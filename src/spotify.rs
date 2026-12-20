use crate::library::UserLibraryCache;
use crate::parser::{ParsedVoiceQuery, PlayerControl};
use base64::{
    engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD},
    Engine as _,
};
use rand::seq::SliceRandom;
use rand::Rng;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;

pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SpotifyCredentials {
    pub client_id: String,
    pub client_secret: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: u64,
    pub account_name: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpotifyDevice {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub device_type: String,
    pub is_active: bool,
    #[serde(default)]
    pub is_restricted: bool,
}

#[derive(Debug, Clone)]
pub struct MatchedTrack {
    pub uri: String,
    pub name: String,
    pub artist: String,
    pub secondary_artists: Vec<String>,
    #[allow(dead_code)]
    pub release_year: Option<u16>,
    pub album_art_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MatchedArtist {
    pub uri: String,
    pub name: String,
    pub image_url: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct DevicesResponse {
    #[serde(default)]
    devices: Vec<RawSpotifyDevice>,
}

#[derive(Deserialize)]
struct RawSpotifyDevice {
    id: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    device_type: String,
    #[serde(default)]
    is_active: bool,
    #[serde(default)]
    is_restricted: bool,
}

#[derive(Deserialize)]
struct SearchResponse {
    tracks: Option<TracksPage>,
    artists: Option<ArtistsPage>,
}

#[derive(Deserialize)]
struct TracksPage {
    #[serde(default)]
    items: Vec<Option<TrackItem>>,
}

#[derive(Deserialize)]
struct ArtistsPage {
    #[serde(default)]
    items: Vec<Option<FullArtistItem>>,
}

#[derive(Clone, Debug, Deserialize)]
struct ImageObject {
    url: String,
    #[serde(default)]
    width: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Default)]
struct AlbumObject {
    #[serde(default)]
    images: Vec<ImageObject>,
    #[serde(default)]
    release_date: Option<String>,
}

/// Every non-essential field is `#[serde(default)]` for Spotify 2026 Development Mode compatibility.
#[derive(Clone, Debug, Deserialize)]
struct TrackItem {
    uri: String,
    name: String,
    #[serde(default)]
    popularity: Option<u32>,
    #[serde(default)]
    artists: Vec<ArtistItem>,
    #[serde(default)]
    album: AlbumObject,
}

#[derive(Clone, Debug, Deserialize)]
struct ArtistItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    uri: String,
}

#[derive(Clone, Debug, Deserialize)]
struct FullArtistItem {
    uri: String,
    name: String,
    #[serde(default)]
    images: Vec<ImageObject>,
}

#[derive(Clone, Debug)]
struct RankedCandidate {
    track: TrackItem,
    rank_index: usize,
}

#[derive(Deserialize)]
struct UserProfile {
    display_name: Option<String>,
    id: String,
}

#[derive(Deserialize)]
struct PlayerStateResponse {
    device: Option<PlayerDeviceVolume>,
}

#[derive(Deserialize)]
struct PlayerDeviceVolume {
    volume_percent: Option<u8>,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn pick_compact_image(images: &[ImageObject]) -> Option<String> {
    // Prefer ~64px..300px thumbnail for tiny RAM & instant download onto Stream Deck key
    images
        .iter()
        .filter(|img| !img.url.is_empty())
        .min_by_key(|img| {
            let w = img.width.unwrap_or(300);
            w.abs_diff(144)
        })
        .map(|img| img.url.clone())
}

pub async fn fetch_image_data_uri(http: &Client, url: &str) -> Option<String> {
    let resp = tokio::time::timeout(std::time::Duration::from_secs(3), http.get(url).send())
        .await
        .ok()?
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_string();
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 512 * 1024 {
        return None;
    }
    Some(format!("data:{};base64,{}", mime, BASE64_STD.encode(&bytes)))
}

pub async fn ensure_valid_token(
    http: &Client,
    creds: &SpotifyCredentials,
) -> Result<(String, Option<SpotifyCredentials>), String> {
    let now = now_epoch();
    let has_valid_access = !creds.access_token.trim().is_empty()
        && (creds.expires_at == 0 || creds.expires_at > now + 45);

    if has_valid_access {
        return Ok((creds.access_token.trim().to_string(), None));
    }

    if !creds.refresh_token.trim().is_empty() && !creds.client_id.trim().is_empty() {
        let updated = refresh_access_token(http, creds).await?;
        let tok = updated.access_token.clone();
        return Ok((tok, Some(updated)));
    }

    if !creds.access_token.trim().is_empty() {
        return Ok((creds.access_token.trim().to_string(), None));
    }

    Err("Spotify is not configured yet. Enter your Spotify Client ID & click Connect in Settings.".to_string())
}

pub async fn refresh_access_token(
    http: &Client,
    creds: &SpotifyCredentials,
) -> Result<SpotifyCredentials, String> {
    let client_id = creds.client_id.trim();
    let refresh_tok = creds.refresh_token.trim();
    if client_id.is_empty() || refresh_tok.is_empty() {
        return Err("Missing Spotify Client ID or Refresh Token".to_string());
    }

    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_tok),
        ("client_id", client_id),
    ];
    let secret = creds.client_secret.trim();
    if !secret.is_empty() {
        form.push(("client_secret", secret));
    }

    let resp = http
        .post("https://accounts.spotify.com/api/token")
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Token refresh network error: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Spotify token refresh failed ({}): {}", status, body));
    }

    let tr: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Invalid token refresh JSON: {}", e))?;

    let mut updated = creds.clone();
    updated.access_token = tr.access_token;
    if let Some(new_rt) = tr.refresh_token {
        if !new_rt.is_empty() {
            updated.refresh_token = new_rt;
        }
    }
    updated.expires_at = now_epoch() + tr.expires_in.unwrap_or(3600);
    Ok(updated)
}

