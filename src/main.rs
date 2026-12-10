mod audio;
mod library;
mod parser;
mod spotify;

use audio::ActiveRecording;
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use library::UserLibraryCache;
use parser::VoiceIntent;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spotify::{SpotifyCredentials, DEFAULT_REDIRECT_URI};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const ACTION_UUID: &str = "com.nicebrotherlol.spotiplay.voice";

const ICON_IDLE_BYTES: &[u8] =
    include_bytes!("../plugin/com.nicebrotherlol.spotiplay.sdPlugin/assets/action@2x.png");
const ICON_REC_BYTES: &[u8] =
    include_bytes!("../plugin/com.nicebrotherlol.spotiplay.sdPlugin/assets/recording@2x.png");
const ICON_SEARCH_BYTES: &[u8] =
    include_bytes!("../plugin/com.nicebrotherlol.spotiplay.sdPlugin/assets/searching@2x.png");

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionSettings {
    pub mic: String,
    pub record_mode: String,
    pub language: String,
    pub whisper_model: String,
    #[serde(default = "default_true")]
    pub show_album_art: bool,
    #[serde(default = "default_true")]
    pub continue_similar: bool,
    pub spotify_device_id: String,
    pub spotify_client_id: String,
    pub spotify_client_secret: String,
    pub spotify_access_token: String,
    pub spotify_refresh_token: String,
    pub spotify_expires_at: u64,
    pub spotify_account_name: String,
    pub spotify_redirect_uri: String,
}

impl Default for ActionSettings {
    fn default() -> Self {
        Self {
            mic: "default".to_string(),
            record_mode: "hybrid".to_string(),
            language: "auto".to_string(),
            whisper_model: "ggml-small-q5_1.bin".to_string(),
            show_album_art: true,
            continue_similar: true,
            spotify_device_id: "active".to_string(),
            spotify_client_id: String::new(),
            spotify_client_secret: String::new(),
            spotify_access_token: String::new(),
            spotify_refresh_token: String::new(),
            spotify_expires_at: 0,
            spotify_account_name: String::new(),
            spotify_redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
        }
    }
}

impl ActionSettings {
    fn to_spotify_creds(&self) -> SpotifyCredentials {
        SpotifyCredentials {
            client_id: self.spotify_client_id.clone(),
            client_secret: self.spotify_client_secret.clone(),
            access_token: self.spotify_access_token.clone(),
            refresh_token: self.spotify_refresh_token.clone(),
            expires_at: self.spotify_expires_at,
            account_name: self.spotify_account_name.clone(),
            redirect_uri: if self.spotify_redirect_uri.trim().is_empty() {
                DEFAULT_REDIRECT_URI.to_string()
            } else {
                self.spotify_redirect_uri.clone()
            },
        }
    }

    fn apply_spotify_creds(&mut self, creds: &SpotifyCredentials) {
        if !creds.client_id.is_empty() {
            self.spotify_client_id = creds.client_id.clone();
        }
        if !creds.client_secret.is_empty() {
            self.spotify_client_secret = creds.client_secret.clone();
        }
        self.spotify_access_token = creds.access_token.clone();
        if !creds.refresh_token.is_empty() {
            self.spotify_refresh_token = creds.refresh_token.clone();
        }
        self.spotify_expires_at = creds.expires_at;
        if !creds.account_name.is_empty() {
            self.spotify_account_name = creds.account_name.clone();
        }
        if !creds.redirect_uri.is_empty() {
            self.spotify_redirect_uri = creds.redirect_uri.clone();
        }
    }

    fn has_spotify_auth(&self) -> bool {
        !self.spotify_access_token.trim().is_empty()
            || (!self.spotify_refresh_token.trim().is_empty()
                && !self.spotify_client_id.trim().is_empty())
    }
}

struct RecordingSession {
    recording: ActiveRecording,
    started_at: Instant,
    tap_timer_running: bool,
    session_id: u64,
}

