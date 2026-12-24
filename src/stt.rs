//! sherpa-onnx (ONNX Runtime) backend: bundle loading (CPU, int8) and
//! transcription of 16 kHz mono f32 audio.
//!
//! The engine is CPU-only by design: sherpa-onnx drives ONNX Runtime on
//! the CPU, so the config `device`/`gpu_device` keys are accepted but
//! ignored (log_cpu_only_note says so once).
//!
//! Log lines from the `log` crate are routed into a small ring buffer so
//! `rwed doctor` and `rwed bench` can report the backend in use.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{anyhow, Result};

/// One transcription request. The language hint is informational only:
/// the parakeet bundle picks the language internally. Empty or "auto"
/// means "let the engine decide".
pub struct TranscribeOpts<'a> {
    pub language: &'a str,
}

/// A loaded parakeet bundle (encoder + decoder + joiner + tokens).
pub struct Model {
    recognizer: sherpa_onnx::OfflineRecognizer,
}

impl Model {
    /// Load the bundle at `path` (a directory holding
    /// encoder/decoder/joiner .int8.onnx files and tokens.txt).
    pub fn load(path: &str) -> Result<Self> {
        use sherpa_onnx::{
            OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig,
        };

        let dir = std::path::Path::new(path);
        const NEEDED: [&str; 4] = [
            "encoder.int8.onnx",
            "decoder.int8.onnx",
            "joiner.int8.onnx",
            "tokens.txt",
        ];
        let missing: Vec<&str> = NEEDED
            .iter()
            .copied()
            .filter(|f| !dir.join(f).exists())
            .collect();
        if !missing.is_empty() {
            return Err(anyhow!(
                "bundle at {path} is missing: {} (run: rwed model download parakeet-v3)",
                missing.join(", ")
            ));
        }

        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8) as i32;

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer = OfflineTransducerModelConfig {
            encoder: Some(dir.join("encoder.int8.onnx").to_string_lossy().into_owned()),
            decoder: Some(dir.join("decoder.int8.onnx").to_string_lossy().into_owned()),
            joiner: Some(dir.join("joiner.int8.onnx").to_string_lossy().into_owned()),
        };
        config.model_config.tokens = Some(dir.join("tokens.txt").to_string_lossy().into_owned());
        config.model_config.provider = Some("cpu".into());
        config.model_config.num_threads = threads;

        let recognizer = OfflineRecognizer::create(&config)
            .ok_or_else(|| anyhow!("sherpa-onnx create failed (bundle unreadable at {path}?)"))?;
        Ok(Self { recognizer })
    }

    /// Transcribe 16 kHz mono f32 audio. Returns the raw joined text
    /// (hallucination filtering is the caller's job: `rwed test` wants
    /// to see both stages).
    pub fn transcribe(&self, audio: &[f32], opts: &TranscribeOpts<'_>) -> Result<String> {
        if !opts.language.is_empty() && opts.language != "auto" {
            log::info!(
                "language hint {:?} ignored: the parakeet bundle detects the language itself",
                opts.language
            );
        }
        let t0 = Instant::now();
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(16_000, audio);
        self.recognizer.decode(&stream);
        let text = stream.get_result().map(|r| r.text).unwrap_or_default();
        let text = text.trim().to_string();
        let elapsed = t0.elapsed();
        log::info!(
            "transcribed {} samples ({:.1}s) in {elapsed:?}",
            audio.len(),
            audio.len() as f32 / 16_000.0
        );
        Ok(text)
    }
}

/// Warn once that the engine ignores the GPU config keys.
pub fn log_cpu_only_note(device: &str) {
    if device != "cpu" {
        static ONCE: AtomicBool = AtomicBool::new(false);
        if !ONCE.swap(true, Ordering::Relaxed) {
            log::warn!("engine is CPU-only (sherpa-onnx); device/gpu_device ({device}) ignored");
        }
    }
}

// ---------------------------------------------------------------------------
// log capture
// ---------------------------------------------------------------------------

