//! Model management (SPEC §7): list, download (curl, resumable, with
//! progress), sha256 verification, removal.
//!
//! One model family ships: the parakeet TDT 0.6B v3 int8 ONNX bundle
//! (sherpa-onnx export). A "model" is a directory under the models dir
//! holding encoder/decoder/joiner graphs plus tokens.txt; the sha256
//! cache stores one digest per file.
//!
//! Legacy whisper names ("small.en", "it-turbo", …) and language aliases
//! resolve to the single bundle: there is exactly one model now.
//!
//! The sha256 of each file is computed at download time and cached in
//! `sha256.json` next to the models; `rwed doctor` recomputes on demand.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, Context, Result};

use crate::config::Config;
use crate::paths;

/// Canonical name of the shipped model (directory under the models dir).
pub const DEFAULT_MODEL: &str = "parakeet-v3";

/// HuggingFace repo of the sherpa-onnx int8 export of parakeet-tdt-0.6b-v3.
const BUNDLE_REPO: &str = "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";

/// Bundle files, downloaded and verified one by one.
const BUNDLE_FILES: [&str; 4] = [
    "encoder.int8.onnx",
    "decoder.int8.onnx",
    "joiner.int8.onnx",
    "tokens.txt",
];

/// ~/.local/share/rwed/models/<name>/ (one directory per bundle)
pub fn model_path(name: &str) -> String {
    paths::models_dir()
        .join(canonical_name(name))
        .to_string_lossy()
        .to_string()
}

/// Map any CLI/config model name to the canonical bundle name.
/// Parakeet-family names pass through (room for future variants);
/// everything else (legacy whisper sizes, language aliases, typos) folds
/// into the single shipped model.
pub fn canonical_name(input: &str) -> String {
    let s = input.trim().to_lowercase();
    if s.contains("parakeet") {
        s
    } else {
        DEFAULT_MODEL.to_string()
    }
}

/// A CLI model name, resolved to a concrete bundle.
pub struct ResolvedModel {
    /// Canonical bundle name, e.g. "parakeet-v3".
    pub model: String,
    /// Always None: the bundle is multilingual and picks the language
    /// internally. Kept for CLI compatibility (main.rs prints a usage
    /// hint when it is Some).
    pub language: Option<String>,
}

/// Resolve a CLI model name into the single shipped bundle.
pub fn resolve_name(input: &str) -> ResolvedModel {
    ResolvedModel {
        model: canonical_name(input),
        language: None,
    }
}

fn bundle_url(file: &str) -> String {
    format!("https://huggingface.co/{BUNDLE_REPO}/resolve/main/{file}")
}

pub fn list_models() -> Vec<(String, u64)> {
    let dir = paths::models_dir();
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            let size = dir_size(&p);
            out.push((
                p.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
                size,
            ));
        }
    }
    out.sort();
    out
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = fs::read_dir(p) else {
        return total;
    };
    for e in rd.flatten() {
        let path = e.path();
        match fs::metadata(&path) {
            Ok(m) if m.is_dir() => total += dir_size(&path),
            Ok(m) => total += m.len(),
            Err(_) => {}
        }
    }
    total
}

fn sha_cache() -> PathBuf {
    paths::models_dir().join("sha256.json")
}

fn load_sha() -> serde_json::Value {
    fs::read_to_string(sha_cache())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()))
}

