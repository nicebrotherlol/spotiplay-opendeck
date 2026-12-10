use crate::spotify::{phonetic_normalize, str_similarity};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedPlaylist {
    pub name: String,
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedArtist {
    pub name: String,
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedTrack {
    pub name: String,
    pub artist: String,
    pub uri: String,
}

/// Synced once on plugin startup (and after connecting Spotify), saved locally to
/// `library_cache.json` (overwritten fresh on every startup) for fast offline matching & Whisper hints.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UserLibraryCache {
    pub playlists: Vec<CachedPlaylist>,
    pub favorite_artists: Vec<CachedArtist>,
    pub favorite_tracks: Vec<CachedTrack>,
    pub missing_scopes_hint: bool,
}

#[derive(Deserialize)]
struct PlaylistsPage {
    #[serde(default)]
    items: Vec<Option<RawPlaylist>>,
    #[serde(default)]
    next: Option<String>,
}

#[derive(Deserialize)]
struct RawPlaylist {
    #[serde(default)]
    name: String,
    #[serde(default)]
    uri: String,
}

#[derive(Deserialize)]
struct TopArtistsPage {
    #[serde(default)]
    items: Vec<Option<RawArtist>>,
}

#[derive(Deserialize)]
struct FollowedArtistsWrapper {
    artists: Option<TopArtistsPage>,
}

#[derive(Clone, Deserialize)]
struct RawArtist {
    #[serde(default)]
    name: String,
    #[serde(default)]
    uri: String,
}

#[derive(Deserialize)]
struct TopTracksPage {
    #[serde(default)]
    items: Vec<Option<RawTrack>>,
}

#[derive(Deserialize)]
struct SavedTracksPage {
    #[serde(default)]
    items: Vec<Option<SavedTrackWrapper>>,
}

#[derive(Deserialize)]
struct SavedTrackWrapper {
    track: Option<RawTrack>,
    /// Spotify 2026 payload may use `item` instead of `track` in some collection endpoints
    item: Option<RawTrack>,
}

#[derive(Clone, Deserialize)]
struct RawTrack {
    #[serde(default)]
    name: String,
    #[serde(default)]
    uri: String,
    #[serde(default)]
    artists: Vec<RawArtist>,
}

impl UserLibraryCache {
    pub fn is_empty(&self) -> bool {
        self.playlists.is_empty()
            && self.favorite_artists.is_empty()
            && self.favorite_tracks.is_empty()
    }

    /// Builds a compact proper-noun glossary (~180 chars max) of the user's actual favorite artists
    /// and playlist names. Passing proper nouns (with NO command verbs!) to Whisper's `--prompt`
    /// dramatically improves mixed German + English artist/song recognition without word echoing.
    pub fn build_whisper_glossary(&self) -> String {
        let mut terms: Vec<&str> = Vec::new();
        let mut total_chars = 0usize;

        for a in self.favorite_artists.iter().take(22) {
            let name = a.name.trim();
            if !name.is_empty() && total_chars + name.len() < 210 {
                terms.push(name);
                total_chars += name.len() + 2;
            }
        }
        for p in self.playlists.iter().take(10) {
            let name = p.name.trim();
            if !name.is_empty() && name.len() <= 28 && total_chars + name.len() < 240 {
                if !terms.iter().any(|t| t.eq_ignore_ascii_case(name)) {
                    terms.push(name);
                    total_chars += name.len() + 2;
                }
            }
        }

        terms.join(", ")
    }

    /// Finds the best matching user playlist for a spoken name.
    /// `explicit_playlist_word` lowers the threshold when the user explicitly said "Spiele Playlist {X}",
    /// while implicit "Spiele {X}" requires a high confidence match so normal songs aren't hijacked.
    pub fn match_playlist(&self, spoken: &str, explicit_playlist_word: bool) -> Option<CachedPlaylist> {
        let norm_spoken = normalize_plain(spoken);
        let phon_spoken = phonetic_normalize(spoken);
        if norm_spoken.is_empty() {
            return None;
        }

        let threshold = if explicit_playlist_word { 0.62 } else { 0.84 };

        let mut best: Option<(f32, &CachedPlaylist)> = None;
        for pl in &self.playlists {
            let norm_pl = normalize_plain(&pl.name);
            let phon_pl = phonetic_normalize(&pl.name);
            if norm_pl.is_empty() {
                continue;
            }

            let score = if norm_pl == norm_spoken {
                1.0
            } else if !phon_pl.is_empty() && phon_pl == phon_spoken {
                0.95
            } else if explicit_playlist_word
                && (norm_pl.contains(&norm_spoken) || norm_spoken.contains(&norm_pl))
                && norm_spoken.len() >= 3
            {
                0.85
            } else {
                str_similarity(&norm_pl, &norm_spoken)
                    .max(str_similarity(&phon_pl, &phon_spoken) * 0.96)
            };

            if score >= threshold {
                if best.map(|(bs, _)| score > bs).unwrap_or(true) {
                    best = Some((score, pl));
                }
            }
        }

        best.map(|(_, pl)| pl.clone())
    }

    /// Resolves a potentially mangled Whisper artist name (e.g. "Bibedubi", "Bee Be Do Bee", "Beep Doobie")
    /// against the user's actual favorite / followed artists (e.g. "beabadoobee")!
    pub fn resolve_favorite_artist(&self, spoken_artist: &str) -> Option<CachedArtist> {
        let norm_spoken = normalize_plain(spoken_artist);
        let phon_spoken = phonetic_normalize(spoken_artist);
        if phon_spoken.len() < 3 {
            return None;
        }

        let mut best: Option<(f32, &CachedArtist)> = None;
        for art in &self.favorite_artists {
            let norm_art = normalize_plain(&art.name);
            let phon_art = phonetic_normalize(&art.name);
            if phon_art.is_empty() {
                continue;
            }

            let score = if norm_art == norm_spoken {
                1.0
            } else if phon_art == phon_spoken {
                0.96
            } else {
                str_similarity(&phon_art, &phon_spoken)
                    .max(str_similarity(&norm_art, &norm_spoken))
            };

            // 0.74 phonetic threshold catches "Bibedubi" / "Beep Doobie" -> "beabadoobee" (0.875)
            // while avoiding false positives between unrelated artists.
            if score >= 0.74 {
                if best.map(|(bs, _)| score > bs).unwrap_or(true) {
                    best = Some((score, art));
                }
            }
        }

        best.map(|(_, a)| a.clone())
    }

    /// Checks if a track URI is one of the user's known Top / Liked songs (used to boost search ranking).
    pub fn is_favorite_track_uri(&self, uri: &str) -> bool {
        self.favorite_tracks.iter().any(|t| t.uri == uri)
    }

    /// Finds a strong phonetic/fuzzy match directly inside the user's Top/Liked tracks
    /// (optionally filtered by artist). Great when Whisper slightly mangles an English song title!
    pub fn match_favorite_track(
        &self,
        spoken_song: &str,
        resolved_artist: Option<&str>,
    ) -> Option<(f32, CachedTrack)> {
        let phon_song = phonetic_normalize(spoken_song);
        let norm_song = normalize_plain(spoken_song);
        if phon_song.len() < 2 {
            return None;
        }
        let wanted_art_phon = resolved_artist.map(phonetic_normalize);

        let mut best: Option<(f32, &CachedTrack)> = None;
        for tr in &self.favorite_tracks {
            if let Some(ref wap) = wanted_art_phon {
                let tap = phonetic_normalize(&tr.artist);
                if !wap.is_empty() && str_similarity(&tap, wap) < 0.72 {
                    continue;
                }
            }
            let norm_tr = normalize_plain(&tr.name);
            let phon_tr = phonetic_normalize(&tr.name);
            let sim = if norm_tr == norm_song {
                1.0
            } else if !phon_tr.is_empty() && phon_tr == phon_song {
                0.95
            } else {
                str_similarity(&phon_tr, &phon_song).max(str_similarity(&norm_tr, &norm_song))
            };

            if sim >= 0.72 {
                if best.map(|(bs, _)| sim > bs).unwrap_or(true) {
                    best = Some((sim, tr));
                }
            }
        }

        best.map(|(s, t)| (s, t.clone()))
    }
}

fn normalize_plain(s: &str) -> String {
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

/// Fetches all user playlists, top artists, followed artists, top tracks, and recent liked tracks
/// once on startup, saving them to `<plugin_dir>/library_cache.json` (overwriting any previous run).
pub async fn sync_user_library(
    http: &Client,
    access_token: &str,
    plugin_dir: &Path,
) -> UserLibraryCache {
    let mut cache = UserLibraryCache::default();
    let mut seen_playlists = HashSet::new();
    let mut seen_artists = HashSet::new();
    let mut seen_tracks = HashSet::new();

    // 1. Fetch User Playlists (up to 4 pages = 200 playlists)
    let mut next_url = Some("https://api.spotify.com/v1/me/playlists?limit=50".to_string());
    let mut pages = 0;
    while let Some(url) = next_url.take() {
        if pages >= 4 {
            break;
        }
        pages += 1;
        match http.get(&url).bearer_auth(access_token.trim()).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(page) = resp.json::<PlaylistsPage>().await {
                    for pl in page.items.into_iter().flatten() {
                        let name = pl.name.trim().to_string();
                        if !name.is_empty() && !pl.uri.is_empty() && seen_playlists.insert(pl.uri.clone()) {
                            cache.playlists.push(CachedPlaylist { name, uri: pl.uri });
                        }
                    }
                    next_url = page.next;
                }
            }
            Ok(resp) if resp.status().as_u16() == 403 || resp.status().as_u16() == 401 => {
                cache.missing_scopes_hint = true;
                break;
            }
            _ => break,
        }
    }

    // 2. Fetch Top Artists (short_term + medium_term)
    for range in ["short_term", "medium_term"] {
        let url = format!(
            "https://api.spotify.com/v1/me/top/artists?time_range={}&limit=50",
            range
        );
        match http.get(&url).bearer_auth(access_token.trim()).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(page) = resp.json::<TopArtistsPage>().await {
                    for art in page.items.into_iter().flatten() {
                        if !art.name.trim().is_empty()
                            && !art.uri.is_empty()
                            && seen_artists.insert(art.uri.clone())
                        {
                            cache.favorite_artists.push(CachedArtist {
                                name: art.name.trim().to_string(),
                                uri: art.uri,
                            });
                        }
                    }
                }
            }
            Ok(resp) if resp.status().as_u16() == 403 => {
                cache.missing_scopes_hint = true;
            }
            _ => {}
        }
    }

    // 3. Fetch Followed Artists
    if let Ok(resp) = http
        .get("https://api.spotify.com/v1/me/following?type=artist&limit=50")
        .bearer_auth(access_token.trim())
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(wrapper) = resp.json::<FollowedArtistsWrapper>().await {
                if let Some(page) = wrapper.artists {
                    for art in page.items.into_iter().flatten() {
                        if !art.name.trim().is_empty()
                            && !art.uri.is_empty()
                            && seen_artists.insert(art.uri.clone())
                        {
                            cache.favorite_artists.push(CachedArtist {
                                name: art.name.trim().to_string(),
                                uri: art.uri,
                            });
                        }
                    }
                }
            }
        }
    }

    // 4. Fetch Top Tracks (short_term + medium_term) -> also extracts favorite artists!
    for range in ["short_term", "medium_term"] {
        let url = format!(
            "https://api.spotify.com/v1/me/top/tracks?time_range={}&limit=50",
            range
        );
        if let Ok(resp) = http.get(&url).bearer_auth(access_token.trim()).send().await {
            if resp.status().is_success() {
                if let Ok(page) = resp.json::<TopTracksPage>().await {
                    for tr in page.items.into_iter().flatten() {
                        record_raw_track(
                            tr,
                            &mut cache,
                            &mut seen_tracks,
                            &mut seen_artists,
                        );
                    }
                }
            }
        }
    }

    // 5. Fetch Recent Liked Songs (`/v1/me/tracks?limit=50`)
    if let Ok(resp) = http
        .get("https://api.spotify.com/v1/me/tracks?limit=50")
        .bearer_auth(access_token.trim())
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(page) = resp.json::<SavedTracksPage>().await {
                for item in page.items.into_iter().flatten() {
                    if let Some(tr) = item.track.or(item.item) {
                        record_raw_track(
                            tr,
                            &mut cache,
                            &mut seen_tracks,
                            &mut seen_artists,
                        );
                    }
                }
            }
        }
    }

    // Save locally to `library_cache.json`, overwriting on every startup as requested!
    let cache_path = plugin_dir.join("library_cache.json");
    if let Ok(serialized) = serde_json::to_string_pretty(&cache) {
        let _ = tokio::fs::write(&cache_path, serialized).await;
    }

    eprintln!(
        "[Spotiplay] Library synced -> {} playlists, {} fav artists, {} fav tracks",
        cache.playlists.len(),
        cache.favorite_artists.len(),
        cache.favorite_tracks.len()
    );

    cache
}

