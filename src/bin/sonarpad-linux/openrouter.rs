//! OpenRouter provider for audio description.
//!
//! Flow (mirrors the existing Gemini/Qwen pipeline in
//! `src/audio_description.rs`: chunk the film, describe each chunk, synthesize
//! narration, mix it over the original audio):
//!   1. a free *video* model watches a chunk and returns description text;
//!   2. a free *TTS* model turns that text into speech via
//!      `POST /api/v1/audio/speech`;
//!   3. ffmpeg mixes the narration track over the original film audio.
//!
//! No API key is embedded: the user supplies their own via the
//! `OPENROUTER_API_KEY` environment variable (or `--api-key`).

use base64::Engine;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const API_BASE: &str = "https://openrouter.ai/api/v1";

/// Fallback selection shown when the live catalog cannot be fetched.
/// Verified against `GET /api/v1/models` on 2027-01-01.
pub const FREE_VIDEO_MODELS: &[&str] = &[
    "nvidia/nemotron-3.5-super-vl:free",
    "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free",
    "google/gemma-4-26b-a4b-it:free",
    "google/gemma-4-31b-it:free",
];
pub const FREE_TTS_MODELS: &[&str] = &[
    "fish-audio/s3-pro:free",
    "fish-audio/s2.1-pro-free:free",
    "heygen/heygen-voice-1-turbo:free",
];
pub const DEFAULT_VIDEO_MODEL: &str = "google/gemma-4-31b-it:free";
pub const DEFAULT_TTS_MODEL: &str = "fish-audio/s3-pro:free";

pub struct Client {
    api_key: String,
    http: reqwest::blocking::Client,
}

impl Client {
    pub fn new(api_key: Option<String>) -> Result<Self, String> {
        let api_key = api_key
            .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
            .filter(|k| !k.trim().is_empty())
            .ok_or(
                "missing OpenRouter API key: set OPENROUTER_API_KEY or pass --api-key \
                 (create a free key at https://openrouter.ai/keys)",
            )?;
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { api_key, http })
    }

    fn post(&self, path: &str, body: &Value) -> Result<reqwest::blocking::Response, String> {
        // Free tier is rate-limited (20 req/min): retry 429/5xx with backoff.
        let mut delay = Duration::from_secs(5);
        for attempt in 0..6 {
            let sent = self.http
                .post(format!("{API_BASE}{path}"))
                .bearer_auth(&self.api_key)
                .header("HTTP-Referer", "https://github.com/jhonata192/Sonarpad")
                .header("X-Title", "Sonarpad")
                .json(body)
                .send();
            let resp = match sent {
                Ok(r) => r,
                Err(e) if attempt < 5 => {
                    eprintln!("  OpenRouter network error ({e}); retrying in {}s", delay.as_secs());
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(120));
                    continue;
                }
                Err(e) => return Err(format!("OpenRouter request failed: {e}")),
            };
            let status = resp.status().as_u16();
            if (status == 429 || status >= 500) && attempt < 5 {
                let wait = resp.headers().get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .map(|secs| Duration::from_secs(secs.min(300)))
                    .unwrap_or(delay);
                eprintln!("  OpenRouter {status}; retrying in {}s", wait.as_secs());
                std::thread::sleep(wait);
                delay = (delay * 2).min(Duration::from_secs(120));
                continue;
            }
            return Ok(resp);
        }
        unreachable!()
    }

    /// Describe one video chunk (mp4/mkv/webm file) as audio-description text.
    pub fn describe_video(
        &self,
        model: &str,
        chunk: &Path,
        language: &str,
        start_sec: f64,
    ) -> Result<String, String> {
        let bytes = fs::read(chunk).map_err(|e| format!("cannot read {}: {e}", chunk.display()))?;
        if bytes.len() > 50 * 1024 * 1024 {
            return Err(format!(
                "chunk {} is {} MB; use shorter --chunk-seconds",
                chunk.display(),
                bytes.len() / 1024 / 1024
            ));
        }
        let mime = match chunk.extension().and_then(|e| e.to_str()).unwrap_or("") {
            "webm" => "video/webm",
            "mkv" => "video/x-matroska",
            "mov" => "video/quicktime",
            _ => "video/mp4",
        };
        let data_url = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        );
        let prompt = format!(
            "You are writing audio description for blind viewers, in {language}. \
             This clip starts at {start_sec:.0} seconds of the film. Describe only \
             what is visually important and not conveyed by dialogue: actions, \
             setting, expressions, on-screen text. Be concise, present tense, \
             no timestamps, no preamble. If nothing needs describing, reply with \
             an empty line."
        );
        let body = json!({
            "model": model,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": prompt},
                    {"type": "video_url", "video_url": {"url": data_url}}
                ]
            }]
        });
        let resp = self.post("/chat/completions", &body)?;
        let status = resp.status();
        let value: Value = resp.json().map_err(|e| format!("invalid OpenRouter reply: {e}"))?;
        if !status.is_success() {
            return Err(format!("OpenRouter describe failed ({status}): {}", error_message(&value)));
        }
        value["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_owned())
            .ok_or_else(|| format!("OpenRouter reply has no text: {value}"))
    }

    /// Synthesize speech; returns audio bytes (mp3 by default).
    pub fn synthesize(&self, model: &str, text: &str, voice: &str) -> Result<Vec<u8>, String> {
        let mut body = json!({
            "model": model,
            "input": text,
            "response_format": "mp3"
        });
        if !voice.trim().is_empty() {
            body["voice"] = json!(voice);
        }
        let resp = self.post("/audio/speech", &body)?;
        let status = resp.status();
        let bytes = resp.bytes().map_err(|e| e.to_string())?;
        if !status.is_success() {
            let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(format!(
                "OpenRouter TTS failed ({status}): {}",
                error_message(&value)
            ));
        }
        if bytes.is_empty() {
            return Err("OpenRouter TTS returned empty audio".into());
        }
        Ok(bytes.to_vec())
    }
}