fn save_sha(v: &serde_json::Value) -> Result<()> {
    let dir = paths::models_dir();
    fs::create_dir_all(&dir).context("creating models dir")?;
    fs::write(sha_cache(), serde_json::to_string_pretty(v)?).context("writing sha256.json")
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::{BufReader, Read};
    let mut hasher = Sha256::new();
    let mut reader = BufReader::new(
        fs::File::open(path).with_context(|| format!("opening {} for sha256", path.display()))?,
    );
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

/// Download one URL into `tmp` with curl: resume first, restart fresh if
/// the partial file is not a prefix the server accepts.
fn curl_download(url: &str, tmp: &Path) -> Result<()> {
    let tmp_s = tmp.to_string_lossy().to_string();
    let resume = Command::new("curl")
        .args(["-fL", "-C", "-", "--retry", "3", "-o", &tmp_s, url])
        .stderr(Stdio::inherit())
        .stdout(Stdio::null())
        .status();
    if matches!(&resume, Ok(s) if s.success()) {
        return Ok(());
    }
    let _ = fs::remove_file(tmp);
    println!("resuming failed, restarting download…");
    let fresh = Command::new("curl")
        .args(["-fL", "--retry", "3", "-o", &tmp_s, url])
        .stderr(Stdio::inherit())
        .stdout(Stdio::null())
        .status()
        .context("spawning curl (is it installed?)")?;
    if !fresh.success() {
        let _ = fs::remove_file(tmp);
        return Err(anyhow!("curl failed (exit {fresh})"));
    }
    Ok(())
}

pub fn download(name: &str) -> Result<String> {
    let name = canonical_name(name);
    let dir = PathBuf::from(model_path(&name));
    fs::create_dir_all(&dir).context("creating models dir")?;

    // What is already on disk and still matches the cache?
    let mut known = load_sha();
    let mut shas: serde_json::Map<String, serde_json::Value> = known
        .get(&name)
        .and_then(|o| o.as_object())
        .cloned()
        .unwrap_or_default();
    let mut missing: Vec<&str> = Vec::new();
    for f in BUNDLE_FILES {
        let p = dir.join(f);
        let cached_ok =
            p.exists() && shas.get(f).and_then(|v| v.as_str()) == sha256_file(&p).ok().as_deref();
        if !cached_ok {
            missing.push(f);
        }
    }
    if missing.is_empty() {
        return Ok(format!("{name} is already up to date ({})", dir.display()));
    }

    for f in &missing {
        let url = bundle_url(f);
        println!("downloading {f}");
        println!("  {url}");
        let tmp = dir.join(format!("{f}.part"));
        curl_download(&url, &tmp)?;
        let sha = sha256_file(&tmp)?;
        println!("  sha256: {sha}");
        fs::rename(&tmp, dir.join(f)).context("moving model file into place")?;
        shas.insert((*f).to_string(), serde_json::Value::String(sha));
        // Persist after every file so an interrupted download resumes.
        known
            .as_object_mut()
            .ok_or_else(|| anyhow!("sha256.json is corrupt"))?
            .insert(name.clone(), serde_json::Value::Object(shas.clone()));
        save_sha(&known)?;
    }

    let size: u64 = BUNDLE_FILES
        .iter()
        .filter_map(|f| fs::metadata(dir.join(f)).ok())
        .map(|m| m.len())
        .sum();
    Ok(format!(
        "installed {name} ({} MiB) in {}",
        size / (1024 * 1024),
        dir.display()
    ))
}

pub fn verify(name: &str) -> Result<(String, bool)> {
    let name = canonical_name(name);
    let dir = PathBuf::from(model_path(&name));
    if !dir.exists() {
        return Err(anyhow!("model {name} not found"));
    }
    let known = load_sha();
    let mut parts: Vec<String> = Vec::new();
    let mut all_ok = true;
    for f in BUNDLE_FILES {
        let sha = match sha256_file(&dir.join(f)) {
            Ok(s) => s,
            Err(e) => {
                all_ok = false;
                parts.push(format!("{f}=missing ({e})"));
                continue;
            }
        };
        let cached_ok = known
            .get(&name)
            .and_then(|o| o.get(f))
            .and_then(|v| v.as_str())
            == Some(sha.as_str());
        if !cached_ok {
            all_ok = false;
        }
        parts.push(format!("{f}={sha}"));
    }
    Ok((parts.join("; "), all_ok))
}

pub fn remove(name: &str) -> Result<()> {
    let name = canonical_name(name);
    let dir = PathBuf::from(model_path(&name));
    if !dir.exists() {
        return Err(anyhow!("model {name} not found"));
    }
    // SPEC §7: refuse to remove the active default model.
    let cfg = Config::load()?;
    if canonical_name(&cfg.model) == name {
        return Err(anyhow!(
            "'{name}' is the active model (config `model`) — change \
             ~/.config/rwed/rwed.toml first"
        ));
    }
    fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    let mut known = load_sha();
    if let Some(obj) = known.as_object_mut() {
        obj.remove(&name);
        save_sha(&known)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_and_alias_names_fold_into_the_bundle() {
        for input in [
            "",
            "small.en",
            "small",
            "it",
            "IT",
            "it-turbo",
            "turbo",
            "large-v3",
            "medium-q5_0",
            "garbage",
        ] {
            assert_eq!(canonical_name(input), DEFAULT_MODEL, "input {input:?}");
        }
    }

    #[test]
    fn parakeet_names_pass_through() {
        assert_eq!(canonical_name("Parakeet-V3"), "parakeet-v3");
        assert_eq!(
            canonical_name("sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"),
            "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"
        );
    }

    #[test]
    fn resolve_name_never_claims_a_language() {
        let r = resolve_name("it");
        assert_eq!(r.model, DEFAULT_MODEL);
        assert_eq!(r.language, None);
    }

    #[test]
    fn bundle_urls_point_at_the_int8_export() {
        assert_eq!(
            bundle_url("tokens.txt"),
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/tokens.txt"
        );
    }
}
