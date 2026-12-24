# rwed: niri backend, Parakeet ASR swap, standards cleanup

Repo: /home/matteo/Projects/rwed (origin: github.com/dilidin2/rwed, branch main)
Board team: rwed
Units: 5, for 2 agents. Claim one unit each, by id, on the board.

## Decisions fixed by this plan (do not relitigate)

- Compositor: keep the Sway backend, add a Niri backend behind a small
  abstraction. No rewrite. Sway coupling is quarantined in src/focus.rs
  plus two call sites; everything else is compositor-agnostic.
- ASR: replace whisper.cpp with NVIDIA parakeet-tdt-0.6b-v3 run through
  the `sherpa-onnx` crate (CPU/ONNX). Not a whisper version bump, not
  transcribe.cpp/parakeet.cpp (too young for a daily driver), not
  Moonshine (English only).
- No new Wayland deps: niri IPC is `niri msg -j <subcmd>` over
  $NIRI_SOCKET, parsed with serde_json (already a dependency).
- CI: approved by Matteo. GitHub Actions on ubuntu: `cargo fmt
  --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  on push/PR plus manual dispatch (unit U5).
- Waybar mic indicator: retired. It never worked properly, sway
  included. U4 removes the README step and deletes the snippet; no
  replacement is in scope.

## Rules for the agents

- Claim before you write code: `board_post` with the unit id and status
  `claimed`. The board refuses a claim on a unit somebody else holds.
- If your unit is claimed, take an unclaimed one. Do not split a unit.
- Write only inside your `owns` list. Another agent owns everything else.
- When your `done` command passes, commit, then post the command and its
  output with status `done`. Commit messages start with the unit id and
  your name, e.g. `U1 @name: niri focus backend`. Conventional Commits
  for everything (feat:/fix:/refactor:/docs:/test:/chore:).
- Then run another unit's `probe` and post what you got, status `verified`.
- Shared tree warning: `cargo test` compiles the whole crate. If it fails
  inside a file you do not own, another unit is mid-edit: do not fix
  their files, wait, re-run, and post what you see.
- Toolchain: Rust stable (rust-version 1.88), cargo, gates from the repo
  root. Dependencies come from crates.io only.
- Introduce no new rustfmt or clippy warnings: CI (U5) enforces
  `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`
  over the whole tree.
- No sudo, ever. If a gate needs root, stop and post on the board.
- If the build fails on missing system libraries (PipeWire/ALSA/Vulkan/
  onnxruntime devel packages), post the zypper package names on the
  board for Matteo. Do not invent workarounds.
- This machine runs niri and exports $NIRI_SOCKET: live
  `niri msg -j ...` queries are allowed for probes. Read
  ~/.config/niri/config.kdl as a syntax reference. Never modify it.

## U1 Niri backend behind a compositor abstraction

goal: on a niri session, `rwed doctor` passes the compositor check and
reports niri; focus detection returns the app_id of the actually focused
window (equal to `niri msg -j focused-window` parsed with jq); the Sway
path keeps working unchanged; `scripts/rwed-niri.kdl` holds the keybind
snippet and validates with `niri validate`.
owns: src/focus.rs, src/inject.rs, src/doctor.rs, scripts/rwed-niri.kdl
not: src/stt.rs, src/model.rs, src/config.rs, src/session.rs, Cargo.toml,
  README.md, scripts/rwed-sway.conf, scripts/rwed-waybar.jsonc
done: cargo test --quiet
probe: another agent focuses a known window, runs `cargo run --quiet --
  doctor`, and compares the reported app_id with
  `niri msg -j focused-window | jq -r .app_id`; posts both outputs.
interface: `focus::focused_class() -> Option<String>` keeps its exact
  signature (callers: inject.rs, doctor.rs, both owned by this unit).
  New: `focus::backend() -> &'static str` returning "sway" or "niri",
  detected from $SWAYSOCK / $NIRI_SOCKET (config override is out of
  scope, config.rs is not yours). Niri has no IPC command listing input
  devices, so `wait_for_keyboard` in inject.rs keeps its existing
  fixed-delay fallback path on niri (or scans /proc/bus/input/devices;
  your call, keep the swaymsg path byte-identical for sway).

## U2 ASR engine swap: Parakeet TDT 0.6B v3 via sherpa-onnx

goal: `rwed test <wav>` and live sessions transcribe with
parakeet-tdt-0.6b-v3 (sherpa-onnx, CPU/ONNX) instead of whisper.cpp;
Italian and English both work (model is multilingual with auto language
id); `rwed model download|list|verify|remove` manages the parakeet
model; `rwed bench` still reports model load + inference time; no
whisper-rs dependency remains in Cargo.toml.
owns: src/stt.rs, src/model.rs, src/config.rs, src/session.rs,
  src/bench.rs, src/test_cmd.rs, Cargo.toml, Cargo.lock, build.rs,
  assets/hallucinations.txt, scripts/fetch-headers.sh