struct AppState {
    plugin_uuid: String,
    plugin_dir: PathBuf,
    ws_tx: mpsc::UnboundedSender<Value>,
    http: Client,
    icon_idle_uri: String,
    icon_rec_uri: String,
    icon_search_uri: String,
    instances: Mutex<HashMap<String, ActionSettings>>,
    global_creds: Mutex<SpotifyCredentials>,
    library: Mutex<UserLibraryCache>,
    initial_library_synced: AtomicBool,
    recordings: Mutex<HashMap<String, RecordingSession>>,
    next_session_id: Mutex<u64>,
    oauth_cancel: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl AppState {
    fn send_ws(&self, msg: Value) {
        let _ = self.ws_tx.send(msg);
    }

    fn set_image(&self, context: &str, data_uri: &str) {
        self.send_ws(json!({
            "event": "setImage",
            "context": context,
            "payload": {
                "image": data_uri,
                "target": 0
            }
        }));
    }

    fn set_title(&self, context: &str, title: &str) {
        self.send_ws(json!({
            "event": "setTitle",
            "context": context,
            "payload": {
                "title": title,
                "target": 0
            }
        }));
    }

    fn show_ok(&self, context: &str) {
        self.send_ws(json!({
            "event": "showOk",
            "context": context
        }));
    }

    fn show_alert(&self, context: &str) {
        self.send_ws(json!({
            "event": "showAlert",
            "context": context
        }));
    }

    fn open_url(&self, url: &str) {
        self.send_ws(json!({
            "event": "openUrl",
            "payload": {
                "url": url
            }
        }));
    }

    fn log_message(&self, message: &str) {
        eprintln!("[Spotiplay] {}", message);
        self.send_ws(json!({
            "event": "logMessage",
            "payload": {
                "message": message
            }
        }));
    }

    fn send_to_pi(&self, context: &str, payload: Value) {
        self.send_ws(json!({
            "action": ACTION_UUID,
            "event": "sendToPropertyInspector",
            "context": context,
            "payload": payload
        }));
    }

    fn save_instance_settings(&self, context: &str, settings: &ActionSettings) {
        if let Ok(val) = serde_json::to_value(settings) {
            self.send_ws(json!({
                "event": "setSettings",
                "context": context,
                "payload": val
            }));
        }
    }

    fn save_global_creds(&self, creds: &SpotifyCredentials) {
        if let Ok(val) = serde_json::to_value(creds) {
            self.send_ws(json!({
                "event": "setGlobalSettings",
                "context": self.plugin_uuid,
                "payload": val
            }));
        }
    }

    async fn effective_settings(&self, context: &str) -> ActionSettings {
        let mut settings = {
            let map = self.instances.lock().await;
            map.get(context).cloned().unwrap_or_default()
        };
        if !settings.has_spotify_auth() {
            let g = self.global_creds.lock().await;
            if !g.access_token.is_empty() || !g.refresh_token.is_empty() || !g.client_id.is_empty()
            {
                if settings.spotify_client_id.is_empty() || settings.spotify_client_id == g.client_id
                {
                    settings.apply_spotify_creds(&g);
                }
            }
        }
        settings
    }

    async fn persist_updated_creds(&self, context: Option<&str>, creds: SpotifyCredentials) {
        {
            let mut g = self.global_creds.lock().await;
            *g = creds.clone();
        }
        self.save_global_creds(&creds);

        if let Some(ctx) = context {
            let updated_settings = {
                let mut map = self.instances.lock().await;
                let entry = map.entry(ctx.to_string()).or_default();
                entry.apply_spotify_creds(&creds);
                entry.clone()
            };
            self.save_instance_settings(ctx, &updated_settings);
        }
    }
}

#[derive(Deserialize)]
struct IncomingEvent {
    event: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    payload: Option<Value>,
}

fn parse_cli_args() -> Result<(u16, String, String), String> {
    let args: Vec<String> = std::env::args().collect();
    let mut port: Option<u16> = None;
    let mut plugin_uuid: Option<String> = None;
    let mut register_event: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        let flag = args[i].trim_start_matches('-');
        if i + 1 < args.len() {
            match flag {
                "port" => {
                    port = args[i + 1].parse::<u16>().ok();
                    i += 2;
                    continue;
                }
                "pluginUUID" => {
                    plugin_uuid = Some(args[i + 1].clone());
                    i += 2;
                    continue;
                }
                "registerEvent" => {
                    register_event = Some(args[i + 1].clone());
                    i += 2;
                    continue;
                }
                "info" => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        i += 1;
    }

    match (port, plugin_uuid, register_event) {
        (Some(p), Some(u), Some(r)) => Ok((p, u, r)),
        _ => Err(format!(
            "Expected OpenDeck WebSocket flags (-port, -pluginUUID, -registerEvent), got: {:?}",
            &args[1..]
        )),
    }
}

fn resolve_plugin_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let (port, plugin_uuid, register_event) = match parse_cli_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[Spotiplay] {}", e);
            std::process::exit(1);
        }
    };

    let url = format!("ws://127.0.0.1:{}", port);
    let (ws_stream, _) = match connect_async(&url).await {
        Ok(conn) => conn,
        Err(e) => {
            eprintln!("[Spotiplay] Failed to connect to {}: {}", url, e);
            std::process::exit(1);
        }
    };

    let (mut ws_write, mut ws_read) = ws_stream.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();

    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Ok(txt) = serde_json::to_string(&msg) {
                if ws_write.send(Message::Text(txt)).await.is_err() {
                    break;
                }
            }
        }
    });

    let _ = tx.send(json!({
        "event": register_event,
        "uuid": plugin_uuid
    }));
    let _ = tx.send(json!({
        "event": "getGlobalSettings",
        "context": plugin_uuid
    }));

    let http = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Spotiplay-OpenDeck/1.2")
        .build()
        .expect("Failed building HTTP client");

    let plugin_dir = resolve_plugin_dir();
    // Clear previous run's local library cache on startup so it is rewritten fresh once credentials load
    let _ = std::fs::remove_file(plugin_dir.join("library_cache.json"));

    let state = Arc::new(AppState {
        plugin_uuid,
        plugin_dir,
        ws_tx: tx,
        http,
        icon_idle_uri: format!("data:image/png;base64,{}", BASE64_STD.encode(ICON_IDLE_BYTES)),
        icon_rec_uri: format!("data:image/png;base64,{}", BASE64_STD.encode(ICON_REC_BYTES)),
        icon_search_uri: format!(
            "data:image/png;base64,{}",
            BASE64_STD.encode(ICON_SEARCH_BYTES)
        ),
        instances: Mutex::new(HashMap::new()),
        global_creds: Mutex::new(SpotifyCredentials::default()),
        library: Mutex::new(UserLibraryCache::default()),
        initial_library_synced: AtomicBool::new(false),
        recordings: Mutex::new(HashMap::new()),
        next_session_id: Mutex::new(1),
        oauth_cancel: Mutex::new(None),
    });

    while let Some(Ok(msg)) = ws_read.next().await {
        let txt = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };

        let Ok(ev) = serde_json::from_str::<IncomingEvent>(&txt) else {
            continue;
        };

        let st = Arc::clone(&state);
        tokio::spawn(async move {
            handle_event(st, ev).await;
        });
    }
}

