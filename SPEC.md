# rwed — SPEC

**A single-binary, on-demand voice dictation tool for Wayland (Sway) that whispers your words into whatever has the cursor focus.**

Working name: **rwed** (Latin *rwed* = "voice").
Runner-up names considered: `dictum` (a statement, "something said"), `quip`, `sotto` (sotto voce), `whip` (fast whisper).

---

## 1. Problem definition

Replicate the *core* of Wispr Flow — press a key, speak naturally, and get clean, punctuated text injected at the cursor of whatever window is focused (terminal, browser search bar, editor, anywhere) — but:

- **No resident daemon, no system-tray app.** The process only exists while a dictation session is in flight. It is launched on demand by a Sway keybind, and exits after pasting.
- **One single binary** (plus OS-level helpers that are standard services, e.g. a udev rule).
- **Local-only STT** — no cloud, no account, no subscription.
- **End-of-speech**: either the same key that started it is pressed again, *or* a VAD automatically commits after ~5 s of silence.
- **Visible "recording" indicator** on screen (a little icon) while the session is active.

### 1.1 Feature scope vs. Wispr Flow

| Wispr Flow capability | rwed | Notes |
|---|---|---|
| Global hotkey dictation in any app | ✅ core | Sway keybind → binary |
| Auto punctuation / capitalization | ✅ | native to Whisper |
| Works in terminal + browser + editors | ✅ core | uinput injection |
| Filler removal / AI text cleanup ("Refine") | ⏳ implemented as opt-in `[llm]` refine pass | any OpenAI-compatible endpoint (llama-server, Ollama, vLLM, …); off by default; fixes ASR errors only — no filler removal yet (prompt-tunable) |
| Personal dictionary / snippets / styles | ⏳ stretch | via Whisper `initial_prompt` bias, then config file |
| Voice command mode (edit by voice) | ❌ non-goal | |
| Multi-device sync, team features, mobile | ❌ non-goal | |
| 100+ languages | ⚠️ | Whisper is multilingual; default is English-optimized `.en` models, multilingual model selectable |

The honest positioning: **rwed = "the 20% of Wispr Flow that is actually used, 100% local, one binary, zero subscription".**

---

## 2. Research findings

### 2.1 Wispr Flow — what it is

Source: wisprflow.ai (features, why-flow, pricing) + independent 2026 reviews (getvoibe.com, eesel.ai).

- **Product**: system-level AI dictation for Mac / Windows / iOS / Android. A global hotkey starts/stops dictation anywhere; the transcript is inserted at the cursor with AI post-processing.
- **The differentiator is post-processing, not STT**: "Flow *edits* while you speak" — filler removal, self-correction handling, list formatting, real-time corrections, name/jargon accuracy via a personal dictionary, app-aware styles. The vendor explicitly states they "layer proprietary models on top of speech recognition and continuously retrain them with real user data."
- **Stack (as far as public info allows)**: Whisper-class STT front-end + proprietary cleanup models. Cloud-routed by default: the published subprocessor list documents a 5-vendor cloud chain (Baseten transcription, OpenAI/Anthropic/Cerebras polish steps, AWS storage); a "Privacy Mode" opts out. Pro is ≈ $144/yr.
- **What we copy**: the *interaction model* (toggle hotkey, anywhere-cursor injection, instant clean text). **What we skip**: the cloud cleanup chain (privacy + cost), the mobile/team surface, the subscription.

### 2.2 Prior art (open source)

