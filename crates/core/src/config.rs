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

use crate::scene::{DEFAULT_HOTWORD_BUDGET, DictationScene, MAX_HOTWORD_BUDGET};

pub const DEFAULT_RECORDING_MAX_SECS: u64 = 0;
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

/// Controls how aggressively Layer 2 trims fillers and redundancy.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conciseness {
    /// Tier 1 (原声保留): keep wording, order, and expressions intact; clean only pure hesitation fillers and stutters.
    Verbatim,
    /// Tier 2 (轻度清理, default): remove meaningless connectors and local repetition while preserving personal tone.
    #[default]
    Light,
    /// Tier 3 (自然顺句): merge repeated sentence starts and fix broken phrasing while keeping subjective judgments.
    Natural,
    /// Tier 4 (精简表达): merge synonymous repetition and trim redundant preamble without dropping any requirement.
    Concise,
    /// Tier 5 (深度整理): reorganize long utterances and group by semantics without inventing conclusions or deciding options.
    Structured,
}

/// Controls the register/voice of Layer 2 output.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// Relaxed conversational register preserving natural particles.
    Casual,
    /// Balanced natural register suitable for everyday collaboration (default).
    #[default]
    Balanced,
    /// Clear, polite written register without bureaucratic bloat.
    Formal,
}

/// Curated `(spoken -> polished)` few-shot example explicitly saved by the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleExample {
    pub spoken: String,
    pub polished: String,
    /// When `false`, the example stays saved in `config.toml` but is excluded from prompts.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

/// High-level writing preset for Layer 2 polishing.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StylePreset {
    /// Standard general dictation cleanup.
    #[default]
    Default,
    /// AI coding/prompt input preset: keeps constraints like `先分析、暂时不要改`,
    /// preserves English technical identifiers verbatim, and avoids turning
    /// independent facts into speculative subordinate bullets.
    AiPrompt,
}

fn is_default_preset(p: &StylePreset) -> bool {
    *p == StylePreset::Default
}

fn is_true(b: &bool) -> bool {
    *b
}

/// Style preferences for Layer 2 polishing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StyleConfig {
    pub conciseness: Conciseness,
    pub tone: Tone,
    /// Allow natural semantic paragraphing and quotation marks for direct speech/errors.
    pub semantic_formatting: bool,
    /// Optional writing preset (`default` or `ai_prompt`).
    #[serde(default, skip_serializing_if = "is_default_preset")]
    pub preset: StylePreset,
    /// Internal runtime-only flag used by `DraftRepolishMode::FixOnly` so the built-in
    /// typo-only instruction survives `sanitize_style_for_remote`. Never persisted to TOML.
    #[serde(skip)]
    pub fix_only_mode: bool,
    /// Internal runtime-only flag used by `DraftRepolishMode::List` so the explicit
    /// list-preservation instruction overrides preset reluctance and survives remote sanitization.
    #[serde(skip)]
    pub list_mode: bool,
    /// Internal runtime-only adapted filler preferences layered locally from `learning.json`.
    /// Tuple is `(word, is_strong)`. Never persisted to `config.toml` and never sent remotely.
    /// Ephemeral adopted filler adaptations layered locally before Layer 1/2 (`0`=light, `1`=medium, `2`=strong).
    #[serde(skip)]
    pub adapted_fillers: Vec<(String, u8)>,
    /// Internal runtime-only adapted layout preferences layered locally from `learning.json`.
    /// Never persisted to `config.toml` and never sent remotely.
    #[serde(skip)]
    pub adapted_layouts: Vec<String>,
    /// Allow trimming non-quoted pure hesitation fillers (`呃`/`嗯`/`额`).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub clean_fillers: bool,
    /// Allow collapsing immediate stutter repetitions (`我觉得，我觉得`).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub dedupe_repetition: bool,
    /// Allow minor clause/sentence reordering in higher conciseness tiers.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub allow_reorder: bool,
    /// Allow merging explicit unambiguous spoken self-corrections (`15秒，不，50秒`).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub merge_self_corrections: bool,
    /// Allow formatting explicit enumerations as lists when `semantic_formatting = true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_lists: bool,
    /// Allow automatic paragraph breaks on topic shifts when `semantic_formatting = true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_paragraphs: bool,
    /// Optional short personal style guidance appended to the local polish prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_prompt: Option<String>,
    /// Optional personal filler words to remove (e.g. `["就是说", "然后的话"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_fillers: Vec<String>,
    /// Optional tone words/phrases to preserve (e.g. `["我觉得", "吧"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep_words: Vec<String>,
    /// Optional curated `(spoken -> polished)` few-shot examples (capped at 8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<StyleExample>,
}

