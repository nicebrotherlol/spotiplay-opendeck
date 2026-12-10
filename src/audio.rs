use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicDevice {
    pub id: String,
    pub label: String,
}

/// Enumerates system microphones using PulseAudio / PipeWire (`pactl`), with ALSA (`arecord`) fallback.
pub async fn list_microphones() -> Vec<MicDevice> {
    let mut mics = vec![MicDevice {
        id: "default".to_string(),
        label: "System Default Microphone".to_string(),
    }];

    // Primary: PipeWire / PulseAudio (`pactl list sources`)
    if let Ok(output) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "sources"])
        .output()
        .await
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let parsed = parse_pactl_sources(&stdout);
            if !parsed.is_empty() {
                mics.extend(parsed);
                return mics;
            }
        }
    }

    // Secondary: `pactl list short sources`
    if let Ok(output) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "short", "sources"])
        .output()
        .await
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 2 {
                    let name = cols[1].trim();
                    if !name.is_empty() && !name.ends_with(".monitor") {
                        mics.push(MicDevice {
                            id: name.to_string(),
                            label: name.to_string(),
                        });
                    }
                }
            }
            if mics.len() > 1 {
                return mics;
            }
        }
    }

    // Fallback: ALSA `arecord -L`
    if let Ok(output) = Command::new("arecord")
        .env("LC_ALL", "C")
        .arg("-L")
        .output()
        .await
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let lines: Vec<&str> = stdout.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                let line = lines[i];
                if !line.starts_with(' ') && !line.starts_with('\t') && !line.trim().is_empty() {
                    let id = line.trim();
                    if id.starts_with("hw:") || id.starts_with("plughw:") || id.starts_with("sysdefault:") || id == "pipewire" || id == "pulse" {
                        let mut desc = id.to_string();
                        if i + 1 < lines.len() && (lines[i + 1].starts_with(' ') || lines[i + 1].starts_with('\t')) {
                            desc = format!("{} ({})", lines[i + 1].trim(), id);
                        }
                        mics.push(MicDevice {
                            id: id.to_string(),
                            label: desc,
                        });
                    }
                }
                i += 1;
            }
        }
    }

    mics
}

fn parse_pactl_sources(stdout: &str) -> Vec<MicDevice> {
    let mut devices = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_desc: Option<String> = None;
    let mut monitor_of: Option<String> = None;

    let flush = |name: &mut Option<String>,
                 desc: &mut Option<String>,
                 mon: &mut Option<String>,
                 out: &mut Vec<MicDevice>| {
        if let Some(n) = name.take() {
            let d = desc.take().unwrap_or_else(|| n.clone());
            let m = mon.take().unwrap_or_else(|| "n/a".to_string());
            let is_monitor = n.ends_with(".monitor") || (!m.eq_ignore_ascii_case("n/a") && !m.is_empty());
            if !is_monitor {
                out.push(MicDevice { id: n, label: d });
            }
        } else {
            desc.take();
            mon.take();
        }
    };

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Source #") {
            flush(&mut current_name, &mut current_desc, &mut monitor_of, &mut devices);
        } else if let Some(rest) = trimmed.strip_prefix("Name:") {
            current_name = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("Description:") {
            current_desc = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("Monitor of Sink:") {
            monitor_of = Some(rest.trim().to_string());
        }
    }
    flush(&mut current_name, &mut current_desc, &mut monitor_of, &mut devices);
    devices
}

pub struct ActiveRecording {
    child: Child,
    pub wav_path: PathBuf,
}

impl ActiveRecording {
    /// Starts recording 16 kHz mono 16-bit PCM WAV from the selected microphone.
    pub async fn start(context_id: &str, mic_device: &str) -> Result<Self, String> {
        let safe_ctx: String = context_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(24)
            .collect();
        let wav_path = std::env::temp_dir().join(format!("spotiplay_{}.wav", safe_ctx));
        let _ = tokio::fs::remove_file(&wav_path).await;

        let is_alsa = mic_device.starts_with("hw:")
            || mic_device.starts_with("plughw:")
            || mic_device.starts_with("sysdefault:");

        // 1. Try `parecord` (PulseAudio / PipeWire pulse layer - works reliably across Ubuntu/Arch/Fedora)
        if !is_alsa {
            let mut cmd = Command::new("parecord");
            cmd.args([
                "--channels=1",
                "--rate=16000",
                "--format=s16le",
                "--file-format=wav",
                "--latency-msec=40",
            ]);
            if !mic_device.is_empty() && mic_device != "default" {
                cmd.arg(format!("--device={}", mic_device));
            }
            cmd.arg(&wav_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());

            if let Ok(child) = cmd.spawn() {
                return Ok(Self { child, wav_path });
            }

            // 2. Fallback: `pw-record`
            let mut pw = Command::new("pw-record");
            pw.args(["--channels=1", "--rate=16000", "--format=s16"]);
            if !mic_device.is_empty() && mic_device != "default" {
                pw.args(["--target", mic_device]);
            }
            pw.arg(&wav_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());

            if let Ok(child) = pw.spawn() {
                return Ok(Self { child, wav_path });
            }
        }

        // 3. Fallback: ALSA `arecord`
        let mut ar = Command::new("arecord");
        ar.args(["-q", "-f", "S16_LE", "-c", "1", "-r", "16000", "-t", "wav"]);
        if !mic_device.is_empty() && mic_device != "default" {
            ar.args(["-D", mic_device]);
        }
        ar.arg(&wav_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = ar
            .spawn()
            .map_err(|e| format!("Failed to start audio recorder (parecord/pw-record/arecord): {}", e))?;

        Ok(Self { child, wav_path })
    }

    /// Gracefully stops the recorder and repairs WAV chunk sizes so `whisper-cli` always reads a valid file.
    pub async fn stop(mut self) -> Result<PathBuf, String> {
        if let Some(pid) = self.child.id() {
            // Send SIGINT so parecord / pw-record / arecord flushes buffered audio samples
            let _ = Command::new("kill")
                .args(["-INT", &pid.to_string()])
                .status()
                .await;
        }

        match tokio::time::timeout(std::time::Duration::from_millis(700), self.child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                let _ = self.child.kill().await;
                let _ = self.child.wait().await;
            }
        }

        repair_wav_header(&self.wav_path).await?;
        Ok(self.wav_path)
    }
}