fn record_raw_track(
    tr: RawTrack,
    cache: &mut UserLibraryCache,
    seen_tracks: &mut HashSet<String>,
    seen_artists: &mut HashSet<String>,
) {
    if tr.name.trim().is_empty() || tr.uri.is_empty() {
        return;
    }
    let primary_artist = tr
        .artists
        .first()
        .map(|a| a.name.trim().to_string())
        .unwrap_or_default();

    for art in &tr.artists {
        if !art.name.trim().is_empty() && !art.uri.is_empty() && seen_artists.insert(art.uri.clone())
        {
            cache.favorite_artists.push(CachedArtist {
                name: art.name.trim().to_string(),
                uri: art.uri.clone(),
            });
        }
    }

    if seen_tracks.insert(tr.uri.clone()) {
        cache.favorite_tracks.push(CachedTrack {
            name: tr.name.trim().to_string(),
            artist: primary_artist,
            uri: tr.uri,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_favorite_artist_beabadoobee_from_whisper_phonetics() {
        let mut cache = UserLibraryCache::default();
        cache.favorite_artists.push(CachedArtist {
            name: "beabadoobee".to_string(),
            uri: "spotify:artist:35l9BRT7MXmM8bv2WDQiyB".to_string(),
        });
        cache.favorite_artists.push(CachedArtist {
            name: "Mark Forster".to_string(),
            uri: "spotify:artist:2x7PC78TmgqpEIjaGAZ0Oz".to_string(),
        });

        for variant in ["Bibedubi", "Bee Be Do Bee", "Beep Doobie", "Bee by Dubie"] {
            let matched = cache.resolve_favorite_artist(variant);
            assert_eq!(
                matched.as_ref().map(|a| a.name.as_str()),
                Some("beabadoobee"),
                "Failed resolving '{}' to beabadoobee",
                variant
            );
        }
    }

    #[test]
    fn test_match_playlist_implicit_and_explicit() {
        let mut cache = UserLibraryCache::default();
        cache.playlists.push(CachedPlaylist {
            name: "Chill Vibes".to_string(),
            uri: "spotify:playlist:111".to_string(),
        });
        cache.playlists.push(CachedPlaylist {
            name: "Deutschrap Workout".to_string(),
            uri: "spotify:playlist:222".to_string(),
        });

        // Implicit: "Spiele Chill Vibes"
        let p1 = cache.match_playlist("Chill Vibes", false).unwrap();
        assert_eq!(p1.uri, "spotify:playlist:111");

        // Explicit partial: "Spiele Playlist Deutschrap"
        let p2 = cache.match_playlist("Deutschrap", true).unwrap();
        assert_eq!(p2.uri, "spotify:playlist:222");

        // Normal song shouldn't match a random playlist implicitly
        assert!(cache.match_playlist("Bohemian Rhapsody", false).is_none());
    }
}
