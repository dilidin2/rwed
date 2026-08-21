//! Model management (SPEC §7): list, download (curl, resumable, with
//! progress), sha256 verification, removal.
//!
//! The sha256 of each model is computed at download time and cached in
//! `sha256.json` next to the models; `rwed doctor` recomputes on demand.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, Context, Result};

use crate::config::Config;
use crate::paths;

/// ~/.local/share/rwed/models/<name>.bin
pub fn model_path(name: &str) -> String {
    paths::models_dir()
        .join(format!("{name}.bin"))
        .to_string_lossy()
        .to_string()
}

pub fn sha_cache() -> PathBuf {
    paths::models_dir().join("sha256.json")
}

/// Official whisper.cpp model files (ggerganov's HF mirror).
pub fn model_url(name: &str) -> String {
    format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{name}.bin")
}

/// A CLI model name, resolved to a concrete whisper.cpp file.
pub struct ResolvedModel {
    /// Concrete model name (ggml-{model}.bin), e.g. "small" or "small.en".
    pub model: String,
    /// Some(lang) when the input was a language alias ("it", "fr", …) or a
    /// "<lang>-<size>" pair ("it-turbo").
    pub language: Option<String>,
}

/// Model sizes accepted after a language code ("it-turbo" → "turbo").
const MODEL_SIZES: [&str; 9] = [
    "tiny", "base", "small", "medium", "large", "large-v1", "large-v2", "large-v3", "turbo",
];

/// Resolve a CLI model name into a concrete model.
///
/// - "en"          → small.en (the built-in default)
/// - "<lang>"      → small, the multilingual model (Italian, French, …);
///                   whisper has no per-language files, the multilingual
///                   models cover every language
/// - "<lang>-<size>" → that size, multilingual ("it-turbo" → turbo)
/// - anything else passes through unchanged ("small", "large-v3-turbo",
///   "medium-q5_0", …)
///
/// Official model names never start with a 2–3-letter language code followed
/// by a dash, so the alias syntax cannot collide with a real name.
pub fn resolve_name(input: &str) -> ResolvedModel {
    let s = input.trim().to_lowercase();
    if s == "en" {
        return ResolvedModel { model: "small.en".into(), language: None };
    }
    let ascii_alpha = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphabetic());
    if ascii_alpha(&s) {
        // A bare 2–3-letter word is treated as a language code.
        if (2..=3).contains(&s.len()) {
            return ResolvedModel {
                model: "small".into(),
                language: Some(s),
            };
        }
        // Bare official sizes pass through ("small", "turbo", …).
        return ResolvedModel { model: input.trim().into(), language: None };
    }
    if let Some((lang, rest)) = s.split_once('-') {
        if ascii_alpha(lang) && (2..=3).contains(&lang.len()) && MODEL_SIZES.contains(&rest) {
            return ResolvedModel {
                model: rest.to_string(),
                language: Some(lang.to_string()),
            };
        }
    }
    // Passthrough: official names ("large-v3-turbo"), quantized variants
    // ("medium-q5_0"), anything we don't recognize.
    ResolvedModel {
        model: input.trim().into(),
        language: None,
    }
}

pub fn list_models() -> Vec<(String, u64)> {
    let dir = paths::models_dir();
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "bin") {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push((
                p.file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
                size,
            ));
        }
    }
    out.sort();
    out
}

fn load_sha() -> serde_json::Value {
    fs::read_to_string(sha_cache())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Object(serde_json::Map::new()))
}

fn save_sha(v: &serde_json::Value) -> Result<()> {
    let dir = paths::models_dir();
    fs::create_dir_all(&dir).context("creating models dir")?;
    fs::write(sha_cache(), serde_json::to_string_pretty(v)?)
        .context("writing sha256.json")
}

