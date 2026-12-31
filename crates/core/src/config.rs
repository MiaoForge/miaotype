//! Configuration and personal glossary models loaded from TOML.
//!
//! Parsing is strict (`deny_unknown_fields`) so typos never silently fall back
//! to potentially unsafe defaults. Secret values are redacted in `Debug` and
//! excluded from error messages.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_RECORDING_MAX_SECS: u64 = 60;
pub const DEFAULT_DRAFT_TTL_SECS: u64 = 60;
pub const DEFAULT_POLISH_TIMEOUT_MS: u64 = 8_000;
pub const DEFAULT_ASR_NUM_THREADS: u32 = 6;
pub const DEFAULT_AUTO_EXPAND_DRAFT: bool = true;

/// Wrapper for sensitive values that never reveals contents through `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub recording_max_secs: u64,
    pub draft_ttl_secs: u64,
    pub quick_paste_enabled: bool,
    /// When true, drafts landing in `PendingDraft` open the Scheme B bar directly
    /// instead of requiring an extra click on the collapsed capsule.
    pub auto_expand_draft: bool,
    pub model_dir: Option<PathBuf>,
    /// Optional path to `libsherpa-onnx-c-api.so` loaded dynamically at runtime.
    pub asr_runtime_lib: Option<PathBuf>,
    /// Number of CPU threads passed to the local ASR runtime (`1..=64`).
    pub asr_num_threads: u32,
    pub polish: Option<PolishConfig>,
    pub glossary: GlossaryConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            recording_max_secs: DEFAULT_RECORDING_MAX_SECS,
            draft_ttl_secs: DEFAULT_DRAFT_TTL_SECS,
            quick_paste_enabled: false,
            auto_expand_draft: DEFAULT_AUTO_EXPAND_DRAFT,
            model_dir: None,
            asr_runtime_lib: None,
            asr_num_threads: DEFAULT_ASR_NUM_THREADS,
            polish: None,
            glossary: GlossaryConfig::default(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolishConfig {
    pub endpoint: String,
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<RedactedSecret>,
    #[serde(default = "default_polish_timeout_ms")]
    pub timeout_ms: u64,
    /// Remote (non-loopback) endpoints require explicit opt-in.
    #[serde(default)]
    pub allow_remote: bool,
}

impl fmt::Debug for PolishConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PolishConfig")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("timeout_ms", &self.timeout_ms)
            .field("allow_remote", &self.allow_remote)
            .finish()
    }
}

fn default_polish_timeout_ms() -> u64 {
    DEFAULT_POLISH_TIMEOUT_MS
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlossaryConfig {
    /// Canonical spellings and casing (e.g., `SystemVerilog`, `Vivado`, `XDC`).
    pub terms: Vec<String>,
    /// Explicit homophone/typo replacements (`alias -> canonical`).
    pub aliases: BTreeMap<String, String>,
}

impl fmt::Debug for GlossaryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlossaryConfig")
            .field("terms_count", &self.terms.len())
            .field("aliases_count", &self.aliases.len())
            .finish()
    }
}

impl GlossaryConfig {
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.aliases.is_empty()
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid TOML config at {location}: {message}")]
    Parse { location: String, message: String },
    #[error("invalid config field `{field}`: {reason}")]
    Validation { field: &'static str, reason: String },
}

impl Config {
    pub fn from_toml_file(path: &Path) -> Result<Self, ConfigError> {
        let content = fs::read_to_string(path)?;
        Self::from_toml_str(&content)
    }