fn error_message(value: &Value) -> String {
    value["error"]["message"]
        .as_str()
        .or_else(|| value["error"].as_str())
        .unwrap_or("unknown error")
        .to_owned()
}

/// Live model selection: free models that accept video / produce speech.
/// Falls back to the built-in lists when offline.
pub fn list_free_models() -> (Vec<String>, Vec<String>, bool) {
    let fetch = |url: &str| -> Option<Value> {
        let result = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .and_then(|c| c.get(url).send())
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json::<Value>());
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("warning: cannot fetch {url}: {e:?}");
                None
            }
        }
    };
    let video = fetch(&format!("{API_BASE}/models"))
        .map(|v| filter_models(&v, "input_modalities", "video"));
    let tts = fetch(&format!("{API_BASE}/models?output_modalities=speech"))
        .map(|v| filter_models(&v, "output_modalities", "speech"));
    match (video, tts) {
        (Some(v), Some(t)) if !v.is_empty() && !t.is_empty() => (v, t, true),
        _ => (
            FREE_VIDEO_MODELS.iter().map(|s| s.to_string()).collect(),
            FREE_TTS_MODELS.iter().map(|s| s.to_string()).collect(),
            false,
        ),
    }
}

pub fn filter_models(catalog: &Value, field: &str, modality: &str) -> Vec<String> {
    let mut models: Vec<String> = catalog["data"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|m| {
                    m["id"].as_str().is_some_and(|id| id.ends_with(":free"))
                        && m["architecture"][field]
                            .as_array()
                            .is_some_and(|mods| mods.iter().any(|x| x.as_str() == Some(modality)))
                })
                .filter_map(|m| m["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    models.dedup();
    models
}

pub struct AdOptions {
    pub video_model: String,
    pub tts_model: String,
    pub voice: String,
    pub language: String,
    pub chunk_seconds: u32,
}

/// Full pipeline: chunk -> describe -> TTS -> mix over original audio.
/// Writes `<output>` (mixed film) and `<output>.ad.txt` (description script).
pub fn audio_describe(
    client: &Client,
    input: &Path,
    output: &Path,
    opts: &AdOptions,
) -> Result<PathBuf, String> {
    require_ffmpeg()?;
    if input.canonicalize().ok() == output.canonicalize().ok() && output.exists() {
        return Err("output must differ from input".into());
    }
    let work = std::env::temp_dir().join(format!("sonarpad-ad-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = audio_describe_inner(client, input, output, opts, &work);
    let _ = fs::remove_dir_all(&work);
    result
}

fn audio_describe_inner(
    client: &Client,
    input: &Path,
    output: &Path,
    opts: &AdOptions,
    work: &Path,
) -> Result<PathBuf, String> {
    // 1. Split into chunks the video model can ingest.
    let pattern = work.join("chunk_%04d.mp4");
    run_ffmpeg(&[
        "-i", &input.to_string_lossy(),
        "-map", "0:v:0", "-map", "0:a:0?",
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "28",
        "-vf", "scale='min(854,iw)':-2",
        "-c:a", "aac", "-b:a", "64k",
        "-f", "segment", "-segment_time", &opts.chunk_seconds.to_string(),
        "-reset_timestamps", "1",
        &pattern.to_string_lossy(),
    ])?;
    let mut chunks: Vec<PathBuf> = fs::read_dir(work)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("chunk_")))
        .collect();
    chunks.sort();
    if chunks.is_empty() {
        return Err("ffmpeg produced no chunks; is the input a video file?".into());
    }

    // 2+3. Describe each chunk and synthesize its narration.
    let mut script = String::new();
    let mut narration: Vec<(f64, PathBuf)> = Vec::new();
    let mut elapsed = 0.0f64;
    for (i, chunk) in chunks.iter().enumerate() {
        let start = elapsed;
        elapsed += probe_duration(chunk).unwrap_or(f64::from(opts.chunk_seconds));
        eprintln!(
            "[{}/{}] describing chunk at {start:.0}s with {}",
            i + 1,
            chunks.len(),
            opts.video_model
        );
        let text = client.describe_video(&opts.video_model, chunk, &opts.language, start)?;
        if text.is_empty() {
            continue;
        }
        script.push_str(&format!("[{start:.0}s] {text}\n"));
        // Checkpoint: never lose descriptions already paid for in quota.
        let _ = fs::write(PathBuf::from(format!("{}.ad.txt", output.display())), &script);
        eprintln!("  TTS with {}", opts.tts_model);
        let audio = client.synthesize(&opts.tts_model, &text, &opts.voice)?;
        let file = work.join(format!("narration_{i:04}.mp3"));
        fs::write(&file, audio).map_err(|e| e.to_string())?;
        if let Some(dur) = probe_duration(&file) {
            if dur > f64::from(opts.chunk_seconds) {
                eprintln!("  warning: narration {dur:.0}s longer than chunk; may overlap next");
            }
        }
        narration.push((start, file));
    }
    if narration.is_empty() {
        return Err("the video model returned no description for any chunk".into());
    }
    let script_path = PathBuf::from(format!("{}.ad.txt", output.display()));
    fs::write(&script_path, &script).map_err(|e| e.to_string())?;

    // 4. Mix: delay each narration clip to its chunk start, duck original.
    let mut args: Vec<String> = vec!["-i".into(), input.to_string_lossy().into_owned()];
    for (_, file) in &narration {
        args.push("-i".into());
        args.push(file.to_string_lossy().into_owned());
    }
    let has_audio = probe_has_audio(input);
    let mut filter = if has_audio {
        String::from("[0:a]volume=0.35[orig];")
    } else {
        String::from("anullsrc=channel_layout=stereo:sample_rate=44100[orig];")
    };
    let mut labels = String::from("[orig]");
    for (i, (start, _)) in narration.iter().enumerate() {
        let delay_ms = (start * 1000.0) as u64;
        filter.push_str(&format!("[{}:a]adelay={delay_ms}|{delay_ms}[n{i}];", i + 1));
        labels.push_str(&format!("[n{i}]"));
    }
    filter.push_str(&format!(
        "{labels}amix=inputs={}:duration=first:dropout_transition=0:normalize=0[aout]",
        narration.len() + 1
    ));
    args.extend([
        "-filter_complex".into(), filter,
        "-map".into(), "0:v:0".into(),
        "-map".into(), "[aout]".into(),
        "-c:v".into(), "copy".into(),
        "-c:a".into(), "aac".into(), "-b:a".into(), "160k".into(),
        "-shortest".into(),
        output.to_string_lossy().into_owned(),
    ]);
    run_ffmpeg(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(script_path)
}

fn require_ffmpeg() -> Result<(), String> {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|_| ())
        .map_err(|_| "ffmpeg not found; install it (Debian/Ubuntu: sudo apt install ffmpeg)".into())
}

fn run_ffmpeg(args: &[&str]) -> Result<(), String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_free_video_and_tts_models() {
        let catalog = json!({"data": [
            {"id": "google/gemma-4-31b-it:free", "architecture": {"input_modalities": ["image","text","video"], "output_modalities": ["text"]}},
            {"id": "google/gemma-4-31b-it", "architecture": {"input_modalities": ["video"], "output_modalities": ["text"]}},
            {"id": "fish-audio/s3-pro:free", "architecture": {"input_modalities": ["text"], "output_modalities": ["speech"]}},
            {"id": "openai/gpt-x:free", "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]}}
        ]});
        assert_eq!(
            filter_models(&catalog, "input_modalities", "video"),
            vec!["google/gemma-4-31b-it:free"]
        );
        assert_eq!(
            filter_models(&catalog, "output_modalities", "speech"),
            vec!["fish-audio/s3-pro:free"]
        );
    }

    #[test]
    fn defaults_are_in_free_lists() {
        assert!(FREE_VIDEO_MODELS.contains(&DEFAULT_VIDEO_MODEL));
        assert!(FREE_TTS_MODELS.contains(&DEFAULT_TTS_MODEL));
    }
}

fn probe_duration(path: &Path) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn probe_has_audio(path: &Path) -> bool {
    Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}