/// Syncs the user's playlists & favorite artists/tracks once on initial plugin load in OpenDeck.
async fn trigger_startup_library_sync_once(
    state: Arc<AppState>,
    creds: SpotifyCredentials,
    notify_context: Option<String>,
) {
    if creds.access_token.trim().is_empty() && creds.refresh_token.trim().is_empty() {
        return;
    }
    if state
        .initial_library_synced
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    run_library_sync(state, creds, notify_context).await;
}

async fn run_library_sync(
    state: Arc<AppState>,
    creds: SpotifyCredentials,
    notify_context: Option<String>,
) {
    let Ok((tok, maybe_updated)) = spotify::ensure_valid_token(&state.http, &creds).await else {
        return;
    };
    if let Some(updated) = maybe_updated {
        state
            .persist_updated_creds(notify_context.as_deref(), updated)
            .await;
    }

    let synced = library::sync_user_library(&state.http, &tok, &state.plugin_dir).await;
    let msg = format!(
        "Startup library sync: {} playlists, {} fav artists, {} fav tracks",
        synced.playlists.len(),
        synced.favorite_artists.len(),
        synced.favorite_tracks.len()
    );
    state.log_message(&msg);

    {
        let mut guard = state.library.lock().await;
        *guard = synced;
    }

    if let Some(ctx) = notify_context {
        push_inspector_state(&state, &ctx, false).await;
    }
}

async fn handle_event(state: Arc<AppState>, ev: IncomingEvent) {
    match ev.event.as_str() {
        "didReceiveGlobalSettings" => {
            if let Some(payload) = ev.payload {
                if let Some(settings_val) = payload.get("settings") {
                    if let Ok(creds) =
                        serde_json::from_value::<SpotifyCredentials>(settings_val.clone())
                    {
                        if !creds.client_id.is_empty() || !creds.access_token.is_empty() {
                            {
                                let mut g = state.global_creds.lock().await;
                                *g = creds.clone();
                            }
                            trigger_startup_library_sync_once(Arc::clone(&state), creds, None)
                                .await;
                        }
                    }
                }
            }
        }
        "willAppear" | "didReceiveSettings" => {
            let Some(context) = ev.context else { return };
            let mut parsed = ev
                .payload
                .as_ref()
                .and_then(|p| p.get("settings"))
                .and_then(|s| serde_json::from_value::<ActionSettings>(s.clone()).ok())
                .unwrap_or_default();

            if !parsed.has_spotify_auth() {
                let g = state.global_creds.lock().await;
                if !g.access_token.is_empty() || !g.refresh_token.is_empty() {
                    parsed.apply_spotify_creds(&g);
                    state.save_instance_settings(&context, &parsed);
                }
            } else {
                let mut g = state.global_creds.lock().await;
                if g.access_token.is_empty() && g.refresh_token.is_empty() {
                    let creds = parsed.to_spotify_creds();
                    *g = creds.clone();
                    state.save_global_creds(&creds);
                }
            }

            let creds_for_sync = parsed.to_spotify_creds();
            {
                let mut map = state.instances.lock().await;
                map.insert(context.clone(), parsed);
            }

            if ev.event == "willAppear" {
                state.set_image(&context, &state.icon_idle_uri);
            }

            trigger_startup_library_sync_once(
                Arc::clone(&state),
                creds_for_sync,
                Some(context),
            )
            .await;
        }
        "willDisappear" => {
            if let Some(context) = ev.context {
                let maybe_rec = {
                    let mut recs = state.recordings.lock().await;
                    recs.remove(&context)
                };
                if let Some(sess) = maybe_rec {
                    if let Ok(wav) = sess.recording.stop().await {
                        let _ = tokio::fs::remove_file(wav).await;
                    }
                }
            }
        }
        "propertyInspectorDidAppear" => {
            if let Some(context) = ev.context {
                push_inspector_state(&state, &context, false).await;
            }
        }
        "sendToPlugin" => {
            if let (Some(context), Some(payload)) = (ev.context, ev.payload) {
                handle_pi_command(state, context, payload).await;
            }
        }
        "keyDown" => {
            if let Some(context) = ev.context {
                if let Some(s) = ev
                    .payload
                    .as_ref()
                    .and_then(|p| p.get("settings"))
                    .and_then(|v| serde_json::from_value::<ActionSettings>(v.clone()).ok())
                {
                    let mut map = state.instances.lock().await;
                    map.insert(context.clone(), s);
                }
                handle_key_down(state, context).await;
            }
        }
        "keyUp" => {
            if let Some(context) = ev.context {
                handle_key_up(state, context).await;
            }
        }
        _ => {}
    }
}

