//! Microphone capture via cpal (PipeWire backend: shared source, so the mic
//! stays capturable even while OBS/browser/etc. hold it), resampled to
//! 16 kHz mono f32 — exactly what whisper.cpp wants.
//!
//! We record at the device's *native* rate/channels (guaranteed
//! supported) and resample in the stream callback, so a 44.1/48 kHz
//! device never breaks us.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};

use crate::vad::SAMPLE_RATE;

/// Linear-interpolation resampler with O(1) state (a queue that keeps at
/// most a couple of samples between chunks).
pub struct Resampler {
    step: f64, // input samples per output sample
    queue: Vec<f32>,
    p: f64, // interpolation position inside `queue`
}

impl Resampler {
    pub fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            step: src_rate as f64 / dst_rate as f64,
            queue: Vec::new(),
            p: 0.0,
        }
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        self.queue.extend_from_slice(input);
        let mut out = Vec::with_capacity(self.queue.len() / self.step.max(1.0) as usize + 2);
        while self.p + 1.0 < self.queue.len() as f64 {
            let i0 = self.p as usize;
            let frac = (self.p - i0 as f64) as f32;
            out.push(self.queue[i0] * (1.0 - frac) + self.queue[i0 + 1] * frac);
            self.p += self.step;
        }
        // Drop consumed samples, but never past the end of the queue. With
        // step > 1 the read position can overshoot the tail once the loop
        // stops (e.g. p = 243.0 with a 242-sample queue); an unbounded
        // drain(..p) used to panic right there ("range end index 243 out of
        // range for slice of length 242").
        let drop = (self.p as usize).min(self.queue.len());
        if drop > 0 {
            self.queue.drain(..drop);
            self.p -= drop as f64;
        }
        out
    }
}

pub struct Recorder {
    #[allow(dead_code)] // held for its lifetime: dropping it kills the stream
    stream: cpal::Stream,
    pub device_name: String,
    pub native_rate: u32,
    pub native_channels: u16,
    /// Captured 16 kHz mono samples, appended by the stream thread.
    pub buf: Arc<Mutex<Vec<f32>>>,
    pub count: Arc<AtomicUsize>,
}

pub struct RecorderOptions {
    pub on_error: Arc<Mutex<Option<String>>>,
    /// Substring match on device name (config `input_device`); None = default.
    pub device: Option<String>,
}

/// Select the input device: explicit substring match if configured, else the
/// system default. On this box the ALSA "default" can point at a dead dsnoop
/// slave while real mics (fifine, C1-2, ...) sit on other cards — an explicit
/// name is the robust choice.
fn pick_input_device(host: &cpal::Host, wanted: Option<&str>) -> Result<cpal::Device> {
    let wanted = match wanted {
        Some(w) if !w.trim().is_empty() => w.trim().to_lowercase(),
        _ => {
            return host.default_input_device().context(
                "no default input device (is a microphone connected and PipeWire running?)",
            );
        }
    };
    let devices: Vec<(String, cpal::Device)> = host
        .input_devices()
        .context("enumerating input devices")?
        .filter_map(|d| d.description().ok().map(|desc| (desc.name().to_string(), d)))
        .collect();
    match devices.into_iter().find(|(name, _)| name.to_lowercase().contains(&wanted)) {
        Some((_, dev)) => Ok(dev),
        None => {
            let avail: Vec<String> = host
                .input_devices()
                .map(|devs| {
                    devs
                        .filter_map(|d| d.description().ok().map(|desc| desc.name().to_string()))
                        .collect()
                })
                .unwrap_or_default();
            Err(anyhow!(
                "no input device matching '{wanted}' — available: {avail:?}"
            ))
        }
    }
}

/// Probe the input device (per config) and report it, without recording.
/// Used by `rwed doctor`.
pub fn audio_probe(wanted: Option<&str>) -> Result<String> {
    let host = cpal::default_host();
    let device = pick_input_device(&host, wanted)?;
    let name = device.description()?.name().to_string();
    let cfg = device.default_input_config()?;
    Ok(format!(
        "{} @ {}Hz x{}ch",
        name,
        cfg.sample_rate(),
        cfg.channels()
    ))
}

