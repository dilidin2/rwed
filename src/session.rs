//! The recording session process (forked by `rwed`).
//!
//! Lifecycle (SPEC §3.4, §9):
//!   open mic ─► write $XDG_RUNTIME_DIR/rwed/active ─► VAD loop
//!   commit (SIGUSR1 / N s silence / hard cap)
//!       └► trim ─► transcribe (model loaded lazily here)
//!       └► hallucination filter ─► inject ─► notify ─► cleanup
//!   cancel (SIGTERM / SIGINT) ─► cleanup ─► exit
//!
//! The `active` file is written only after the microphone has actually
//! opened, so the indicator never lies. All exit paths remove it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::audio::{self, Recorder};
use crate::config::Config;
use crate::notify;
use crate::paths;
use crate::stt;
use crate::vad::{self, EnergyVad, VadEvent};
static REQUESTED_COMMIT: AtomicBool = AtomicBool::new(false);
static REQUESTED_CANCEL: AtomicBool = AtomicBool::new(false);

fn install_signal_handlers() {
    use signal_hook::consts::signal::{SIGINT, SIGTERM, SIGUSR1};
    unsafe {
        let _ = signal_hook::low_level::register(SIGUSR1, || {
            REQUESTED_COMMIT.store(true, Ordering::SeqCst);
        });
        let _ = signal_hook::low_level::register(SIGTERM, || {
            REQUESTED_CANCEL.store(true, Ordering::SeqCst);
        });
        let _ = signal_hook::low_level::register(SIGINT, || {
            REQUESTED_CANCEL.store(true, Ordering::SeqCst);
        });
    }
}

/// Short label of the configured compute device for the status line.
fn device_label(cfg: &Config) -> String {
    if cfg.device == "cpu" {
        "cpu".into()
    } else {
        format!("vulkan[{}]", cfg.gpu_device)
    }
}

/// Write the waybar/status state file. Called only after the microphone has
/// actually opened (the indicator is a promise, SPEC §8). Content is JSON so
/// `rwed status` can report model/device/elapsed (SPEC §7).
fn write_active(cfg: &Config) -> std::io::Result<()> {
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let payload = serde_json::json!({
        "pid": std::process::id(),
        "model": cfg.model,
        "device": device_label(cfg),
        "started": started,
    });
    std::fs::write(paths::active_file(), payload.to_string())
}

fn cleanup_active() {
    let _ = std::fs::remove_file(paths::active_file());
}

enum LoopExit {
    /// Commit with the VAD's trim range (None if it never armed).
    Commit { trimmed: Option<(u64, u64)> },
    Cancel,
    /// The capture stream stopped delivering data (dead thread, ALSA hang).
    StreamDead,
}

