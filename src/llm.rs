//! Optional LLM post-processing ("refine") pass.
//!
//! After Whisper produces a transcript, the text is sent to any
//! OpenAI-compatible `/v1/chat/completions` endpoint (llama.cpp
//! `llama-server`, Ollama, LM Studio, vLLM, …) with a strict system
//! prompt: fix *only* obvious speech-recognition errors, never change
//! content or language, and reply with bare corrected text.
//!
//! The pass is entirely best-effort. If the endpoint is down, slow, or
//! returns anything that doesn't look like corrected text, `refine`
//! returns `None` and the caller falls back to the raw Whisper
//! transcript — dictation must never fail because of the LLM.

use std::time::Duration;

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Master switch. Off by default (the refine pass is opt-in).
    pub enabled: bool,
    /// Base URL of the OpenAI-compatible server. Any of the three forms is
    /// accepted: root (`http://127.0.0.1:8080`), `…/v1`, or the full
    /// `…/v1/chat/completions` path.
    pub url: String,
    /// Model name, exactly as the server lists it (the `model` field of
    /// its `/v1/models` response).
    pub model: String,
    /// Optional API key, sent as `Authorization: Bearer …`. Most local
    /// servers don't need one.
    pub api_key: String,
    /// Hard cap on the LLM call; on timeout the raw transcript is pasted.
    pub timeout_s: u64,
    /// Sampling temperature. Kept low on purpose: we want a faithful
    /// correction, not a rewrite.
    pub temperature: f32,
    /// Cap on the completion length (tokens). Generous on purpose: the
    /// completion includes the model's reasoning/thinking tokens as well,
    /// which come out of the same budget.
    pub max_tokens: u32,
    /// System-prompt override. Empty → the built-in prompt below.
    pub system_prompt: String,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            model: String::new(),
            api_key: String::new(),
            timeout_s: 10,
            temperature: 0.2,
            max_tokens: 2048,
            system_prompt: String::new(),
        }
    }
}

impl LlmConfig {
    /// Enabled *and* fully configured (a URL without a model is a broken
    /// setup, so treat it as disabled).
    pub fn is_enabled(&self) -> bool {
        self.enabled && !self.url.trim().is_empty() && !self.model.trim().is_empty()
    }

    /// The prompt actually used: the config override, or the built-in.
    pub fn system_prompt(&self) -> &str {
        if self.system_prompt.trim().is_empty() {
            DEFAULT_SYSTEM_PROMPT
        } else {
            &self.system_prompt
        }
    }

    /// Normalize the configured URL to a full chat-completions path.
    /// `http://host:8080` → `http://host:8080/chat/completions`; a URL that
    /// already ends in `/chat/completions` (with or without any prefix,
    /// e.g. `…/v1/chat/completions`) is used as-is.
    pub fn completions_url(&self) -> String {
        let u = self.url.trim().trim_end_matches('/');
        if u.ends_with("/chat/completions") {
            u.to_string()
        } else {
            format!("{u}/chat/completions")
        }
    }
}

