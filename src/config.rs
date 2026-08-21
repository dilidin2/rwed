//! rwed.toml loading + built-in defaults.

use std::fs;

use serde::Deserialize;

use crate::llm::LlmConfig;
use crate::paths;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub model: String,
    pub device: String, // auto | vulkan | cpu
    pub gpu_device: i32,
    /// Substring match on the PipeWire/ALSA input device name. None = system default.
    pub input_device: Option<String>,
    pub silence_commit_s: f32,
    pub max_record_s: f32,
    pub vad_speech_margin_db: f32,
    pub vad_silence_margin_db: f32,
    pub vad_arm_frames: u32,
    pub paste_mode: String, // auto | clipboard | type
    pub clipboard_restore: bool,
    pub terminal_classes: Vec<String>,
    pub language: String,
    pub initial_prompt: String,
    pub extra_hallucinations: Vec<String>,
    /// Optional LLM refine pass (OpenAI-compatible endpoint).
    pub llm: LlmConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: "small.en".into(),
            device: "auto".into(),
            gpu_device: 0,
            input_device: None,
            silence_commit_s: 5.0,
            max_record_s: 60.0,
            vad_speech_margin_db: 12.0,
            vad_silence_margin_db: 6.0,
            vad_arm_frames: 3,
            paste_mode: "auto".into(),
            clipboard_restore: true,
            terminal_classes: vec![
                "foot".into(),
                "wezterm".into(),
                "alacritty".into(),
                "kitty".into(),
                "ghostty".into(),
                "konsole".into(),
                "xterm".into(),
                "gnome-terminal".into(),
                "urxvt".into(),
                "rio".into(),
                "tilix".into(),
                "contour".into(),
            ],
            language: "en".into(),
            initial_prompt: String::new(),
            extra_hallucinations: Vec::new(),
            llm: LlmConfig::default(),
        }
    }
}

impl Config {
    /// Load ~/.config/rwed/rwed.toml, merged over defaults.
    /// A missing file is auto-created from the shipped annotated template
    /// (so users can discover and edit every knob); a malformed one is an
    /// error (we'd rather fail loudly than silently ignore their settings).
    pub fn load() -> anyhow::Result<Config> {
    let path = paths::config_file();
    let mut cfg = Config::default();
    if !path.exists() {
        // Best-effort: never block a session on config scaffolding.
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, CONFIG_TEMPLATE);
    }
    if path.exists() {
        let text = fs::read_to_string(&path)?;
        cfg = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("{}: {}", path.display(), e))?;
    }
    // CLI overrides (SPEC §7): set by main() before fork() and inherited
    // by the session child, so `rwed --model turbo` reaches the session.
    if let Ok(m) = std::env::var("RWED_MODEL") {
        if !m.trim().is_empty() {
            cfg.model = m.trim().to_string();
        }
    }
    if let Ok(d) = std::env::var("RWED_DEVICE") {
        if !d.trim().is_empty() {
            cfg.device = d.trim().to_string();
        }
    }
    // `--no-llm` escape hatch (set by main before fork, inherited by the
    // session child): disable the refine pass for this run only.
    if std::env::var("RWED_NO_LLM")
        .ok()
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        cfg.llm.enabled = false;
    }
    // sanity
    match cfg.paste_mode.as_str() {
        "auto" | "clipboard" | "type" => {}
        other => anyhow::bail!("paste_mode must be auto|clipboard|type, got {other:?}"),
    }
    match cfg.device.as_str() {
        "auto" | "vulkan" | "cpu" => {}
        other => anyhow::bail!("device must be auto|vulkan|cpu, got {other:?}"),
    }
    if !(1.0..=30.0).contains(&cfg.silence_commit_s) {
        anyhow::bail!("silence_commit_s out of range (1..=30): {}", cfg.silence_commit_s);
    }
    if !(5.0..=300.0).contains(&cfg.max_record_s) {
        anyhow::bail!("max_record_s out of range (5..=300): {}", cfg.max_record_s);
    }
    if cfg.llm.enabled && (cfg.llm.url.trim().is_empty() || cfg.llm.model.trim().is_empty()) {
        anyhow::bail!(
            "llm.enabled = true but llm.url and llm.model are required (see config/rwed.toml.example)"
        );
    }
    Ok(cfg)
    }
}


/// Shipped on first run as ~/.config/rwed/rwed.toml.
const CONFIG_TEMPLATE: &str = include_str!("../config/rwed.toml.example");

/// The built-in hallucination blacklist (shipped in the binary) plus
/// any phrases the user appended via config. See assets/hallucinations.txt.
pub fn hallucination_list(cfg: &Config) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for line in include_str!("../assets/hallucinations.txt").lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        list.push(line.to_string());
    }
    list.extend(cfg.extra_hallucinations.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    list
}
