# rwed

On-demand, **local** voice dictation. Press a key, speak, and the
transcript lands at the cursor of whatever window is focused —
terminal, browser, editor, anywhere.

**niri-first.** rwed talks niri IPC (`niri msg`) for keybinds and
focused-window detection. Sway remains supported as a legacy backend
(`swaymsg` tree walk); no other compositor is tested.

- **No daemon, no tray, no subscription.** One binary. The process only
  exists while a dictation session is in flight; the compositor spawns it
  on a keybind and it exits after pasting.
- **100% local STT** — [NVIDIA Parakeet TDT](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3)
  0.6B int8 ONNX, run on CPU through
  [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) at ~30x realtime
  on a desktop-class machine. Multilingual: Italian and English are
  detected automatically, no language flag needed.
- **End-of-speech**: re-press the same key (tap-to-commit, the primary
  flow) or let the energy VAD commit after a silence window (hands-free).
- **Injection**: virtual keyboard via `/dev/uinput` + Wayland clipboard —
  works in every surface, with the right paste combo per app (Ctrl+V vs
  Ctrl+Shift+V in terminals).
- **Anti-hallucination**: the VAD trims to the speech span, digital
  silence is discarded by a guard before the engine ever sees it, and a
  data-file blacklist of known artifacts (`assets/hallucinations.txt`,
  extendable via `extra_hallucinations`) catches the rest.
