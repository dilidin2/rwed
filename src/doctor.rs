//! `rwed doctor`: environment verification (SPEC §10), M0 gate.
//!
//! Every probe degrades to a warning — the purpose of doctor is to show
//! what's broken *and why*, not to fail on the first missing thing.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use crate::config::Config;
use crate::model;
use crate::paths;

pub struct Report {
    pub all_ok: bool,
    pub lines: Vec<(Status, String)>,
}

#[derive(PartialEq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    #[allow(dead_code)]
    fn tag(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

fn run(cmd: &str, args: &[&str]) -> Option<Output> {
    Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()
}

pub fn run_doctor(quiet: bool) -> Report {
    let mut r = Report {
        all_ok: true,
        lines: Vec::new(),
    };
    let cfg = Config::load().unwrap_or_default();

    macro_rules! add {
        ($s:expr, $msg:expr) => {{
            if $s == Status::Fail {
                r.all_ok = false;
            }
            r.lines.push(($s, $msg.to_string()));
        }};
    }

    // --- 1. display environment -------------------------------------------
    match std::env::var("WAYLAND_DISPLAY") {
        Ok(d) if !d.is_empty() => add!(Status::Ok, format!("WAYLAND_DISPLAY={d}")),
        _ => {
            if std::env::var("DISPLAY").is_ok() {
                add!(
                    Status::Warn,
                    "no Wayland, X11 detected — clipboard and compositor IPC won't work"
                );
            } else {
                add!(
                    Status::Fail,
                    "neither WAYLAND_DISPLAY nor DISPLAY is set (run inside a session)"
                );
            }
        }
    }

    // --- 2. compositor IPC ---------------------------------------------------
    match crate::focus::backend() {
        "niri" => match run("niri", &["msg", "-j", "version"]) {
            Some(out) if out.status.success() => {
                let ver = serde_json::from_slice::<serde_json::Value>(&out.stdout)
                    .ok()
                    .and_then(|v| {
                        v.get("compositor")
                            .and_then(|c| c.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "?".to_string());
                add!(Status::Ok, format!("niri IPC reachable (niri {ver})"));
            }
            Some(_) => add!(
                Status::Fail,
                "niri binary found but `niri msg` failed — is a niri session running ($NIRI_SOCKET)?"
            ),
            None => add!(
                Status::Fail,
                "$NIRI_SOCKET set but the `niri` binary is not in PATH"
            ),
        },
        _ => match run("swaymsg", &["-t", "get_tree"]) {
            Some(out) if out.status.success() => add!(Status::Ok, "swaymsg reachable (Sway)"),
            Some(_) => add!(
                Status::Fail,
                "swaymsg exists but get_tree failed — not a Sway session?"
            ),
            None => add!(
                Status::Fail,
                "swaymsg not found — is Sway installed? (apt install sway)"
            ),
        },
    }

    // Focused-window app_id through the active backend (focus::focused_class).
    match crate::focus::focused_class() {
        Some(class) => add!(Status::Ok, format!("focused window app_id: {class}")),
        None => add!(
            Status::Warn,
            "no focused-window app_id (nothing focused, or compositor IPC silent)"
        ),
    }

    // --- 3. notify-send ------------------------------------------------------
    match run("notify-send", &["--help"]) {
        Some(_) => add!(Status::Ok, "notify-send available"),
        None => add!(
            Status::Warn,
            "notify-send missing — notifications disabled (libnotify-bin)"
        ),
    }

    // --- 4. uinput ------------------------------------------------------------
    {
        let dev = Path::new("/dev/uinput");
        match std::fs::metadata(dev) {
            Ok(meta) => {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                // The real test: can this process OPEN the device for
                // writing? (A plain open has no side effects — nothing is
                // created until the UI_DEV_CREATE ioctl.) fs::read is the
                // wrong probe: read access on /dev/uinput is not what the
                // virtual keyboard needs, and it can fail even when write
                // works.
                match std::fs::OpenOptions::new()
                    .write(true)
                    .open(dev)
                {
                    Ok(_) => add!(
                        Status::Ok,
                        format!("/dev/uinput writable (mode {mode:o}) — virtual keyboard ok")
                    ),
                    Err(e) => add!(
                        Status::Warn,
                        format!(
                            "/dev/uinput not writable (mode {mode:o}, {e}) — virtual keyboard disabled.\n\
                             fix (one-time, needs sudo):\n  \
                             sudo cp scripts/90-rwed-uinput.rules /etc/udev/rules.d/\n  \
                             sudo usermod -aG input $USER   # then re-login\n  \
                             sudo udevadm control --reload && sudo udevadm trigger\n\
                             Fallback: config paste_mode = \"type\" won't work either;\n\
                             rwed will put text on the clipboard and ask for a manual Ctrl+V."
                        )
                    ),
                }
            }
            Err(_) => add!(
                Status::Fail,
                "/dev/uinput missing — kernel CONFIG_UI? module uinput not loaded?"
            ),
        }
    }

    // --- 5. audio --------------------------------------------------------------
    {
        let ok = matches!(run("pw-record", &["--help"]), Some(o) if o.status.success())
            || run("pactl", &["info"]).is_some()
            || run("pulseserver", &["-v"]).is_some();
        if ok {
            add!(Status::Ok, "PipeWire/Pulse audio present");
        } else {
            add!(
                Status::Warn,
                "no PipeWire/Pulse tool found — audio capture may fail (cpal uses ALSA directly)"
            );
        }
        // real probe: open the configured input through cpal
        match crate::audio::audio_probe(cfg.input_device.as_deref()) {
            Ok(info) => add!(
                Status::Ok,
                match &cfg.input_device {
                    Some(name) => format!("input '{name}': {info}"),
                    None => format!("default input: {info}"),
                }
            ),
            Err(e) => add!(
                Status::Warn,
                format!(
                    "input probe failed: {e:#} — set input_device in rwed.toml (substring of the device name)"
                )
            ),
        }
    }

    // --- 6. GPU / Vulkan ---------------------------------------------------------
    {
        match run("vulkaninfo", &["--summary"]) {
            Some(out) if out.status.success() => {
                let s = String::from_utf8_lossy(&out.stdout);
                let devs: Vec<&str> = s
                    .lines()
                    .filter(|l| l.contains("apiVersion") || l.contains("deviceName"))
                    .map(|l| l.trim())
                    .collect();
                add!(
                    Status::Ok,
                    format!(
                        "Vulkan loader OK:\n{}",
                        devs.join("\n")
                            .lines()
                            .map(|l| format!("  {l}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                );
            }
            Some(_) => add!(
                Status::Warn,
                "vulkaninfo present but the loader failed (driver issue?)"
            ),
            None => add!(
                Status::Warn,
                "vulkaninfo not found (vulkan-tools) — cannot enumerate devices;\n\
                 `rwed bench` will show whether the Vulkan backend actually loads"
            ),
        }

        // Loader library check (the full backend test is `rwed bench`).
        if Path::new("/usr/lib/x86_64-linux-gnu/libvulkan.so.1").exists() {
            add!(Status::Ok, "libvulkan.so.1 present (loader)");
        } else {
            add!(
                Status::Warn,
                "libvulkan.so.1 not found — Vulkan backend will fail; CPU fallback only (apt install libvulkan1)"
            );
        }
    }

    // --- 7. model ------------------------------------------------------------------
    {
        let p = model::model_path(&cfg.model);
        match Path::new(&p).exists() {
            true => {
                add!(Status::Ok, format!("model present: {p}"));
                if let Ok((sha, verified)) = model::verify(&cfg.model) {
                    if verified {
                        add!(Status::Ok, format!("sha256 verified: {sha}"));
                    } else {
                        add!(
                            Status::Warn,
                            format!("sha256 mismatch or unknown: {sha} (re-download: rwed model download {})", cfg.model)
                        );
                    }
                }
            }
            false => add!(
                Status::Fail,
                format!(
                    "model '{}' not found — run: rwed model download {}",
                    cfg.model, cfg.model
                )
            ),
        }
    }

    // --- 7b. LLM refine endpoint (only when enabled) ----------------------------
    if cfg.llm.is_enabled() {
        // Reachability hint only: GET {base}/models with a short timeout.
        // The refine pass is best-effort by design (falls back to the raw
        // transcript), so problems here are warnings, not failures.
        let base = cfg
            .llm
            .completions_url()
            .trim_end_matches("/chat/completions")
            .to_string();
        let models_url = format!("{base}/models");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(5)))
            .build()
            .into();
        let mut req = agent.get(&models_url);
        if !cfg.llm.api_key.trim().is_empty() {
            req = req.header(
                "Authorization",
                format!("Bearer {}", cfg.llm.api_key.trim()),
            );
        }
        match req.call() {
            Ok(mut resp) if (200..300).contains(&resp.status().as_u16()) => {
                // Try to confirm the configured model actually exists.
                // OpenAI-style servers list `data[].id`; llama.cpp's native
                // /models lists `models[].model` (and `.name`).
                let body = resp.body_mut().read_to_string().unwrap_or_default();
                let v = serde_json::from_str::<serde_json::Value>(&body).ok();
                let listed: Vec<String> = v
                    .as_ref()
                    .map(|v| {
                        let mut out = Vec::new();
                        if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                            for m in arr {
                                if let Some(id) = m.get("id").and_then(|i| i.as_str()) {
                                    out.push(id.to_string());
                                }
                            }
                        }
                        if let Some(arr) = v.get("models").and_then(|d| d.as_array()) {
                            for m in arr {
                                for key in ["model", "name", "id"] {
                                    if let Some(s) = m.get(key).and_then(|i| i.as_str()) {
                                        out.push(s.to_string());
                                    }
                                }
                            }
                        }
                        out
                    })
                    .unwrap_or_default();
                let known = listed.iter().any(|s| s == &cfg.llm.model);
                if known {
                    add!(
                        Status::Ok,
                        format!(
                            "llm refine endpoint ok: {models_url} — model '{}' found",
                            cfg.llm.model
                        )
                    );
                } else {
                    add!(
                        Status::Warn,
                        format!(
                            "llm refine endpoint reachable ({models_url}) but model '{}' not listed — check the name",
                            cfg.llm.model
                        )
                    );
                }
            }
            Ok(resp) => add!(
                Status::Warn,
                format!(
                    "llm refine endpoint {models_url} → HTTP {} (raw transcript will be pasted)",
                    resp.status().as_u16()
                )
            ),
            Err(e) => add!(
                Status::Warn,
                format!(
                    "llm refine endpoint unreachable: {models_url} ({e}) — raw transcript will be pasted"
                )
            ),
        }
    }

    // --- 8. runtime dir ------------------------------------------------------------
    {
        let dir = paths::runtime_dir();
        match std::fs::create_dir_all(&dir) {
            Ok(()) => add!(Status::Ok, format!("runtime dir ok: {}", dir.display())),
            Err(e) => add!(
                Status::Fail,
                format!("runtime dir not creatable: {e} (XDG_RUNTIME_DIR?)")
            ),
        }
        // lockfile sanity: try the lock briefly.
        match crate::toggle::lock_probe() {
            crate::toggle::LockProbe::Free => {
                add!(Status::Ok, "flock on lockfile works (no session running)")
            }
            crate::toggle::LockProbe::Busy => add!(
                Status::Warn,
                "lockfile held — a session is running (or a very recent one)"
            ),
            crate::toggle::LockProbe::Error(e) => {
                add!(Status::Fail, format!("lockfile unusable: {e}"))
            }
        }
    }

    if !quiet {
        print_report(&r);
    }
    r
}

pub fn print_report(r: &Report) {
    println!("rwed doctor");
    println!("==========");
    for (s, msg) in &r.lines {
        let tag = match s {
            Status::Ok => "\x1b[32mok  \x1b[0m",
            Status::Warn => "\x1b[33mwarn\x1b[0m",
            Status::Fail => "\x1b[31mfail\x1b[0m",
        };
        for (i, line) in msg.lines().enumerate() {
            let prefix = if i == 0 {
                format!("[{tag}]")
            } else {
                "       ".to_string()
            };
            println!("{prefix}  {line}");
        }
    }
    println!(
        "\nresult: {}",
        if r.all_ok {
            "all good"
        } else {
            "fix the [fail] items (warnings are optional)"
        }
    );
}