| Project | What it is | What we learned |
|---|---|---|
| **Handy** (cjpais/Handy, MIT, ~22k★, Rust) | Cross-platform local dictation app, Whisper-class, push-to-talk | Confirms Rust + on-device Whisper is the standard OSS architecture. It's a full app (tray/daemon-ish, config UI) — opposite of our "on command" shape. |
| **nerd-dictation** (ideasman42, GPL, Python, VOSK) | The canonical Linux CLI dictation | Its **output backends are the map of the Wayland injection problem**: xdotool (X11) vs ydotool (Wayland) vs pipe. Maintenance slowing (last commit Oct 2025). VOSK = weaker accuracy, no punctuation. |
| **hyprvoice** (Wayland/Hyprland, Rust, 26 models) | Toggle-key dictation with "text injection via ydotool, wtype, and clipboard fallback **with clipboard restore**" | Validates our exact injection strategy and the toggle UX. Uses a resident systemd user service — we deliberately do not. |
| **jaronjones/dictate** (whisper.cpp + ydotool + wl-copy, script) | Push-to-talk on Ubuntu/Wayland: `pw-record` → `whisper-server` → `wl-copy`/`ydotool` | Confirms the minimal 4-part pipeline (capture, STT, injection, trigger) and the uinput permission dance (udev rule + `input` group + ydotoold user service). |
| **whisper-dictate-linux**, various Reddit "ported to Linux" builds | faster-whisper or whisper.cpp + cloud fallback | Confirms faster-whisper is a real option on Linux but always paired with a Python runtime → kills "single binary". |
| **Speech Note / dsnote** (GTK, MPL-2.0, multi-engine incl. faster-whisper) | Polished GUI, Flatpak | Great app, but its dictation is "into its own window" and it's a GUI app, not a keybind-spawned binary. |
| **OpenWhispr** (MIT, local + BYOK cloud) | Cross-platform dictation | BYOK cloud is a different product decision; not our shape. |
| **Vibe Typer / Voibe / FluidVoice / VoiceInk / VoiceTypr** | Commercial or Mac-focused | Useful for pricing/positioning context ($0–$149 vs Wispr $144/yr). VoiceInk (macOS, GPL) is the closest 1:1 Wispr clone but macOS-only. |

**Consensus across all prior art — a dictation tool is 4 parts:**
1. **Capture** (PipeWire/Pulse) — solved, boring.
2. **Recognition** (Whisper) — solved, pick an engine.
3. **Injection** — *the* hard part on Wayland, by design.
4. **Trigger** — global hotkey.

### 2.3 The Wayland problem (and how Sway answers it)