- **Optional LLM refine pass** (off by default): any OpenAI-compatible
  endpoint (`llama-server`, Ollama, LM Studio, vLLM, …) fixes obvious
  speech-recognition errors — garbled words, broken punctuation, stutters —
  and resolves self-corrections ("mi chiamo Matteo, no, Marco" → "mi chiamo
  Marco"). Never translates: English words stay in English. Best-effort:
  if the server is down or slow, the raw transcript is pasted instead.

`rwed` = one honest binary, zero cloud.

---

## Requirements

| What | Why |
|---|---|
| niri | primary compositor: keybinds + focused-window detection (`niri msg`) |
| Sway | legacy backend only: `swaymsg` tree walk, `scripts/rwed-sway.conf` |
| PipeWire/Pulse | microphone capture (cpal → native PipeWire, shared source — works even while OBS/browser hold the mic) |
| `curl` | model downloads |
| Rust stable | only to build from source; the first build fetches the sherpa-onnx static ONNX runtime from GitHub (network needed once) |
| `ffmpeg` | optional: `rwed test file.wav` and the e2e silence fixture |
| udev rule + `input` group | write access to `/dev/uinput` (one-time, `sudo`) |

## Install

The binary lives at `~/.local/bin/rwed` — make sure `~/.local/bin` is in
your `$PATH`. First run auto-creates an annotated default config at
`~/.config/rwed/rwed.toml`.

**Prebuilt** — grab the latest release from the GitHub repo and put it
there:

```sh
curl -LO https://github.com/dilidin2/rwed/releases/latest/download/rwed
install -Dm755 rwed ~/.local/bin/rwed
```

**From source**:

```sh
cargo build --release
install -m755 target/release/rwed ~/.local/bin/rwed
```

## First-time setup

**1. uinput permissions** (one-time; lets the virtual keyboard work):

```sh
sudo cp scripts/90-rwed-uinput.rules /etc/udev/rules.d/
sudo usermod -aG input "$USER"        # log out/in afterwards
sudo udevadm control --reload && sudo udevadm trigger
```

**2. Download the model** (one bundle, ~640 MB, int8 multilingual):

```sh
rwed model download            # = parakeet-v3, the only shipped model
rwed model list
rwed model verify
```

Legacy whisper names (`small.en`, `it`, `it-turbo`, …) and language
aliases fold into `parakeet-v3`, so old configs keep working.

**3. Compositor keybind**

*niri*: merge the two binds of `scripts/rwed-niri.kdl` into the
`binds { ... }` block of `~/.config/niri/config.kdl` (or copy the file
next to it and `include "rwed-niri.kdl"`), then `niri validate`.
`$mod+Space` toggles dictation, `$mod+Shift+Escape` cancels.

*Sway (legacy)*: append `scripts/rwed-sway.conf` to `~/.config/sway/config`
(or copy it into `~/.config/sway/config.d/`), then `swaymsg reload`.

**4. Check the environment**:

```sh
rwed doctor     # compositor IPC, uinput, mic, model, runtime dir…
rwed bench      # model load + inference time (engine is CPU-only)
```

## Usage

```
$mod+Space            toggle (start / commit)        — the compositor keybind
$mod+Shift+Escape     cancel (drop the recording)
```

CLI:

| Command | Behavior |
|---|---|
| `rwed` | Toggle: start a session, or commit the running one |
| `rwed start` | Explicit start (`--exclusive`: error if one is already running) |
| `rwed stop` | Explicit commit; no-op with a warning while idle |
| `rwed cancel` | Abort: drop the audio, paste nothing |
| `rwed status` | `idle`, or `recording: pid=… model=… elapsed=…s device=…` |
| `rwed test [file]` | Transcribe a file (or 5 s of silence) without injecting — pipeline check |
| `rwed bench` | Model load + RTF |
| `rwed doctor` | Environment self-check; non-zero exit on hard failures |
| `rwed model list \| download \| verify \| remove` | Model management (sha256 cached) |

Global flags on every subcommand: `--model NAME`, `--verbose`.

Config lives at `~/.config/rwed/rwed.toml` — auto-created with sensible
defaults (fully annotated) on first run; every key is optional. The knobs that
matter in practice:

- `model` — `parakeet-v3`, the single shipped bundle.
- `device` / `gpu_device` — kept for compatibility; the engine runs on
  CPU and logs once that they are ignored.
- `language` — kept for compatibility; the engine detects the language
  itself, the hint is ignored.
- `input_device` — substring of the mic name (`wpctl status`); needed when
  the ALSA "default" points at a dead dsnoop slave.
- `silence_commit_s` — hands-free commit delay (default 5; use 2 for a
  snappier hands-free feel).
- `paste_mode` — `auto` (default) / `clipboard` / `type`; `terminal_classes`
  is the config-side map for Ctrl+Shift+V terminals.
- `[llm]` — optional refine pass through an OpenAI-compatible endpoint
  (`enabled`, `url`, `model`, …). Off by default; see
  `config/rwed.toml.example`. `--no-llm` skips it for a single run.

## How it works

```
keypress → rwed (flock on $XDG_RUNTIME_DIR/rwed/rwed.lock)
  lock busy  → SIGUSR1 to the session → commit
  lock free  → fork; child = session (setsid), parent exits in < 1 ms
session: mic (cpal, 16 kHz mono) → energy VAD → trim to speech span
  → sherpa-onnx parakeet TDT 0.6B int8 (CPU) → hallucination guard
  → [optional LLM refine via OpenAI-compatible endpoint]
  → clipboard + synthetic Ctrl+V / Ctrl+Shift+V (uinput) → exit
```

The lock is a `flock`, so the kernel releases it on *any* death
(crash, `kill -9`, OOM) — a stale lockfile can never fake a running
session, and two fast keypresses cannot spawn two recorders. The
`active` state file is written only after the microphone has actually
opened: an indicator reading it is a promise, not a guess.

## Testing

```sh
cargo test                 # unit + black-box smoke tests (model steps skip when no model)
bash scripts/e2e.sh        # whole-pipeline gate on this machine
rwed test                   # 5 s of silence must be discarded (guard check)
rwed test recording.wav     # real clip, raw + filtered transcript
scripts/race-test.sh        # M1 exit gate: 20× double-toggles + kill -9
rwed doctor
```

## Troubleshooting

| Symptom | Fix |
|---|---|
| "mic failed" | `rwed doctor`; set `input_device` in `rwed.toml`; check PipeWire |
| "paste blocked: … udev rule" | install the udev rule + `input` group (above), re-login; text stays on the clipboard |
| Typing lands in the wrong window / not at all | try `paste_mode = "type"` in the config (universal, slower) |
| Transcription feels slow | `rwed bench` separates the ~4 s one-time model load (paid per session process) from inference (~0.03 RTF on CPU); inference itself is not the bottleneck |
| Engine "hears" silence | silence never reaches the engine (VAD trims, guard discards); for leftover artifacts add the phrase to `extra_hallucinations` in `rwed.toml` |
| Session feels dead after a pause | that's the `silence_commit_s` window — set 2 for hands-free, or just re-tap the key |

## Roadmap (stretch)

- Compositor-native overlay dot instead of external indicators
- Silero VAD via ONNX for noisy rooms
- Personal-dictionary bias (mechanism to be chosen post ASR swap)
- Filler-word removal in the refine prompt ("uh", "e quindi"…) — one-line
  config change to `system_prompt`

## License

MIT — see [LICENSE](LICENSE).