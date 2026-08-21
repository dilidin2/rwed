//! `rwed bench` (M0 spike): prove the GPU is actually used and measure
//! load time + real-time factor.
//!
//! Generates a fixed synthetic clip (10 s: sine sweep + silence — content
//! is irrelevant; we time the pipeline, not the accuracy) and runs it
//! through the model on each candidate device:
//!
//!   cpu, vulkan device 0, vulkan device 1, … (max 5)
//!
//! whisper.cpp prints the backend it picked to stderr; we capture it
//! (via the stt log ring buffer) and report it alongside the timings so
//! the dGPU selection is *visible*, not assumed.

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

#[derive(Debug, Clone, Copy)]
enum Device {
    Cpu,
    Vulkan(i32),
}

impl Device {
    fn label(self) -> String {
        match self {
            Device::Cpu => "cpu".into(),
            Device::Vulkan(i) => format!("vulkan[{i}]"),
        }
    }
    fn use_gpu(self) -> bool {
        matches!(self, Device::Vulkan(_))
    }
    fn index(self) -> i32 {
        match self {
            Device::Cpu => 0,
            Device::Vulkan(i) => i,
        }
    }
}

pub fn run_bench() -> Result<()> {
    stt::install_log_capture();

    let cfg = Config::load()?;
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
        "rwed bench — model: {path}  clip: {CLIP_SECONDS}s synthetic 16 kHz mono\n"
    );

    let candidates: Vec<Device> = std::iter::once(Device::Cpu)
        .chain((0..5).map(Device::Vulkan))
        .collect();

    let mut rows: Vec<(Device, Result<(f32, f32, String)>)> = Vec::new();
    for dev in candidates {
        let t0 = Instant::now();
        match load_and_transcribe(&path, dev, &clip) {
            Ok((load_ms, infer_ms, backend)) => {
                let rtf = infer_ms / 1000.0 / CLIP_SECONDS as f32;
                println!(
                    "  {:14} ok    load {load_ms:8.0} ms   infer {infer_ms:8.0} ms   RTF {rtf:.3}   backend: {backend}",
                    dev.label()
                );
                rows.push((dev, Ok((load_ms, infer_ms, backend))));
            }
            Err(e) => {
                println!(
                    "  {:14} FAIL  ({e})  [{} ms]",
                    dev.label(),
                    t0.elapsed().as_millis()
                );
                rows.push((dev, Err(anyhow!("{e}"))));
            }
        }
    }

    // Summary: pick the fastest working non-CPU device.
    let mut best: Option<(Device, f32)> = None;
    for (dev, res) in &rows {
        if dev.use_gpu() {
            if let Ok((_, infer_ms, _)) = res {
                let rtf = *infer_ms / 1000.0 / CLIP_SECONDS as f32;
                if best.map_or(true, |(_, b)| rtf < b) {
                    best = Some((*dev, rtf));
                }
            }
        }
    }
    println!();
    match best {
        Some((dev, rtf)) => println!(
            "best GPU: {} (RTF {rtf:.3}) → set gpu_device = {} in ~/.config/rwed/rwed.toml",
            dev.label(),
            dev.index()
        ),
        None => {
            println!("no Vulkan device worked — rwed will use CPU (device = \"cpu\").");
            println!("On this machine the 7900 XT usually enumerates as device 1;");
            println!("check the log lines above for which backend whisper.cpp actually picked.")
        }
    }
    Ok(())
}

fn load_and_transcribe(
    path: &str,
    dev: Device,
    clip: &[f32],
) -> Result<(f32, f32, String)> {
    let t0 = Instant::now();
    let model = stt::Model::load(path, dev.use_gpu(), dev.index())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let load_ms = t0.elapsed().as_secs_f32() * 1000.0;

    stt::set_verbose(true);
    let t1 = Instant::now();
    let text = model
        .transcribe(
            clip,
            &stt::TranscribeOpts {
                language: "en",
                initial_prompt: "",
                suppress_blank: true,
                suppress_nst: true,
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let infer_ms = t1.elapsed().as_secs_f32() * 1000.0;
    stt::set_verbose(false);

    let backend = stt::backend_summary();
    if !text.is_empty() {
        log::info!("synthetic clip transcript: {text:?}");
    }
    Ok((load_ms, infer_ms, backend))
}