    pub fn from_toml_str(input: &str) -> Result<Self, ConfigError> {
        let config: Config = toml::from_str(input).map_err(|err| {
            let location = match err.span() {
                Some(span) => {
                    let (line, col) = byte_offset_to_line_col(input, span.start);
                    format!("line {line}, column {col}")
                }
                None => "unknown location".to_owned(),
            };
            let message = sanitize_parse_message(input, err.span().map(|s| s.start), err.message());
            ConfigError::Parse { location, message }
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.recording_max_secs == 0 {
            return Err(ConfigError::Validation {
                field: "recording_max_secs",
                reason: "must be greater than 0".to_owned(),
            });
        }
        if self.draft_ttl_secs == 0 {
            return Err(ConfigError::Validation {
                field: "draft_ttl_secs",
                reason: "must be greater than 0".to_owned(),
            });
        }
        if let Some(lib_path) = &self.asr_runtime_lib
            && lib_path.as_os_str().is_empty()
        {
            return Err(ConfigError::Validation {
                field: "asr_runtime_lib",
                reason: "must not be empty when set".to_owned(),
            });
        }
        if !(1..=64).contains(&self.asr_num_threads) {
            return Err(ConfigError::Validation {
                field: "asr_num_threads",
                reason: "must be between 1 and 64".to_owned(),
            });
        }
        if let Some(polish) = &self.polish {
            polish.validate()?;
        }
        if self.glossary.terms.iter().any(|t| t.trim().is_empty()) {
            return Err(ConfigError::Validation {
                field: "glossary.terms",
                reason: "must not contain empty terms".to_owned(),
            });
        }
        if self.glossary.aliases.keys().any(|k| k.trim().is_empty()) {
            return Err(ConfigError::Validation {
                field: "glossary.aliases",
                reason: "must not contain empty alias keys".to_owned(),
            });
        }
        if self.glossary.aliases.values().any(|v| v.trim().is_empty()) {
            return Err(ConfigError::Validation {
                field: "glossary.aliases",
                reason: "must not contain empty alias replacement values".to_owned(),
            });
        }
        Ok(())
    }
}

impl PolishConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        let endpoint = self.endpoint.trim();
        if endpoint.is_empty() {
            return Err(ConfigError::Validation {
                field: "polish.endpoint",
                reason: "must not be empty".to_owned(),
            });
        }
        let host = extract_http_host(endpoint).ok_or_else(|| ConfigError::Validation {
            field: "polish.endpoint",
            reason: "must start with http:// or https:// and contain a valid host".to_owned(),
        })?;
        if !is_loopback_host(host) && !self.allow_remote {
            return Err(ConfigError::Validation {
                field: "polish.allow_remote",
                reason: "remote (non-loopback) polish endpoints require allow_remote = true"
                    .to_owned(),
            });
        }
        if self.model.trim().is_empty() {
            return Err(ConfigError::Validation {
                field: "polish.model",
                reason: "must not be empty".to_owned(),
            });
        }
        if self.timeout_ms == 0 {
            return Err(ConfigError::Validation {
                field: "polish.timeout_ms",
                reason: "must be greater than 0".to_owned(),
            });
        }
        if let Some(env_name) = &self.api_key_env
            && env_name.trim().is_empty()
        {
            return Err(ConfigError::Validation {
                field: "polish.api_key_env",
                reason: "must not be empty when set".to_owned(),
            });
        }
        if let Some(secret) = &self.api_key
            && secret.is_empty()
        {
            return Err(ConfigError::Validation {
                field: "polish.api_key",
                reason: "must not be empty when set".to_owned(),
            });
        }
        Ok(())
    }

