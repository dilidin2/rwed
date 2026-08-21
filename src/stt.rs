//! whisper.cpp via whisper-rs: model loading (Vulkan dGPU with automatic
//! CPU fallback) + transcription with the anti-hallucination knobs.
//!
//! whisper.cpp logs (device selection, backend init) are routed through
//! the `log` crate (feature `log_backend`) into a small ring buffer so
//! `rwed doctor` can report which GPU was actually chosen.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{anyhow, Result};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperError,
};

/// Map the config's `device` setting to whisper params.
/// `auto` tries GPU first and lets the caller fall back on error.
pub struct DeviceChoice {
    pub use_gpu: bool,
    pub gpu_device: i32,
}

pub fn device_choice(device: &str, gpu_device: i32) -> DeviceChoice {
    match device {
        "cpu" => DeviceChoice {
            use_gpu: false,
            gpu_device: 0,
        },
        _ => DeviceChoice {
            use_gpu: true,
            gpu_device,
        },
    }
}

#[allow(dead_code)] // fields kept for future diagnostics (status, doctor)
pub struct Model {
    ctx: WhisperContext,
    pub path: String,
    pub use_gpu: bool,
    pub gpu_device: i32,
}

pub struct TranscribeOpts<'a> {
    pub language: &'a str, // "en" or "auto"
    pub initial_prompt: &'a str,
    pub suppress_blank: bool,
    pub suppress_nst: bool,
}

impl Model {
    pub fn load(
        path: &str,
        use_gpu: bool,
        gpu_device: i32,
    ) -> Result<Self, WhisperError> {
        let mut params = WhisperContextParameters::default();
        params.use_gpu = use_gpu;
        params.gpu_device = gpu_device;
        let ctx = WhisperContext::new_with_params(path, params)?;
        Ok(Self {
            ctx,
            path: path.to_string(),
            use_gpu,
            gpu_device,
        })
    }

    #[allow(dead_code)]
    fn path_ref(&self) -> &str {
        &self.path
    }

    /// Transcribe 16 kHz mono f32 audio. Returns the raw joined text
    /// (hallucination filtering is the caller's job — `rwed test` wants
    /// to see both stages).
    pub fn transcribe(&self, audio: &[f32], opts: &TranscribeOpts<'_>) -> Result<String> {
        let mut state = self.ctx.create_state()?;

        let mut full = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        full.set_no_timestamps(true);
        full.set_print_progress(false);
        full.set_suppress_blank(opts.suppress_blank);
        full.set_suppress_nst(opts.suppress_nst);
        if opts.language.is_empty() || opts.language == "auto" {
            full.set_language(None); // auto-detect
        } else {
            full.set_language(Some(opts.language));
        }
        if !opts.initial_prompt.is_empty() {
            full.set_initial_prompt(opts.initial_prompt);
        }

        let t0 = Instant::now();
        state
            .full(full, audio)
            .map_err(|e| anyhow!("whisper full(): {e}"))?;
        let elapsed = t0.elapsed();

        let n = state.full_n_segments();
        let mut text = String::new();
        for i in 0..n.max(0) {
            if let Some(seg) = state.get_segment(i) {
                if let Ok(s) = seg.to_str_lossy() {
                    text.push_str(s.trim());
                    text.push(' ');
                }
            }
        }
        let text = text.trim().to_string();
        log::info!(
            "transcribed {} samples ({:.1}s) in {elapsed:?}",
            audio.len(),
            audio.len() as f32 / 16000.0
        );
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// whisper.cpp log capture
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
    // Route whisper.cpp/ggml logs into the `log` crate.
    whisper_rs::install_logging_hooks();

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
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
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

/// Compact summary of which backend whisper.cpp actually loaded (from
/// the captured logs): e.g. "ggml_vulkan: device count: 2" + driver line.
pub fn backend_summary() -> String {
    let logs = recent_logs();
    // The decisive line is the backend selection: "using Vulkan0 backend"
    // (or "using CPU backend"). Show that one, not the whole init log.
    let using: Vec<String> = logs
        .iter()
        .filter(|l| l.contains("using") && l.contains("backend"))
        .map(|l| l.clone())
        .collect();
    if let Some(line) = using.into_iter().next_back() {
        return line;
    }
    // Fallback: no selection line captured — report what we do have.
    let mut summary: Vec<String> = logs
        .iter()
        .filter(|l| l.contains("Vulkan") || l.contains("ggml_cpu") || l.contains("CPU"))
        .map(|l| l.clone())
        .collect();
    summary.dedup();
    if summary.is_empty() {
        "no backend log lines captured".to_string()
    } else {
        summary.join(" | ")
    }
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

    fn list() -> Vec<String> {
        crate::config::hallucination_list(&crate::config::Config::default())
    }

    #[test]
    fn drops_known_hallucinations_and_keeps_speech() {
        let list = list();
        // exact match (punctuation-insensitive)
        assert!(filter_hallucinations("Thank you for watching.", &list).is_none());
        assert!(filter_hallucinations("wow", &list).is_none());
        // '!' containment entry
        assert!(filter_hallucinations("[BLANK_AUDIO]", &list).is_none());
        // empty / non-verbatim
        assert!(filter_hallucinations("", &list).is_none());
        assert!(filter_hallucinations("   ", &list).is_none());
        // real speech survives
        assert!(filter_hallucinations("hello world, this is a test", &list).is_some());
    }

    #[test]
    fn normalize_strips_punctuation_and_case() {
        assert_eq!(normalize("Hello, world!"), "hello world");
    }
}