/// The built-in system prompt. This is a *repair* step, not a writing
/// assistant: it fixes obvious ASR errors (garbled words, broken
/// punctuation, stutters), resolves self-corrections, and keeps English
/// words in English — but never changes the meaning or adds content.
pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are the post-processing stage of a local voice-dictation pipeline. \
You receive a raw speech-to-text transcript. Your job is to turn it into \
clean, readable text while preserving exactly what was said:
- replace words that are misrecognized, garbled, or nonsensical in context \
with the word that fits
- fix missing, broken, or duplicated punctuation and capitalization
- collapse stutters and repeated words (\"I I I think\" -> \"I think\")
- drop transcription artifacts (parentheses, bracketed sounds, stray symbols)

Self-corrections: when the speaker retracts or corrects something they just \
said, keep only the final version and drop the retracted part. Example: \
\"Ciao mi chiamo Matteo, no aspetta, in realta mi chiamo Marco\" -> \
\"Ciao, mi chiamo Marco.\" You may rearrange words minimally so the \
corrected sentence reads naturally.

Strict rules:
- Never translate. Keep the exact language of the input. Words spoken in \
English (technical terms, product names, code) stay in English — never \
render them in Italian or any other language.
- Never change the meaning and never add information that was not spoken.
- Keep names, brands, and technical terms as spoken when recognizable.
- Reply with the corrected text ONLY: no preamble, no explanation, no \
quotation marks, no markdown.";

/// Send `text` through the configured endpoint and return the corrected
/// text. Returns `None` when the pass is disabled or when anything fails
/// (network, timeout, HTTP error, bad JSON, empty or suspicious output) —
/// the caller then uses the raw transcript.
pub fn refine(cfg: &LlmConfig, text: &str) -> Option<String> {
    if !cfg.is_enabled() {
        return None;
    }
    let body = serde_json::json!({
        "model": cfg.model,
        "stream": false,
        "temperature": cfg.temperature,
        "max_tokens": cfg.max_tokens,
        "messages": [
            { "role": "system", "content": cfg.system_prompt() },
            { "role": "user", "content": text },
        ],
    });

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(cfg.timeout_s.max(1))))
        .build()
        .into();
    let mut req = agent
        .post(cfg.completions_url().as_str())
        .content_type("application/json");
    if !cfg.api_key.trim().is_empty() {
        req = req.header("Authorization", format!("Bearer {}", cfg.api_key.trim()));
    }

    let mut resp = match req.send_json(body) {
        Ok(r) => r,
        Err(e) => {
            log::info!("llm refine: request failed: {e}");
            return None;
        }
    };
    let status = resp.status().as_u16();
    let payload = match resp.body_mut().read_to_string() {
        Ok(s) => s,
        Err(e) => {
            log::info!("llm refine: no response body: {e}");
            return None;
        }
    };
    if !(200..300).contains(&status) {
        log::info!(
            "llm refine: HTTP {status}: {}",
            payload.chars().take(200).collect::<String>()
        );
        return None;
    }
    let v: serde_json::Value = match serde_json::from_str(&payload) {
        Ok(v) => v,
        Err(e) => {
            log::info!("llm refine: bad JSON: {e}");
            return None;
        }
    };
    let content = v
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())?;
    let out = content.trim().to_string();
    if out.is_empty() {
        log::info!("llm refine: empty completion — using raw transcript");
        return None;
    }
    // Guard against a chatty model rambling instead of correcting: a pure
    // repair pass should not balloon the text. If it does, treat it as a
    // failure and keep the raw transcript.
    if out.len() > text.len() * 2 + 128 {
        log::info!("llm refine: output suspiciously long — using raw transcript");
        return None;
    }
    log::info!("llm refine: {text:?} -> {out:?}");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_normalization() {
        let cases = [
            (
                "http://127.0.0.1:8080",
                "http://127.0.0.1:8080/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/",
                "http://127.0.0.1:8080/chat/completions",
            ),
            (
                "http://127.0.0.1:8080/v1/chat/completions/",
                "http://127.0.0.1:8080/v1/chat/completions",
            ),
            (
                "https://api.example.com",
                "https://api.example.com/chat/completions",
            ),
        ];
        for (url, expected) in cases {
            let c = LlmConfig {
                url: url.into(),
                ..LlmConfig::default()
            };
            assert_eq!(c.completions_url(), expected);
        }
    }

    #[test]
    fn enabled_requires_url_and_model() {
        let c = LlmConfig {
            enabled: true,
            url: String::new(),
            ..LlmConfig::default()
        };
        assert!(!c.is_enabled());
        let c = LlmConfig {
            enabled: true,
            url: "http://127.0.0.1:8080".into(),
            ..LlmConfig::default()
        };
        assert!(!c.is_enabled());
        let c = LlmConfig {
            enabled: true,
            url: "http://127.0.0.1:8080".into(),
            model: "qwen2.5-3b-instruct".into(),
            ..LlmConfig::default()
        };
        assert!(c.is_enabled());
        // disabled in config stays disabled even when configured
        assert!(!LlmConfig::default().is_enabled());
    }

    #[test]
    fn fallback_prompt_is_used_when_override_is_empty() {
        let c = LlmConfig::default();
        assert_eq!(c.system_prompt(), DEFAULT_SYSTEM_PROMPT);
        let c = LlmConfig {
            system_prompt: "custom prompt".into(),
            ..LlmConfig::default()
        };
        assert_eq!(c.system_prompt(), "custom prompt");
    }

    #[test]
    fn refine_disabled_is_a_noop() {
        assert!(refine(&LlmConfig::default(), "some text").is_none());
    }

    #[test]
    fn refine_unreachable_endpoint_is_none_not_panic() {
        // Nothing listens here: must degrade to None, never error out.
        let c = LlmConfig {
            enabled: true,
            url: "http://127.0.0.1:1".into(), // port 1 — refused immediately
            model: "test".into(),
            timeout_s: 2,
            ..LlmConfig::default()
        };
        assert!(refine(&c, "hello world").is_none());
    }
}