impl Default for StyleConfig {
    fn default() -> Self {
        Self {
            conciseness: Conciseness::Light,
            tone: Tone::Balanced,
            semantic_formatting: true,
            preset: StylePreset::Default,
            fix_only_mode: false,
            list_mode: false,
            adapted_fillers: Vec::new(),
            adapted_layouts: Vec::new(),
            clean_fillers: true,
            dedupe_repetition: true,
            allow_reorder: true,
            merge_self_corrections: true,
            auto_lists: true,
            auto_paragraphs: true,
            custom_prompt: None,
            remove_fillers: Vec::new(),
            keep_words: Vec::new(),
            examples: Vec::new(),
        }
    }
}

/// Feature toggles exposed in settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeaturesConfig {
    pub selection_command_enabled: bool,
    pub clipboard_learn_enabled: bool,
    /// Opt-in Linux AT-SPI2 in-place edit learning after paste (skips password/terminal fields).
    #[serde(default)]
    pub atspi_inplace_learn_enabled: bool,
    pub offline_quick_ask_enabled: bool,
    pub mpris_pause_enabled: bool,
    pub global_shortcuts_portal_enabled: bool,
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            selection_command_enabled: true,
            clipboard_learn_enabled: true,
            atspi_inplace_learn_enabled: true,
            offline_quick_ask_enabled: false,
            mpris_pause_enabled: false,
            global_shortcuts_portal_enabled: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Zero disables automatic stop.
    pub recording_max_secs: u64,
    pub draft_ttl_secs: u64,
    pub quick_paste_enabled: bool,
    pub window_level_paste: bool,
    /// When true, drafts landing in `PendingDraft` open the Scheme B bar directly
    /// instead of requiring an extra click on the collapsed capsule.
    pub auto_expand_draft: bool,
    /// Optional explicit PulseAudio/PipeWire input source ID (`None` = system default).
    pub audio_input_device: Option<String>,
    /// Fall back to the system default microphone when `audio_input_device` is missing.
    pub audio_fallback_to_default: bool,
    pub model_dir: Option<PathBuf>,
    /// Optional path to `libsherpa-onnx-c-api.so` loaded dynamically at runtime.
    pub asr_runtime_lib: Option<PathBuf>,
    /// Number of CPU threads passed to the local ASR runtime (`1..=64`).
    pub asr_num_threads: u32,
    pub polish: Option<PolishConfig>,
    pub style: StyleConfig,
    pub features: FeaturesConfig,
    pub glossary: GlossaryConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            recording_max_secs: DEFAULT_RECORDING_MAX_SECS,
            draft_ttl_secs: DEFAULT_DRAFT_TTL_SECS,
            quick_paste_enabled: false,
            window_level_paste: false,
            auto_expand_draft: DEFAULT_AUTO_EXPAND_DRAFT,
            audio_input_device: None,
            audio_fallback_to_default: true,
            model_dir: None,
            asr_runtime_lib: None,
            asr_num_threads: DEFAULT_ASR_NUM_THREADS,
            polish: None,
            style: StyleConfig::default(),
            features: FeaturesConfig::default(),
            glossary: GlossaryConfig::default(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolishConfig {
    /// Whether Layer 2 polishing is active; toggling off preserves endpoint/model settings.
    #[serde(default = "default_true")]
    pub enabled: bool,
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
            .field("enabled", &self.enabled)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("timeout_ms", &self.timeout_ms)
            .field("allow_remote", &self.allow_remote)
            .finish()
    }
}