async fn handle_key_down(state: Arc<AppState>, context: String) {
    let existing_tap = {
        let mut recs = state.recordings.lock().await;
        if recs.get(&context).map(|r| r.tap_timer_running).unwrap_or(false) {
            recs.remove(&context)
        } else {
            None
        }
    };
    if let Some(sess) = existing_tap {
        finalize_and_play(state, context, sess.recording).await;
        return;
    }

    let settings = state.effective_settings(&context).await;
    let rec = match ActiveRecording::start(&context, &settings.mic).await {
        Ok(r) => r,
        Err(e) => {
            state.log_message(&format!("Mic start error: {}", e));
            state.show_alert(&context);
            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "error",
                    "message": e
                }),
            );
            return;
        }
    };

    let session_id = {
        let mut id_guard = state.next_session_id.lock().await;
        let id = *id_guard;
        *id_guard += 1;
        id
    };

    {
        let mut recs = state.recordings.lock().await;
        recs.insert(
            context.clone(),
            RecordingSession {
                recording: rec,
                started_at: Instant::now(),
                tap_timer_running: false,
                session_id,
            },
        );
    }

    state.set_image(&context, &state.icon_rec_uri);
    state.set_title(&context, "REC");

    let st_cap = Arc::clone(&state);
    let ctx_cap = context.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(12)).await;
        let expired = {
            let mut recs = st_cap.recordings.lock().await;
            if recs
                .get(&ctx_cap)
                .map(|r| r.session_id == session_id)
                .unwrap_or(false)
            {
                recs.remove(&ctx_cap)
            } else {
                None
            }
        };
        if let Some(sess) = expired {
            finalize_and_play(st_cap, ctx_cap, sess.recording).await;
        }
    });
}

async fn handle_key_up(state: Arc<AppState>, context: String) {
    let settings = state.effective_settings(&context).await;

    enum UpAction {
        StopNow(ActiveRecording),
        WaitRemaining(Duration, u64),
        Nothing,
    }

    let action = {
        let mut recs = state.recordings.lock().await;
        if let Some(sess) = recs.get_mut(&context) {
            if sess.tap_timer_running {
                UpAction::Nothing
            } else {
                let held = sess.started_at.elapsed();
                let use_3s_fallback = settings.record_mode == "tap3s"
                    || (settings.record_mode != "hold" && held < Duration::from_millis(380));

                if use_3s_fallback && held < Duration::from_secs(3) {
                    sess.tap_timer_running = true;
                    let remaining = Duration::from_secs(3).saturating_sub(held);
                    UpAction::WaitRemaining(remaining, sess.session_id)
                } else {
                    let removed = recs.remove(&context).unwrap();
                    UpAction::StopNow(removed.recording)
                }
            }
        } else {
            UpAction::Nothing
        }
    };

    match action {
        UpAction::StopNow(rec) => {
            finalize_and_play(state, context, rec).await;
        }
        UpAction::WaitRemaining(rem, sid) => {
            state.set_title(&context, "3s...");
            tokio::time::sleep(rem).await;
            let maybe_sess = {
                let mut recs = state.recordings.lock().await;
                if recs.get(&context).map(|r| r.session_id == sid).unwrap_or(false) {
                    recs.remove(&context)
                } else {
                    None
                }
            };
            if let Some(sess) = maybe_sess {
                finalize_and_play(state, context, sess.recording).await;
            }
        }
        UpAction::Nothing => {}
    }
}

async fn finalize_and_play(state: Arc<AppState>, context: String, rec: ActiveRecording) {
    state.set_image(&context, &state.icon_search_uri);
    state.set_title(&context, "...");

    let wav_path = match rec.stop().await {
        Ok(p) => p,
        Err(e) => {
            state.log_message(&format!("Recording stop error: {}", e));
            reset_button_with_alert(&state, &context, &e).await;
            return;
        }
    };

    let settings = state.effective_settings(&context).await;
    let glossary = {
        let lib = state.library.lock().await;
        lib.build_whisper_glossary()
    };

    let transcript = match audio::transcribe_wav(
        &state.plugin_dir,
        &wav_path,
        &settings.language,
        &settings.whisper_model,
        &glossary,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            state.log_message(&format!("Whisper error: {}", e));
            reset_button_with_alert(&state, &context, &e).await;
            return;
        }
    };

    state.log_message(&format!("Whisper heard: '{}'", transcript));
    execute_command_text(state, context, transcript, glossary).await;
}

