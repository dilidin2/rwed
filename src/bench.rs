//! `rwed bench`: measure model load time and inference time on a fixed
//! synthetic clip (10 s: sine sweep + silence). Content is irrelevant;
//! we time the pipeline, not the accuracy.
//!
//! The sherpa-onnx engine runs on the CPU, so there is a single device
//! row; the backend line and the RTF make the cost visible.

use std::time::Instant;

use anyhow::{anyhow, Result};

use crate::config::Config;
use crate::model;
use crate::stt;

const CLIP_SECONDS: usize = 10;

fn synthetic_clip() -> Vec<f32> {
    // 10 s, 16 kHz mono: a 440 Hz sine in the first half, silence after.
    // Deterministic, no microphone, no model knowledge required.
    let n = CLIP_SECONDS * 16000;
    (0..n)
        .map(|i| {
            if i < n / 2 {
                (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16000.0).sin() * 0.3
            } else {
                0.0
            }
        })
        .collect()
}

pub fn run_bench() -> Result<()> {
    stt::install_log_capture();

    let cfg = Config::load()?;
    stt::log_cpu_only_note(&cfg.device);
    let path = model::model_path(&cfg.model);
    if !std::path::Path::new(&path).exists() {
        return Err(anyhow!(
            "model '{}' not found at {path} — run: rwed model download {}",
            cfg.model,
            cfg.model
        ));
    }

    let clip = synthetic_clip();
    println!(
        "rwed bench — model: {path}  clip: {CLIP_SECONDS}s synthetic 16 kHz mono  engine: cpu\n"
    );

    let t0 = Instant::now();
    let model = stt::Model::load(&path).map_err(|e| anyhow!("{e}"))?;
    let load_ms = t0.elapsed().as_secs_f32() * 1000.0;

    stt::set_verbose(true);
    let t1 = Instant::now();
    let text = model
        .transcribe(&clip, &stt::TranscribeOpts { language: "" })
        .map_err(|e| anyhow!("{e}"))?;
    let infer_ms = t1.elapsed().as_secs_f32() * 1000.0;
    stt::set_verbose(false);

    let rtf = infer_ms / 1000.0 / CLIP_SECONDS as f32;
    println!(
        "  {:14} ok    load {load_ms:8.0} ms   infer {infer_ms:8.0} ms   RTF {rtf:.3}   backend: {}",
        "cpu",
        stt::backend_summary()
    );
    if !text.is_empty() {
        log::info!("synthetic clip transcript: {text:?}");
    }

    println!(
        "\nengine is CPU-only (sherpa-onnx / ONNX Runtime): the device and \
         gpu_device keys in rwed.toml are ignored."
    );
    Ok(())
}
