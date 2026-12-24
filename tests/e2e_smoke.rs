//! End-to-end smoke tests against the built `rwed` binary (U3).
//!
//! Black-box checks on the shipped binary: CLI surface, the silence
//! guard, and — when a model is installed — real transcription of the
//! committed fixture. Steps that need a model skip themselves, so CI
//! runners without a model stay green.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rwed"))
}

fn models_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local/share/rwed/models")
}

fn model_present() -> bool {
    std::fs::read_dir(models_dir())
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}

/// Write 5 s of 16-bit PCM mono 16 kHz digital silence as a WAV file.
fn write_silence_wav(path: &Path) {
    let rate = 16_000u32;
    let data_len = rate * 5 * 2; // 16-bit mono
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    w.extend_from_slice(&2u16.to_le_bytes()); // block align
    w.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    w.resize(44 + data_len as usize, 0);
    std::fs::write(path, w).expect("write silence wav");
}

#[test]
fn help_exits_zero() {
    let out = bin().arg("--help").output().expect("spawn rwed --help");
    assert!(
        out.status.success(),
        "rwed --help failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn five_seconds_of_silence_produce_no_text() {
    if !model_present() {
        eprintln!("skip: no model installed");
        return;
    }
    let wav = std::env::temp_dir().join("rwed_e2e_silence_test.wav");
    write_silence_wav(&wav);
    let out = bin()
        .arg("test")
        .arg(&wav)
        .output()
        .expect("spawn rwed test");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = std::fs::remove_file(&wav);
    assert!(out.status.success(), "rwed test failed: {stdout}");
    let guarded = stdout.contains("discarded") || stdout.contains("raw        : \"\"");
    assert!(
        guarded,
        "silence produced text or bypassed the guard:\n{stdout}"
    );
}

#[test]
fn fixture_speech_transcribes_to_nonempty_text() {
    if !model_present() {
        eprintln!("skip: no model installed");
        return;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/it_speech.wav");
    assert!(fixture.exists(), "missing fixture: {}", fixture.display());
    let out = bin()
        .arg("test")
        .arg(&fixture)
        .output()
        .expect("spawn rwed test");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "rwed test failed: {stdout}");
    let raw = stdout
        .lines()
        .find(|l| l.contains("raw"))
        .and_then(|l| l.split('"').nth(1))
        .unwrap_or("");
    assert!(!raw.trim().is_empty(), "empty transcript:\n{stdout}");
}