async fn execute_command_text(
    state: Arc<AppState>,
    context: String,
    transcript: String,
    glossary: String,
) {
    let Some(intent) = parser::parse_voice_intent(&transcript, &glossary) else {
        let msg = if transcript.trim().is_empty() {
            "No speech detected. Check your selected Mic.".to_string()
        } else {
            format!("Could not understand command '{}'", transcript)
        };
        state.log_message(&msg);
        reset_button_with_alert(&state, &context, &msg).await;
        return;
    };

    state.log_message(&format!("Parsed intent -> {:?}", intent));

    let settings = state.effective_settings(&context).await;
    let creds = settings.to_spotify_creds();
    let (mut access_token, maybe_updated) =
        match spotify::ensure_valid_token(&state.http, &creds).await {
            Ok(res) => res,
            Err(e) => {
                state.log_message(&e);
                reset_button_with_alert(&state, &context, &e).await;
                return;
            }
        };

    if let Some(updated) = maybe_updated {
        state
            .persist_updated_creds(Some(&context), updated)
            .await;
    }

    // Refresh once on 401 helper
    if !creds.refresh_token.is_empty() {
        // Ensure library was synced if startup sync hadn't run yet
        let is_empty_lib = state.library.lock().await.is_empty();
        if is_empty_lib && !state.initial_library_synced.load(Ordering::SeqCst) {
            trigger_startup_library_sync_once(
                Arc::clone(&state),
                settings.to_spotify_creds(),
                None,
            )
            .await;
        }
    }

    let library_snapshot = state.library.lock().await.clone();

    // Outcome summary: (button_label, status_message, optional_artwork_url)
    let outcome: Result<(String, String, Option<String>), String> =
        dispatch_intent(&state, &mut access_token, &creds, &context, &settings, &library_snapshot, intent).await;

    match outcome {
        Ok((btn_label, status_msg, art_url)) => {
            state.log_message(&status_msg);

            let mut displayed_cover = false;
            if settings.show_album_art {
                if let Some(url) = art_url {
                    if let Some(data_uri) = spotify::fetch_image_data_uri(&state.http, &url).await {
                        state.set_image(&context, &data_uri);
                        displayed_cover = true;
                    }
                }
            }
            if !displayed_cover {
                state.set_image(&context, &state.icon_idle_uri);
            }

            state.show_ok(&context);
            state.set_title(&context, &truncate_label(&btn_label, 11));

            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "ok",
                    "message": format!("Heard: \"{}\" → {}", transcript, status_msg)
                }),
            );

            tokio::time::sleep(Duration::from_secs(5)).await;
            let is_recording = state.recordings.lock().await.contains_key(&context);
            if !is_recording {
                state.set_image(&context, &state.icon_idle_uri);
                state.set_title(&context, "");
            }
        }
        Err(e) => {
            state.log_message(&e);
            reset_button_with_alert(&state, &context, &e).await;
        }
    }
}

