# Spotiplay OpenDeck

Low-RAM, local-Whisper (mixed German & English) voice-to-Spotify plugin for **OpenDeck** built in Rust.

> [!IMPORTANT]
> Since this project uses the Spotify-API, Spotify premium is **<u>required</u>**

## Key Features
- **Low RAM:** ~4.5 MB idle RAM; Whisper (`ggml-small-q5_1.bin`) runs on demand (~550 MB peak for <1s) and immediately frees 100% of its memory back to Linux.
- **Language:** Supports both German and English. Standalone or mixed.
- **Continuous Similar-Songs Autoplay Radio:** Single-track requests automatically build a ~28-track radio queue of similar songs & collaborating/era artists so music keeps playing naturally instead of stopping after one song.
- **Startup Playlist & Favorites Sync:** Fetches your Spotify Playlists, Top/Followed Artists, and Top/Liked Songs **once on plugin startup** and writes `library_cache.json` fresh each restart:
  - Say *"Spiele {Playlist-Name}"* or *"Spiele meine Playlist {Playlist-Name}"* to play any of your playlists.
  - Say *"Spiele meine Lieblingssongs"* / *"Play my liked songs"* to shuffle your favorites.
  - Feeds your favorite artists & playlist names to Whisper as a proper-noun glossary so mixed German + English commands (*"Spiele Glue Song von beabadoobee"*) transcribe accurately, and boosts your favorites during search.
- **Artist Shuffle:** Say *"Spiele Songs von {Artist}"*, *"Spiele Lieder von {Artist}"*, *"Spiele was von {Artist}"*, or *"Shuffle {Artist}"* to shuffle a randomized queue of that artist's songs.
- **Voice Playback Controls:** Say *"Pause"*, *"Weiter"* / *"Skip"*, *"Zurück"*, *"Fortsetzen"*, *"Shuffle an/aus"*, *"Lauter"*, *"Leiser"*, or *"Lautstärke auf 40 Prozent"*.
- **Album Cover Art on Key:** Displays the matched song/artist cover art on your Stream Deck key for 5 seconds when playback starts (toggleable in settings).
- **Dark & Light Mode UI:** Dropdowns and fields automatically match OpenDeck's selected Dark or Light theme.

## Build from Source
Requirements: `cargo` (Rust), `cmake`, `g++`, `python3`, `curl`, and PulseAudio/PipeWire (`pactl` / `parecord`) or ALSA (`arecord`).

1. Clone this repo:
   ```bash
   git clone https://github.com/nicebrotherlol/spotiplay-opendeck.git
   cd spotiplay-opendeck
   ```
2. Build and package the plugin:
   ```bash
   ./build_and_package.sh
   ```

This compiles `whisper-cli` (if not present), downloads `ggml-small-q5_1.bin` (if not present), compiles `spotiplay-opendeck`, and outputs `com.nicebrotherlol.spotiplay.streamDeckPlugin`.

## Installation & Setup in OpenDeck
1. In OpenDeck, open **Plugins → Install from file** and select `com.nicebrotherlol.spotiplay.streamDeckPlugin`.
2. Drag **Spotiplay → Voice Play** onto a key and click it to open the bottom settings panel:
   - **Mic:** Select your microphone.
   - **Spotify API:** Create an app in the [Spotify Developer Dashboard](https://developer.spotify.com/dashboard) with Redirect URI `http://127.0.0.1:8888/callback`, paste your **Client ID**, and click **Connect Spotify**.

## Customizing the Icon
Since I don't want Spotify on my back, `Icon.png` uses my PFP over the logo as a placeholder. If you want your own icon, without my stupid PFP:
- Either set a custom key image directly inside **OpenDeck** (right-click the key), **or**
- Replace `Icon.png` in the repo root before running `./build_and_package.sh` (with `python3-pil` / `Pillow` installed, the build script automatically regenerates all button state icons in `plugin/.../assets/`). (might look goofy, with some icons, tbh.)

## Disclaimer
I made this project for my own Linux setup and used AI (I'm not that skilled, chill). I don't like larping as a dev, therefore the disclaimer. PRs and help are appreciated!