/// Run the session (the forked child). Never returns.
pub fn run() -> ! {
    install_signal_handlers();
    // The log sink and --verbose state are inherited from the invoking
    // process (fork); do not clobber them here.
    stt::install_log_capture();

    // Child re-establishes lockfile bookkeeping (pid inside the lockfile).
    if let Err(e) = crate::toggle::session_child_setup() {
        eprintln!("rwed session: pid file: {e}");
    }

    // Persistent session log (fresh per session): silent discards and
    // injection outcomes stay diagnosable after the process exits.
    if std::fs::File::create(crate::paths::session_log()).is_ok() {
        stt::set_session_log(Some(crate::paths::session_log()));
    }

    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            notify::notify("rwed", &format!("config error: {e}"));
            exit_now(1)
        }
    };

    let err_box: std::sync::Arc<std::sync::Mutex<Option<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let recorder = match audio::open(audio::RecorderOptions {
        on_error: std::sync::Arc::clone(&err_box),
        device: cfg.input_device.clone(),
    }) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("rwed: {e:#}");
            notify::notify(
                "rwed",
                &format!("mic failed: {e:#}\n(need a working PipeWire/Pulse source?)"),
            );
            exit_now(1)
        }
    };
    log::info!(
        "recording on {} @ {}Hz x{}ch",
        recorder.device_name,
        recorder.native_rate,
        recorder.native_channels
    );

    // Indicator: only now, with a live mic.
    if let Err(e) = write_active(&cfg) {
        log::warn!("cannot write active file: {e}");
    }

    let mut vad = EnergyVad::new(
        cfg.vad_speech_margin_db,
        cfg.vad_silence_margin_db,
        cfg.vad_arm_frames,
        cfg.silence_commit_s,
    );
    let frame_dt = 30.0 / 1000.0;
    let hard_cap_s = cfg.max_record_s;

    let mut frame = vec![0.0f32; vad::FRAME_SAMPLES];
    let start = Instant::now();
    // Watchdog state: a live stream delivers data continuously (silence is
    // data too), so "no samples for 2 s" means the capture thread is dead.
    let mut last_data = start;
    // Cursor into the capture buffer. The buffer itself is append-only for
    // the whole session: run_commit indexes it with the VAD's *absolute*
    // offsets (counted from session start), so draining it here used to
    // leave only residual samples at commit time and clamped every real
    // trim range to "empty" (silent discard, no whisper call at all).
    let mut read_pos: usize = 0;

    let exit: LoopExit = loop {
        // Consume all available 30 ms chunks. The stream thread only ever
        // appends, so each chunk is copied out in a single lock scope.
        let commit_end: Option<u64> = loop {
            let take = match read_next_frame(&recorder.buf, &mut read_pos, &mut frame) {
                Some(n) => n,
                None => break None,
            };
            last_data = Instant::now();
            let ev = vad.process(&frame[..take], frame_dt);
            if let VadEvent::Commit = ev {
                let end = recorder.count.load(Ordering::Relaxed) as u64;
                break Some(end);
            }
        };
        if let Some(end) = commit_end {
            break LoopExit::Commit {
                trimmed: vad.trim_range(end),
            };
        }

        if REQUESTED_CANCEL.load(Ordering::SeqCst) {
            break LoopExit::Cancel;
        }
        if REQUESTED_COMMIT.load(Ordering::SeqCst) {
            let end = recorder.count.load(Ordering::Relaxed) as u64;
            break LoopExit::Commit {
                trimmed: vad.trim_range(end),
            };
        }
        // Hard cap (SPEC §3.2/§8): ends the session even when the VAD never
        // armed (prevents a runaway silent session if the noise floor
        // misbehaves).
        if start.elapsed().as_secs_f32() >= hard_cap_s {
            let end = recorder.count.load(Ordering::Relaxed) as u64;
            break LoopExit::Commit {
                trimmed: vad.trim_range(end),
            };
        }
        if let Some(e) = err_box.lock().unwrap().take() {
            eprintln!("rwed: input stream error: {e}");
            notify::notify("rwed", &format!("mic error: {e} — session ended"));
            break LoopExit::Cancel;
        }
        // Dead-stream watchdog: bail instead of waiting out the hard cap.
        if start.elapsed() > Duration::from_secs(2)
            && last_data.elapsed() > Duration::from_secs(2)
        {
            eprintln!("rwed: no audio from the microphone for 2 s — capture stream is dead; aborting");
            break LoopExit::StreamDead;
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    cleanup_active();

    match exit {
        LoopExit::Commit { trimmed } => {
            run_commit(&cfg, &recorder, trimmed);
            exit_now(0)
        }
        LoopExit::Cancel => {
            notify::notify("rwed", "recording discarded");
            exit_now(0)
        }
        LoopExit::StreamDead => {
            notify::notify("rwed", "capture stream died — session aborted");
            exit_now(1)
        }
    }
}

/// Copy up to `frame.len()` samples from the capture buffer starting at
/// `*read_pos`, advancing the cursor. The buffer is never modified: it must
/// stay intact for the whole session so `run_commit` can index it with the
/// VAD's absolute sample offsets (buffer grows to at most `max_record_s`:
/// 16 kHz x f32 x 60 s ≈ 3.8 MB, negligible).
fn read_next_frame(buf: &Mutex<Vec<f32>>, read_pos: &mut usize, frame: &mut Vec<f32>) -> Option<usize> {
    let chunk = {
        let guard = buf.lock().unwrap();
        let start = *read_pos;
        if guard.len() <= start {
            return None;
        }
        let take = (guard.len() - start).min(frame.len());
        guard[start..start + take].to_vec()
    };
    *read_pos += chunk.len();
    frame[..chunk.len()].copy_from_slice(&chunk);
    Some(chunk.len())
}

/// Commit path: trim, transcribe, filter, inject, notify.
fn run_commit(cfg: &Config, recorder: &Recorder, trimmed: Option<(u64, u64)>) {
    let buf: Vec<f32> = recorder.buf.lock().unwrap().clone();
    let end = buf.len() as u64;

    let (start_idx, end_idx) = match trimmed {
        Some((s, e)) => (s.min(end) as usize, e.min(end) as usize),
        None => {
            // SPEC §8: no-speech ends *silently* (log line only) — this is
            // the normal "I changed my mind" path.
            log::info!("commit with no armed speech; discarding silently");
            return;
        }
    };
    if end_idx <= start_idx {
        log::info!("empty trim range; discarding silently");
        return;
    }
    let clip: Vec<f32> = buf[start_idx..end_idx].to_vec();
    let clip_s = clip.len() as f32 / 16000.0;
    log::info!(
        "committing {:.2}s clip (trimmed from {:.2}s)",
        clip_s,
        end as f32 / 16000.0
    );

    // Model: lazy-loaded at commit so *recording* start stays < 50 ms.
    let model = match load_model_with_fallback(cfg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("rwed: model load failed: {e:#}");
            notify::notify("rwed", &format!("model failed to load:\n{e:#}\nrun: rwed doctor"));
            return;
        }
    };

    let opts = stt::TranscribeOpts {
        language: &cfg.language,
        initial_prompt: &cfg.initial_prompt,
        suppress_blank: true,
        suppress_nst: true,
    };
    let raw = match model.transcribe(&clip, &opts) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("rwed: transcription failed: {e:#}");
            notify::notify("rwed", &format!("transcription failed: {e:#}"));
            return;
        }
    };
    log::info!("raw transcript: {raw:?}");

    let blacklist = crate::config::hallucination_list(cfg);
    let final_text = match stt::filter_hallucinations(&raw, &blacklist) {
        Some(t) => t,
        None => {
            // SPEC §8: hallucinated transcript is discarded the same way as
            // no-speech — nothing pasted, no notification.
            log::info!("hallucination filter dropped: {raw:?} — discarding silently");
            return;
        }
    };

    // Optional LLM refine pass (OpenAI-compatible endpoint, config [llm]):
    // fixes obvious ASR errors, never rewrites. Best-effort — any failure
    // (down, slow, garbage) pastes the raw transcript instead.
    let final_text = if cfg.llm.is_enabled() {
        match crate::llm::refine(&cfg.llm, &final_text) {
            Some(t) => t,
            None => {
                notify::notify("rwed", "LLM refine unavailable — pasting raw transcript");
                final_text
            }
        }
    } else {
        final_text
    };

    let outcome = crate::inject::inject(
        &final_text,
        &cfg.paste_mode,
        cfg.clipboard_restore,
        &cfg.terminal_classes,
    );
    log::info!("injected: {outcome:?}");
    notify::notify("rwed", &format!("injected: {final_text}"));
}

