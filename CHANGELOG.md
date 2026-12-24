# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- niri compositor backend behind the focus abstraction: `focus::backend()`
  detects niri via $NIRI_SOCKET; the focused-window app_id comes from
  `niri msg -j focused-window`; `rwed doctor` reports the active compositor
  and the focused app_id. Keybind snippet `scripts/rwed-niri.kdl`, validated
  with `niri validate`.
- `scripts/e2e.sh`: end-to-end pipeline gate (release build, doctor, silence
  guard, live app_id agreement with niri, fixture transcription).
- `tests/e2e_smoke.rs` integration tests and the committed speech fixture
  `tests/fixtures/it_speech.wav`.
- GitHub Actions CI: `cargo fmt --check`, `cargo clippy --all-targets -D
  warnings`, `cargo test` on push, pull request and manual dispatch.

### Changed

- STT engine swap: whisper.cpp replaced by NVIDIA parakeet-tdt-0.6b-v3 int8
  ONNX via sherpa-onnx, CPU-only, multilingual with automatic language
  detection.
- Model management ships a single parakeet-v3 bundle (sha256 verified);
  legacy whisper model names and language aliases fold into it.
- `device` / `gpu_device`: keys kept for compatibility; the engine runs on
  CPU and logs once that they are ignored.

### Removed

- Config key `initial_prompt`; existing configs carrying it are stripped
  with a warning instead of failing.
- waybar mic indicator: `scripts/rwed-waybar.jsonc` deleted and the README
  step removed. No replacement in scope.
- `build.rs` and `scripts/fetch-headers.sh` (whisper/vulkan link shim, dead
  after the engine swap).

## [0.1.0] - 2026-12-24

Initial public release: on-demand local dictation for Sway — whisper.cpp STT
(Vulkan dGPU with CPU-int8 fallback), energy VAD, uinput + clipboard
injection, tap-to-commit and hands-free modes, optional OpenAI-compatible
LLM refine pass.
