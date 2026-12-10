/// Bilingual (German + English + mixed Denglisch) voice intent parser.
/// Zero LLM / ML RAM overhead (0 MB).

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerControl {
    Pause,
    Resume,
    Next,
    Previous,
    Shuffle(bool),
    VolumePercent(u8),
    VolumeStep(i8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVoiceQuery {
    pub song: String,
    pub artist: Option<String>,
    pub cleaned_full: String,
    pub shuffle: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceIntent {
    /// "Spiele Songs von {Artist}", "Spiele was von {Artist}", "Shuffle {Artist}"
    PlayArtistShuffle { artist: String },
    /// Explicit "Spiele [meine] Playlist {Name}"
    PlayPlaylist { name: String, shuffle: bool },
    /// "Spiele meine Lieblingssongs" / "Play my liked songs"
    PlayFavorites { shuffle: bool },
    /// Quick voice controls ("Pause", "Skip", "Weiter", "Lauter", "Shuffle an")
    Control(PlayerControl),
    /// Standard song/artist or implicit playlist request ("Spiele {Song} von {Artist}" or "Spiele {Song/Playlist}")
    PlayQuery(ParsedVoiceQuery),
}

/// Parses a raw Whisper transcript (German, English, or mixed Denglisch) into a high-level `VoiceIntent`.
pub fn parse_voice_intent(raw: &str, whisper_glossary: &str) -> Option<VoiceIntent> {
    let stripped = strip_annotations(raw);
    let normalized = normalize_whitespace_and_punct(&stripped);
    if normalized.is_empty() || is_whisper_hallucination(&normalized, whisper_glossary) {
        return None;
    }

    // 1. Strip optional wake words ("hey spotify", "ok spotify", etc.)
    let mut text = strip_prefixes_ci(
        &normalized,
        &[
            "hey spotify",
            "ok spotify",
            "okay spotify",
            "hallo spotify",
            "hi spotify",
            "spotify",
        ],
    );

    // 2. Check quick playback control commands ("Pause", "Skip", "Weiter", "Zurück", "Lauter", "Leiser", "Lautstärke 50")
    if let Some(ctrl) = parse_control_command(&text) {
        return Some(VoiceIntent::Control(ctrl));
    }

    // 3. Detect & strip trailing shuffle modifiers ("auf shuffle", "im shuffle", "on shuffle", "zufällig")
    let (without_shuffle_suffix, mut shuffle_flag) = strip_shuffle_modifiers(&text);
    text = without_shuffle_suffix;

    // Leading "Shuffle ..." verb ("Shuffle Queen", "Shuffle Playlist Gym", "Shuffle Songs von Queen")
    if let Some(rest) = strip_word_prefix_ci(&text, "shuffle") {
        let rest_trimmed = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':');
        if !rest_trimmed.is_empty() {
            shuffle_flag = true;
            text = rest_trimmed.to_string();
        }
    } else if let Some(rest) = strip_word_prefix_ci(&text, "zufallswiedergabe") {
        let rest_trimmed = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':');
        if !rest_trimmed.is_empty() {
            shuffle_flag = true;
            text = rest_trimmed.to_string();
        }
    }

    // 4. Strip leading command verbs ("Spiele", "Kannst du bitte mal", "Mach mal", "Play", "Put on", etc.)
    let had_mach_verb = {
        let low = normalized.to_lowercase();
        low.starts_with("mach ") || low.starts_with("mache ") || low.contains(" mach ")
    };

    let verb_prefixes = [
        "kannst du mir bitte mal",
        "kannst du bitte mal",
        "kannst du mir bitte",
        "kannst du mir",
        "kannst du bitte",
        "kannst du mal",
        "kannst du",
        "könntest du bitte",
        "könntest du",
        "würdest du bitte",
        "ich möchte gerne",
        "ich möchte bitte",
        "ich möchte",
        "ich will gerne",
        "ich will",
        "ich würde gerne",
        "ich mag",
        "spiele mir bitte mal",
        "spiele mir mal",
        "spiele bitte mal",
        "spiele mir bitte",
        "spiele bitte",
        "spiele mal",
        "spiele mir",
        "spiel mir bitte mal",
        "spiel mir mal",
        "spiel bitte mal",
        "spiel mir bitte",
        "spiel bitte",
        "spiel mal",
        "spiel mir",
        "spiele jetzt",
        "spiel jetzt",
        "spieler",
        "spiela",
        "spiele",
        "spiel",
        "mach bitte mal",
        "mach mir mal",
        "mach bitte",
        "mach mal",
        "mache mal",
        "mache bitte",
        "mache",
        "mach",
        "starte bitte",
        "starte mal",
        "starte",
        "leg mal",
        "lege mal",
        "leg",
        "lege",
        "hör mal",
        "höre",
        "hör",
        "can you please play",
        "could you please play",
        "would you please play",
        "can you play me",
        "can you play",
        "could you play",
        "i want to listen to",
        "i wanna listen to",
        "i want to hear",
        "i wanna hear",
        "i'd like to hear",
        "i would like to hear",
        "please play me",
        "please play",
        "please put on",
        "play me",
        "put on",
        "start playing",
        "listen to",
        "play",
        "bitte",
        "please",
        "mal",
        "jetzt",
        "now",
    ];

    for _ in 0..3 {
        let before = text.clone();
        text = strip_prefixes_ci(&text, &verb_prefixes);
        if text == before {
            break;
        }
    }

    // 5. Strip trailing polite / platform suffixes ("auf spotify", "abspielen", "anmachen", "bitte", "on spotify")
    let suffixes = [
        "auf spotify abspielen",
        "auf spotify spielen",
        "auf spotify anmachen",
        "auf spotify hören",
        "auf spotify",
        "on spotify please",
        "on spotify",
        "in spotify",
        "für mich bitte",
        "für mich",
        "for me please",
        "for me",
        "bitte abspielen",
        "bitte spielen",
        "bitte anmachen",
        "abspielen bitte",
        "spielen bitte",
        "abspielen",
        "anspielen",
        "spielen",
        "anmachen",
        "auflegen",
        "hören",
        "an bitte",
        "bitte",
        "please",
        "jetzt",
        "now",
    ];

    for _ in 0..3 {
        let before = text.clone();
        text = strip_suffixes_ci(&text, &suffixes);
        if text == before {
            break;
        }
    }

    // Re-check shuffle suffix in case it sat inside "... auf shuffle abspielen"
    let (without_shuf2, shuf2) = strip_shuffle_modifiers(&text);
    if shuf2 {
        shuffle_flag = true;
        text = without_shuf2;
    }

    if had_mach_verb && has_word_suffix_ci(&text, "an") && text.split_whitespace().count() >= 2 {
        text = strip_suffixes_ci(&text, &["an"]);
    }

    text = clean_edges(&text);
    if text.is_empty() {
        return None;
    }

    // 6. Check Liked Songs / Favorites intent ("meine Lieblingssongs", "Liked Songs", "meine Favoriten")
    if is_favorites_phrase(&text) {
        return Some(VoiceIntent::PlayFavorites { shuffle: true });
    }

    // 7. Check EXPLICIT Playlist intent ("meine Playlist {X}", "die Playlist {X}", "Playlist {X}")
    for pl_prefix in [
        "meine playlist",
        "die playlist",
        "playliste",
        "playlist",
        "my playlist",
        "the playlist",
    ] {
        if let Some(rest) = strip_word_prefix_ci(&text, pl_prefix) {
            let name = clean_edges(rest);
            if !name.is_empty() {
                return Some(VoiceIntent::PlayPlaylist {
                    name,
                    shuffle: shuffle_flag,
                });
            }
        }
    }
    // Also trailing "... playlist" when user says "Spiele meine Gym Playlist" or "Spiele It's Giving Lina Playlist"
    if has_word_suffix_ci(&text, "playlist") && split_song_and_artist(&text).is_none() {
        let mut inner = strip_suffixes_ci(&text, &["playlist"]);
        for pl_leading in ["meine ", "die ", "my ", "the "] {
            if inner.len() > pl_leading.len() && inner[..pl_leading.len()].eq_ignore_ascii_case(pl_leading) {
                inner = inner[pl_leading.len()..].to_string();
                break;
            }
        }
        let name = clean_edges(&inner);
        if !name.is_empty() {
            return Some(VoiceIntent::PlayPlaylist {
                name,
                shuffle: shuffle_flag,
            });
        }
    }

    // 8. Check ARTIST SHUFFLE intent:
    //    "Songs von {Artist}", "Lieder von {Artist}", "Musik von {Artist}", "Tracks von {Artist}",
    //    "alle Songs von {Artist}", "ein paar Songs von {Artist}", "etwas von {Artist}",
    //    "irgendwas von {Artist}", "was von {Artist}", "einen Song von {Artist}", "von {Artist}",
    //    "songs by {Artist}", "music by {Artist}", "something by {Artist}", "tracks from {Artist}"
    if let Some(artist) = match_artist_shuffle_pattern(&text) {
        return Some(VoiceIntent::PlayArtistShuffle { artist });
    }

    // Also if user explicitly said "Shuffle {Artist}" or "Spiele {Artist} auf Shuffle" with NO "von"/"by"
    if shuffle_flag && split_song_and_artist(&text).is_none() {
        return Some(VoiceIntent::PlayArtistShuffle {
            artist: text.clone(),
        });
    }

    // 9. Strip singular specific-track noun prefixes ("das Lied {X}", "den Song {X}", "the song {X}")
    text = strip_prefixes_ci(
        &text,
        &[
            "das lied",
            "den song",
            "den track",
            "den titel",
            "the song",
            "the track",
            "song",
            "track",
            "lied",
        ],
    );
    text = clean_edges(&text);
    if text.is_empty() {
        return None;
    }

    // Re-check if stripping "song" left "von {Artist}" (e.g. "Spiele Song von beabadoobee")
    for sep_prefix in ["von ", "by ", "from "] {
        if text.len() > sep_prefix.len() && text[..sep_prefix.len()].eq_ignore_ascii_case(sep_prefix)
        {
            let artist = clean_edges(&text[sep_prefix.len()..]);
            if !artist.is_empty() {
                return Some(VoiceIntent::PlayArtistShuffle { artist });
            }
        }
    }

    // 10. Standard "{Song} von/by/from {Artist}" or "{Song / Playlist}"
    if let Some((song, artist)) = split_song_and_artist(&text) {
        return Some(VoiceIntent::PlayQuery(ParsedVoiceQuery {
            song,
            artist: Some(artist),
            cleaned_full: text,
            shuffle: shuffle_flag,
        }));
    }

    Some(VoiceIntent::PlayQuery(ParsedVoiceQuery {
        song: text.clone(),
        artist: None,
        cleaned_full: text,
        shuffle: shuffle_flag,
    }))
}

fn match_artist_shuffle_pattern(text: &str) -> Option<String> {
    let shuffle_trigger_prefixes = [
        "alle songs von",
        "alle lieder von",
        "ein paar songs von",
        "ein paar lieder von",
        "paar songs von",
        "paar lieder von",
        "einen song von",
        "ein lied von",
        "songs von",
        "lieder von",
        "musik von",
        "tracks von",
        "titel von",
        "irgendetwas von",
        "irgendwas von",
        "etwas von",
        "was von",
        "von",
        "all songs by",
        "some songs by",
        "some music by",
        "a song by",
        "songs by",
        "songs from",
        "tracks by",
        "tracks from",
        "music by",
        "music from",
        "something by",
        "something from",
        "anything by",
        "anything from",
    ];

    for prefix in shuffle_trigger_prefixes {
        if let Some(rest) = strip_word_prefix_ci(text, prefix) {
            let artist = clean_edges(rest);
            if !artist.is_empty() {
                return Some(artist);
            }
        }
    }
    None
}

fn is_favorites_phrase(text: &str) -> bool {
    let low = text.to_lowercase();
    matches!(
        low.as_str(),
        "lieblingssongs"
            | "meine lieblingssongs"
            | "lieblingslieder"
            | "meine lieblingslieder"
            | "meine favoriten"
            | "favoriten"
            | "liked songs"
            | "my liked songs"
            | "favorite songs"
            | "my favorite songs"
            | "my favorites"
            | "favourites"
            | "my favourites"
    )
}

fn strip_shuffle_modifiers(text: &str) -> (String, bool) {
    let shuffle_suffixes = [
        "auf zufallswiedergabe",
        "im zufallsmodus",
        "auf shuffle",
        "im shuffle",
        "mit shuffle",
        "on shuffle",
        "in shuffle",
        "shuffled",
        "zufällig",
    ];
    for suf in shuffle_suffixes {
        if let Some(rest) = strip_word_suffix_ci(text.trim(), suf) {
            let cleaned = clean_edges(rest);
            if !cleaned.is_empty() {
                return (cleaned, true);
            }
        }
    }
    (text.to_string(), false)
}

fn parse_control_command(text: &str) -> Option<PlayerControl> {
    let low = text.to_lowercase();
    let low = low.trim_end_matches(|c: char| c.is_whitespace() || c == '.' || c == '!');

    match low {
        "pause" | "stopp" | "stop" | "pausieren" | "musik pausieren" | "musik stoppen"
        | "musik aus" | "halt" | "anhalten" => return Some(PlayerControl::Pause),
        "weiter spielen" | "weiterspielen" | "fortsetzen" | "resume" | "unpause" | "continue" => {
            return Some(PlayerControl::Resume)
        }
        "weiter" | "skip" | "next" | "next song" | "next track" | "nächster song"
        | "nächstes lied" | "nächster titel" | "überspringen" | "song überspringen" => {
            return Some(PlayerControl::Next)
        }
        "zurück" | "previous" | "previous song" | "previous track" | "vorheriger song"
        | "vorheriges lied" | "letzter song" | "go back" => return Some(PlayerControl::Previous),
        "shuffle an" | "shuffle ein" | "shuffle on" | "zufallswiedergabe an"
        | "zufallswiedergabe ein" => return Some(PlayerControl::Shuffle(true)),
        "shuffle aus" | "shuffle off" | "zufallswiedergabe aus" => {
            return Some(PlayerControl::Shuffle(false))
        }
        "lauter" | "mach lauter" | "etwas lauter" | "volume up" | "louder" | "turn it up" => {
            return Some(PlayerControl::VolumeStep(15))
        }
        "leiser" | "mach leiser" | "etwas leiser" | "volume down" | "quieter" | "turn it down" => {
            return Some(PlayerControl::VolumeStep(-15))
        }
        _ => {}
    }

    // "Lautstärke [auf] 50 [Prozent]" / "Volume [to] 50 [%]"
    if low.starts_with("lautstärke ") || low.starts_with("volume ") {
        for tok in low.split_whitespace() {
            let digits: String = tok.chars().filter(|c| c.is_ascii_digit()).collect();
            if let Ok(pct) = digits.parse::<u16>() {
                if pct <= 100 {
                    return Some(PlayerControl::VolumePercent(pct as u8));
                }
            }
        }
    }

    None
}

fn clean_edges(s: &str) -> String {
    s.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '-' | '"' | '\'' | '„' | '“' | '”' | ':' | ';')
    })
    .to_string()
}