async fn dispatch_intent(
    state: &Arc<AppState>,
    access_token: &mut String,
    creds: &SpotifyCredentials,
    context: &str,
    settings: &ActionSettings,
    library: &UserLibraryCache,
    intent: VoiceIntent,
) -> Result<(String, String, Option<String>), String> {
    match intent {
        VoiceIntent::Control(ctrl) => {
            let label = spotify::execute_player_control(
                &state.http,
                access_token,
                &ctrl,
                &settings.spotify_device_id,
            )
            .await?;
            Ok((label.clone(), format!("Player: {}", label), None))
        }
        VoiceIntent::PlayFavorites { shuffle } => {
            let count = spotify::play_favorites_on_device(
                &state.http,
                access_token,
                library,
                shuffle,
                &settings.spotify_device_id,
            )
            .await?;
            Ok((
                "Liked ♥".to_string(),
                format!("Playing {} Favorite / Liked Songs (Shuffle)", count),
                None,
            ))
        }
        VoiceIntent::PlayPlaylist { name, shuffle } => {
            if let Some(pl) = library.match_playlist(&name, true) {
                spotify::play_context_on_device(
                    &state.http,
                    access_token,
                    &pl.uri,
                    shuffle,
                    &settings.spotify_device_id,
                )
                .await?;
                return Ok((
                    pl.name.clone(),
                    format!(
                        "Playing Playlist '{}'{}",
                        pl.name,
                        if shuffle { " (Shuffle)" } else { "" }
                    ),
                    None,
                ));
            }
            Err(format!(
                "No playlist matching '{}' in your library ({} playlists loaded). Click 'Reconnect Spotify' or 'Sync Library' if missing.",
                name,
                library.playlists.len()
            ))
        }
        VoiceIntent::PlayArtistShuffle { artist } => {
            let res = match spotify::play_artist_shuffle(
                &state.http,
                access_token,
                &artist,
                library,
                &settings.spotify_device_id,
            )
            .await
            {
                Ok(a) => a,
                Err(err) if err.contains("401") && !creds.refresh_token.is_empty() => {
                    let refreshed = spotify::refresh_access_token(&state.http, creds).await?;
                    *access_token = refreshed.access_token.clone();
                    state
                        .persist_updated_creds(Some(context), refreshed)
                        .await;
                    spotify::play_artist_shuffle(
                        &state.http,
                        access_token,
                        &artist,
                        library,
                        &settings.spotify_device_id,
                    )
                    .await?
                }
                Err(e) => return Err(e),
            };

            Ok((
                format!("🔀 {}", res.name),
                format!("Shuffling songs by {}", res.name),
                res.image_url,
            ))
        }
        VoiceIntent::PlayQuery(query) => {
            // 1. If no artist was specified ("Spiele {Name}"), check if `{Name}` matches one of the user's Playlists!
            if query.artist.is_none() {
                if let Some(pl) = library.match_playlist(&query.song, false) {
                    spotify::play_context_on_device(
                        &state.http,
                        access_token,
                        &pl.uri,
                        query.shuffle,
                        &settings.spotify_device_id,
                    )
                    .await?;
                    return Ok((
                        pl.name.clone(),
                        format!(
                            "Playing Playlist '{}'{}",
                            pl.name,
                            if query.shuffle { " (Shuffle)" } else { "" }
                        ),
                        None,
                    ));
                }
            }

            // 2. Otherwise search best matching track (with automatic 401 refresh retry)
            let matched = match spotify::search_best_track(&state.http, access_token, &query, library)
                .await
            {
                Ok(m) => m,
                Err(err) if err.contains("401") && !creds.refresh_token.is_empty() => {
                    let refreshed = spotify::refresh_access_token(&state.http, creds).await?;
                    *access_token = refreshed.access_token.clone();
                    state
                        .persist_updated_creds(Some(context), refreshed)
                        .await;
                    spotify::search_best_track(&state.http, access_token, &query, library).await?
                }
                Err(e) => return Err(e),
            };

            let queued_total = spotify::play_track_on_device(
                &state.http,
                access_token,
                &matched,
                library,
                settings.continue_similar,
                &settings.spotify_device_id,
            )
            .await?;

            let radio_note = if queued_total > 1 {
                format!(" (+{} similar queued)", queued_total - 1)
            } else {
                String::new()
            };

            Ok((
                matched.name.clone(),
                format!("Playing '{}' – {}{}", matched.name, matched.artist, radio_note),
                matched.album_art_url,
            ))
        }
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = chars.into_iter().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

async fn reset_button_with_alert(state: &AppState, context: &str, err_msg: &str) {
    state.set_image(context, &state.icon_idle_uri);
    state.set_title(context, "");
    state.show_alert(context);
    state.send_to_pi(
        context,
        json!({
            "type": "status",
            "level": "error",
            "message": err_msg
        }),
    );
}

async fn push_inspector_state(state: &Arc<AppState>, context: &str, fetch_devices: bool) {
    let mics = audio::list_microphones().await;
    let settings = state.effective_settings(context).await;
    let model_ready = audio::model_exists(&state.plugin_dir, &settings.whisper_model);

    let mut devices = Vec::new();
    let mut account_name = settings.spotify_account_name.clone();

    if (fetch_devices || settings.has_spotify_auth()) && settings.has_spotify_auth() {
        let creds = settings.to_spotify_creds();
        if let Ok((tok, maybe_updated)) = spotify::ensure_valid_token(&state.http, &creds).await {
            if let Some(mut updated) = maybe_updated {
                if updated.account_name.is_empty() {
                    if let Ok(name) = spotify::fetch_current_user_name(&state.http, &tok).await {
                        updated.account_name = name.clone();
                        account_name = name;
                    }
                }
                state
                    .persist_updated_creds(Some(context), updated)
                    .await;
            } else if account_name.is_empty() {
                if let Ok(name) = spotify::fetch_current_user_name(&state.http, &tok).await {
                    account_name = name.clone();
                    let mut c2 = creds.clone();
                    c2.account_name = name;
                    state.persist_updated_creds(Some(context), c2).await;
                }
            }
            if let Ok(devs) = spotify::list_devices(&state.http, &tok).await {
                devices = devs;
            }
        }
    }

    let (playlist_names, fav_artists_count, fav_tracks_count, missing_scopes) = {
        let lib = state.library.lock().await;
        (
            lib.playlists.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
            lib.favorite_artists.len(),
            lib.favorite_tracks.len(),
            lib.missing_scopes_hint,
        )
    };

    let latest_settings = state.effective_settings(context).await;
    state.send_to_pi(
        context,
        json!({
            "type": "state",
            "mics": mics,
            "devices": devices,
            "model_ready": model_ready,
            "account_name": account_name,
            "connected": latest_settings.has_spotify_auth(),
            "playlists": playlist_names,
            "fav_artists_count": fav_artists_count,
            "fav_tracks_count": fav_tracks_count,
            "missing_scopes_hint": missing_scopes,
            "settings": latest_settings
        }),
    );
}

async fn handle_pi_command(state: Arc<AppState>, context: String, payload: Value) {
    let cmd = payload.get("cmd").and_then(|v| v.as_str()).unwrap_or("");

    match cmd {
        "init" | "refreshMics" => {
            push_inspector_state(&state, &context, false).await;
        }
        "refreshDevices" => {
            push_inspector_state(&state, &context, true).await;
        }
        "syncLibrary" => {
            let settings = state.effective_settings(&context).await;
            if !settings.has_spotify_auth() {
                state.send_to_pi(
                    &context,
                    json!({
                        "type": "status",
                        "level": "error",
                        "message": "Connect Spotify first before syncing playlists & favorites."
                    }),
                );
                return;
            }
            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "info",
                    "message": "Syncing your Spotify playlists & favorite artists/tracks..."
                }),
            );
            run_library_sync(
                Arc::clone(&state),
                settings.to_spotify_creds(),
                Some(context.clone()),
            )
            .await;
            let (pl_cnt, art_cnt, tr_cnt, missing) = {
                let lib = state.library.lock().await;
                (
                    lib.playlists.len(),
                    lib.favorite_artists.len(),
                    lib.favorite_tracks.len(),
                    lib.missing_scopes_hint,
                )
            };
            let msg = if missing && pl_cnt == 0 && art_cnt == 0 {
                "Click 'Reconnect Spotify' once to approve Playlist & Favorites permissions.".to_string()
            } else {
                format!(
                    "Synced {} playlists, {} favorite artists, {} favorite songs!",
                    pl_cnt, art_cnt, tr_cnt
                )
            };
            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": if missing && pl_cnt == 0 { "info" } else { "ok" },
                    "message": msg
                }),
            );
        }
        "testCommand" => {
            let text = payload
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                return;
            }
            let glossary = state.library.lock().await.build_whisper_glossary();
            execute_command_text(state, context, text, glossary).await;
        }
        "connectSpotify" => {
            let mut settings = state.effective_settings(&context).await;
            if let Some(cid) = payload.get("client_id").and_then(|v| v.as_str()) {
                settings.spotify_client_id = cid.trim().to_string();
            }
            if let Some(sec) = payload.get("client_secret").and_then(|v| v.as_str()) {
                settings.spotify_client_secret = sec.trim().to_string();
            }
            if let Some(redir) = payload.get("redirect_uri").and_then(|v| v.as_str()) {
                if !redir.trim().is_empty() {
                    settings.spotify_redirect_uri = redir.trim().to_string();
                }
            }
            {
                let mut map = state.instances.lock().await;
                map.insert(context.clone(), settings.clone());
            }
            state.save_instance_settings(&context, &settings);

            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "info",
                    "message": "Browser opened — approve Spotify login (with Playlists & Favorites access)..."
                }),
            );

            let cancel_rx = {
                let mut guard = state.oauth_cancel.lock().await;
                if let Some(prev_tx) = guard.take() {
                    let _ = prev_tx.send(());
                }
                let (tx, rx) = tokio::sync::oneshot::channel();
                *guard = Some(tx);
                rx
            };
            tokio::time::sleep(Duration::from_millis(50)).await;

            let creds = settings.to_spotify_creds();
            let st_open = Arc::clone(&state);
            match spotify::start_pkce_oauth_flow(state.http.clone(), creds, cancel_rx, move |url| {
                st_open.open_url(&url);
            })
            .await
            {
                Ok(connected_creds) => {
                    let name = connected_creds.account_name.clone();
                    state
                        .persist_updated_creds(Some(&context), connected_creds.clone())
                        .await;
                    state.initial_library_synced.store(true, Ordering::SeqCst);
                    run_library_sync(
                        Arc::clone(&state),
                        connected_creds,
                        Some(context.clone()),
                    )
                    .await;
                    push_inspector_state(&state, &context, true).await;
                    let (pl_cnt, art_cnt) = {
                        let lib = state.library.lock().await;
                        (lib.playlists.len(), lib.favorite_artists.len())
                    };
                    state.send_to_pi(
                        &context,
                        json!({
                            "type": "status",
                            "level": "ok",
                            "message": format!(
                                "Connected{}! Loaded {} playlists & {} favorite artists.",
                                if name.is_empty() { String::new() } else { format!(" as {}", name) },
                                pl_cnt,
                                art_cnt
                            )
                        }),
                    );
                }
                Err(e) => {
                    state.log_message(&format!("Spotify OAuth error: {}", e));
                    state.send_to_pi(
                        &context,
                        json!({
                            "type": "status",
                            "level": "error",
                            "message": e
                        }),
                    );
                }
            }
        }
        "verifyDirectToken" => {
            let mut settings = state.effective_settings(&context).await;
            if let Some(tok) = payload.get("access_token").and_then(|v| v.as_str()) {
                settings.spotify_access_token = tok.trim().to_string();
                settings.spotify_expires_at = 0;
            }
            if let Some(rt) = payload.get("refresh_token").and_then(|v| v.as_str()) {
                if !rt.trim().is_empty() {
                    settings.spotify_refresh_token = rt.trim().to_string();
                }
            }
            if let Some(cid) = payload.get("client_id").and_then(|v| v.as_str()) {
                if !cid.trim().is_empty() {
                    settings.spotify_client_id = cid.trim().to_string();
                }
            }

            let mut creds = settings.to_spotify_creds();
            match spotify::ensure_valid_token(&state.http, &creds).await {
                Ok((tok, maybe_refreshed)) => {
                    if let Some(r) = maybe_refreshed {
                        creds = r;
                    }
                    match spotify::fetch_current_user_name(&state.http, &tok).await {
                        Ok(name) => {
                            creds.account_name = name.clone();
                            state
                                .persist_updated_creds(Some(&context), creds.clone())
                                .await;
                            run_library_sync(Arc::clone(&state), creds, Some(context.clone()))
                                .await;
                            push_inspector_state(&state, &context, true).await;
                            state.send_to_pi(
                                &context,
                                json!({
                                    "type": "status",
                                    "level": "ok",
                                    "message": format!("Token verified! Connected as {}", name)
                                }),
                            );
                        }
                        Err(e) => {
                            state.send_to_pi(
                                &context,
                                json!({
                                    "type": "status",
                                    "level": "error",
                                    "message": format!("Spotify API rejected token: {}", e)
                                }),
                            );
                        }
                    }
                }
                Err(e) => {
                    state.send_to_pi(
                        &context,
                        json!({
                            "type": "status",
                            "level": "error",
                            "message": e
                        }),
                    );
                }
            }
        }
        "disconnectSpotify" => {
            let mut settings = state.effective_settings(&context).await;
            settings.spotify_access_token.clear();
            settings.spotify_refresh_token.clear();
            settings.spotify_account_name.clear();
            settings.spotify_expires_at = 0;
            let cleared = settings.to_spotify_creds();
            state
                .persist_updated_creds(Some(&context), cleared)
                .await;
            {
                let mut lib = state.library.lock().await;
                *lib = UserLibraryCache::default();
            }
            push_inspector_state(&state, &context, false).await;
            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "info",
                    "message": "Disconnected Spotify session."
                }),
            );
        }
        "downloadModel" => {
            let model_name = payload
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("ggml-small-q5_1.bin")
                .to_string();
            download_whisper_model(state, context, model_name).await;
        }
        _ => {}
    }
}