/// Load the configured model; on GPU failure fall back to CPU with a
/// notification (SPEC §6.3: automatic fallback).
fn load_model_with_fallback(cfg: &Config) -> anyhow::Result<stt::Model> {
    use crate::stt::device_choice;
    let path = crate::model::model_path(&cfg.model);
    if !std::path::Path::new(&path).exists() {
        anyhow::bail!(
            "model '{}' not found at {path}\nrun: rwed model download {}",
            cfg.model,
            cfg.model
        );
    }
    let choice = device_choice(&cfg.device, cfg.gpu_device);
    if !choice.use_gpu {
        return stt::Model::load(&path, false, choice.gpu_device)
            .map_err(|e| anyhow::anyhow!("model load (cpu): {e}"));
    }
    match stt::Model::load(&path, true, choice.gpu_device) {
        Ok(m) => {
            log::info!(
                "model loaded (Vulkan, gpu_device={}) {}",
                choice.gpu_device,
                path
            );
            Ok(m)
        }
        Err(e) => {
            log::warn!("Vulkan model load failed ({e}); falling back to CPU");
            notify::notify("rwed", "Vulkan unavailable — using CPU (slow)");
            stt::Model::load(&path, false, choice.gpu_device)
                .map_err(|e| anyhow::anyhow!("model load (cpu): {e}"))
        }
    }
}

