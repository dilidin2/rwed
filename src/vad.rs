//! Energy VAD (M1): 30 ms frames, RMS in dB against an adaptive noise
//! floor (min over a rolling ~6 s window). Zero extra dependencies.
//!
//! Invariants (SPEC §3.2, §9):
//! - a silent clip must never arm the VAD (no transcription call at all);
//! - arming requires `arm_frames` consecutive voiced frames (noise-click
//!   false-start guard);
//! - the clip is trimmed to [first_speech - 300 ms .. end] so Whisper is
//!   never fed pure silence.

use std::collections::VecDeque;

pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE as usize * 30) / 1000; // 480 = 30 ms @ 16 kHz
/// Pre-roll kept before the first voiced frame.
pub const PREROLL_MS: u32 = 300;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VadState {
    /// No speech seen yet this session.
    Idle,
    /// Speech is in progress.
    Armed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VadEvent {
    /// Silence held long enough (or hard cap reached elsewhere): commit.
    Commit,
    /// Silence is ongoing but not yet long enough: keep recording.
    Waiting,
    /// Still not armed; nothing to commit yet.
    None,
}

pub struct EnergyVad {
    /// Recent frame levels (dB), window capped at `window_frames`.
    window: VecDeque<f32>,
    window_frames: usize,
    speech_margin_db: f32,
    silence_margin_db: f32,
    arm_frames: u32,
    voiced_run: u32,
    state: VadState,
    /// Seconds of consecutive silence required to commit (config knob).
    silence_commit_s: f32,
    /// Samples consumed so far (for trimming).
    pub samples_in: u64,
    /// Sample offset where the current voiced run started.
    pub voiced_start: Option<u64>,
    silence_since: Option<f32>, // seconds of consecutive silence
}

impl EnergyVad {
    pub fn new(
        speech_margin_db: f32,
        silence_margin_db: f32,
        arm_frames: u32,
        silence_commit_s: f32,
    ) -> Self {
        Self {
            window: VecDeque::with_capacity(200),
            window_frames: 200, // ~6 s
            speech_margin_db,
            silence_margin_db,
            arm_frames: arm_frames.max(1),
            voiced_run: 0,
            state: VadState::Idle,
            silence_commit_s,
            samples_in: 0,
            voiced_start: None,
            silence_since: None,
        }
    }

    /// Feed one 30 ms frame of 16 kHz mono f32 audio and get the verdict.
    /// `dt` is the frame duration in seconds (1/30).
    ///
    /// Hysteresis per SPEC §3.2: speech = RMS > floor + `speech_margin_db`;
    /// silence = RMS < floor + `silence_margin_db`; the band in between
    /// counts as neither and breaks both the arm run and the consecutive-
    /// silence run. Commit needs `silence_commit_s` of *consecutive*
    /// clearly-silent frames — one mid-band frame resets the clock.
    pub fn process(&mut self, frame: &[f32], dt: f32) -> VadEvent {
        let db = rms_db(frame);
        self.window.push_back(db);
        if self.window.len() > self.window_frames {
            self.window.pop_front();
        }
        let floor = self.window.iter().cloned().fold(f32::INFINITY, f32::min);
        let floor = if floor.is_finite() { floor } else { db };
        self.samples_in += frame.len() as u64;

        let speech = db > floor + self.speech_margin_db;
        let silent = db < floor + self.silence_margin_db;

        match self.state {
            VadState::Idle => {
                if speech {
                    self.voiced_run += 1;
                    if self.voiced_run == 1 {
                        self.voiced_start = Some(self.samples_in - frame.len() as u64);
                    }
                    if self.voiced_run >= self.arm_frames {
                        self.state = VadState::Armed;
                        self.silence_since = None;
                        VadEvent::Waiting
                    } else {
                        VadEvent::None
                    }
                } else {
                    self.voiced_run = 0;
                    self.voiced_start = None;
                    VadEvent::None
                }
            }
            VadState::Armed => {
                if silent {
                    // voiced_start is intentionally NOT reset here: the trim
                    // spans the whole utterance from its first speech frame.
                    let s = self.silence_since.unwrap_or(0.0) + dt;
                    if s >= self.silence_commit_s {
                        return VadEvent::Commit;
                    }
                    self.silence_since = Some(s);
                } else {
                    // speech or hysteresis band: the consecutive-silence run
                    // is broken (SPEC §3.2: "consecutive seconds").
                    self.silence_since = None;
                }
                VadEvent::Waiting
            }
        }
    }

    #[allow(dead_code)] // used by unit tests and future diagnostics
    pub fn state(&self) -> VadState {
        self.state
    }

    /// [first_speech - pre-roll .. end] in samples of the full capture.
    pub fn trim_range(&self, end_samples: u64) -> Option<(u64, u64)> {
        let start = self.voiced_start?;
        let pre = (PREROLL_MS as usize) * SAMPLE_RATE as usize / 1000;
        let start = start.saturating_sub(pre as u64);
        Some((start, end_samples.max(start)))
    }
}

pub fn rms_db(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return f32::MIN;
    }
    let sum: f32 = frame.iter().map(|s| s * s).sum();
    let rms = (sum / frame.len() as f32).sqrt();
    // 20*log10 with a floor so silence maps to a low, finite dB.
    (20.0 * rms.log10()).clamp(-90.0, 90.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vad() -> EnergyVad {
        // Production defaults: 12 dB speech margin, 6 dB silence margin,
        // 3 arm frames, 5 s commit window.
        EnergyVad::new(12.0, 6.0, 3, 5.0)
    }

    const DT: f32 = 1.0 / 30.0;
    const SILENT: [f32; FRAME_SAMPLES] = [0.0; FRAME_SAMPLES]; // -90 dB
    const LOUD: [f32; FRAME_SAMPLES] = [0.5; FRAME_SAMPLES]; // -6 dB
                                                             // Between floor+6 (-84 dB) and floor+12 (-78 dB): rms 1e-4 = -80 dB.
    const MID: [f32; FRAME_SAMPLES] = [0.0001; FRAME_SAMPLES];

    /// SPEC §9 invariant: a silent clip must not even arm the VAD —
    /// no transcription call at all.
    #[test]
    fn silence_never_arms_or_commits() {
        let mut v = vad();
        for _ in 0..30 * 10 {
            // 10 s of digital silence
            assert_ne!(v.process(&SILENT, DT), VadEvent::Commit);
        }
        assert_eq!(v.state(), VadState::Idle);
        assert!(v.trim_range(10 * 16_000 as u64).is_none());
    }

    /// A noise click (isolated loud frames) must not arm (arm_frames guard).
    #[test]
    fn isolated_noise_clicks_do_not_arm() {
        let mut v = vad();
        for _ in 0..30 {
            v.process(&SILENT, DT);
        }
        for _ in 0..20 {
            // 20 clicks, 10 silent frames apart
            assert_eq!(v.process(&LOUD, DT), VadEvent::None);
            for _ in 0..10 {
                v.process(&SILENT, DT);
            }
        }
        assert_eq!(v.state(), VadState::Idle);
    }

    #[test]
    fn arms_on_sustained_speech_and_commits_after_commit_window() {
        let mut v = vad();
        for _ in 0..30 {
            v.process(&SILENT, DT);
        } // warm the floor
        for _ in 0..7 {
            v.process(&LOUD, DT);
        } // 210 ms of speech
        assert_eq!(v.state(), VadState::Armed);

        let mut commit_at: Option<usize> = None;
        for i in 0..200 {
            if v.process(&SILENT, DT) == VadEvent::Commit {
                commit_at = Some(i);
                break;
            }
        }
        // 5 s / (1/30 s) ≈ 150 frames of consecutive silence (±a couple of
        // frames for f32 accumulation of the silence clock).
        let i = commit_at.expect("expected a commit within 200 silent frames");
        assert!(
            (145..=155).contains(&i),
            "commit at frame {i}, expected ~150"
        );

        // Trim: starts 300 ms before the first speech frame (sample 14400),
        // i.e. at 9600.
        let (s, e) = v.trim_range(100 * 480 as u64).unwrap();
        assert_eq!(s, 9600);
        assert!(e > s);
    }

    /// A mid-band frame breaks the consecutive-silence run (SPEC §3.2
    /// hysteresis): two runs of 149 silent frames separated by one mid-band
    /// frame must NOT commit (neither run is 5 s long).
    #[test]
    fn mid_band_frame_breaks_silence_run() {
        let mut v = vad();
        for _ in 0..30 {
            v.process(&SILENT, DT);
        }
        for _ in 0..7 {
            v.process(&LOUD, DT);
        }
        assert_eq!(v.state(), VadState::Armed);

        // 200 silent frames with no mid-band interruption would commit at
        // frame 149; we only want to prove the run mechanics, so interrupt
        // early: 149 silent, one mid, 149 silent — still no commit.
        for i in 0..149 {
            assert_ne!(
                v.process(&SILENT, DT),
                VadEvent::Commit,
                "unexpected commit at frame {i}"
            );
        }
        v.process(&MID, DT);
        for i in 0..149 {
            assert_ne!(
                v.process(&SILENT, DT),
                VadEvent::Commit,
                "silence run was not reset at frame {i}"
            );
        }
    }

    #[test]
    fn rms_db_clamps_silence() {
        assert!(rms_db(&[0.0; 10]) <= -89.0);
        assert!((rms_db(&[0.5; 10]) - (-6.0206)).abs() < 0.01);
    }
}