async fn download_whisper_model(state: Arc<AppState>, context: String, model_name: String) {
    let allowed = [
        "ggml-small-q5_1.bin",
        "ggml-base-q5_1.bin",
        "ggml-tiny-q5_1.bin",
    ];
    if !allowed.contains(&model_name.as_str()) {
        state.send_to_pi(
            &context,
            json!({
                "type": "status",
                "level": "error",
                "message": format!("Unsupported model filename: {}", model_name)
            }),
        );
        return;
    }

    let models_dir = state.plugin_dir.join("models");
    let _ = tokio::fs::create_dir_all(&models_dir).await;
    let target_path = models_dir.join(&model_name);
    if target_path.exists() {
        push_inspector_state(&state, &context, false).await;
        state.send_to_pi(
            &context,
            json!({
                "type": "status",
                "level": "ok",
                "message": format!("Model {} is already installed.", model_name)
            }),
        );
        return;
    }

    state.send_to_pi(
        &context,
        json!({
            "type": "status",
            "level": "info",
            "message": format!("Downloading {} from HuggingFace...", model_name)
        }),
    );

    let url = format!(
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
        model_name
    );
    let tmp_path = models_dir.join(format!("{}.part", model_name));

    let dl_client = Client::builder()
        .user_agent("Spotiplay-OpenDeck/1.2")
        .build()
        .unwrap_or_else(|_| state.http.clone());

    let res: Result<(), String> = async {
        let resp = dl_client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Download failed: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} downloading {}", resp.status(), model_name));
        }
        let mut file = tokio::fs::File::create(&tmp_path)
            .await
            .map_err(|e| format!("Cannot create {}: {}", tmp_path.display(), e))?;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| format!("Stream error: {}", e))?;
            file.write_all(&bytes)
                .await
                .map_err(|e| format!("Disk write error: {}", e))?;
        }
        file.flush().await.map_err(|e| e.to_string())?;
        tokio::fs::rename(&tmp_path, &target_path)
            .await
            .map_err(|e| format!("Rename failed: {}", e))?;
        Ok(())
    }
    .await;

    match res {
        Ok(()) => {
            push_inspector_state(&state, &context, false).await;
            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "ok",
                    "message": format!("Downloaded {}! Ready for voice commands.", model_name)
                }),
            );
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            state.send_to_pi(
                &context,
                json!({
                    "type": "status",
                    "level": "error",
                    "message": e
                }),
            );
        }
    }
}

#[allow(dead_code)]
fn _assert_path_ref(_p: &Path) {}