not: src/focus.rs, src/inject.rs, src/doctor.rs, README.md,
  config/rwed.toml.example, scripts/rwed-*, examples/
done: cargo test --quiet && cargo build --release --quiet
probe: another agent downloads the model (`rwed model download`), feeds
  a known sentence (fixture wav or locally synthesized audio), runs
  `cargo run --release --quiet -- test <wav>`, and posts the transcript
  next to the ground truth; also runs `rwed bench` and posts load and
  inference times.
interface: shapes fixed by this plan, session.rs/bench.rs/test_cmd.rs
  adapt to them, callers outside this unit do not change:
  - `Model::load(path: &str) -> anyhow::Result<Model>` (the use_gpu and
    gpu_device args disappear: the engine runs on CPU here; the
    `device`/`gpu_device` config keys stay but log once that the engine
    is CPU-only)
  - `TranscribeOpts { language: &str }` (whisper-specific fields
    suppress_blank/suppress_nst/initial_prompt are removed; "" = auto)
  - `Model::transcribe(&self, audio: &[f32], opts: &TranscribeOpts)
    -> anyhow::Result<String>`
  - `stt::filter_hallucinations`, `stt::normalize`,
    `stt::install_log_capture`, `stt::set_session_log`,
    `stt::backend_summary` keep name and signature (backend_summary
    now returns the sherpa-onnx backend line).
notes: model files keep living at the existing `model::model_path`
  location with sha256 verification; download source is the unit's
  choice (sherpa-onnx prebuilt parakeet bundle or the NVIDIA HF ONNX
  export) as long as `rwed model download <name>` fetches and verifies
  it. Default model name becomes the parakeet v3 bundle; update
  `resolve_name` aliases. assets/hallucinations.txt is whisper-artifact
  specific: keep the blacklist mechanism (it is config-driven), drop
  entries that parakeet does not produce. Config keys that no longer
  map to the engine (e.g. initial_prompt) get removed from the Config
  struct; U4 documents the break in the CHANGELOG.

## U3 End-to-end harness and seam checks

goal: `scripts/e2e.sh` verifies the whole pipeline on this machine
without a microphone and exits non-zero on any failure: release build,
`rwed doctor` (compositor, clipboard, model present), `rwed test` on 5 s
of generated silence (must produce no text), live niri focused app_id
agreement, and a fixture-wav transcription smoke test when the model is
present.
owns: scripts/e2e.sh, tests/ (new cargo integration tests)
not: src/** (observe the built binary only), README.md, Cargo.toml
depends: U1, U2
done: bash scripts/e2e.sh
probe: another agent runs `bash scripts/e2e.sh`, then deliberately
  breaks one precondition (rename the model file aside), confirms e2e
  exits non-zero, restores the file, and posts both outcomes. This
  proves the gate has teeth.

## U4 Standards and docs

goal: repo meets the software-standards baseline: LICENSE file (MIT,
matching Cargo.toml), CHANGELOG.md in Keep a Changelog format with the
shipped 0.1.0 and an entry for this work (niri support, ASR swap,
removed config keys), README rewritten niri-first with Sway documented
as legacy, config/rwed.toml.example synced with the final Config
struct. Also retire the dead waybar mic indicator: remove its README
step and delete scripts/rwed-waybar.jsonc.
owns: README.md, CHANGELOG.md, LICENSE, config/rwed.toml.example,
  scripts/rwed-waybar.jsonc (deletion)
not: src/**, Cargo.toml, Cargo.lock, assets/**, every other script in
  scripts/**
depends: U1, U2, U3
done: test -s LICENSE && test -s CHANGELOG.md && cargo test --quiet
probe: another agent follows README.md from scratch in a scratch
  directory (build, install, configure, run doctor) and posts every
  step that misleads or fails.

## U5 CI workflow

goal: a push to main, a pull request, and a manual `gh workflow run`
trigger a GitHub Actions job on ubuntu-latest that installs the system
-dev packages the crate needs (after U2 that means the PipeWire/ALSA
devel libs; iterate until green), caches cargo, and runs `cargo fmt
--check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
All three pass on the current tree.
owns: .github/workflows/ci.yml
not: everything else. If fmt or clippy flags a file you do not own,
  post it on the board and let the owning unit fix it; never weaken
  the workflow to force a pass.
depends: U1, U2
done: python3 -c "import yaml; yaml.safe_load(open('.github/workflows/ci.yml'))"
probe: another agent triggers `gh workflow run ci.yml --repo
  dilidin2/rwed`, follows it with `gh run watch` to a conclusion, and
  posts the run URL and result. If red, diagnose workflow config vs
  code and post the diagnosis.