fn split_song_and_artist(text: &str) -> Option<(String, String)> {
    // Check " von " first so mixed German-command + English-title containing "by"
    // ("Spiele Stand by Me von Ben E. King") splits on "von", not "by"!
    for sep in [" von ", " fon ", " by ", " from "] {
        if let Some((left, right)) = rsplit_once_ci(text, sep) {
            let song = clean_edges(left);
            let artist = clean_edges(right);
            if !song.is_empty() && !artist.is_empty() {
                return Some((song, artist));
            }
        }
    }
    None
}

fn rsplit_once_ci<'a>(text: &'a str, needle_lower: &str) -> Option<(&'a str, &'a str)> {
    let lower = text.to_lowercase();
    if lower.len() == text.len() {
        let idx = lower.rfind(needle_lower)?;
        if text.is_char_boundary(idx) && text.is_char_boundary(idx + needle_lower.len()) {
            return Some((&text[..idx], &text[idx + needle_lower.len()..]));
        }
    }

    let nlen = needle_lower.len();
    let indices: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    for &idx in indices.iter().rev() {
        if idx + nlen <= text.len() && text.is_char_boundary(idx + nlen) {
            if text[idx..idx + nlen].eq_ignore_ascii_case(needle_lower) {
                return Some((&text[..idx], &text[idx + nlen..]));
            }
        }
    }
    None
}