    pub fn is_remote(&self) -> bool {
        extract_http_host(self.endpoint.trim())
            .map(|h| !is_loopback_host(h))
            .unwrap_or(true)
    }
}

fn byte_offset_to_line_col(input: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(input.len());
    let prefix = &input[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = match prefix.rfind('\n') {
        Some(pos) => prefix[pos + 1..].chars().count() + 1,
        None => prefix.chars().count() + 1,
    };
    (line, col)
}

fn sanitize_parse_message(input: &str, span_start: Option<usize>, message: &str) -> String {
    // Avoid echoing inline secret values that serde/toml may include in value errors.
    let line_mentions_secret = span_start.is_some_and(|offset| {
        let clamped = offset.min(input.len());
        let line_start = input[..clamped].rfind('\n').map_or(0, |p| p + 1);
        let line_end = input[clamped..]
            .find('\n')
            .map_or(input.len(), |p| clamped + p);
        let line = &input[line_start..line_end];
        line.split('=')
            .next()
            .is_some_and(|key| key.trim().eq_ignore_ascii_case("api_key"))
    });
    if line_mentions_secret || message.to_ascii_lowercase().contains("api_key") {
        return "invalid value for sensitive field `api_key` (value redacted)".to_owned();
    }
    message.to_owned()
}

pub(crate) fn extract_http_host(endpoint: &str) -> Option<&str> {
    let rest = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    // Strip optional userinfo if present
    let host_port = authority.rsplit('@').next()?;
    if let Some(after_bracket) = host_port.strip_prefix('[') {
        let end = after_bracket.find(']')?;
        let ipv6 = &after_bracket[..end];
        if ipv6.is_empty() {
            return None;
        }
        Some(ipv6)
    } else {
        let host = host_port.split(':').next()?;
        if host.is_empty() { None } else { Some(host) }
    }
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_prd_baselines() {
        let cfg = Config::default();
        assert_eq!(cfg.recording_max_secs, 60);
        assert_eq!(cfg.draft_ttl_secs, 60);
        assert!(!cfg.quick_paste_enabled);
        assert!(cfg.polish.is_none());
        assert!(cfg.glossary.is_empty());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn parse_valid_local_config_and_redacts_secret_in_debug() {
        let raw = r#"
recording_max_secs = 45
draft_ttl_secs = 90
quick_paste_enabled = false
model_dir = "/opt/models/qwen3-asr"

[polish]
endpoint = "http://127.0.0.1:8080/v1"
model = "qwen-polish"
api_key = "sk-super-secret-value-123"
timeout_ms = 5000

[glossary]
terms = ["SystemVerilog", "Vivado", "XDC"]

[glossary.aliases]
"维瓦多" = "Vivado"
"#;
        let cfg = Config::from_toml_str(raw).expect("valid config");
        assert_eq!(cfg.recording_max_secs, 45);
        assert_eq!(cfg.draft_ttl_secs, 90);
        assert!(!cfg.polish.as_ref().unwrap().is_remote());

        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("sk-super-secret-value-123"));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn rejects_unknown_field_with_location() {
        let raw = "quick_past_enabled = true\n";
        let err = Config::from_toml_str(raw).expect_err("unknown field must fail");
        let msg = err.to_string();
        assert!(msg.contains("line 1"), "expected line number, got: {msg}");
        assert!(
            msg.contains("quick_past_enabled"),
            "expected field name, got: {msg}"
        );
    }

    #[test]
    fn rejects_type_mismatch_with_location() {
        let raw = "recording_max_secs = \"sixty\"\n";
        let err = Config::from_toml_str(raw).expect_err("type mismatch must fail");
        let msg = err.to_string();
        assert!(msg.contains("line 1"), "expected line number, got: {msg}");
    }

    #[test]
    fn rejects_remote_endpoint_without_explicit_opt_in() {
        let raw = r#"
[polish]
endpoint = "https://api.example.com/v1"
model = "gpt-4o-mini"
"#;
        let err = Config::from_toml_str(raw).expect_err("remote without allow_remote must fail");
        assert!(err.to_string().contains("polish.allow_remote"));
    }

    #[test]
    fn allows_remote_endpoint_with_explicit_opt_in() {
        let raw = r#"
[polish]
endpoint = "https://api.example.com/v1"
model = "gpt-4o-mini"
api_key_env = "MIAOTYPE_API_KEY"
allow_remote = true
"#;
        let cfg = Config::from_toml_str(raw).expect("explicit allow_remote should pass");
        assert!(cfg.polish.as_ref().unwrap().is_remote());
    }

    #[test]
    fn allows_ipv6_loopback_without_allow_remote() {
        let raw = r#"
[polish]
endpoint = "http://[::1]:8080/v1"
model = "local"
"#;
        let cfg = Config::from_toml_str(raw).expect("ipv6 loopback should pass");
        assert!(!cfg.polish.as_ref().unwrap().is_remote());
    }

    #[test]
    fn rejects_zero_limits() {
        let err = Config::from_toml_str("recording_max_secs = 0\n").unwrap_err();
        assert!(err.to_string().contains("recording_max_secs"));
        let err = Config::from_toml_str("draft_ttl_secs = 0\n").unwrap_err();
        assert!(err.to_string().contains("draft_ttl_secs"));
        let err = Config::from_toml_str("asr_num_threads = 0\n").unwrap_err();
        assert!(err.to_string().contains("asr_num_threads"));
        let err = Config::from_toml_str("asr_num_threads = 65\n").unwrap_err();
        assert!(err.to_string().contains("asr_num_threads"));
    }

    #[test]
    fn redacts_api_key_if_parse_error_mentions_it() {
        let raw = r#"
[polish]
endpoint = "http://127.0.0.1:8080/v1"
model = "local"
api_key = 123456789
"#;
        let err = Config::from_toml_str(raw).unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("123456789"));
        assert!(msg.contains("redacted"));
    }

    #[test]
    fn config_example_toml_parses_and_validates() {
        let raw = include_str!("../../../config.example.toml");
        let cfg = Config::from_toml_str(raw).expect("config.example.toml must parse and validate");
        assert_eq!(cfg.recording_max_secs, 60);
        assert_eq!(cfg.draft_ttl_secs, 60);
        assert!(!cfg.quick_paste_enabled);
        assert!(cfg.auto_expand_draft);
        assert_eq!(cfg.asr_num_threads, 6);
        assert!(cfg.polish.is_none());
        assert!(!cfg.glossary.is_empty());
        assert!(!raw.contains("/home/"));
    }
}