fn exit_now(code: i32) -> ! {
    cleanup_active();
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::read_next_frame;
    use crate::vad::FRAME_SAMPLES;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Regression test for the drained-buffer bug: the VAD loop must read
    /// through a cursor and never truncate `recorder.buf`. If the buffer
    /// shrank while the VAD's absolute offsets kept growing, run_commit
    /// would index a nearly-empty buffer and every real utterance would
    /// land on the silent "empty trim range" path.
    #[test]
    fn read_next_frame_never_drains_the_capture_buffer() {
        const TOTAL: usize = 10_000; // ~0.625 s @ 16 kHz
        let buf = Mutex::new((0..TOTAL).map(|i| i as f32).collect::<Vec<f32>>());
        let mut read_pos = 0usize;
        let mut frame = vec![0.0f32; FRAME_SAMPLES];
        let mut read = 0usize;
        loop {
            // The buffer must be intact after *every* read, not just at the end.
            assert_eq!(buf.lock().unwrap().len(), TOTAL, "buffer was drained mid-read");
            match read_next_frame(&buf, &mut read_pos, &mut frame) {
                Some(take) => {
                    assert!(take > 0 && take <= FRAME_SAMPLES);
                    // Data must be contiguous with the cursor: frame k starts
                    // exactly where the previous frame ended.
                    for k in 0..take {
                        assert_eq!(frame[k], (read + k) as f32, "non-contiguous sample at {k}");
                    }
                    assert_eq!(read_pos, read + take, "cursor must advance by exactly what was read");
                    read += take;
                }
                None => {
                    assert_eq!(read, TOTAL, "cursor exhausted early");
                    assert_eq!(buf.lock().unwrap().len(), TOTAL, "buffer must survive a full read-through");
                    break;
                }
            }
        }
        // Exhausted cursor keeps returning None.
        assert!(read_next_frame(&buf, &mut read_pos, &mut frame).is_none());
    }

    /// The writer thread only ever appends (like the cpal stream callback)
    /// while the cursor reads concurrently: no sample lost, no sample
    /// duplicated, buffer never shrinks.
    #[test]
    fn read_next_frame_tracks_concurrent_appends() {
        const TOTAL: usize = FRAME_SAMPLES * 210; // 100_800, whole chunks
        let buf = Arc::new(Mutex::new(Vec::<f32>::new()));
        let writer = {
            let b = Arc::clone(&buf);
            std::thread::spawn(move || {
                for _ in 0..TOTAL / FRAME_SAMPLES {
                    let mut guard = b.lock().unwrap();
                    let base = guard.len();
                    for j in 0..FRAME_SAMPLES {
                        guard.push((base + j) as f32);
                    }
                }
            })
        };
        let mut read_pos = 0usize;
        let mut frame = vec![0.0f32; FRAME_SAMPLES];
        let mut read = 0usize;
        loop {
            match read_next_frame(&buf, &mut read_pos, &mut frame) {
                Some(take) => {
                    for k in 0..take {
                        assert_eq!(frame[k], (read + k) as f32, "lost or duplicated sample");
                    }
                    read += take;
                    if read >= TOTAL {
                        break;
                    }
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        writer.join().unwrap();
        assert_eq!(buf.lock().unwrap().len(), TOTAL, "appended samples must never be lost");
        assert_eq!(read, TOTAL);
    }
}