fn strip_annotations(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut star_open = false;

    for ch in raw.chars() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '*' => star_open = !star_open,
            _ if bracket_depth == 0 && paren_depth == 0 && !star_open => out.push(ch),
            _ => {}
        }
    }
    out
}

fn normalize_whitespace_and_punct(s: &str) -> String {
    let trimmed = s.trim().trim_matches(|c: char| {
        matches!(
            c,
            '.' | '!' | '?' | ',' | ';' | ':' | '"' | '„' | '“' | '”' | '\''
        )
    });
    let mut words = Vec::new();
    for w in trimmed.split_whitespace() {
        let cleaned = w.trim_matches(|c: char| matches!(c, ',' | ';' | '!' | '?'));
        let cleaned = if cleaned.ends_with('.') && cleaned.chars().count() > 3 {
            cleaned.trim_end_matches('.')
        } else {
            cleaned
        };
        if !cleaned.is_empty() {
            words.push(cleaned);
        }
    }
    words.join(" ")
}

fn is_whisper_hallucination(s: &str, glossary: &str) -> bool {
    let lower = s.to_lowercase();
    if lower.chars().count() <= 1 {
        return true;
    }
    // Reject if Whisper echoed our comma-separated artist glossary on pure silence
    if !glossary.is_empty() && s.matches(',').count() >= 3 {
        let g_low = glossary.to_lowercase();
        if g_low.contains(&lower) || lower.contains(&g_low) {
            return true;
        }
    }
    let hallucinations = [
        "untertitel",
        "amara.org",
        "vielen dank fürs zuschauen",
        "danke fürs zuschauen",
        "thank you for watching",
        "thanks for watching",
        "blank_audio",
        "stille",
        "silence",
        "musik",
        "music",
        "you",
    ];
    hallucinations
        .iter()
        .any(|h| lower == *h || (lower.contains("untertitel") && lower.contains("zdf")))
}

