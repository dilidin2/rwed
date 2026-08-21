//! `rwed test` (SPEC §10.5): pipeline test without the microphone.
//!
//! No argument:  5 s of silence through the real pipeline
//!   (model load → transcribe → hallucination filter). A well-configured
//!   setup should end with "silence discarded" — that proves the
//!   anti-hallucination guard works end-to-end.
//!
//! With an audio file (wav/mp3/m4a/ogg — anything ffmpeg reads):
//!   real audio, RTF measured, raw + filtered transcript printed.
//!
//! `--raw` skips the hallucination filter (to see what Whisper actually
//! said); `--device cpu|vulkan` overrides the config for this run.

use std::process::Stdio;
use std::time::Instant;

use anyhow::{anyhow, Result};

use crate::config::Config;
use crate::model;
use crate::stt;

pub fn run_test(input: Option<&str>, raw: bool) -> Result<()> {
    stt::install_log_capture();
    stt::set_verbose(true);

    let cfg = Config::load()?;
    let path = model::model_path(&cfg.model);
    if !std::path::Path::new(&path).exists() {
        return Err(anyhow!(
            "model '{}' not found at {path} — run: rwed model download {}",
            cfg.model,
            cfg.model
        ));
    }

    // Device: config `device`, overridable via the global --device flag
    // (applied to cfg by Config::load through RWED_DEVICE).
    let (use_gpu, gpu_device) = match cfg.device.as_str() {
        "cpu" => (false, 0),
        _ => (true, cfg.gpu_device),
    };

    // --- get the clip -------------------------------------------------------
    let (clip, source) = match input {
        Some(file) => (load_audio(file)?, file.to_string()),
        None => {
            println!("no input file — testing with 5 s of pure silence");
            (vec![0.0f32; 5 * 16000], "5 s silence".into())
        }
    };
    let clip_s = clip.len() as f32 / 16000.0;

    // --- load + transcribe ----------------------------------------------------
    let t0 = Instant::now();
    let model = stt::Model::load(&path, use_gpu, gpu_device)
        .map_err(|e| anyhow!("model load: {e}"))?;
    let load_ms = t0.elapsed().as_secs_f32() * 1000.0;

    let t1 = Instant::now();
    let raw_text = model
        .transcribe(
            &clip,
            &stt::TranscribeOpts {
                language: &cfg.language,
                initial_prompt: &cfg.initial_prompt,
                suppress_blank: true,
                suppress_nst: true,
            },
        )
        .map_err(|e| anyhow!("transcribe: {e}"))?;
    let infer_ms = t1.elapsed().as_secs_f32() * 1000.0;
    let rtf = infer_ms / 1000.0 / clip_s.max(0.001);

    // --- report -----------------------------------------------------------------
    println!("\n=== rwed test ===");
    println!("model      : {path}");
    println!("device     : {}", if use_gpu { format!("vulkan[{gpu_device}]") } else { "cpu".into() });
    println!("backend    : {}", stt::backend_summary());
    println!("source     : {source}");
    println!("clip       : {clip_s:.2}s");
    println!("load       : {load_ms:.0} ms");
    println!("infer      : {infer_ms:.0} ms   RTF {rtf:.3} ({:.1}x realtime)", 1.0 / rtf.max(0.001));
    println!("raw        : {raw_text:?}");

    if raw {
        return Ok(());
    }

    let blacklist = crate::config::hallucination_list(&cfg);
    let filtered = match stt::filter_hallucinations(&raw_text, &blacklist) {
        Some(t) => {
            println!("filtered   : {t:?}  → would inject this text");
            Some(t)
        }
        None => {
            println!("filtered   : (discarded as silence hallucination) ✓ guard works");
            None
        }
    };

    // LLM refine pass (if enabled in config): exercises the real endpoint
    // so `rwed test file.wav` shows exactly what would be injected.
    if let Some(t) = filtered {
        if cfg.llm.is_enabled() {
            let t0 = Instant::now();
            match crate::llm::refine(&cfg.llm, &t) {
                Some(out) => println!(
                    "refined    : {out:?}  ({:.0} ms) → would inject this text",
                    t0.elapsed().as_secs_f32() * 1000.0
                ),
                None => println!("refined    : (endpoint failed — would inject the raw filtered text)"),
            }
        } else {
            println!("refined    : disabled (llm.enabled in rwed.toml)");
        }
    }
    Ok(())
}

/// Load an audio file as 16 kHz mono f32 via ffmpeg (already on this box).
fn load_audio(file: &str) -> Result<Vec<f32>> {
    let out = std::process::Command::new("ffmpeg")
        .args([
            "-v", "error",
            "-i", file,
            "-f", "f32le",
            "-acodec", "pcm_f32le",
            "-ar", "16000",
            "-ac", "1",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| anyhow!("running ffmpeg: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("ffmpeg failed on {file}:\n{msg}"));
    }
    Ok(out.stdout.chunks_exact(4).map(|c| f32::from_le_bytes([
        c[0], c[1], c[2], c[3],
    ])).collect())
}