Wayland intentionally forbids one client from synthesizing input into another (unlike X11's `xdotool`). Three viable injection paths on Sway:

| Path | Mechanism | Verdict for rwed |
|---|---|---|
| **uinput** (`/dev/uinput`) | Kernel virtual device; events are indistinguishable from a physical keyboard. Below the compositor, works in *every* surface (terminals, browsers, TTYs). | ✅ **Chosen.** No protocol negotiation, no per-app quirks. Cost: `/dev/uinput` is root-only by default → one udev rule + `input` group. Prior art (nerd-dictation, hyprvoice, dictate) all land here; ydotool is just a daemon wrapper around the same ioctl. We do it **in-process** (a small Rust `uinput` layer, `uinput` crate exists on crates.io) so there is no extra daemon at all. |
| **wtype** | `wlr-input-method-unstable-v1` / virtual-keyboard protocols | ❌ Not on GNOME/Mutter (fragile by design), trust/approval semantics, and it's a separate binary. Sway supports it, but uinput strictly dominates for our use. |
| **Clipboard + synthetic paste** | Put text on the Wayland clipboard (`WLR data-control` protocol, `wl-clipboard-rs`), then synthesize Ctrl+V (or Ctrl+Shift+V in terminals like foot) | ✅ **Chosen as the fast path** for multi-word/multi-line text (fewer synthetic events, atomic paste, respects bracketed paste). Caveats: clobbers clipboard (→ we snapshot & restore), and the paste shortcut differs per app (→ we detect the focused window's class via `swaymsg -t get_tree` and pick Ctrl+V vs Ctrl+Shift+V; terminals in our config: foot, WezTerm). |

**Indicator on Wayland** — two mechanisms:

1. **wlr-layer-shell-v1** (the "proper" Wayland answer): a surface the compositor places *above all normal windows* in the `OVERLAY` layer, non-exclusive (no focus grab). Sway supports it (standard on all wlroots compositors). From Rust: `wayland-client` + `smithay-client-toolkit` (ships a `wlr_layer` client module) + render a 16 px dot to an `wl_buffer` (tiny-skia, zero GPU deps) or wgpu from a raw wl_surface. ~150–250 LOC. This is what a polished in-binary indicator would use.
2. **Waybar** (the pragmatic answer): waybar is already running in this desktop; its `custom/*` module runs a script on an interval and can hide itself via `exec-if` exit code. Our binary only needs to create/remove a tiny **state file** in `$XDG_RUNTIME_DIR` (created at session start, removed on exit via `trap`). The waybar module polls it (1 s) and shows a mic glyph only while recording. ~20 lines total, zero compositor protocol, and clicking the icon can re-invoke the toggle.

Decision: **M2 ships the waybar module** (matches "stay simple"), **M3 makes the layer-shell dot available as a `--overlay` mode** of the same binary (no extra daemon either way), selectable in config.

---

## 3. Target environment (this machine — verified)

| Item | Value | Why it matters |
|---|---|---|
| Compositor | Sway (`/usr/local/bin/sway`), config `~/.config/sway/config` | Keybinds + `swaymsg` for focus-class detection |
| Panel | waybar, `~/.config/waybar/config.json` (JSONC, already has a `custom/power` module) | Indicator host (M2) |
| Audio | PipeWire + Pulse compat (`pactl` works), mic present | Capture via cpal → PipeWire |
| CPU | Ryzen 7 7800X3D 8C/16T, Zen 4 → **AVX-512** | CPU int8 Whisper fallback is genuinely fast |
| GPU | **RX 7900 XT (Navi 31, gfx1101)** + Raphael iGPU; Vulkan 1.4.309, render nodes renderD128/129 | whisper.cpp **Vulkan backend** runs on RDNA3; we must select the dGPU (not the iGPU) via device index / ICD env |
| Toolchain | Rust 1.97.1 stable, cargo | Single-binary build |
| Missing (to install) | `ydotool` *not needed*; we need: udev rule for `/dev/uinput` + user in `input` group; dev libs for build (`libasound2-dev`, cmake, `libvulkan-dev` optional for whisper.cpp vulkan build) | One-time setup |
| Sway keybind | `$mod+Space` is **free** (checked config) | Toggle key |

### 3.1 STT engine decision (the main one)

| Candidate | Fit | Verdict |
|---|---|---|
| **faster-whisper** (CTranslate2, Python) | Fastest *with an NVIDIA GPU*; ~4× reference Whisper on CUDA. On AMD it means experimental CTranslate2-ROCm, or slow CPU. **It is a Python library** → PyInstaller-bundled "binary" = 1 GB of Python runtime, CTranslate2 libs, CUDA/ROCm libs. | ❌ Wrong shape: contradicts the single-binary requirement and fights our AMD GPU. (We acknowledge the user's preference — this is the one place the research overrules it, for concrete reasons: Python runtime + AMD/CUDA mismatch.) |
| **whisper.cpp** (C/C++, GGML, MIT) | CPU (AVX/AVX-512), CUDA, **Vulkan**, Metal. C API (`whisper.h`), GGUF/GGML models, int8 quant, `large-v3-turbo` (809 M params, near-large-v3 quality). Rust bindings: **`whisper-rs` 0.16.0** with a `vulkan` build feature (verified in its Cargo.toml) → compiles whisper.cpp from vendored source into our binary. | ✅ **Chosen.** Single binary, first-class AMD path (Vulkan on the 7900 XT, CPU int8 fallback), 16 kHz in / text out, native punctuation. |
| Parakeet (NVIDIA) | Very fast | ❌ CUDA/NVIDIA only. |
| VOSK | Fast, streaming | ❌ No punctuation, clearly worse accuracy (nerd-dictation's weakness). |
| Kokoro/other ASR | n/a | ❌ not dictation-grade. |

**Model plan** (GGML, downloaded once into `~/.local/share/rwed/models/`):
- Default: `ggml-small.en` (int8) — the "honest default for dictation": fast, punctuated, English-optimized.
- Quality mode: `ggml-large-v3-turbo` — Whisper-large-v3 accuracy at 8× the speed; on the 7900 XT (Vulkan) a 10 s clip should transcribe well under a second; CPU int8 fallback still usable.
- Model is `mmap`-loaded at process start (sub-300 ms from warm page cache — acceptable for an on-demand process; there is no daemon to keep it hot, so we don't pay RAM cost while idle).

### 3.2 VAD decision — and the UX reality of a 5 s silence window

Requirement: auto-commit + close after **5 s of silence**; the same-key press also commits.

**Honest UX note:** in natural dictation the user pauses at commas and sentence ends, not for 5 s. So the 5 s commit window means one of two things, and we document which one we ship:

- **Mode A — "tap to commit" (expected primary flow):** the user re-presses the toggle key at the end of each utterance. The VAD is then *not* the primary end-of-speech signal — it is a **safety net** (forgotten tap, hands-free moment). Latency after the tap ≈ 0 s. This is what Wispr Flow's "press to stop" feels like.
- **Mode B — "hands-free":** the user never re-presses; every utterance ends with a dead pause of `silence_commit_s` before the text lands. At 5 s that is a noticeable dead time per sentence; at 2 s it reads like a natural pause.

Decisions:
- `silence_commit_s` is a first-class config knob, **default 5** (the original requirement), **documented as "set 2 for hands-free use"**. Both modes work from day one; the spec no longer pretends the VAD is the primary commit path.
- **Observation task (M2, after first week of use):** if the user re-taps in the overwhelming majority of sessions, the README documents Mode A as the primary flow and the VAD as a timeout; if hands-free usage dominates, the default becomes 2 s.

Mechanism (M1, energy VAD, zero extra dependencies): 30 ms frames, RMS in dB vs. an adaptive noise floor (rolling minimum over the session, re-calibrated at start). Speech = `RMS > floor + 12 dB` sustained; silence = `RMS < floor + 6 dB` for `silence_commit_s` consecutive seconds → commit. The clip is trimmed to `[first_speech − 300 ms … silence_end]` so Whisper is never fed pure silence (source of the classic "Thank you for watching!" hallucinations — defense in depth + tests in §9).
- **Hard guard**: max recording time 60 s → forced commit (prevents runaway if the noise floor misbehaves).
- **M3 (optional upgrade): Silero VAD** (2 MB ONNX, the model faster-whisper itself uses in `vad_filter`) via the `ort` crate — dramatically more robust in noisy rooms / low voices. Off by default until M3.

---

## 4. Chosen stack (summary)

| Layer | Choice | Crate / tool |
|---|---|---|
| Language | **Rust**, one binary `rwed` | rustc 1.97 |
| STT | **whisper.cpp via `whisper-rs` 0.16** (feature `vulkan`; CPU fallback automatic) | `whisper-rs` |
| Audio capture | **cpal** 0.18 (PipeWire backend), 16 kHz mono f32 | `cpal` |
| VAD | energy/RMS adaptive (M1), Silero via ONNX (M3) | built-in, later `ort` |
| Key injection | **direct uinput** in-process (virtual keyboard, Ctrl+V / char typing) | `uinput` crate / raw ioctl |
| Clipboard | **wl-clipboard-rs** 0.9 (WLR data-control; works windowless — ideal for our daemonless binary), snapshot+restore | `wl-clipboard-rs` (spawn `wl-paste`/`wl-copy` fallback) |
| Focus detection | `swaymsg -t get_tree` → focused window class → paste shortcut + terminal special-case | `std::process` |
| Indicator | M2: **waybar `custom` module** polling `$XDG_RUNTIME_DIR/rwed/active`; M3: **wlr-layer-shell overlay dot** in-binary | waybar config; later `wayland-client` + `smithay-client-toolkit` |
| Process model | single invocation = **toggle**; self-daemonizing fork behind a **flock**-guarded lockfile (§4.2); `SIGUSR1`=commit, `SIGTERM`=cancel | std |
| Config | `~/.config/rwed/rwed.toml` (model, VAD thresholds, silence window, paste mode, keybind hints) | `toml` |

### 4.1 Why not faster-whisper (explicitly, since it was the ask)

1. **Single binary**: faster-whisper is Python (CTranslate2). A "binary" means PyInstaller freezing Python + CTranslate2 + cuBLAS/ROCm libs → multi-hundred-MB to GB blobs, slow cold start, fragile across distros. The whole point of the project is one honest binary in `~/.local/bin`.
2. **GPU mismatch**: faster-whisper's speed story is CUDA (NVIDIA). On the RX 7900 XT it means CTranslate2's experimental ROCm build; whisper.cpp's **Vulkan** path is the supported, battle-tested AMD route, with a trivial CPU int8 fallback that the 7800X3D (AVX-512) handles well anyway.
3. **Ecosystem**: whisper.cpp + `whisper-rs` is what every serious local dictation project (Handy et al.) converged on for non-NVIDIA hardware.

If the user later wants faster-whisper, the clean way is an `STT backend` trait with a `faster-whisper` child-process adapter — but that ships the Python stack as a separate service, which is a different project.

### 4.2 Process model: a toggle without a daemon (locking done right)

A naive "test pidfile, if absent write it" has two classic races:
1. **Stale pidfile**: the previous session died between our check and start (crash, OOM) → we think a session is running and signal a dead pid.
2. **Double toggle**: two fast keypresses (or waybar-icon click + keypress) interleave check-then-write → two recorders open the mic simultaneously.

Design (both races removed by the kernel, not by logic):

- A single **lockfile** `$XDG_RUNTIME_DIR/rwed/rwed.lock` is opened/created on every invocation, then `flock(LOCK_EX | LOCK_NB)`:
  - `EWOULDBLOCK` → a session *is* running (the kernel holds the lock while that process is alive — a stale file can never fake this). Read the pid written in it, `kill -USR1 <pid>` (commit), exit.
  - Lock acquired → this invocation becomes the session: `fork` + `setsid` in the child, parent exits so the Sway keybind returns immediately; the child writes its pid into the lockfile (for `rwed status` / `rwed cancel` convenience) and enters the record loop.
- The lock is released automatically when the session process exits **by any path** (normal exit, panic, `kill -9`, OOM) — no cleanup code can leave a "locked but dead" state.
- The **state file** `active` (for waybar) is written only *after the microphone has opened successfully* (see §8 — the icon must never light up for a broken session) and removed on every exit path; if it ever survives a crash, `rwed start` removes any `active` whose lock is free.
- Signals: `SIGUSR1` = commit now (VAD-independent), `SIGTERM`/`SIGINT` = cancel (drop audio, no paste).

---

## 5. Architecture & flow

```
 Sway keybind ($mod+Space)
        │  exec rwed
        ▼
   ┌─────────┐   lock held (flock NB) ┌────────────────────────┐
   │  rwed    │ ─────────────────────► │ read pid from lockfile │
   │ toggle  │                        │ → SIGUSR1 → commit     │
   │ (M1)    │                        └────────────────────────┘
   │         │  else: acquire lock, fork+setsid, parent exits (keybind returns)
   └────┬────┘
        ▼ child = session process
  write $XDG_RUNTIME_DIR/rwed/active (+pid)     ◄── waybar polls this (1 s) → mic icon ON
  load model (mmap) · open mic via cpal (16 kHz mono)
  record loop:
     └─ VAD: speech? keep buffer ── silence ≥ 5 s ──┐
        SIGUSR1 (same key) ─────────────────────────┤
        SIGTERM (cancel) → drop, no paste           │
        max 60 s guard ─────────────────────────────┤
                                                     ▼
                                    trim to speech span
                                    whisper.cpp (Vulkan dGPU / CPU int8)
                                    → text (hallucination filter)
                                                     ▼
                                    snapshot clipboard (wl-paste)
                                    wl-copy → text
                                    focused class via swaymsg:
                                      terminal (foot…) → Ctrl+Shift+V
                                      else             → Ctrl+V
                                    (uinput synthetic keys)
                                                     ▼
                                    restore clipboard after ~500 ms
                                    remove state file        → waybar icon OFF
                                    exit 0
```

**Key invariants**
- The process **only lives during a session** (idle CPU ≈ 0; no tray, no daemon, no systemd unit required).
- State is a **lockfile** (`rwed.lock`, flock — auto-released on any death, §4.2) + a `active` state file (for waybar) under `$XDG_RUNTIME_DIR/rwed/`; `active` is written only after the mic opens and removed on every exit path.
- Toggle semantics are idempotent: a second invocation while recording never spawns a second recorder.

### 5.1 Sway integration (concrete)

`~/.config/sway/config` (`$mod` = Mod4; `$mod+Space` verified unbound):

```
# rwed — toggle local dictation
bindsym $mod+Space    exec rwed
# optional: cancel a running session (drops audio, pastes nothing)
bindsym $mod+Shift+Escape exec rwed cancel
```

`~/.config/waybar/config.json` — add to `modules-right` and to the config block (JSONC-friendly, next to the existing `custom/power`):

```jsonc
"custom/dictate": {
    "format": "",                      // mic glyph while recording
    "interval": 1,
    "exec-if": "test -f $XDG_RUNTIME_DIR/rwed/active",
    "exec": "echo -n",
    "on-click": "rwed"                    // clicking the icon toggles too
}
```

One-time system setup (documented in README):

```bash
echo 'KERNEL=="uinput", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"' \
  | sudo tee /etc/udev/rules.d/90-rwed-uinput.rules
sudo usermod -aG input "$USER"   # then log out/in
```

### 5.2 Injection detail: paste mode (the terminal map is config, not code)

The Ctrl+V / Ctrl+Shift+V decision is based on the focused window's class (via `swaymsg -t get_tree`). A hardcoded terminal list would be a maintenance trap (every new terminal the user adopts breaks the map). Decisions:

- **The list lives in `rwed.toml`, not in the binary.** Ships with a generous default (`foot`, `wezterm`, `alacritty`, `kitty`, `konsole`, `xterm`, `st`, `ghostty`, `tilix`, `gnome-terminal`, `urxvt`, `rio`, `contour`); adding a new terminal is a one-line config edit — no rebuild, no release.
- **`paste-mode = auto | clipboard | type`** (default `auto`):
  - `auto`: focused class ∈ terminal list → clipboard + Ctrl+Shift+V; otherwise → clipboard + Ctrl+V.
  - `clipboard`: always Ctrl+V (fastest, atomic; fine outside terminals).
  - `type`: skip the clipboard entirely, type the text char-by-char via uinput. Slower for long text (uinput sustains ~500–1000 key events/s → 200 words ≈ 2–4 s) but **universal** — works in any surface, including ones where paste shortcuts are rebound. This is the always-available last resort, and what `rwed doctor` recommends when paste mysteriously fails somewhere.
- **Why not simply "default to `type` for terminals"?** Clipboard paste is atomic and instant even for paragraphs; typing a 200-word dictation one key at a time adds seconds of dead time in the most common dev case. So we keep the map — as a *config* map with a `type` escape hatch, instead of a code map.
- Clipboard snapshot/restore surrounds every clipboard-mode injection (restore delay ~500 ms so the target app can consume the paste first); `clipboard-restore = true` by default.

---

## 6. Performance budget (targets, to be validated in M0 benchmark)

| Stage | Target |
|---|---|
| keypress → recording started, icon up | < 100 ms (icon ≤ 1 s, waybar poll cadence) |
| speech end → VAD fires (5 s window, per spec) | 5.0–5.2 s |
| 5 s clip → transcript, `small.en` int8, **Vulkan 7900 XT** | < 0.5 s |
| 5 s clip → transcript, `small.en` int8, CPU AVX-512 (fallback) | < 1.5 s |
| `large-v3-turbo` 10 s clip, Vulkan | < 1 s |
| clipboard + synthetic paste | < 100 ms |
| **perceived end-of-speech → text at cursor** | **≈ 5 s (VAD) + < 1 s** on GPU; < 2 s on CPU fallback |

Model load: `small.en` ≈ 250 MB, `turbo` ≈ 1.6 GB, mmap'd; cold load < 1 s on the NVMe, near-zero warm (page cache).

---

## 7. CLI interface (frozen before M1 starts)

One binary, subcommands are cheap:

| Command | Behavior |
|---|---|
| `rwed` | **Toggle**: start a session, or commit the running one (the Sway keybind calls exactly this) |
| `rwed start` / `rwed stop` | Explicit start / explicit commit (debugging; `stop` while idle is a no-op with a warning) |
| `rwed cancel` | Abort the running session: drop audio, paste nothing, exit. Bound to `$mod+Shift+Escape` |
| `rwed status` | `idle`, or `recording: pid=… model=… elapsed=…s device=…`; exit 0 either way |
| `rwed model list` | List downloaded models, mark the default |
| `rwed model download [name]` | Fetch a GGML model (default `small.en`); verify size/checksum on completion |
| `rwed model remove [name]` | Remove a model (refuses the active default) |
| `rwed test [file.wav]` | Transcribe a file, print the text, **inject nothing** (dev tool; also runs the §9 hallucination suite) |
| `rwed doctor` | Self-check report: `/dev/uinput` access, default mic + 1 s capture sample, model present, Vulkan device chosen (dGPU vs iGPU), `swaymsg` reachable, clipboard round-trip. Prints ✅/❌ lines; non-zero exit if any hard requirement fails |

Flags on all subcommands: `--model NAME`, `--device vulkan|cpu`, `--verbose`. No state outside `~/.config/rwed/`, `~/.local/share/rwed/`, `$XDG_RUNTIME_DIR/rwed/`.

---

## 8. Error handling & failure modes

Principle: **the icon is a promise.** It must never light up for a session that cannot record, and every failure is user-visible (swaync notification + stderr + non-zero exit for explicit commands).

| Failure | Detection | User-visible behavior |
|---|---|---|
| Mic open fails (cpal) / no default source / PipeWire down | cpal input build error, **before** the state file is written | `active` never created → no icon; one `notify-send` "rwed: microphone unavailable (…)"; exit 1. Re-pressing the keybind works again as soon as PipeWire is back. |
| Model file missing | check at start | `notify-send` "rwed: run `rwed model download`"; exit 1 (no icon) |
| `/dev/uinput` not accessible (udev rule / group not applied) | `open()` at injection time | transcription still runs and the text is placed on the clipboard (useful!), plus a notification "paste blocked: … udev rule"; user can paste manually with Ctrl+V |
| Vulkan init fails / dGPU not found | whisper-rs device error at model load | automatic fallback to CPU int8 + one-time notification (session continues) |
| No speech detected (all silence / noise under floor) | VAD never armed by max-time or by stop | session ends **silently**: nothing pasted, no notification (this is the normal "I changed my mind" path); a `--verbose` log line is emitted |
| Transcript is a known hallucination / empty | output filter (§9) | same as no-speech: discard, no paste |
| `swaymsg` fails (class detection) | non-zero exit | fall back to `clipboard` + Ctrl+V default path, do not abort |
| waybar absent / icon stale | n/a | state file is still correct; worst case a cosmetic 1 s delay |

---

## 9. Testing & acceptance

- **M0 benchmark gate:** M1 may only start if the chosen backend meets the §6 budget on this machine; the benchmark script (`rwed bench`, M0 artifact) is committed so regressions are visible.
- **Hallucination negative suite (run by `rwed test`):**
  - Corpus: ~20 clips — pure silence (0.5–5 s), room tone / fan / keyboard noise, near-threshold hiss, plus 5 real-speech clips as positive control.
  - Acceptance: **0/20 silent clips produce a pasteable string** (nothing, or filtered to nothing); 5/5 positive clips transcribed correctly.
  - Blacklist management: seed = `[BLANK_AUDIO]` + the most frequent community-collected Whisper silence artifacts (135-phrase community corpus, §12); kept as a **data file** (shipped list + `rwed.toml` overrides), not hardcoded, so new artifacts are added without a release. First line of defense is the upstream knobs already exposed by the whisper.cpp C API (`include/whisper.h`, verified on current master): `suppress_nst` (non-speech tokens) and `suppress_blank`.
  - VAD-level test: silent clips must not even *arm* the VAD (no transcription call at all) — the output filter is the last line, not the first.
- **Injection test matrix (manual, M1 exit):** foot, Firefox, Firefox address bar, wofi, helix, empty terminal, terminal with a running program (must not type into it). Each in `auto` mode + one `type`-mode pass.
- **Toggle race test (M1 exit):** scripted 20× fast double-invocations → exactly one session at any time, zero lost commits, zero double pastes; then `kill -9` the session mid-recording and re-toggle → next session starts cleanly (flock auto-release, §4.2).

---

## 10. Milestones

- **M0 — spikes (1 full day — revised from ½ after review; the Vulkan dGPU-selection item alone can eat half a day if `whisper-rs` does not expose clean device selection):** build `whisper-rs` with `vulkan`; benchmark `small.en`/`turbo` on the 7900 XT (Vulkan) vs CPU int8 with 10 s samples; verify Vulkan **selects the dGPU** (device index / `VK_ICD_FILENAMES` — the machine also has the Raphael iGPU); verify in-process uinput after the udev rule; verify `wl-clipboard-rs` copy → Ctrl+V into foot and Firefox. **Exit gate: §6 budget met on the chosen backend.**
- **M1 — MVP (1–2 days):** toggle binary (flock, §4.2), cpal capture, energy VAD (`silence_commit_s`), whisper transcribe + hallucination filter, injection (`paste-mode=auto|clipboard|type`, §5.2), state files, cancel, config file, CLI per §7, sway keybinds. *No indicator yet — terminal log + notify-send.* **Exit: §9 hallucination suite + toggle race test green.**
- **M2 — polish (1 day):** waybar indicator module + click-to-toggle, clipboard snapshot/restore, focused-class paste selection (config terminal list), max-recording guard, first-run `rwed model download`, README. **Plus the §3.2 observation task:** one week of real use → document the effective primary flow (Mode A vs B) and fix the `silence_commit_s` default accordingly.
- **M3 — stretch:** in-binary **wlr-layer-shell overlay dot** (`rwed --overlay`, pure `wayland-client` + smithay + tiny-skia `wl_buffer`, no GPU); **Silero VAD** via `ort`; ~~local LLM cleanup pass~~ → **implemented**: opt-in `[llm]` refine pass over any OpenAI-compatible `/v1/chat/completions` endpoint (config: `enabled`, `url`, `model`, `api_key`, `timeout_s`, `temperature`, `max_tokens`, `system_prompt`; `--no-llm` per-run escape hatch). Strict built-in system prompt: fix obvious ASR errors only, never translate/reword, bare-text reply. Best-effort — any failure (down/slow/garbage/overlong output) falls back to the raw Whisper transcript with a notification. Filler removal is a future `system_prompt` tweak; dictionary via `initial_prompt`.

---

## 11. Risks & mitigations

| Risk | Mitigation |
|---|---|
| whisper.cpp Vulkan quirks on gfx1101 (RDNA3) | M0 benchmark gate; automatic CPU int8 fallback (flag or device-open failure). Vulkan on RDNA3 is widely used (llama.cpp community) but whisper.cpp specifics are unverified here. |
| Vulkan picks the iGPU | explicit device selection in M0; `VK_ICD_FILENAMES`/device-index; verify by model-load device string. |
| `/dev/uinput` permission friction | one udev rule + `input` group (documented); fallback: `ydotool` user service (apt package) behind the same injection trait. |
| Paste shortcut mismatch (Ctrl+V vs Ctrl+Shift+V) | class detection via `swaymsg` + config override map; `paste-mode=type` (type char-by-char) always works as last resort. |
| Clipboard clobbering | snapshot before, restore 500 ms after; toggle in config. |
| Whisper silence hallucinations | defense in depth, §9: VAD trims to speech span (silence never reaches Whisper) + upstream `suppress_nst`/`suppress_blank` + data-file output blacklist + `rwed test` negative suite as a regression gate. |
| No-speech / noise misfire (VAD false start) | require sustained speech (N consecutive frames) before arming; cancel key (`$mod+Shift+Escape`) as escape hatch. |
| Toggle race (stale pid / double keypress → two recorders or signal to a dead pid) | **flock** on the lockfile — the kernel releases the lock on process death, so both the stale-pid and interleave races cannot exist by construction (§4.2); race test in §9. |
| 5 s VAD window feels dead in natural flow | `silence_commit_s` is a config knob, not a constant; Mode A (tap-to-commit) documented as the primary flow from day one; M2 observation task pins the default (5 s vs 2 s). |
| Terminal-class map drifts as the user adopts new terminals | map lives in `rwed.toml` (one-line addition, no rebuild), ships with a generous default; `paste-mode=type` is the universal escape hatch (§5.2). |
| State file left behind on kill -9 | flock auto-releases on the lock; `rwed start` removes an orphaned `active` whose lock is free; `$XDG_RUNTIME_DIR` wiped per login. |
| Scope creep toward "Wispr Flow" (LLM cleanup, commands, dictionary) | explicit non-goals (M1/M2); LLM pass is opt-in in M3 only. |

---

## 12. References

- Wispr Flow: https://wisprflow.ai/features · https://wisprflow.ai/why-flow · https://wisprflow.ai/
- OSS landscape & pricing context: https://www.getvoibe.com/resources/best-open-source-wispr-flow-alternatives/ · https://www.digitalapplied.com/blog/open-source-voice-dictation-tools-wispr-alternatives
- Linux dictation pipeline & injection options: https://vibetyper.com/blog/whisper-dictation-linux · https://github.com/leonardotrapani/hyprvoice · https://github.com/jaronjones/dictate · https://github.com/ideasman42/nerd-dictation
- STT: https://github.com/ggml-org/whisper.cpp · https://crates.io/crates/whisper-rs (v0.16.0, `vulkan` feature) · https://crates.io/crates/faster-whisper
- Rust crates (verified on crates.io): `cpal` 0.18.2, `wl-clipboard-rs` 0.9.3, `uinput` 0.1.3, `ort` (Silero, M3), `wayland-client` + `smithay-client-toolkit` (layer-shell, M3)
- Protocols: `wlr-layer-shell` (https://gitlab.freedesktop.org/wlroots/wlr-protocols) · WLR `data-control` (clipboard)
- Whisper silence hallucinations — community corpus of 135 collected phrases: https://www.reddit.com/r/LocalLLaMA/comments/1rlqfd7/ · background on the training-data cause: https://metawhisp.com/blog/whisper-hallucination-silence-fix/
- whisper.cpp C API anti-hallucination knobs (`suppress_nst`, `suppress_blank`, `initial_prompt`, `no_timestamps`): `include/whisper.h`, verified against current master (note: the repo was restructured in 2026 — header moved to `include/`)