fn default_true() -> bool {
    true
}

fn default_polish_timeout_ms() -> u64 {
    DEFAULT_POLISH_TIMEOUT_MS
}

fn default_hotword_budget() -> usize {
    DEFAULT_HOTWORD_BUDGET
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlossaryConfig {
    /// Canonical spellings and casing (e.g., `SystemVerilog`, `Vivado`, `XDC`).
    pub terms: Vec<String>,
    /// Explicit homophone/typo replacements (`alias -> canonical`).
    pub aliases: BTreeMap<String, String>,
    /// User-selected dictation scene (`general`, `ai_coding`, `linux`, `hardware`).
    #[serde(default)]
    pub scene: DictationScene,
    /// Opt-in coarse app-category scene hint (never reads window titles or body text).
    #[serde(default)]
    pub auto_scene_enabled: bool,
    /// Maximum number of hotwords forwarded to ASR on load/config change (`1..=256`).
    #[serde(default = "default_hotword_budget")]
    pub hotword_budget: usize,
}

impl Default for GlossaryConfig {
    fn default() -> Self {
        Self {
            terms: Vec::new(),
            aliases: BTreeMap::new(),
            scene: DictationScene::default(),
            auto_scene_enabled: false,
            hotword_budget: DEFAULT_HOTWORD_BUDGET,
        }
    }
}

impl fmt::Debug for GlossaryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlossaryConfig")
            .field("terms_count", &self.terms.len())
            .field("aliases_count", &self.aliases.len())
            .field("scene", &self.scene)
            .field("auto_scene_enabled", &self.auto_scene_enabled)
            .field("hotword_budget", &self.hotword_budget)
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
        if self.draft_ttl_secs == 0 {
            return Err(ConfigError::Validation {
                field: "draft_ttl_secs",
                reason: "must be greater than 0".to_owned(),
            });
        }
        if let Some(dev) = &self.audio_input_device
            && dev.trim().is_empty()
        {
            return Err(ConfigError::Validation {
                field: "audio_input_device",
                reason: "must not be empty when set".to_owned(),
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
        if !(1..=MAX_HOTWORD_BUDGET).contains(&self.glossary.hotword_budget) {
            return Err(ConfigError::Validation {
                field: "glossary.hotword_budget",
                reason: format!("must be between 1 and {MAX_HOTWORD_BUDGET}"),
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

    pub fn is_loopback_endpoint(&self) -> bool {
        extract_http_host(self.endpoint.trim()).is_some_and(is_loopback_host)
    }

    pub fn is_remote(&self) -> bool {
        !self.is_loopback_endpoint()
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

/// Validate, serialize, re-parse, and atomically write a full [`Config`] to TOML.
pub fn save_config_to_toml_file(path: &Path, config: &Config) -> Result<(), ConfigError> {
    config.validate()?;
    let rendered = toml::to_string_pretty(config).map_err(|err| ConfigError::Parse {
        location: "serialization".to_owned(),
        message: sanitize_parse_message("", None, &err.to_string()),
    })?;
    let _ = Config::from_toml_str(&rendered)?;
    write_file_atomically(path, rendered.as_bytes())
}

/// Safely insert or update a glossary `alias` and/or canonical `term` inside a TOML
/// config file while preserving comments and unrelated sections.
///
/// Validates the resulting document with [`Config::from_toml_str`] before atomically
/// writing via a same-directory temporary file and `rename`.
pub fn upsert_glossary_in_toml_file(
    path: &Path,
    alias: Option<(&str, &str)>,
    term: Option<&str>,
) -> Result<GlossaryConfig, ConfigError> {
    let alias_clean = match alias {
        Some((k, v)) => {
            let kt = k.trim();
            let vt = v.trim();
            if kt.is_empty() {
                return Err(ConfigError::Validation {
                    field: "glossary.aliases",
                    reason: "alias key must not be empty".to_owned(),
                });
            }
            if vt.is_empty() {
                return Err(ConfigError::Validation {
                    field: "glossary.aliases",
                    reason: "alias replacement value must not be empty".to_owned(),
                });
            }
            Some((kt, vt))
        }
        None => None,
    };
    let term_clean = match term {
        Some(t) => {
            let tt = t.trim();
            if tt.is_empty() {
                return Err(ConfigError::Validation {
                    field: "glossary.terms",
                    reason: "term must not be empty".to_owned(),
                });
            }
            Some(tt)
        }
        None => None,
    };

    let existing = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(ConfigError::Io(err)),
    };

    let existing_cfg = if existing.trim().is_empty() {
        Config::default()
    } else {
        Config::from_toml_str(&existing)?
    };

    let mut content = existing;

    if let Some(new_term) = term_clean
        && !existing_cfg.glossary.terms.iter().any(|t| t == new_term)
    {
        content = upsert_glossary_term_in_toml(&content, new_term);
    }

    if let Some((from, to)) = alias_clean {
        content = upsert_glossary_alias_in_toml(&content, from, to);
    }

    let updated_cfg = Config::from_toml_str(&content)?;
    write_file_atomically(path, content.as_bytes())?;
    Ok(updated_cfg.glossary)
}

/// Update `glossary.scene` inside a TOML config file while preserving comments,
/// secrets (e.g. `polish.api_key`), and all unrelated sections.
pub fn upsert_glossary_scene_in_toml_file(
    path: &Path,
    scene: DictationScene,
) -> Result<GlossaryConfig, ConfigError> {
    let existing = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(ConfigError::Io(err)),
    };
    if !existing.trim().is_empty() {
        let _ = Config::from_toml_str(&existing)?;
    }

    let scene_line = format!("scene = \"{}\"", scene.as_str());
    let content = if existing.trim().is_empty() {
        format!("[glossary]\n{scene_line}\n")
    } else {
        let lines: Vec<&str> = existing.lines().collect();
        let mut glossary_header_idx: Option<usize> = None;
        let mut glossary_end_idx = lines.len();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed == "[glossary]" {
                glossary_header_idx = Some(idx);
                continue;
            }
            if glossary_header_idx.is_some()
                && idx > glossary_header_idx.unwrap()
                && trimmed.starts_with('[')
                && trimmed.ends_with(']')
            {
                glossary_end_idx = idx;
                break;
            }
        }
        match glossary_header_idx {
            None => {
                let mut out = existing;
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&format!("\n[glossary]\n{scene_line}\n"));
                out
            }
            Some(start) => {
                let mut out_lines: Vec<String> = Vec::with_capacity(lines.len() + 1);
                let mut replaced = false;
                for (idx, line) in lines.iter().enumerate() {
                    if idx > start && idx < glossary_end_idx && !replaced {
                        let trimmed = line.trim_start();
                        if trimmed.starts_with("scene")
                            && trimmed["scene".len()..].trim_start().starts_with('=')
                        {
                            out_lines.push(scene_line.clone());
                            replaced = true;
                            continue;
                        }
                    }
                    out_lines.push((*line).to_owned());
                    if idx == start && !replaced {
                        // Defer insertion until end of section in case `scene = ...` appears later.
                    }
                }
                if !replaced {
                    out_lines.insert(start + 1, scene_line);
                }
                let mut joined = out_lines.join("\n");
                if existing.ends_with('\n') {
                    joined.push('\n');
                }
                joined
            }
        }
    };

    let updated_cfg = Config::from_toml_str(&content)?;
    write_file_atomically(path, content.as_bytes())?;
    Ok(updated_cfg.glossary)
}

fn format_toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_table_header(line: &str) -> Option<&str> {
    let trimmed = strip_toml_comment(line).trim();
    if trimmed.starts_with("[[") || !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    Some(trimmed[1..trimmed.len() - 1].trim())
}

fn find_section_line_range(lines: &[String], target: &str) -> Option<(usize, usize)> {
    let mut start = None;
    for (idx, line) in lines.iter().enumerate() {
        if let Some(header) = parse_table_header(line) {
            if let Some(s) = start {
                return Some((s, idx));
            }
            if header == target {
                start = Some(idx);
            }
        }
    }
    start.map(|s| (s, lines.len()))
}

fn split_lines_keep_newline_style(content: &str) -> (Vec<String>, bool) {
    if content.is_empty() {
        return (Vec::new(), true);
    }
    let trailing_nl = content.ends_with('\n');
    let lines = content.lines().map(str::to_owned).collect();
    (lines, trailing_nl)
}

fn join_lines(lines: &[String], trailing_nl: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join("\n");
    if trailing_nl {
        out.push('\n');
    }
    out
}

fn last_non_blank_line_in_range(lines: &[String], start: usize, end: usize) -> usize {
    let mut pos = end;
    while pos > start && lines[pos - 1].trim().is_empty() {
        pos -= 1;
    }
    pos
}

fn parse_toml_key_prefix(code: &str) -> Option<(&str, usize)> {
    let trimmed_start = code.len() - code.trim_start().len();
    let rest = &code[trimmed_start..];
    if let Some(after_q) = rest.strip_prefix('"') {
        let mut escaped = false;
        for (idx, ch) in after_q.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                let raw = &after_q[..idx];
                return Some((raw, trimmed_start + 1 + idx + 1));
            }
        }
        None
    } else if let Some(after_q) = rest.strip_prefix('\'') {
        let end = after_q.find('\'')?;
        Some((&after_q[..end], trimmed_start + 1 + end + 1))
    } else {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(rest.len());
        if end == 0 {
            None
        } else {
            Some((&rest[..end], trimmed_start + end))
        }
    }
}

fn unescape_toml_key(line: &str) -> Option<String> {
    let code = strip_toml_comment(line);
    let (raw, after_key) = parse_toml_key_prefix(code)?;
    if !code[after_key..].trim_start().starts_with('=') {
        return None;
    }
    let trimmed_start = code.trim_start();
    if trimmed_start.starts_with('"') {
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next()? {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else {
        Some(raw.to_owned())
    }
}

fn upsert_glossary_term_in_toml(content: &str, new_term: &str) -> String {
    let formatted = format_toml_basic_string(new_term);
    let (mut lines, _) = split_lines_keep_newline_style(content);

    let Some((sec_start, sec_end)) = find_section_line_range(&lines, "glossary") else {
        if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
            lines.push(String::new());
        }
        lines.push("[glossary]".to_owned());
        lines.push(format!("terms = [{formatted}]"));
        return join_lines(&lines, true);
    };

    // Search for `terms = ...` inside `[glossary]`.
    for idx in (sec_start + 1)..sec_end {
        let code = strip_toml_comment(&lines[idx]);
        let Some((key, after_key)) = parse_toml_key_prefix(code) else {
            continue;
        };
        if key != "terms" {
            continue;
        }
        let after_eq = code[after_key..].trim_start();
        let Some(rhs) = after_eq.strip_prefix('=') else {
            continue;
        };
        let rhs_trim = rhs.trim_start();
        if !rhs_trim.starts_with('[') {
            continue;
        }

        // Single-line array.
        if let Some(close_rel) = find_closing_bracket(rhs_trim) {
            let line = &lines[idx];
            let comment_start = strip_toml_comment(line).len();
            let code_part = &line[..comment_start];
            let comment_part = &line[comment_start..];
            let open_pos = code_part.find('[').unwrap();
            let close_pos = open_pos + find_closing_bracket(&code_part[open_pos..]).unwrap();
            let inner = code_part[open_pos + 1..close_pos].trim();
            let new_inner = if inner.is_empty() {
                formatted
            } else if inner.ends_with(',') {
                format!("{inner} {formatted}")
            } else {
                format!("{inner}, {formatted}")
            };
            let _ = close_rel;
            lines[idx] = format!(
                "{}[{new_inner}]{}{comment_part}",
                &code_part[..open_pos],
                &code_part[close_pos + 1..]
            );
            return join_lines(&lines, true);
        }

        // Multi-line array: find closing `]`.
        let mut close_idx = None;
        for (scan, scan_line) in lines.iter().enumerate().take(sec_end).skip(idx + 1) {
            if strip_toml_comment(scan_line).trim_start().starts_with(']') {
                close_idx = Some(scan);
                break;
            }
        }
        if let Some(c_idx) = close_idx {
            // Find previous non-blank non-comment line inside array to ensure trailing comma and reuse indent.
            let mut indent = "  ".to_owned();
            let mut prev_item_idx = None;
            for back in ((idx + 1)..c_idx).rev() {
                let c = strip_toml_comment(&lines[back]).trim();
                if !c.is_empty() {
                    indent = lines[back]
                        .chars()
                        .take_while(|ch| *ch == ' ' || *ch == '\t')
                        .collect();
                    prev_item_idx = Some(back);
                    break;
                }
            }
            if let Some(p_idx) = prev_item_idx {
                let code_len = strip_toml_comment(&lines[p_idx]).len();
                let code_p = lines[p_idx][..code_len].trim_end();
                if !code_p.ends_with(',') {
                    let comment_p = &lines[p_idx][code_len..];
                    lines[p_idx] = format!("{code_p},{comment_p}");
                }
            }
            lines.insert(c_idx, format!("{indent}{formatted},"));
            return join_lines(&lines, true);
        }
    }

    let insert_at = last_non_blank_line_in_range(&lines, sec_start + 1, sec_end);
    lines.insert(insert_at, format!("terms = [{formatted}]"));
    join_lines(&lines, true)
}

fn find_closing_bracket(s: &str) -> Option<usize> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            ']' => return Some(idx),
            _ => {}
        }
    }
    None
}