/// Temporary one-shot OAuth 2.0 PKCE loopback login flow with playlist & favorites read scopes.
pub async fn start_pkce_oauth_flow<F>(
    http: Client,
    mut creds: SpotifyCredentials,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
    open_url_cb: F,
) -> Result<SpotifyCredentials, String>
where
    F: FnOnce(String),
{
    let client_id = creds.client_id.trim().to_string();
    if client_id.is_empty() {
        return Err("Please enter your Spotify Client ID first.".to_string());
    }

    let redirect_uri = if creds.redirect_uri.trim().is_empty() {
        DEFAULT_REDIRECT_URI.to_string()
    } else {
        creds.redirect_uri.trim().to_string()
    };

    let port: u16 = redirect_uri
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .and_then(|hostport| hostport.split(':').nth(1))
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8888);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let socket = TcpSocket::new_v4().map_err(|e| format!("Socket error: {}", e))?;
    let _ = socket.set_reuseaddr(true);
    socket.bind(addr).map_err(|e| {
        format!(
            "Could not bind local OAuth callback port 127.0.0.1:{}: {}",
            port, e
        )
    })?;
    let listener = socket
        .listen(8)
        .map_err(|e| format!("Could not listen on OAuth callback port: {}", e))?;

    let verifier: String = {
        const CHARSET: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
        let mut rng = rand::thread_rng();
        (0..64)
            .map(|_| {
                let idx = rng.gen_range(0..CHARSET.len());
                CHARSET[idx] as char
            })
            .collect()
    };
    let challenge = {
        let digest = Sha256::digest(verifier.as_bytes());
        URL_SAFE_NO_PAD.encode(digest)
    };

    let scopes = "user-modify-playback-state user-read-playback-state user-read-currently-playing playlist-read-private playlist-read-collaborative user-top-read user-library-read user-follow-read";
    let auth_url = format!(
        "https://accounts.spotify.com/authorize?client_id={}&response_type=code&redirect_uri={}&code_challenge_method=S256&code_challenge={}&scope={}",
        urlencoding::encode(&client_id),
        urlencoding::encode(&redirect_uri),
        urlencoding::encode(&challenge),
        urlencoding::encode(scopes),
    );

    open_url_cb(auth_url);

    let wait_fut = async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|e| format!("OAuth accept failed: {}", e))?;

            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("");

            if path.starts_with("/favicon") {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                continue;
            }

            if let Some(err) = extract_query_param(path, "error") {
                let html = format!(
                    "<html><body style='background:#121212;color:#ff5555;font-family:sans-serif;text-align:center;padding-top:60px'><h2>Spotify Login Cancelled ({})</h2><p>You can close this tab and try again in OpenDeck.</p></body></html>",
                    err
                );
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                return Err(format!("Spotify authorization error: {}", err));
            }

            if let Some(code) = extract_query_param(path, "code") {
                let html = "<html><body style='background:#121212;color:#1ED760;font-family:sans-serif;text-align:center;padding-top:60px'><h2>&#10003; Spotiplay Connected!</h2><p style='color:#ccc'>Playlists &amp; Favorites will now sync automatically. You can close this tab.</p></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
                return Ok(code);
            }

            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
        }
    };

    let code = tokio::select! {
        _ = &mut cancel_rx => {
            return Err("Previous Spotify login attempt superseded.".to_string());
        }
        res = tokio::time::timeout(std::time::Duration::from_secs(150), wait_fut) => {
            res.map_err(|_| "Spotify login timed out after 150 seconds.".to_string())??
        }
    };

    drop(listener);

    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", &client_id),
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", &redirect_uri),
        ("code_verifier", &verifier),
    ];
    let secret = creds.client_secret.trim().to_string();
    if !secret.is_empty() {
        form.push(("client_secret", &secret));
    }

    let resp = http
        .post("https://accounts.spotify.com/api/token")
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Token exchange network error: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Token exchange failed ({}): {}", status, body));
    }

    let tr: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Invalid token JSON: {}", e))?;

    creds.access_token = tr.access_token;
    if let Some(rt) = tr.refresh_token {
        creds.refresh_token = rt;
    }
    creds.expires_at = now_epoch() + tr.expires_in.unwrap_or(3600);
    creds.redirect_uri = redirect_uri;

    if let Ok(profile_name) = fetch_current_user_name(&http, &creds.access_token).await {
        creds.account_name = profile_name;
    }

    Ok(creds)
}

pub async fn fetch_current_user_name(http: &Client, access_token: &str) -> Result<String, String> {
    let resp = http
        .get("https://api.spotify.com/v1/me")
        .bearer_auth(access_token.trim())
        .send()
        .await
        .map_err(|e| format!("Profile request error: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Spotify /v1/me returned {}", resp.status()));
    }

    let profile: UserProfile = resp
        .json()
        .await
        .map_err(|e| format!("Invalid profile JSON: {}", e))?;

    Ok(profile
        .display_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(profile.id))
}

fn extract_query_param(path: &str, key: &str) -> Option<String> {
    let query = path.split('?').nth(1)?;
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        let k = kv.next()?;
        let v = kv.next().unwrap_or("");
        if k == key {
            return urlencoding::decode(v).ok().map(|s| s.into_owned());
        }
    }
    None
}

pub async fn list_devices(http: &Client, access_token: &str) -> Result<Vec<SpotifyDevice>, String> {
    let resp = http
        .get("https://api.spotify.com/v1/me/player/devices")
        .bearer_auth(access_token.trim())
        .send()
        .await
        .map_err(|e| format!("Devices request failed: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Spotify devices error ({}): {}", status, body));
    }

    let data: DevicesResponse = resp
        .json()
        .await
        .map_err(|e| format!("Invalid devices JSON: {}", e))?;

    Ok(data
        .devices
        .into_iter()
        .filter_map(|d| {
            d.id.map(|id| SpotifyDevice {
                id,
                name: d.name,
                device_type: d.device_type,
                is_active: d.is_active,
                is_restricted: d.is_restricted,
            })
        })
        .collect())
}