static VERBOSE: AtomicBool = AtomicBool::new(false);
static LOGS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// Persistent per-session log file (set by the session process).
static SESSION_LOG: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
const LOG_KEEP: usize = 200;

pub fn set_verbose(v: bool) {
    VERBOSE.store(v, Ordering::Relaxed);
}

/// Point log lines at a persistent file. The session sets this so silent
/// discards, VAD behaviour and injection results are diagnosable after
/// the process is gone.
pub fn set_session_log(path: Option<std::path::PathBuf>) {
    *SESSION_LOG.lock().unwrap() = path;
}

pub fn recent_logs() -> Vec<String> {
    LOGS.lock().unwrap().iter().cloned().collect()
}

pub fn install_log_capture() {
    struct RwedLog;
    impl log::Log for RwedLog {
        fn enabled(&self, _metadata: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            let line = format!("[{}] {}", record.level(), record.args());
            if VERBOSE.load(Ordering::Relaxed) {
                eprintln!("{line}");
            }
            if let Some(p) = SESSION_LOG.lock().unwrap().as_ref() {
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                {
                    let _ = writeln!(f, "{line}");
                }
            }
            let mut logs = LOGS.lock().unwrap();
            if logs.len() >= LOG_KEEP {
                logs.pop_front();
            }
            logs.push_back(line);
            // flush so panics don't eat it
            let _ = std::io::stderr().flush();
        }
        fn flush(&self) {
            let _ = std::io::stderr().flush();
        }
    }
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = log::set_boxed_logger(Box::new(RwedLog));
        log::set_max_level(log::LevelFilter::Info);
    });
}

/// Compact summary of the backend in use. The sherpa-onnx engine has a
/// single backend (ONNX Runtime on the CPU), so the summary is a fixed
/// line; captured engine log lines win when present.
pub fn backend_summary() -> String {
    let logs = recent_logs();
    if let Some(line) = logs.iter().rev().find(|l| {
        (l.contains("sherpa") || l.contains("onnx"))
            && !l.contains("[WARN]")
            && !l.contains("[ERROR]")
    }) {
        return line.clone();
    }
    "sherpa-onnx (ONNX Runtime, CPU, int8)".to_string()
}

/// Normalize a transcript for blacklist matching: lowercase, strip
/// punctuation/whitespace runs.
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        }
        // punctuation dropped
    }
    out.trim().to_string()
}

/// Returns Some(filtered) when the transcript survives the blacklist,
/// None when it's a known silence hallucination or empty.
pub fn filter_hallucinations(raw: &str, blacklist: &[String]) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm = normalize(trimmed);
    if norm.is_empty() {
        return None;
    }
    for phrase in blacklist {
        let (containment, phrase) = match phrase.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, phrase.as_str()),
        };
        let pnorm = normalize(phrase);
        if pnorm.is_empty() {
            continue;
        }
        if norm == pnorm {
            return None;
        }
        if containment && norm.contains(&pnorm) {
            return None;
        }
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_blacklisted_phrases_and_keeps_speech() {
        let list: Vec<String> = vec!["wow".into(), "!blank audio".into()];
        // exact match (punctuation-insensitive)
        assert!(filter_hallucinations("Wow!", &list).is_none());
        // '!' entry: containment
        assert!(filter_hallucinations("the blank audio continues", &list).is_none());
        // empty / non-verbatim
        assert!(filter_hallucinations("", &list).is_none());
        assert!(filter_hallucinations("   ", &list).is_none());
        // real speech survives
        assert!(filter_hallucinations("hello world, this is a test", &list).is_some());
    }

    #[test]
    fn shipped_blacklist_parses() {
        let list = crate::config::hallucination_list(&crate::config::Config::default());
        assert!(!list.is_empty());
        assert!(list.iter().any(|p| p == "um"));
    }

    #[test]
    fn normalize_strips_punctuation_and_case() {
        assert_eq!(normalize("Hello, world!"), "hello world");
    }
}