fn upsert_glossary_alias_in_toml(content: &str, from: &str, to: &str) -> String {
    let entry = format!(
        "{} = {}",
        format_toml_basic_string(from),
        format_toml_basic_string(to)
    );
    let (mut lines, _) = split_lines_keep_newline_style(content);

    if let Some((sec_start, sec_end)) = find_section_line_range(&lines, "glossary.aliases") {
        for line in lines.iter_mut().take(sec_end).skip(sec_start + 1) {
            if unescape_toml_key(line).as_deref() == Some(from) {
                let code_len = strip_toml_comment(line).len();
                let comment = &line[code_len..];
                let trailing_space = if comment.is_empty() { "" } else { " " };
                let comment_clean = if comment.is_empty() {
                    String::new()
                } else {
                    format!("{trailing_space}{comment}")
                };
                *line = format!("{entry}{comment_clean}");
                return join_lines(&lines, true);
            }
        }
        let insert_at = last_non_blank_line_in_range(&lines, sec_start + 1, sec_end);
        lines.insert(insert_at, entry);
        return join_lines(&lines, true);
    }

    if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
        lines.push(String::new());
    }
    lines.push("[glossary.aliases]".to_owned());
    lines.push(entry);
    join_lines(&lines, true)
}

fn write_file_atomically(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{nanos}", std::process::id()));

    #[cfg(unix)]
    let target_mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o600)
            .unwrap_or(0o600)
    };

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(target_mode);
        }
        let mut f = opts.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(target_mode));
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_prd_baselines() {
        let cfg = Config::default();
        assert_eq!(cfg.recording_max_secs, 0);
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
    fn accepts_unlimited_recording_but_rejects_zero_ttl() {
        assert_eq!(
            Config::from_toml_str("recording_max_secs = 0\n")
                .unwrap()
                .recording_max_secs,
            0
        );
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
        assert_eq!(cfg.recording_max_secs, 0);
        assert_eq!(cfg.draft_ttl_secs, 60);
        assert!(!cfg.quick_paste_enabled);
        assert!(cfg.auto_expand_draft);
        assert_eq!(cfg.asr_num_threads, 6);
        assert!(cfg.polish.is_none());
        assert!(!cfg.glossary.is_empty());
        assert!(!raw.contains("/home/"));
    }

    #[test]
    fn upsert_glossary_preserves_comments_and_other_sections() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "miaotype-cfg-upsert-{}-{nanos}",
            std::process::id()
        ));
        let path = dir.join("config.toml");

        let initial = r#"# User config comment