/// Resolves a spoken artist (e.g. "Bibedubi", "Bee Be Do Bee", "Rammstein") using:
/// 1) The user's cached favorite/followed artists (phonetic + fuzzy match),
/// 2) Spotify `/v1/search?type=artist` + collapsed-space fallback (e.g. "beebedobee" -> "beabadoobee").
pub async fn resolve_best_artist(
    http: &Client,
    access_token: &str,
    spoken_artist: &str,
    library: &UserLibraryCache,
) -> Result<MatchedArtist, String> {
    if let Some(fav) = library.resolve_favorite_artist(spoken_artist) {
        eprintln!(
            "[Spotiplay] Resolved spoken artist '{}' -> favorite artist '{}'",
            spoken_artist, fav.name
        );
        return Ok(MatchedArtist {
            uri: fav.uri,
            name: fav.name,
            image_url: None,
        });
    }

    let mut found: Vec<(usize, FullArtistItem)> = Vec::new();
    let mut seen = HashSet::new();
    let mut last_err = None;

    match run_artist_search(http, access_token, spoken_artist, 10).await {
        Ok(items) => {
            for (idx, a) in items.into_iter().enumerate() {
                if seen.insert(a.uri.clone()) {
                    found.push((idx, a));
                }
            }
        }
        Err(e) => last_err = Some(e),
    }

    // Collapsed-space fallback for stylized single-word artists ("Bee Be Do Bee" -> "beebedobee" -> "beabadoobee")
    if spoken_artist.contains(' ') {
        let collapsed: String = spoken_artist.chars().filter(|c| c.is_alphanumeric()).collect();
        if collapsed.len() >= 4 {
            if let Ok(items) = run_artist_search(http, access_token, &collapsed, 10).await {
                for (idx, a) in items.into_iter().enumerate() {
                    if seen.insert(a.uri.clone()) {
                        found.push((idx, a));
                    }
                }
            }
        }
    }

    if found.is_empty() {
        if let Some(e) = last_err {
            return Err(e);
        }
        return Err(format!("No Spotify artist found for '{}'", spoken_artist));
    }

    let norm_spoken = normalize_for_match(spoken_artist);
    let phon_spoken = phonetic_normalize(spoken_artist);

    let (_, best) = found
        .into_iter()
        .max_by(|(idx_a, a), (idx_b, b)| {
            let score = |idx: usize, art: &FullArtistItem| -> f32 {
                let na = normalize_for_match(&art.name);
                let pa = phonetic_normalize(&art.name);
                let sim = if na == norm_spoken {
                    80.0
                } else if !pa.is_empty() && pa == phon_spoken {
                    72.0
                } else {
                    (str_similarity(&pa, &phon_spoken) * 65.0)
                        .max(str_similarity(&na, &norm_spoken) * 58.0)
                };
                let fav_bonus = if library.favorite_artists.iter().any(|fa| fa.uri == art.uri) {
                    15.0
                } else {
                    0.0
                };
                let rank_bonus = (10usize.saturating_sub(idx.min(10)) as f32) * 1.5;
                sim + fav_bonus + rank_bonus
            };
            score(*idx_a, a)
                .partial_cmp(&score(*idx_b, b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap();

    Ok(MatchedArtist {
        image_url: pick_compact_image(&best.images),
        uri: best.uri,
        name: best.name,
    })
}

/// Plays an artist's catalog on true random shuffle!
pub async fn play_artist_shuffle(
    http: &Client,
    access_token: &str,
    spoken_artist: &str,
    library: &UserLibraryCache,
    preferred_device_id: &str,
) -> Result<MatchedArtist, String> {
    let artist = resolve_best_artist(http, access_token, spoken_artist, library).await?;

    // Gather up to 30 tracks by this artist + any saved favorite tracks by this artist and shuffle them randomly
    // so playback ALWAYS starts immediately on a genuinely random song by the artist!
    let mut track_uris: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut art_img = artist.image_url.clone();

    for fav_tr in &library.favorite_tracks {
        if fav_tr.artist.eq_ignore_ascii_case(&artist.name) && seen.insert(fav_tr.uri.clone()) {
            track_uris.push(fav_tr.uri.clone());
        }
    }

    let q_art = format!("artist:{}", artist.name);
    for offset in [0u16, 10, 20] {
        if let Ok(items) = run_spotify_search(http, access_token, &q_art, 10, offset).await {
            let count = items.len();
            for item in items {
                // Verify track is actually by this artist (not just mentioning artist name)
                let matches_artist = item.artists.iter().any(|a| {
                    a.uri == artist.uri || a.name.eq_ignore_ascii_case(&artist.name)
                });
                if matches_artist {
                    if art_img.is_none() {
                        art_img = pick_compact_image(&item.album.images);
                    }
                    if seen.insert(item.uri.clone()) {
                        track_uris.push(item.uri);
                    }
                }
            }
            if count < 10 {
                break;
            }
        } else {
            break;
        }
    }

    if track_uris.len() >= 3 {
        {
            let mut rng = rand::thread_rng();
            track_uris.shuffle(&mut rng);
        }
        play_payload_on_device(
            http,
            access_token,
            serde_json::json!({ "uris": track_uris }),
            preferred_device_id,
        )
        .await?;
        let _ = set_shuffle_state(http, access_token, true, preferred_device_id).await;
    } else {
        // Fallback: play `spotify:artist:<id>` context directly + enable shuffle
        play_payload_on_device(
            http,
            access_token,
            serde_json::json!({ "context_uri": artist.uri }),
            preferred_device_id,
        )
        .await?;
        let _ = set_shuffle_state(http, access_token, true, preferred_device_id).await;
    }

    Ok(MatchedArtist {
        uri: artist.uri,
        name: artist.name,
        image_url: art_img,
    })
}

/// Multi-stage Spotify track search boosted by the user's Favorite Artists & Favorite/Liked Songs.
pub async fn search_best_track(
    http: &Client,
    access_token: &str,
    query: &ParsedVoiceQuery,
    library: &UserLibraryCache,
) -> Result<MatchedTrack, String> {
    let mut candidates: Vec<RankedCandidate> = Vec::new();
    let mut seen_uris: HashSet<String> = HashSet::new();
    let mut last_err: Option<String> = None;

    fn push_items(
        candidates: &mut Vec<RankedCandidate>,
        seen_uris: &mut HashSet<String>,
        items: Vec<TrackItem>,
    ) {
        for (idx, item) in items.into_iter().enumerate() {
            if seen_uris.insert(item.uri.clone()) {
                candidates.push(RankedCandidate {
                    track: item,
                    rank_index: idx,
                });
            }
        }
    }

    // Step 0: Pre-resolve spoken artist against user's favorite artists!
    // ("Pylons von Beep Doobie" -> artist becomes "beabadoobee" BEFORE querying Spotify!)
    let effective_artist: Option<String> = query.artist.as_ref().map(|spoken_art| {
        if let Some(fav_art) = library.resolve_favorite_artist(spoken_art) {
            if !fav_art.name.eq_ignore_ascii_case(spoken_art) {
                eprintln!(
                    "[Spotiplay] Upgraded spoken artist '{}' -> favorite artist '{}'",
                    spoken_art, fav_art.name
                );
            }
            fav_art.name
        } else {
            spoken_art.clone()
        }
    });

    // Inject any matching track from the user's cached Top/Liked songs right into candidates!
    if let Some((_, fav_tr)) =
        library.match_favorite_track(&query.song, effective_artist.as_deref())
    {
        if seen_uris.insert(fav_tr.uri.clone()) {
            candidates.push(RankedCandidate {
                track: TrackItem {
                    uri: fav_tr.uri,
                    name: fav_tr.name,
                    popularity: None,
                    artists: vec![ArtistItem {
                        name: fav_tr.artist,
                        uri: String::new(),
                    }],
                    album: AlbumObject::default(),
                },
                rank_index: 0,
            });
        }
    }

    if let Some(artist) = &effective_artist {
        let q_free = format!("{} {}", query.song, artist);
        match run_spotify_search(http, access_token, &q_free, 10, 0).await {
            Ok(items) => push_items(&mut candidates, &mut seen_uris, items),
            Err(e) => {
                eprintln!("[Spotiplay] Search error on '{}': {}", q_free, e);
                last_err = Some(e);
            }
        }

        let q_strict = format!("track:{} artist:{}", query.song, artist);
        if let Ok(items) = run_spotify_search(http, access_token, &q_strict, 10, 0).await {
            push_items(&mut candidates, &mut seen_uris, items);
        }

        // If Whisper spelled the song phonetically (e.g. "Köhre" for "Chöre", or mangled an English title),
        // fetch up to 30 tracks by that artist so phonetic + fuzzy scoring finds the real song!
        let has_strong_match = candidates.iter().any(|c| {
            let same_artist = c
                .track
                .artists
                .iter()
                .any(|a| str_similarity(&phonetic_normalize(&a.name), &phonetic_normalize(artist)) >= 0.75);
            same_artist && title_similarity_score(&c.track.name, &query.song) >= 54.0
        });

        if !has_strong_match || candidates.is_empty() {
            // Also try resolving the artist via Spotify artist search if `artist` still looks misspelled
            let catalog_artist = if candidates.is_empty() {
                resolve_best_artist(http, access_token, artist, library)
                    .await
                    .map(|a| a.name)
                    .unwrap_or_else(|_| artist.clone())
            } else {
                artist.clone()
            };

            let q_artist = format!("artist:{}", catalog_artist);
            for offset in [0u16, 10, 20] {
                match run_spotify_search(http, access_token, &q_artist, 10, offset).await {
                    Ok(items) => {
                        let got = items.len();
                        push_items(&mut candidates, &mut seen_uris, items);
                        if got < 10 {
                            break;
                        }
                    }
                    Err(e) => {
                        last_err.get_or_insert(e);
                        break;
                    }
                }
            }
        }
    } else {
        match run_spotify_search(http, access_token, &query.song, 10, 0).await {
            Ok(items) => push_items(&mut candidates, &mut seen_uris, items),
            Err(e) => {
                eprintln!("[Spotiplay] Search error on '{}': {}", query.song, e);
                last_err = Some(e);
            }
        }
        if candidates.is_empty() && query.song.contains(' ') {
            let collapsed: String = query.song.chars().filter(|c| c.is_alphanumeric()).collect();
            if collapsed.len() >= 5 {
                if let Ok(items) = run_spotify_search(http, access_token, &collapsed, 10, 0).await {
                    push_items(&mut candidates, &mut seen_uris, items);
                }
            }
        }
    }

    if candidates.is_empty() {
        if let Some(api_err) = last_err {
            return Err(api_err);
        }
        return Err(format!("No Spotify tracks found for '{}'", query.cleaned_full));
    }

    let mut effective_query = query.clone();
    if let Some(ea) = effective_artist {
        effective_query.artist = Some(ea);
    }

    let best = candidates
        .into_iter()
        .max_by(|a, b| {
            let sa = score_candidate(a, &effective_query, library);
            let sb = score_candidate(b, &effective_query, library);
            sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap();

    let primary_artist = best
        .track
        .artists
        .first()
        .map(|a| a.name.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Artist".to_string());

    let secondary_artists: Vec<String> = best
        .track
        .artists
        .iter()
        .skip(1)
        .map(|a| a.name.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let release_year = best
        .track
        .album
        .release_date
        .as_deref()
        .and_then(|d| d.get(0..4))
        .and_then(|y| y.parse::<u16>().ok());

    Ok(MatchedTrack {
        album_art_url: pick_compact_image(&best.track.album.images),
        uri: best.track.uri,
        name: best.track.name,
        artist: primary_artist,
        secondary_artists,
        release_year,
    })
}

async fn run_spotify_search(
    http: &Client,
    access_token: &str,
    q: &str,
    limit: u8,
    offset: u16,
) -> Result<Vec<TrackItem>, String> {
    let safe_limit = limit.clamp(1, 10);
    let url = format!(
        "https://api.spotify.com/v1/search?type=track&limit={}&offset={}&q={}",
        safe_limit,
        offset,
        urlencoding::encode(q)
    );
    let resp = http
        .get(&url)
        .bearer_auth(access_token.trim())
        .send()
        .await
        .map_err(|e| format!("Spotify search network error: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Spotify search failed ({}): {}", status, body));
    }

    let body_txt = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading search response: {}", e))?;

    let parsed: SearchResponse =
        serde_json::from_str(&body_txt).map_err(|e| format!("Invalid search JSON: {}", e))?;

    Ok(parsed
        .tracks
        .map(|t| t.items.into_iter().flatten().collect())
        .unwrap_or_default())
}

async fn run_artist_search(
    http: &Client,
    access_token: &str,
    q: &str,
    limit: u8,
) -> Result<Vec<FullArtistItem>, String> {
    let safe_limit = limit.clamp(1, 10);
    let url = format!(
        "https://api.spotify.com/v1/search?type=artist&limit={}&q={}",
        safe_limit,
        urlencoding::encode(q)
    );
    let resp = http
        .get(&url)
        .bearer_auth(access_token.trim())
        .send()
        .await
        .map_err(|e| format!("Artist search network error: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Artist search failed ({}): {}", status, body));
    }

    let parsed: SearchResponse = resp
        .json()
        .await
        .map_err(|e| format!("Invalid artist search JSON: {}", e))?;

    Ok(parsed
        .artists
        .map(|a| a.items.into_iter().flatten().collect())
        .unwrap_or_default())
}

fn title_similarity_score(track_name: &str, wanted_song: &str) -> f32 {
    let norm_track = normalize_for_match(track_name);
    let norm_base = normalize_for_match(strip_remaster_suffix(track_name));
    let norm_song = normalize_for_match(wanted_song);

    if norm_song.is_empty() || norm_base.is_empty() {
        return 0.0;
    }
    if norm_track == norm_song || norm_base == norm_song {
        return 75.0;
    }

    // Compound-word spacing equivalence: "passion fruit" == "Passionfruit"
    let collapsed_base: String = norm_base.chars().filter(|c| !c.is_whitespace()).collect();
    let collapsed_song: String = norm_song.chars().filter(|c| !c.is_whitespace()).collect();
    if !collapsed_song.is_empty() && collapsed_base == collapsed_song {
        return 74.5;
    }

    let phon_base = phonetic_normalize(strip_remaster_suffix(track_name));
    let phon_song = phonetic_normalize(wanted_song);
    if !phon_song.is_empty() && phon_base == phon_song {
        return 68.0;
    }

    let mut best = 0.0f32;
    if norm_base.starts_with(&norm_song) || norm_song.starts_with(&norm_base) {
        best = best.max(52.0);
    } else if norm_track.contains(&norm_song) {
        best = best.max(42.0);
    }

    let jacc = token_jaccard(&norm_base, &norm_song) * 45.0;
    let edit_norm = str_similarity(&norm_base, &norm_song) * 55.0;
    let edit_phon = str_similarity(&phon_base, &phon_song) * 60.0;

    best.max(jacc).max(edit_norm).max(edit_phon)
}

fn score_candidate(
    cand: &RankedCandidate,
    query: &ParsedVoiceQuery,
    library: &UserLibraryCache,
) -> f32 {
    let track = &cand.track;
    let mut score = title_similarity_score(&track.name, &query.song);

    if let Some(wanted_artist) = &query.artist {
        let norm_wanted = normalize_for_match(wanted_artist);
        let phon_wanted = phonetic_normalize(wanted_artist);
        let best_artist_sim = track
            .artists
            .iter()
            .map(|a| {
                let ta = normalize_for_match(&a.name);
                let pa = phonetic_normalize(&a.name);
                if ta == norm_wanted {
                    60.0
                } else if !phon_wanted.is_empty() && pa == phon_wanted {
                    54.0
                } else if ta.contains(&norm_wanted) || norm_wanted.contains(&ta) {
                    44.0
                } else {
                    (token_jaccard(&ta, &norm_wanted) * 35.0)
                        .max(str_similarity(&pa, &phon_wanted) * 46.0)
                }
            })
            .fold(0.0f32, f32::max);
        score += best_artist_sim;

        // Heavily penalize tracks by completely unrelated artists when user explicitly named an artist!
        // (Prevents playing Mase's 'Cheat on You' when user asked for a song by beabadoobee!)
        if best_artist_sim < 24.0 {
            score -= 35.0;
        }
    }

    // User taste boost: prefer songs/artists in the user's Top / Liked library!
    if library.is_favorite_track_uri(&track.uri) {
        score += 18.0;
    } else if track.artists.iter().any(|ta| {
        library
            .favorite_artists
            .iter()
            .any(|fa| (!ta.uri.is_empty() && fa.uri == ta.uri) || fa.name.eq_ignore_ascii_case(&ta.name))
    }) {
        score += 10.0;
    }

    // Penalize karaoke / tribute / instrumental covers unless requested
    let lower_track_and_artists = format!(
        "{} {}",
        track.name.to_lowercase(),
        track
            .artists
            .iter()
            .map(|a| a.name.to_lowercase())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let lower_query = query.cleaned_full.to_lowercase();
    for unwanted in [
        "karaoke",
        "tribute",
        "made famous",
        "instrumental",
        "8-bit",
        "lullaby",
        "ringtone",
    ] {
        if lower_track_and_artists.contains(unwanted) && !lower_query.contains(unwanted) {
            score -= 45.0;
        }
    }

    for variant in ["remix", "live at", "live in", "sped up", "slowed", "acoustic"] {
        if track.name.to_lowercase().contains(variant) && !lower_query.contains(variant) {
            score -= 10.0;
        }
    }

    if let Some(pop) = track.popularity {
        score += (pop as f32) * 0.25;
    } else {
        let rank_bonus = (10usize.saturating_sub(cand.rank_index.min(10)) as f32) * 1.6;
        score += rank_bonus;
    }

    score
}

/// Normalizes German & English homophones into a unified phonetic skeleton so mixed-language
/// Whisper transcriptions match true titles/artists ("Köhre" == "Chöre", "Bibedubi" ~ "beabadoobee").
pub fn phonetic_normalize(s: &str) -> String {
    let mut t = s.to_lowercase();
    for (from, to) in [
        ("sch", "s"),
        ("sh", "s"),
        ("ch", "k"),
        ("ck", "k"),
        ("ph", "f"),
        ("qu", "kw"),
        ("th", "t"),
        ("dt", "t"),
        ("tz", "s"),
        ("ß", "s"),
        ("ä", "e"),
        ("ae", "e"),
        ("ö", "o"),
        ("oe", "o"),
        ("ü", "u"),
        ("ue", "u"),
        ("ee", "i"),
        ("ea", "i"),
        ("oo", "u"),
        ("ou", "u"),
        ("ie", "i"),
        ("ei", "ai"),
        ("ey", "ai"),
        ("ay", "ai"),
        ("by", "ba"),
    ] {
        t = t.replace(from, to);
    }

    let mut out = String::with_capacity(t.len());
    let mut prev: Option<char> = None;
    for raw_c in t.chars() {
        if !raw_c.is_alphanumeric() {
            continue;
        }
        let c = match raw_c {
            'c' | 'q' => 'k',
            'v' | 'w' => 'f',
            'y' => 'i',
            'z' => 's',
            other => other,
        };
        if c == 'h' && matches!(prev, Some('a' | 'e' | 'i' | 'o' | 'u')) {
            continue;
        }
        if prev == Some(c) {
            continue;
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Normalized Levenshtein similarity in `[0.0, 1.0]`.
pub fn str_similarity(a: &str, b: &str) -> f32 {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let max_len = ac.len().max(bc.len());
    if max_len == 0 {
        return 1.0;
    }
    if ac.is_empty() || bc.is_empty() {
        return 0.0;
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr = vec![0usize; bc.len() + 1];
    for i in 1..=ac.len() {
        curr[0] = i;
        for j in 1..=bc.len() {
            let cost = if ac[i - 1] == bc[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev[bc.len()];
    1.0 - (dist as f32 / max_len as f32)
}

fn strip_remaster_suffix(title: &str) -> &str {
    if let Some((left, right)) = title.split_once(" - ") {
        let rl = right.to_lowercase();
        if rl.contains("remaster")
            || rl.contains("version")
            || rl.contains("edit")
            || rl.contains("mono")
            || rl.contains("stereo")
        {
            return left;
        }
    }
    if let Some((left, right)) = title.split_once(" (") {
        let rl = right.to_lowercase();
        if rl.contains("remaster") || rl.contains("feat") || rl.contains("with ") {
            return left;
        }
    }
    title
}

fn normalize_for_match(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn token_jaccard(a: &str, b: &str) -> f32 {
    let sa: HashSet<&str> = a.split_whitespace().collect();
    let sb: HashSet<&str> = b.split_whitespace().collect();
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count() as f32;
    let union = sa.union(&sb).count() as f32;
    inter / union
}

/// Plays a single matched track and—when `continue_similar` is true—automatically builds and attaches
/// a ~25-track continuous Radio queue of similar songs & collaborating/related artists so playback
/// keeps going naturally after the song finishes (without using deprecated `/v1/recommendations`).
pub async fn play_track_on_device(
    http: &Client,
    access_token: &str,
    matched: &MatchedTrack,
    library: &UserLibraryCache,
    continue_similar: bool,
    preferred_device_id: &str,
) -> Result<usize, String> {
    if !continue_similar {
        play_payload_on_device(
            http,
            access_token,
            serde_json::json!({ "uris": [&matched.uri] }),
            preferred_device_id,
        )
        .await?;
        return Ok(1);
    }

    let uris = build_similar_radio_queue(http, access_token, matched, library).await;
    let total = uris.len();

    // `offset: { position: 0 }` guarantees `matched.uri` ALWAYS plays first immediately,
    // even if Shuffle is currently toggled ON in the user's Spotify client!
    play_payload_on_device(
        http,
        access_token,
        serde_json::json!({
            "uris": uris,
            "offset": { "position": 0 }
        }),
        preferred_device_id,
    )
    .await?;

    Ok(total)
}

/// Builds a ~28-song continuous queue with:
/// - **0% Title Matching** (never searches song titles or loose text words)
/// - **50% Same Artist** (clean songs from the artist's catalog + user's favorites by that artist)
/// - **40% Playlist Neighbors** (co-artists who share the user's own playlists with this artist)
/// - **10% Features** (`feat.` collaborators discovered from the main artist's top 20 songs, both collabs & solo songs)
/// - **If there are NO features:** **50% Same Artist / 50% Playlist Neighbors**!
async fn build_similar_radio_queue(
    http: &Client,
    access_token: &str,
    seed: &MatchedTrack,
    library: &UserLibraryCache,
) -> Vec<String> {
    let q_exact_artist = format!("artist:\"{}\"", seed.artist);

    // 1. Fetch the main artist's top 20 tracks in parallel (for 50% Same Artist pool + top-20 `feat.` discovery)
    let (p0, p1) = tokio::join!(
        run_spotify_search(http, access_token, &q_exact_artist, 10, 0),
        run_spotify_search(http, access_token, &q_exact_artist, 10, 10),
    );

    let mut artist_tracks_raw: Vec<TrackItem> = Vec::new();
    for page in [p0, p1] {
        if let Ok(items) = page {
            artist_tracks_raw.extend(items);
        }
    }
    if artist_tracks_raw.is_empty() {
        let q_unquoted = format!("artist:{}", seed.artist);
        let (u0, u1) = tokio::join!(
            run_spotify_search(http, access_token, &q_unquoted, 10, 0),
            run_spotify_search(http, access_token, &q_unquoted, 10, 10),
        );
        if let Ok(items) = u0 {
            artist_tracks_raw.extend(items);
        }
        if let Ok(items) = u1 {
            artist_tracks_raw.extend(items);
        }
    }

    // Strictly keep only tracks that actually list `seed.artist` in `artists` (0% title/word noise!)
    artist_tracks_raw.retain(|tr| {
        tr.artists
            .iter()
            .any(|a| a.name.trim().eq_ignore_ascii_case(&seed.artist))
    });

    // 2. Discover `feat.` / collaborating artists from the main artist's TOP 20 songs (+ seed track features)
    let mut collab_counts: std::collections::HashMap<String, (String, usize)> =
        std::collections::HashMap::new();
    for sec in &seed.secondary_artists {
        let trimmed = sec.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(&seed.artist) {
            let entry = collab_counts
                .entry(trimmed.to_lowercase())
                .or_insert_with(|| (trimmed.to_string(), 0));
            entry.1 += 2;
        }
    }
    for tr in artist_tracks_raw.iter().take(20) {
        for art in &tr.artists {
            let aname = art.name.trim();
            if !aname.is_empty() && !aname.eq_ignore_ascii_case(&seed.artist) {
                let entry = collab_counts
                    .entry(aname.to_lowercase())
                    .or_insert_with(|| (aname.to_string(), 0));
                entry.1 += 1;
            }
        }
    }

    let mut ranked_collabs: Vec<(String, usize)> = collab_counts.into_values().collect();
    ranked_collabs.sort_by(|a, b| b.1.cmp(&a.1));

    // Up to 3 `feat.` artists for the 10% Feature pool
    let feature_artists: Vec<String> = ranked_collabs
        .into_iter()
        .take(3)
        .map(|(name, _)| name)
        .collect();

    // Up to 5 Playlist Neighbor artists for the 40% (or 50% when no features) Neighbor pool
    let mut neighbor_artists: Vec<String> = Vec::new();
    for neighbor in library.playlist_co_artists(&seed.artist) {
        if neighbor_artists.len() >= 5 {
            break;
        }
        if !neighbor.eq_ignore_ascii_case(&seed.artist)
            && !feature_artists.iter().any(|f| f.eq_ignore_ascii_case(&neighbor))
            && !neighbor_artists.iter().any(|n| n.eq_ignore_ascii_case(&neighbor))
        {
            neighbor_artists.push(neighbor);
        }
    }

    // 3. Fetch top tracks for both `neighbor_artists` and `feature_artists` in parallel!
    let fetch_verified_artist_tracks = |artist_name: String, limit: u8| async move {
        let q = format!("artist:\"{}\"", artist_name);
        let mut items = run_spotify_search(http, access_token, &q, limit, 0)
            .await
            .unwrap_or_default();
        if items.is_empty() {
            let q2 = format!("artist:{}", artist_name);
            items = run_spotify_search(http, access_token, &q2, limit, 0)
                .await
                .unwrap_or_default();
        }
        items.retain(|tr| {
            tr.artists
                .iter()
                .any(|a| a.name.trim().eq_ignore_ascii_case(&artist_name))
        });
        items
    };

    let neighbor_futs = neighbor_artists
        .iter()
        .map(|na| fetch_verified_artist_tracks(na.clone(), 10));
    let feature_futs = feature_artists
        .iter()
        .map(|fa| fetch_verified_artist_tracks(fa.clone(), 8));

    let (neighbor_results, feature_results) = tokio::join!(
        futures_util::future::join_all(neighbor_futs),
        futures_util::future::join_all(feature_futs),
    );

    // 4. Clean track filter & 3-pool assignment (`same_artist_pool`, `neighbor_pool`, `feature_pool`)
    let seed_lower = seed.name.to_lowercase();
    let seed_base_norm = normalize_for_match(strip_remaster_suffix(&seed.name));
    let seed_base_phon = phonetic_normalize(strip_remaster_suffix(&seed.name));

    let mut seen_uris: HashSet<String> = HashSet::new();
    let mut seen_titles: HashSet<String> = HashSet::new();
    seen_uris.insert(seed.uri.clone());
    if !seed_base_norm.is_empty() {
        seen_titles.insert(seed_base_norm.clone());
    }

    let is_clean_song = |track_name: &str, seen_titles: &mut HashSet<String>| -> bool {
        let lower_name = track_name.to_lowercase();
        for junk in [
            "karaoke",
            "tribute",
            "made famous",
            "instrumental",
            "8-bit",
            "lullaby",
            "ringtone",
            "commentary",
            "skit",
            "interlude",
        ] {
            if lower_name.contains(junk) && !seed_lower.contains(junk) {
                return false;
            }
        }
        for variant in ["live at", "live in", "live from", "sped up", "slowed", "demo", "acoustic"] {
            if lower_name.contains(variant) && !seed_lower.contains(variant) {
                return false;
            }
        }
        if (lower_name == "intro" || lower_name == "outro" || lower_name.ends_with(" - intro") || lower_name.ends_with(" - outro"))
            && !seed_lower.contains("intro")
            && !seed_lower.contains("outro")
        {
            return false;
        }

        let tr_base_norm = normalize_for_match(strip_remaster_suffix(track_name));
        let tr_base_phon = phonetic_normalize(strip_remaster_suffix(track_name));
        if tr_base_norm.is_empty() {
            return false;
        }
        if (!seed_base_norm.is_empty() && str_similarity(&tr_base_norm, &seed_base_norm) >= 0.86)
            || (!seed_base_phon.is_empty() && tr_base_phon == seed_base_phon)
        {
            return false;
        }
        seen_titles.insert(tr_base_norm)
    };

    let mut same_artist_pool: Vec<String> = Vec::new();
    let mut neighbor_pool: Vec<String> = Vec::new();
    let mut feature_pool: Vec<String> = Vec::new();

    let mut collab_with_main_pool: Vec<String> = Vec::new();
    for tr in artist_tracks_raw {
        if !seen_uris.insert(tr.uri.clone()) {
            continue;
        }
        if !is_clean_song(&tr.name, &mut seen_titles) {
            continue;
        }
        let has_feature = tr
            .artists
            .iter()
            .any(|a| !a.name.trim().is_empty() && !a.name.trim().eq_ignore_ascii_case(&seed.artist));
        if has_feature {
            collab_with_main_pool.push(tr.uri);
        } else {
            same_artist_pool.push(tr.uri);
        }
    }

    // Round-robin clean tracks across Playlist Neighbors so multiple neighbors share the 40%/50% pool evenly
    let max_per_neighbor = 6usize;
    let mut per_neighbor_clean: Vec<Vec<String>> = Vec::new();
    for items in neighbor_results {
        let mut clean_uris = Vec::new();
        for tr in items {
            if clean_uris.len() >= max_per_neighbor {
                break;
            }
            if seen_uris.insert(tr.uri.clone()) && is_clean_song(&tr.name, &mut seen_titles) {
                clean_uris.push(tr.uri);
            }
        }
        if !clean_uris.is_empty() {
            per_neighbor_clean.push(clean_uris);
        }
    }
    for round in 0..max_per_neighbor {
        for list in &per_neighbor_clean {
            if let Some(uri) = list.get(round) {
                neighbor_pool.push(uri.clone());
            }
        }
    }

    // Round-robin clean tracks across `feat.` Collaborators (both their solo songs & collabs with main artist)
    let max_per_feat = 4usize;
    let mut per_feat_clean: Vec<Vec<String>> = Vec::new();
    for items in feature_results {
        let mut clean_uris = Vec::new();
        for tr in items {
            if clean_uris.len() >= max_per_feat {
                break;
            }
            if seen_uris.insert(tr.uri.clone()) && is_clean_song(&tr.name, &mut seen_titles) {
                clean_uris.push(tr.uri);
            }
        }
        if !clean_uris.is_empty() {
            per_feat_clean.push(clean_uris);
        }
    }
    for round in 0..max_per_feat {
        for list in &per_feat_clean {
            if let Some(uri) = list.get(round) {
                feature_pool.push(uri.clone());
            }
        }
    }
    for uri in collab_with_main_pool {
        feature_pool.push(uri);
    }

    // Include cached favorite tracks matching any of the 3 pools
    for fav in &library.favorite_tracks {
        if fav.artist.eq_ignore_ascii_case(&seed.artist) {
            if seen_uris.insert(fav.uri.clone()) && is_clean_song(&fav.name, &mut seen_titles) {
                same_artist_pool.push(fav.uri.clone());
            }
        } else if neighbor_artists.iter().any(|n| n.eq_ignore_ascii_case(&fav.artist)) {
            if seen_uris.insert(fav.uri.clone()) && is_clean_song(&fav.name, &mut seen_titles) {
                neighbor_pool.push(fav.uri.clone());
            }
        } else if feature_artists.iter().any(|f| f.eq_ignore_ascii_case(&fav.artist)) {
            if seen_uris.insert(fav.uri.clone()) && is_clean_song(&fav.name, &mut seen_titles) {
                feature_pool.push(fav.uri.clone());
            }
        }
    }

    {
        let mut rng = rand::thread_rng();
        same_artist_pool.shuffle(&mut rng);
        neighbor_pool.shuffle(&mut rng);
        feature_pool.shuffle(&mut rng);
    }

    mix_50_40_10_randomized(seed.uri.clone(), same_artist_pool, neighbor_pool, feature_pool, 28)
}

/// Selects follow-up tracks matching the exact target percentages:
/// - **50% Same Artist / 40% Playlist Neighbors / 10% Features**
/// - **50% Same Artist / 50% Playlist Neighbors** when `feature_pool` is empty
/// and then **randomly shuffles** the entire follow-up queue (keeping `seed_uri` at index 0)
/// so playback order feels organic (allowing natural streaks of 2–3 songs) rather than alternating predictably.
fn mix_50_40_10_randomized(
    seed_uri: String,
    same_pool: Vec<String>,
    neighbor_pool: Vec<String>,
    feature_pool: Vec<String>,
    max_total: usize,
) -> Vec<String> {
    if max_total <= 1 {
        return vec![seed_uri];
    }
    let follow_budget = max_total - 1;

    let want_same = ((follow_budget as f32) * 0.50).round() as usize;
    let want_feat = if feature_pool.is_empty() {
        0
    } else {
        (((follow_budget as f32) * 0.10).round() as usize).max(1)
    };
    let want_neigh = follow_budget.saturating_sub(want_same + want_feat);

    // 1. Take Features first; any unused feature quota rolls straight into Playlist Neighbors (making 40%+10% -> 50%)
    let feat_take = want_feat.min(feature_pool.len());
    let feat_shortfall = want_feat - feat_take;

    // 2. Take Playlist Neighbors (including any unused feature quota); shortfall rolls into Same Artist
    let target_neigh = want_neigh + feat_shortfall;
    let neigh_take = target_neigh.min(neighbor_pool.len());
    let neigh_shortfall = target_neigh - neigh_take;

    // 3. Take Same Artist (including any neighbor shortfall)
    let target_same = want_same + neigh_shortfall;
    let same_take = target_same.min(same_pool.len());

    let mut follow_up = Vec::with_capacity(follow_budget);
    follow_up.extend(same_pool.iter().take(same_take).cloned());
    follow_up.extend(neighbor_pool.iter().take(neigh_take).cloned());
    follow_up.extend(feature_pool.iter().take(feat_take).cloned());

    // Top up any remaining budget if `same_pool` also ran short while other pools still have verified songs
    let mut ni = neigh_take;
    let mut fi = feat_take;
    while follow_up.len() < follow_budget && (ni < neighbor_pool.len() || fi < feature_pool.len()) {
        if ni < neighbor_pool.len() {
            follow_up.push(neighbor_pool[ni].clone());
            ni += 1;
        } else if fi < feature_pool.len() {
            follow_up.push(feature_pool[fi].clone());
            fi += 1;
        }
    }

    // Randomize the entire follow-up order so streaks occur naturally!
    {
        let mut rng = rand::thread_rng();
        follow_up.shuffle(&mut rng);
    }

    let mut queue = Vec::with_capacity(1 + follow_up.len());
    queue.push(seed_uri);
    queue.extend(follow_up);
    queue
}

pub async fn play_context_on_device(
    http: &Client,
    access_token: &str,
    context_uri: &str,
    enable_shuffle: bool,
    preferred_device_id: &str,
) -> Result<(), String> {
    if enable_shuffle {
        let _ = set_shuffle_state(http, access_token, true, preferred_device_id).await;
    }
    play_payload_on_device(
        http,
        access_token,
        serde_json::json!({ "context_uri": context_uri }),
        preferred_device_id,
    )
    .await?;
    if enable_shuffle {
        let _ = set_shuffle_state(http, access_token, true, preferred_device_id).await;
    }
    Ok(())
}

pub async fn play_favorites_on_device(
    http: &Client,
    access_token: &str,
    library: &UserLibraryCache,
    shuffle: bool,
    preferred_device_id: &str,
) -> Result<usize, String> {
    if library.favorite_tracks.is_empty() {
        return Err("No Liked/Top songs cached yet. Click 'Reconnect Spotify' once to grant library access.".to_string());
    }
    let mut uris: Vec<String> = library
        .favorite_tracks
        .iter()
        .map(|t| t.uri.clone())
        .collect();
    if shuffle {
        let mut rng = rand::thread_rng();
        uris.shuffle(&mut rng);
    }
    uris.truncate(80);
    let count = uris.len();
    play_payload_on_device(
        http,
        access_token,
        serde_json::json!({ "uris": uris }),
        preferred_device_id,
    )
    .await?;
    Ok(count)
}

async fn play_payload_on_device(
    http: &Client,
    access_token: &str,
    body: serde_json::Value,
    preferred_device_id: &str,
) -> Result<(), String> {
    let explicit_device =
        !preferred_device_id.trim().is_empty() && preferred_device_id.trim() != "active";
    let first_url = if explicit_device {
        format!(
            "https://api.spotify.com/v1/me/player/play?device_id={}",
            urlencoding::encode(preferred_device_id.trim())
        )
    } else {
        "https://api.spotify.com/v1/me/player/play".to_string()
    };

    let resp = http
        .put(&first_url)
        .bearer_auth(access_token.trim())
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Playback request network error: {}", e))?;

    if resp.status().is_success() || resp.status().as_u16() == 204 {
        return Ok(());
    }

    if resp.status().as_u16() == 404 {
        let devices = list_devices(http, access_token).await?;
        if let Some(best_dev) = pick_fallback_device(&devices) {
            let retry_url = format!(
                "https://api.spotify.com/v1/me/player/play?device_id={}",
                urlencoding::encode(&best_dev.id)
            );
            let retry_resp = http
                .put(&retry_url)
                .bearer_auth(access_token.trim())
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("Playback retry error: {}", e))?;

            if retry_resp.status().is_success() || retry_resp.status().as_u16() == 204 {
                return Ok(());
            }
            let st = retry_resp.status();
            let err_txt = retry_resp.text().await.unwrap_or_default();
            return Err(format!(
                "Failed playing on '{}': {} {}",
                best_dev.name, st, err_txt
            ));
        } else {
            return Err("No open Spotify device found. Please open the Spotify app on your PC, phone, or speaker.".to_string());
        }
    }

    let status = resp.status();
    let err_body = resp.text().await.unwrap_or_default();
    Err(format!("Spotify playback failed ({}): {}", status, err_body))
}

pub async fn set_shuffle_state(
    http: &Client,
    access_token: &str,
    state: bool,
    preferred_device_id: &str,
) -> Result<(), String> {
    let explicit_device =
        !preferred_device_id.trim().is_empty() && preferred_device_id.trim() != "active";
    let url = if explicit_device {
        format!(
            "https://api.spotify.com/v1/me/player/shuffle?state={}&device_id={}",
            state,
            urlencoding::encode(preferred_device_id.trim())
        )
    } else {
        format!("https://api.spotify.com/v1/me/player/shuffle?state={}", state)
    };

    let resp = http
        .put(&url)
        .bearer_auth(access_token.trim())
        .header(reqwest::header::CONTENT_LENGTH, 0)
        .send()
        .await
        .map_err(|e| format!("Shuffle error: {}", e))?;

    if resp.status().is_success() || resp.status().as_u16() == 204 {
        Ok(())
    } else {
        Err(format!("Spotify shuffle returned {}", resp.status()))
    }
}

pub async fn execute_player_control(
    http: &Client,
    access_token: &str,
    ctrl: &PlayerControl,
    preferred_device_id: &str,
) -> Result<String, String> {
    let explicit_device =
        !preferred_device_id.trim().is_empty() && preferred_device_id.trim() != "active";
    let dev_qs = if explicit_device {
        format!("?device_id={}", urlencoding::encode(preferred_device_id.trim()))
    } else {
        String::new()
    };

    match ctrl {
        PlayerControl::Pause => {
            let url = format!("https://api.spotify.com/v1/me/player/pause{}", dev_qs);
            let resp = http
                .put(&url)
                .bearer_auth(access_token.trim())
                .header(reqwest::header::CONTENT_LENGTH, 0)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok("Paused".to_string())
            } else {
                Err(format!("Pause failed ({})", resp.status()))
            }
        }
        PlayerControl::Resume => {
            play_payload_on_device(
                http,
                access_token,
                serde_json::json!({}),
                preferred_device_id,
            )
            .await?;
            Ok("Resumed".to_string())
        }
        PlayerControl::Next => {
            let url = format!("https://api.spotify.com/v1/me/player/next{}", dev_qs);
            let resp = http
                .post(&url)
                .bearer_auth(access_token.trim())
                .header(reqwest::header::CONTENT_LENGTH, 0)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok("Skipped".to_string())
            } else {
                Err(format!("Skip failed ({})", resp.status()))
            }
        }
        PlayerControl::Previous => {
            let url = format!("https://api.spotify.com/v1/me/player/previous{}", dev_qs);
            let resp = http
                .post(&url)
                .bearer_auth(access_token.trim())
                .header(reqwest::header::CONTENT_LENGTH, 0)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok("Previous".to_string())
            } else {
                Err(format!("Previous failed ({})", resp.status()))
            }
        }
        PlayerControl::Shuffle(on) => {
            set_shuffle_state(http, access_token, *on, preferred_device_id).await?;
            Ok(if *on {
                "Shuffle ON".to_string()
            } else {
                "Shuffle OFF".to_string()
            })
        }
        PlayerControl::VolumePercent(pct) => {
            set_volume_percent(http, access_token, *pct, preferred_device_id).await?;
            Ok(format!("Vol {}%", pct))
        }
        PlayerControl::VolumeStep(delta) => {
            let current = get_current_volume(http, access_token).await.unwrap_or(50);
            let next_vol = (current as i16 + *delta as i16).clamp(0, 100) as u8;
            set_volume_percent(http, access_token, next_vol, preferred_device_id).await?;
            Ok(format!("Vol {}%", next_vol))
        }
    }
}

async fn get_current_volume(http: &Client, access_token: &str) -> Option<u8> {
    let resp = http
        .get("https://api.spotify.com/v1/me/player")
        .bearer_auth(access_token.trim())
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() || resp.status().as_u16() == 204 {
        return None;
    }
    let st: PlayerStateResponse = resp.json().await.ok()?;
    st.device.and_then(|d| d.volume_percent)
}

async fn set_volume_percent(
    http: &Client,
    access_token: &str,
    pct: u8,
    preferred_device_id: &str,
) -> Result<(), String> {
    let explicit_device =
        !preferred_device_id.trim().is_empty() && preferred_device_id.trim() != "active";
    let url = if explicit_device {
        format!(
            "https://api.spotify.com/v1/me/player/volume?volume_percent={}&device_id={}",
            pct.min(100),
            urlencoding::encode(preferred_device_id.trim())
        )
    } else {
        format!(
            "https://api.spotify.com/v1/me/player/volume?volume_percent={}",
            pct.min(100)
        )
    };
    let resp = http
        .put(&url)
        .bearer_auth(access_token.trim())
        .header(reqwest::header::CONTENT_LENGTH, 0)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("Volume failed ({})", resp.status()))
    }
}

fn pick_fallback_device(devices: &[SpotifyDevice]) -> Option<&SpotifyDevice> {
    let usable: Vec<&SpotifyDevice> = devices.iter().filter(|d| !d.is_restricted).collect();
    if let Some(active) = usable.iter().find(|d| d.is_active) {
        return Some(*active);
    }
    if let Some(pc) = usable
        .iter()
        .find(|d| d.device_type.eq_ignore_ascii_case("Computer"))
    {
        return Some(*pc);
    }
    if let Some(phone) = usable
        .iter()
        .find(|d| d.device_type.eq_ignore_ascii_case("Smartphone"))
    {
        return Some(*phone);
    }
    usable.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spotify_2026_dev_mode_json_without_popularity() {
        let json = r#"{
            "tracks": {
                "items": [
                    null,
                    {
                        "uri": "spotify:track:12345",
                        "name": "Chöre",
                        "artists": [{ "name": "Mark Forster" }]
                    }
                ]
            }
        }"#;
        let parsed: SearchResponse =
            serde_json::from_str(json).expect("Should parse without popularity field");
        let tracks: Vec<TrackItem> = parsed.tracks.unwrap().items.into_iter().flatten().collect();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].name, "Chöre");
        assert_eq!(tracks[0].popularity, None);
    }

    #[test]
    fn test_phonetic_homophones_koehre_choere_and_beabadoobee() {
        assert_eq!(phonetic_normalize("Köhre"), phonetic_normalize("Chöre"));
        assert!(title_similarity_score("Chöre", "Köhre") >= 65.0);

        for variant in ["Bibedubi", "Bee Be Do Bee", "Beep Doobie", "Bee by Dubie"] {
            let sim = str_similarity(
                &phonetic_normalize(variant),
                &phonetic_normalize("beabadoobee"),
            );
            assert!(
                sim >= 0.74,
                "Expected high phonetic similarity for '{}', got {}",
                variant,
                sim
            );
        }

        // Compound title equivalence: "passion fruit" vs "Passionfruit"
        assert!(title_similarity_score("Passionfruit", "passion fruit") >= 74.0);
    }

    #[test]
    fn test_randomized_50_40_10_and_50_50_without_features() {
        let same: Vec<String> = (1..=20).map(|i| format!("same:{}", i)).collect();
        let neigh: Vec<String> = (1..=20).map(|i| format!("neigh:{}", i)).collect();
        let feat: Vec<String> = (1..=10).map(|i| format!("feat:{}", i)).collect();

        // 1. With features: exact 50% Same (10) / 40% Neighbor (8) / 10% Feature (2) across 20 follow-up tracks
        let q1 = mix_50_40_10_randomized("seed:0".to_string(), same.clone(), neigh.clone(), feat, 21);
        assert_eq!(q1.len(), 21);
        assert_eq!(q1[0], "seed:0");
        assert_eq!(q1[1..].iter().filter(|u| u.starts_with("same:")).count(), 10);
        assert_eq!(q1[1..].iter().filter(|u| u.starts_with("neigh:")).count(), 8);
        assert_eq!(q1[1..].iter().filter(|u| u.starts_with("feat:")).count(), 2);

        // 2. Without features: exact 50% Same (10) / 50% Neighbor (10) across 20 follow-up tracks
        let q2 = mix_50_40_10_randomized("seed:0".to_string(), same, neigh, Vec::new(), 21);
        assert_eq!(q2.len(), 21);
        assert_eq!(q2[0], "seed:0");
        assert_eq!(q2[1..].iter().filter(|u| u.starts_with("same:")).count(), 10);
        assert_eq!(q2[1..].iter().filter(|u| u.starts_with("neigh:")).count(), 10);
    }
}