fn strip_prefixes_ci(text: &str, prefixes: &[&str]) -> String {
    let trimmed = text.trim();
    for p in prefixes {
        if let Some(rest) = strip_word_prefix_ci(trimmed, p) {
            let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':' || c == '-');
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn strip_suffixes_ci(text: &str, suffixes: &[&str]) -> String {
    let trimmed = text.trim();
    for s in suffixes {
        if let Some(rest) = strip_word_suffix_ci(trimmed, s) {
            let rest = rest.trim_end_matches(|c: char| c.is_whitespace() || c == ',');
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn strip_word_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut text_chars = text.char_indices();
    for p_ch in prefix.chars() {
        let (_, t_ch) = text_chars.next()?;
        if !t_ch.to_lowercase().eq(p_ch.to_lowercase()) {
            return None;
        }
    }
    match text_chars.next() {
        None => Some(""),
        Some((idx, next_ch))
            if next_ch.is_whitespace() || next_ch == ',' || next_ch == ':' || next_ch == '-' =>
        {
            Some(&text[idx..])
        }
        _ => None,
    }
}

fn strip_word_suffix_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let t_chars: Vec<(usize, char)> = text.char_indices().collect();
    let s_chars: Vec<char> = suffix.chars().collect();
    if s_chars.is_empty() || t_chars.len() < s_chars.len() {
        return None;
    }
    let start_pos = t_chars.len() - s_chars.len();
    for (i, &s_ch) in s_chars.iter().enumerate() {
        let (_, t_ch) = t_chars[start_pos + i];
        if !t_ch.to_lowercase().eq(s_ch.to_lowercase()) {
            return None;
        }
    }
    if start_pos == 0 {
        return Some("");
    }
    let (_, prev_ch) = t_chars[start_pos - 1];
    if prev_ch.is_whitespace() || prev_ch == ',' {
        let byte_idx = t_chars[start_pos].0;
        Some(&text[..byte_idx])
    } else {
        None
    }
}

fn has_word_suffix_ci(text: &str, suffix: &str) -> bool {
    strip_word_suffix_ci(text, suffix).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_artist_shuffle_commands() {
        assert_eq!(
            parse_voice_intent("Spiele Songs von Bibedubi.", ""),
            Some(VoiceIntent::PlayArtistShuffle {
                artist: "Bibedubi".to_string()
            })
        );
        assert_eq!(
            parse_voice_intent("Spiele Lieder von Rammstein!", ""),
            Some(VoiceIntent::PlayArtistShuffle {
                artist: "Rammstein".to_string()
            })
        );
        assert_eq!(
            parse_voice_intent("Spiele irgendwas von Kraftwerk", ""),
            Some(VoiceIntent::PlayArtistShuffle {
                artist: "Kraftwerk".to_string()
            })
        );
        assert_eq!(
            parse_voice_intent("Play songs by beabadoobee", ""),
            Some(VoiceIntent::PlayArtistShuffle {
                artist: "beabadoobee".to_string()
            })
        );
        assert_eq!(
            parse_voice_intent("Spiele Linkin Park auf Shuffle", ""),
            Some(VoiceIntent::PlayArtistShuffle {
                artist: "Linkin Park".to_string()
            })
        );
    }

    #[test]
    fn test_playlist_and_favorites_commands() {
        assert_eq!(
            parse_voice_intent("Spiele meine Playlist Chill Vibes", ""),
            Some(VoiceIntent::PlayPlaylist {
                name: "Chill Vibes".to_string(),
                shuffle: false
            })
        );
        assert_eq!(
            parse_voice_intent("Spiele Playlist Workout auf Shuffle", ""),
            Some(VoiceIntent::PlayPlaylist {
                name: "Workout".to_string(),
                shuffle: true
            })
        );
        assert_eq!(
            parse_voice_intent("Spiele meine Lieblingssongs", ""),
            Some(VoiceIntent::PlayFavorites { shuffle: true })
        );
        assert_eq!(
            parse_voice_intent("Spiele-Playlist, It's Giving Lina", ""),
            Some(VoiceIntent::PlayPlaylist {
                name: "It's Giving Lina".to_string(),
                shuffle: false
            })
        );
        assert_eq!(
            parse_voice_intent("Spiele It's Giving Lina Playlist", ""),
            Some(VoiceIntent::PlayPlaylist {
                name: "It's Giving Lina".to_string(),
                shuffle: false
            })
        );
    }

    #[test]
    fn test_mixed_german_english_track_queries() {
        assert_eq!(
            parse_voice_intent("Spiele Stand by Me von Ben E. King", ""),
            Some(VoiceIntent::PlayQuery(ParsedVoiceQuery {
                song: "Stand by Me".to_string(),
                artist: Some("Ben E. King".to_string()),
                cleaned_full: "Stand by Me von Ben E. King".to_string(),
                shuffle: false,
            }))
        );
        assert_eq!(
            parse_voice_intent("Kannst du bitte mal The Way Things Go von beabadoobee abspielen?", ""),
            Some(VoiceIntent::PlayQuery(ParsedVoiceQuery {
                song: "The Way Things Go".to_string(),
                artist: Some("beabadoobee".to_string()),
                cleaned_full: "The Way Things Go von beabadoobee".to_string(),
                shuffle: false,
            }))
        );
    }

    #[test]
    fn test_voice_player_controls() {
        assert_eq!(
            parse_voice_intent("Pause", ""),
            Some(VoiceIntent::Control(PlayerControl::Pause))
        );
        assert_eq!(
            parse_voice_intent("Nächster Song", ""),
            Some(VoiceIntent::Control(PlayerControl::Next))
        );
        assert_eq!(
            parse_voice_intent("Lautstärke auf 40 Prozent", ""),
            Some(VoiceIntent::Control(PlayerControl::VolumePercent(40)))
        );
    }
}
