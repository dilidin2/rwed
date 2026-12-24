//! XDG paths for rwed (config / data / runtime).

use std::path::PathBuf;

fn xdg(var: &str, home_fallback: &str) -> PathBuf {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
            PathBuf::from(home).join(home_fallback)
        }
    }
}

/// `~/.config/rwed/rwed.toml`
pub fn config_file() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
        .join("rwed")
        .join("rwed.toml")
}

/// `~/.local/share/rwed/models/`
pub fn models_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
        .join("rwed")
        .join("models")
}

/// `$XDG_RUNTIME_DIR/rwed/` — session state visible to waybar.
pub fn runtime_dir() -> PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(v) if !v.is_empty() => PathBuf::from(v).join("rwed"),
        _ => PathBuf::from("/tmp").join(format!("rwed-{}", std::process::id())),
    }
}

/// Lockfile for the flock-based session lock (no daemon).
pub fn lock_file() -> PathBuf {
    runtime_dir().join("rwed.lock")
}

/// Written while a session is armed; waybar polls it for the indicator.
pub fn active_file() -> PathBuf {
    runtime_dir().join("active")
}

/// Per-session log (truncated at each session start) — diagnostics for
/// VAD behaviour, transcripts and injection results.
pub fn session_log() -> PathBuf {
    runtime_dir().join("session.log")
}