/// Ensures RIFF and data chunk headers match actual file bytes even if the recorder exited before updating header sizes.
async fn repair_wav_header(path: &Path) -> Result<(), String> {
    let mut bytes = tokio::fs::read(path)
        .await
        .map_err(|e| format!("Recorded audio file missing ({}): {}", path.display(), e))?;

    if bytes.len() < 1600 {
        // Less than 0.05s of 16kHz 16-bit audio
        let _ = tokio::fs::remove_file(path).await;
        return Err("Recording too short (< 0.05s)".to_string());
    }

    if bytes.len() >= 44 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        let riff_size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());

        // Locate "data" subchunk
        let mut pos = 12usize;
        while pos + 8 <= bytes.len().min(256) {
            if &bytes[pos..pos + 4] == b"data" {
                let data_size = (bytes.len() - (pos + 8)) as u32;
                bytes[pos + 4..pos + 8].copy_from_slice(&data_size.to_le_bytes());
                break;
            }
            let chunk_size = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            pos = pos.saturating_add(8).saturating_add(chunk_size);
        }
        tokio::fs::write(path, &bytes)
            .await
            .map_err(|e| format!("Failed updating WAV header: {}", e))?;
    }

    Ok(())
}

const DEFAULT_PROPER_NOUN_GLOSSARY: &str =
    "beabadoobee, Mark Forster, The Weeknd, Linkin Park, Queen, Rammstein, Taylor Swift, Billie Eilish, Drake, Eminem";

/// Runs `whisper-cli` on demand so 100% of Whisper's RAM (~500 MB) is freed immediately after transcription.
/// Uses a proper-noun glossary of the user's favorite artists & playlists (never command verbs!)
/// so mixed German + English sentences transcribe English titles and artist names accurately.
pub async fn transcribe_wav(
    plugin_dir: &Path,
    wav_path: &Path,
    language: &str,
    model_file: &str,
    user_glossary: &str,
) -> Result<String, String> {
    let local_cli = plugin_dir.join("whisper-cli");
    let cli_bin = if local_cli.exists() {
        local_cli
    } else {
        PathBuf::from("whisper-cli")
    };

    let model_name = if model_file.trim().is_empty() {
        "ggml-small-q5_1.bin"
    } else {
        model_file.trim()
    };
    let model_path = plugin_dir.join("models").join(model_name);
    if !model_path.exists() {
        let _ = tokio::fs::remove_file(wav_path).await;
        return Err(format!(
            "Whisper model not found at {}. Click 'Download Model' in plugin settings.",
            model_path.display()
        ));
    }

    let lang = match language.trim() {
        "de" | "en" | "auto" => language.trim(),
        _ => "auto",
    };

    let prompt = if user_glossary.trim().is_empty() {
        DEFAULT_PROPER_NOUN_GLOSSARY
    } else {
        user_glossary.trim()
    };

    // Use up to 6 physical threads for sweet-spot latency without oversubscribing SMT threads
    let threads = std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 8))
        .unwrap_or(4);

    let output = Command::new(&cli_bin)
        .arg("-m")
        .arg(&model_path)
        .arg("-f")
        .arg(wav_path)
        .arg("-l")
        .arg(lang)
        .arg("-t")
        .arg(threads.to_string())
        .args(["-nt", "-np", "-sns", "-nth", "0.55", "--prompt", prompt])
        .output()
        .await
        .map_err(|e| format!("Failed to execute whisper-cli: {}", e));

    // Always clean up temporary WAV immediately
    let _ = tokio::fs::remove_file(wav_path).await;

    let output = output?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("whisper-cli exited with {}: {}", output.status, stderr.trim()));
    }

    let transcript = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    Ok(transcript)
}

/// Checks whether a given model exists inside `<plugin_dir>/models/<model_name>`.
pub fn model_exists(plugin_dir: &Path, model_name: &str) -> bool {
    let name = if model_name.trim().is_empty() {
        "ggml-small-q5_1.bin"
    } else {
        model_name.trim()
    };
    plugin_dir.join("models").join(name).exists()
}