fn sha256_file(path: &Path) -> Result<String> {
    use std::io::{BufReader, Read};
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut reader = BufReader::new(fs::File::open(path).with_context(|| {
        format!("opening {} for sha256", path.display())
    })?);
    let mut buf = [0u8; 1 << 16];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub fn download(name: &str) -> Result<String> {
    let dir = paths::models_dir();
    fs::create_dir_all(&dir).context("creating models dir")?;
    let dest = dir.join(format!("{name}.bin"));

    // Already there and verified?
    if dest.exists() {
        let sha = sha256_file(&dest)?;
        let known = load_sha();
        if known.get(name).and_then(|v| v.as_str()) == Some(sha.as_str()) {
            return Ok(format!("{} is already up to date", dest.display()));
        }
        println!("local copy changed; re-verifying…");
    }

    let url = model_url(name);
    let tmp = dir.join(format!("{name}.bin.part"));
    println!("downloading {name}");
    println!("  {url}");
    // curl: -L redirects, -C - resume, --no-progress is off (we keep the
    // progress bar on stderr so the user sees it live).
    let status = Command::new("curl")
        .args([
            "-fL",
            "-C", "-",
            "--retry",
            "3",
            "-o",
            &tmp.to_string_lossy(),
            &url,
        ])
        .stderr(Stdio::inherit())
        .stdout(Stdio::null())
        .status()
        .context("spawning curl (is it installed?)")?;
    if !status.success() {
        // curl -C - fails when the partial file is not a prefix (server
        // mismatch); retry fresh.
        if tmp.exists() {
            println!("resuming failed, restarting download…");
            let _ = fs::remove_file(&tmp);
            let status = Command::new("curl")
                .args(["-fL", "--retry", "3", "-o", &tmp.to_string_lossy(), &url])
                .stderr(Stdio::inherit())
                .stdout(Stdio::null())
                .status()
                .context("spawning curl (retry)")?;
            if !status.success() {
                let _ = fs::remove_file(&tmp);
                return Err(anyhow!("curl failed (exit {status})"));
            }
        } else {
            return Err(anyhow!("curl failed (exit {status})"));
        }
    }

    let sha = sha256_file(&tmp)?;
    println!("sha256: {sha}");

    fs::rename(&tmp, &dest).context("moving model into place")?;

    let mut known = load_sha();
    let obj = known
        .as_object_mut()
        .ok_or_else(|| anyhow!("sha256.json is corrupt"))?;
    obj.insert(name.to_string(), serde_json::Value::String(sha.clone()));
    save_sha(&known)?;

    let size = fs::metadata(&dest)?.len();
    Ok(format!(
        "installed {} ({} MiB, sha256 {sha})",
        dest.display(),
        size / (1024 * 1024)
    ))
}

pub fn verify(name: &str) -> Result<(String, bool)> {
    let mpath = model_path(name);
    let p = Path::new(&mpath);
    if !p.exists() {
        return Err(anyhow!("model {name} not found"));
    }
    let sha = sha256_file(p)?;
    let known = load_sha();
    let ok = known.get(name).and_then(|v| v.as_str()) == Some(sha.as_str());
    Ok((sha, ok))
}

pub fn remove(name: &str) -> Result<()> {
    let mpath = model_path(name);
    let p = Path::new(&mpath);
    if !p.exists() {
        return Err(anyhow!("model {name} not found"));
    }
    // SPEC §7: refuse to remove the active default model.
    let cfg = Config::load()?;
    if cfg.model == name {
        return Err(anyhow!(
            "'{name}' is the active model (config `model`) — change \
             ~/.config/rwed/rwed.toml first"
        ));
    }
    fs::remove_file(p).with_context(|| format!("removing {}", p.display()))?;
    let mut known = load_sha();
    if let Some(obj) = known.as_object_mut() {
        obj.remove(name);
        save_sha(&known)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_name;

    #[test]
    fn bare_language_code_maps_to_multilingual_small() {
        for code in ["it", "fr", "de", "pt", "zh"] {
            let r = resolve_name(code);
            assert_eq!(
                (r.model.as_str(), r.language.as_deref()),
                ("small", Some(code)),
                "code {code}"
            );
        }
        // Case-insensitive, surrounding whitespace trimmed.
        let r = resolve_name("  IT ");
        assert_eq!((r.model.as_str(), r.language.as_deref()), ("small", Some("it")));
    }

    #[test]
    fn lang_size_pairs_map_to_that_size() {
        for (input, size) in [
            ("it-turbo", "turbo"),
            ("it-base", "base"),
            ("it-small", "small"),
            ("es-medium", "medium"),
            ("de-large-v3", "large-v3"),
        ] {
            let r = resolve_name(input);
            assert_eq!(
                (r.model.as_str(), r.language.as_deref()),
                (size, Some(&input[..2])),
                "input {input}"
            );
        }
    }

    #[test]
    fn en_is_the_english_default() {
        let r = resolve_name("en");
        assert_eq!((r.model.as_str(), r.language.as_deref()), ("small.en", None));
    }

    #[test]
    fn official_names_pass_through_unchanged() {
        for name in [
            "small",
            "small.en",
            "base",
            "turbo",
            "large-v3-turbo",
            "medium-q5_0",
            "tiny.en-q8_0",
        ] {
            let r = resolve_name(name);
            assert_eq!(r.model, name, "name {name} must pass through");
            assert!(r.language.is_none(), "name {name} must not gain a language");
        }
    }
}