/// Build the input stream with sample type `T`, mixing down to mono and
/// resampling to 16 kHz in the callback.
fn build_stream<T>(
    device: &cpal::Device,
    cfg: StreamConfig,
    buf: &Arc<Mutex<Vec<f32>>>,
    count: &Arc<AtomicUsize>,
    err_box: &Arc<Mutex<Option<String>>>,
    res: &Arc<Mutex<Resampler>>,
    channels: u16,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + Send + 'static,
    f32: cpal::FromSample<T>,
{
    let rbuf = Arc::clone(buf);
    let rcount = Arc::clone(count);
    let data_err_box = Arc::clone(err_box);
    let err_cb_box = Arc::clone(err_box);
    let res = Arc::clone(res);

    device
        .build_input_stream::<T, _, _>(
            cfg,
            move |data: &[T], _cs| {
                // The body is panic-captured: an in-callback panic must not
                // kill the capture thread (the session would hang forever
                // with no error); it is routed to err_box so the session
                // bails cleanly.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // Convert to f32 and mix down to mono.
                    let mono: Vec<f32> = if channels >= 2 {
                        data.chunks(channels as usize)
                            .map(|c| {
                                c.iter()
                                    .map(|&s| s.to_sample::<f32>())
                                    .sum::<f32>()
                                    / channels as f32
                            })
                            .collect()
                    } else {
                        data.iter().map(|&s| s.to_sample::<f32>()).collect()
                    };
                    let out = res.lock().unwrap().process(&mono);
                    rbuf.lock().unwrap().extend_from_slice(&out);
                    rcount.fetch_add(out.len(), Ordering::Relaxed);
                }));
                if let Err(payload) = result {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_string());
                    let mut guard = data_err_box.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(format!("capture callback panicked: {msg}"));
                    }
                }
            },
            move |err| {
                *err_cb_box.lock().unwrap() = Some(format!("input stream error: {err}"));
            },
            None,
        )
        .with_context(|| format!("building {} input stream", std::any::type_name::<T>()))
}

pub fn open(opts: RecorderOptions) -> Result<Recorder> {
    let host = cpal::default_host();
    let device = pick_input_device(&host, opts.device.as_deref())?;
    let device_name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "unknown device".into());

    let supported = device.default_input_config()?;
    let native_rate = supported.sample_rate();
    let native_channels = supported.channels();

    let cfg = StreamConfig {
        channels: native_channels,
        sample_rate: native_rate,
        buffer_size: BufferSize::Default,
    };

    let buf = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::new(AtomicUsize::new(0));
    let err_box = opts.on_error;
    let res = Arc::new(Mutex::new(Resampler::new(native_rate, SAMPLE_RATE)));

    // Many ALSA devices (USB mics among them) only expose S16, not f32.
    // Try f32 first, then fall back to i16 — the callback converts either
    // way via cpal's FromSample.
    let stream = build_stream::<f32>(
        &device, cfg.clone(), &buf, &count, &err_box, &res, native_channels,
    )
    .or_else(|e_f32| {
        build_stream::<i16>(&device, cfg, &buf, &count, &err_box, &res, native_channels)
            .map_err(|e_i16| {
                e_i16.context(format!("(f32 attempt failed first: {e_f32:#})"))
            })
    })
    .with_context(|| format!("building input stream ({device_name})"))?;
    stream
        .play()
        .context("starting input stream (PipeWire/Pulse error?)")?;

    Ok(Recorder {
        stream,
        device_name,
        native_rate,
        native_channels,
        buf,
        count,
    })
}

#[cfg(test)]
mod tests {
    use super::Resampler;

    #[test]
    fn constant_input_is_constant_output() {
        let mut r = Resampler::new(48000, 16000);
        let out = r.process(&vec![0.5f32; 960]);
        assert!(!out.is_empty());
        for &s in &out {
            assert!((s - 0.5).abs() < 1e-6);
        }
    }

    #[test]
    fn drain_never_overshoots_the_queue() {
        // step = 3 (48k -> 16k). Feeding 100-sample chunks makes the read
        // position overshoot the queue tail on the second chunk (p = 102
        // with a 101-sample queue); the old unbounded drain(..p) panicked
        // exactly here. Must simply keep producing ~input/step samples.
        let mut r = Resampler::new(48000, 16000);
        let mut total = 0usize;
        for _ in 0..100 {
            total += r.process(&vec![0.25f32; 100]).len();
        }
        let expected = 10000 / 3; // 3333
        assert!(
            (total as i64 - expected as i64).abs() <= 50,
            "got {total} outputs, expected ~{expected}"
        );
    }

    #[test]
    fn rate_ratio_is_respected() {
        let mut r = Resampler::new(48000, 16000);
        let input: Vec<f32> = (0..48000).map(|i| (i as f32 / 100.0).sin()).collect();
        let out = r.process(&input);
        assert!((out.len() as i64 - 16000).abs() <= 2);
    }
}