recording_max_secs = 45
quick_paste_enabled = true

[polish]
endpoint = "http://127.0.0.1:18080/v1"
model = "qwen3"

[glossary]
# Existing terms comment
terms = [
  "SystemVerilog",
  "Vivado",
]

[glossary.aliases]
"维瓦多" = "Vivado"
"#;
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, initial).unwrap();

        let g =
            upsert_glossary_in_toml_file(&path, Some(("Typelise", "Typeless")), Some("Typeless"))
                .expect("upsert succeeds");
        assert!(g.terms.contains(&"Typeless".to_owned()));
        assert_eq!(
            g.aliases.get("Typelise").map(String::as_str),
            Some("Typeless")
        );

        // Overwrite existing alias value and deduplicate existing term.
        let g2 =
            upsert_glossary_in_toml_file(&path, Some(("Typelise", "TypelessPro")), Some("Vivado"))
                .expect("second upsert succeeds");
        assert_eq!(
            g2.terms.iter().filter(|t| t.as_str() == "Vivado").count(),
            1
        );
        assert_eq!(
            g2.aliases.get("Typelise").map(String::as_str),
            Some("TypelessPro")
        );

        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# User config comment"));
        assert!(saved.contains("# Existing terms comment"));
        assert!(saved.contains("endpoint = \"http://127.0.0.1:18080/v1\""));
        let reparsed = Config::from_toml_file(&path).unwrap();
        assert_eq!(reparsed.recording_max_secs, 45);
        assert_eq!(reparsed.polish.unwrap().model, "qwen3");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_glossary_scene_preserves_comments_and_secrets() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "miaotype-scene-upsert-{}-{nanos}.toml",
            std::process::id()
        ));
        let original = "\
# top comment
[polish]
endpoint = \"http://127.0.0.1:18080/v1\"
model = \"local\"
api_key = \"sk-secret-keep-me\"

# glossary section
[glossary]
terms = [\"Vivado\"]
";
        fs::write(&path, original).unwrap();
        let updated = upsert_glossary_scene_in_toml_file(&path, DictationScene::AiCoding).unwrap();
        assert_eq!(updated.scene, DictationScene::AiCoding);
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# top comment"));
        assert!(raw.contains("# glossary section"));
        assert!(raw.contains("api_key = \"sk-secret-keep-me\""));
        assert!(raw.contains("scene = \"ai_coding\""));

        // Overwrite existing `scene = ...` cleanly without duplication.
        let updated2 = upsert_glossary_scene_in_toml_file(&path, DictationScene::Hardware).unwrap();
        assert_eq!(updated2.scene, DictationScene::Hardware);
        let raw2 = fs::read_to_string(&path).unwrap();
        assert_eq!(raw2.matches("scene =").count(), 1);
        assert!(raw2.contains("scene = \"hardware\""));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn upsert_glossary_creates_new_valid_file() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "miaotype-cfg-create-{}-{nanos}",
            std::process::id()
        ));
        let path = dir.join("nested").join("config.toml");

        let g = upsert_glossary_in_toml_file(&path, Some(("xdc", "XDC")), Some("XDC"))
            .expect("create succeeds");
        assert_eq!(g.terms, vec!["XDC".to_owned()]);
        assert_eq!(g.aliases.get("xdc").map(String::as_str), Some("XDC"));

        let cfg = Config::from_toml_file(&path).expect("created config validates");
        assert_eq!(cfg.glossary, g);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "config file must be written with 0600 mode");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_config_roundtrips_style_features_and_polish_enabled() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("miaotype-cfg-save-{}-{nanos}", std::process::id()));
        let path = dir.join("config.toml");

        let mut cfg = Config {
            recording_max_secs: 45,
            draft_ttl_secs: 90,
            quick_paste_enabled: true,
            window_level_paste: true,
            auto_expand_draft: false,
            audio_input_device: Some("alsa_input.usb-mic".to_owned()),
            audio_fallback_to_default: false,
            model_dir: Some(PathBuf::from("/opt/models/qwen3-asr")),
            asr_runtime_lib: None,
            asr_num_threads: 4,
            polish: Some(PolishConfig {
                enabled: false,
                endpoint: "http://127.0.0.1:18080/v1".to_owned(),
                model: "Qwen3-4B-Instruct-2507".to_owned(),
                api_key_env: None,
                api_key: None,
                timeout_ms: 6000,
                allow_remote: false,
            }),
            style: StyleConfig {
                conciseness: Conciseness::Concise,
                tone: Tone::Formal,
                semantic_formatting: false,
                custom_prompt: Some("偏开发口语，少用书面连接词".to_owned()),
                remove_fillers: vec!["就是说".to_owned()],
                keep_words: vec!["我觉得".to_owned()],
                examples: vec![StyleExample {
                    spoken: "呃，就是说这个接口先别改".to_owned(),
                    polished: "这个接口先别改。".to_owned(),
                    enabled: true,
                }],
                ..StyleConfig::default()
            },
            features: FeaturesConfig {
                selection_command_enabled: false,
                clipboard_learn_enabled: true,
                atspi_inplace_learn_enabled: true,
                offline_quick_ask_enabled: true,
                mpris_pause_enabled: true,
                global_shortcuts_portal_enabled: true,
            },
            glossary: GlossaryConfig {
                terms: vec!["Vivado".to_owned()],
                aliases: [("xdc".to_owned(), "XDC".to_owned())].into_iter().collect(),
                scene: DictationScene::Hardware,
                auto_scene_enabled: false,
                hotword_budget: 32,
            },
        };

        save_config_to_toml_file(&path, &cfg).expect("save succeeds");
        let loaded = Config::from_toml_file(&path).expect("reload succeeds");
        assert_eq!(loaded, cfg);

        // All 5 conciseness tiers deserialize cleanly and missing value keeps default `light`.
        for (raw, expected) in [
            ("verbatim", Conciseness::Verbatim),
            ("light", Conciseness::Light),
            ("natural", Conciseness::Natural),
            ("concise", Conciseness::Concise),
            ("structured", Conciseness::Structured),
        ] {
            let parsed =
                Config::from_toml_str(&format!("[style]\nconciseness = \"{raw}\"\n")).unwrap();
            assert_eq!(parsed.style.conciseness, expected);
        }
        assert_eq!(
            Config::from_toml_str("").unwrap().style.conciseness,
            Conciseness::Light
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "config file must stay 0600 after save");
        }

        // Old polish table without `enabled` defaults to `enabled = true`.
        let legacy = r#"
[polish]
endpoint = "http://127.0.0.1:18080/v1"
model = "legacy"
"#;
        let legacy_cfg = Config::from_toml_str(legacy).expect("legacy config parses");
        assert!(legacy_cfg.polish.unwrap().enabled);
        assert_eq!(legacy_cfg.audio_input_device, None);
        assert!(legacy_cfg.audio_fallback_to_default);
        assert_eq!(legacy_cfg.style, StyleConfig::default());
        assert_eq!(legacy_cfg.features, FeaturesConfig::default());

        let mut bad_dev = cfg.clone();
        bad_dev.audio_input_device = Some("   ".to_owned());
        assert!(save_config_to_toml_file(&path, &bad_dev).is_err());

        cfg.draft_ttl_secs = 0;
        assert!(save_config_to_toml_file(&path, &cfg).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
