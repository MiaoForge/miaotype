//! Privacy-safe DTOs exchanged between the Tauri Rust backend and the React WebView.
//!
//! Secret fields (`polish.api_key` and `polish.api_key_env`) MUST NEVER be serialized
//! to or accepted from the WebView; only boolean presence indicators cross the boundary.

use std::collections::BTreeMap;

use miaotype_core::{
    Conciseness, Config, PolishConfig, StylePreset, Tone, UsageStats, today_local_date_string,
};
use miaotype_runtime::PlatformCapabilityReport;
use serde::{Deserialize, Serialize};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleExampleDto {
    pub spoken: String,
    pub polished: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleDto {
    pub conciseness: Conciseness,
    pub tone: Tone,
    pub semantic_formatting: bool,
    #[serde(default)]
    pub preset: StylePreset,
    #[serde(default = "default_true")]
    pub clean_fillers: bool,
    #[serde(default = "default_true")]
    pub dedupe_repetition: bool,
    #[serde(default = "default_true")]
    pub allow_reorder: bool,
    #[serde(default = "default_true")]
    pub merge_self_corrections: bool,
    #[serde(default = "default_true")]
    pub auto_lists: bool,
    #[serde(default = "default_true")]
    pub auto_paragraphs: bool,
    #[serde(default)]
    pub custom_prompt: Option<String>,
    #[serde(default)]
    pub remove_fillers: Vec<String>,
    #[serde(default)]
    pub keep_words: Vec<String>,
    #[serde(default)]
    pub examples: Vec<StyleExampleDto>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeaturesDto {
    pub selection_command_enabled: bool,
    pub clipboard_learn_enabled: bool,
    pub atspi_inplace_learn_enabled: bool,
    pub offline_quick_ask_enabled: bool,
    pub mpris_pause_enabled: bool,
    pub global_shortcuts_portal_enabled: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlossaryDto {
    pub terms: Vec<String>,
    pub aliases: BTreeMap<String, String>,
}

/// Strictly redacted view of `[polish]` — contains NO `api_key` or `api_key_env` values.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolishSummaryDto {
    pub configured: bool,
    pub enabled: bool,
    pub model: String,
    pub is_remote: bool,
    pub has_api_key: bool,
    pub has_api_key_env: bool,
    pub timeout_ms: u64,
    pub allow_remote: bool,
}

impl PolishSummaryDto {
    pub fn from_config(cfg: Option<&PolishConfig>) -> Self {
        match cfg {
            Some(pc) => Self {
                configured: true,
                enabled: pc.enabled,
                model: pc.model.clone(),
                is_remote: pc.is_remote(),
                has_api_key: pc.api_key.is_some(),
                has_api_key_env: pc.api_key_env.is_some(),
                timeout_ms: pc.timeout_ms,
                allow_remote: pc.allow_remote,
            },
            None => Self {
                configured: false,
                enabled: false,
                model: String::new(),
                is_remote: false,
                has_api_key: false,
                has_api_key_env: false,
                timeout_ms: 0,
                allow_remote: false,
            },
        }
    }
}

/// Complete non-secret settings payload loaded into the WebView.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsDto {
    pub config_path: String,
    pub config_dir: String,
    pub config_exists: bool,
    pub recording_max_secs: u64,
    pub draft_ttl_secs: u64,
    pub quick_paste_enabled: bool,
    pub window_level_paste: bool,
    pub auto_expand_draft: bool,
    pub audio_input_device: Option<String>,
    pub audio_fallback_to_default: bool,
    pub model_dir: Option<String>,
    pub asr_num_threads: u32,
    pub style: StyleDto,
    pub features: FeaturesDto,
    pub glossary: GlossaryDto,
    pub polish: PolishSummaryDto,
    pub is_fully_offline: bool,
    pub unknown_keys_preserved: bool,
}

impl SettingsDto {
    pub fn from_config(
        cfg: &Config,
        config_path: &str,
        config_dir: &str,
        config_exists: bool,
        unknown_keys_preserved: bool,
    ) -> Self {
        let is_fully_offline = match &cfg.polish {
            Some(pc) if pc.enabled => !pc.is_remote(),
            _ => true,
        };
        Self {
            config_path: config_path.to_owned(),
            config_dir: config_dir.to_owned(),
            config_exists,
            recording_max_secs: cfg.recording_max_secs,
            draft_ttl_secs: cfg.draft_ttl_secs,
            quick_paste_enabled: cfg.quick_paste_enabled,
            window_level_paste: cfg.window_level_paste,
            auto_expand_draft: cfg.auto_expand_draft,
            audio_input_device: cfg.audio_input_device.clone(),
            audio_fallback_to_default: cfg.audio_fallback_to_default,
            model_dir: cfg
                .model_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            asr_num_threads: cfg.asr_num_threads,
            style: StyleDto {
                conciseness: cfg.style.conciseness,
                tone: cfg.style.tone,
                semantic_formatting: cfg.style.semantic_formatting,
                preset: cfg.style.preset,
                clean_fillers: cfg.style.clean_fillers,
                dedupe_repetition: cfg.style.dedupe_repetition,
                allow_reorder: cfg.style.allow_reorder,
                merge_self_corrections: cfg.style.merge_self_corrections,
                auto_lists: cfg.style.auto_lists,
                auto_paragraphs: cfg.style.auto_paragraphs,
                custom_prompt: cfg.style.custom_prompt.clone(),
                remove_fillers: cfg.style.remove_fillers.clone(),
                keep_words: cfg.style.keep_words.clone(),
                examples: cfg
                    .style
                    .examples
                    .iter()
                    .map(|e| StyleExampleDto {
                        spoken: e.spoken.clone(),
                        polished: e.polished.clone(),
                        enabled: e.enabled,
                    })
                    .collect(),
            },
            features: FeaturesDto {
                selection_command_enabled: cfg.features.selection_command_enabled,
                clipboard_learn_enabled: cfg.features.clipboard_learn_enabled,
                atspi_inplace_learn_enabled: cfg.features.atspi_inplace_learn_enabled,
                offline_quick_ask_enabled: cfg.features.offline_quick_ask_enabled,
                mpris_pause_enabled: cfg.features.mpris_pause_enabled,
                global_shortcuts_portal_enabled: cfg.features.global_shortcuts_portal_enabled,
            },
            glossary: GlossaryDto {
                terms: cfg.glossary.terms.clone(),
                aliases: cfg.glossary.aliases.clone(),
            },
            polish: PolishSummaryDto::from_config(cfg.polish.as_ref()),
            is_fully_offline,
            unknown_keys_preserved,
        }
    }
}

/// Editable fields accepted from the WebView when saving settings.
///
/// Intentionally omits `api_key`, `api_key_env`, `endpoint`, `allow_remote`,
/// and any unknown TOML fields so those remain strictly under disk/backend control.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsPatchDto {
    pub recording_max_secs: u64,
    pub draft_ttl_secs: u64,
    pub quick_paste_enabled: bool,
    pub window_level_paste: bool,
    pub auto_expand_draft: bool,
    pub audio_input_device: Option<String>,
    pub audio_fallback_to_default: bool,
    pub model_dir: Option<String>,
    pub polish_enabled: Option<bool>,
    pub style: StyleDto,
    pub features: FeaturesDto,
    pub glossary: GlossaryDto,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReloadStatus {
    Reloaded,
    DaemonOffline,
    ReloadFailed,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSettingsResultDto {
    pub settings: SettingsDto,
    pub reload_status: ReloadStatus,
    pub reload_message: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyStatDto {
    pub date: String,
    pub chars: u64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageStatsDto {
    pub today_chars: u64,
    pub estimated_saved_secs: u64,
    pub last_7_days: Vec<DailyStatDto>,
}

impl UsageStatsDto {
    pub fn from_stats(stats: &UsageStats) -> Self {
        let today = today_local_date_string();
        let last_7_days = stats
            .last_7_days(&today)
            .into_iter()
            .map(|(date, chars)| DailyStatDto { date, chars })
            .collect();
        Self {
            today_chars: stats.today_chars(&today),
            estimated_saved_secs: stats.estimated_saved_secs(),
            last_7_days,
        }
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceDto {
    pub id: String,
    pub description: String,
    pub is_default: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevicesResultDto {
    pub devices: Vec<AudioDeviceDto>,
    pub error: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsrStatusDto {
    pub state: String, // "ready" | "unconfigured" | "missing_files"
    pub label: String,
    pub detail: String,
    pub model_name: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusDto {
    pub online: bool,
    pub phase: Option<String>,
    pub detail: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalStatusDto {
    pub state: String, // "disabled" | "available" | "unavailable" | "unknown"
    pub label: String,
    pub version: Option<u32>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelEntryDto {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub kind: String, // "asr_archive" | "llm_gguf"
    pub size_bytes: u64,
    pub size_human: String,
    pub installed: bool,
    pub has_sha256: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDownloadResultDto {
    pub id: String,
    pub installed_path: String,
    pub auto_configured_asr: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartStatusDto {
    pub available: bool,
    pub enabled: bool,
    pub detail: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckDto {
    pub current_version: String,
    pub status: String, // "up_to_date" | "update_available" | "no_release" | "error"
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub can_self_update: bool,
    pub message: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInstallResultDto {
    pub version: String,
    pub install_dir: String,
    pub restarted_daemon: bool,
    pub message: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicTestResultDto {
    pub status: String, // "passed" | "silence" | "no_frames" | "blocked" | "error"
    pub peak_rms: String,
    pub duration_ms: u64,
    pub saved_audio: bool,
    pub message: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalLlmServiceDto {
    pub available: bool,
    pub binary_ready: bool,
    pub model_ready: bool,
    pub active: bool,
    pub endpoint: String,
    pub model_name: Option<String>,
    pub detail: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningCandidateDto {
    pub from: String,
    pub to: String,
    pub count: u32,
    pub threshold: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillerObservationDto {
    pub word: String,
    pub count: u32,
    pub threshold: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutPreferenceDto {
    pub key: String,
    pub label: String,
    pub count: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningRuleDto {
    pub from: String,
    pub to: String,
    pub source: miaotype_core::LearningSource,
    pub source_label: String,
    pub state: miaotype_core::LearningRuleState,
    pub state_label: String,
    pub count: u32,
    pub threshold: u32,
    pub last_seen_unix_ms: Option<u64>,
    pub last_seen_label: String,
    pub reason: String,
    pub scope: String,
    pub auto_promotable: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleSuggestionDto {
    pub kind: String,
    pub key: String,
    pub label: String,
    pub count: u32,
    pub reason: String,
    pub scope: String,
    pub adopted: bool,
    pub level: Option<miaotype_core::FillerAdaptLevel>,
    pub overridden_by_setting: bool,
    pub override_note: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningCenterDto {
    pub paused: bool,
    pub corrupted: bool,
    pub error: Option<String>,
    pub learning_path: String,
    pub rules: Vec<LearningRuleDto>,
    pub filler_observations: Vec<FillerObservationDto>,
    pub layout_preferences: Vec<LayoutPreferenceDto>,
    pub style_suggestions: Vec<StyleSuggestionDto>,
    pub adapted_filler_count: usize,
    pub adapted_layout_count: usize,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningActionResultDto {
    pub center: LearningCenterDto,
    pub settings: Option<SettingsDto>,
    pub reload_status: ReloadStatus,
    pub message: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningSummaryDto {
    pub alias_candidates: Vec<LearningCandidateDto>,
    pub filler_observations: Vec<FillerObservationDto>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsOverviewDto {
    pub version: String,
    pub repo_url: String,
    pub daemon: DaemonStatusDto,
    pub asr: AsrStatusDto,
    pub portal: PortalStatusDto,
    pub autostart: AutostartStatusDto,
    pub local_llm: LocalLlmServiceDto,
    pub learning: LearningSummaryDto,
    pub models_dir: Option<String>,
    pub models: Vec<ModelEntryDto>,
    pub capabilities: PlatformCapabilityReport,
}

#[test]
fn desktop_bindings() {
    use miaotype_runtime::{
        CapabilityEntry, CapabilityStatus, DraftCapabilities, UiCommand, UiSnapshot,
        overlay::OverlayFrame,
    };
    use ts_rs::TS;
    let cfg = ts_rs::Config::new().with_large_int("number");
    macro_rules! declarations {
        ($($ty:ty),+) => {[$(format!("export {}", <$ty>::decl(&cfg))),+].join("\n")};
    }
    let types = declarations!(
        Conciseness,
        Tone,
        StylePreset,
        miaotype_core::PolishStatus,
        miaotype_core::PolishDegradeReason,
        miaotype_core::DraftRepolishMode,
        miaotype_core::StylePreviewItem,
        miaotype_core::StylePreviewResponse,
        miaotype_core::DictationScene,
        miaotype_runtime::TryDictatePhase,
        miaotype_runtime::TryDictateSnapshot,
        CapabilityStatus,
        CapabilityEntry,
        PlatformCapabilityReport,
        DraftCapabilities,
        miaotype_core::DisambiguationOption,
        UiSnapshot,
        UiCommand,
        OverlayFrame,
        StyleExampleDto,
        StyleDto,
        FeaturesDto,
        GlossaryDto,
        PolishSummaryDto,
        SettingsDto,
        SettingsPatchDto,
        ReloadStatus,
        SaveSettingsResultDto,
        DailyStatDto,
        UsageStatsDto,
        AudioDeviceDto,
        AudioDevicesResultDto,
        AsrStatusDto,
        DaemonStatusDto,
        PortalStatusDto,
        ModelEntryDto,
        ModelDownloadResultDto,
        AutostartStatusDto,
        LocalLlmServiceDto,
        UpdateCheckDto,
        UpdateInstallResultDto,
        MicTestResultDto,
        LearningCandidateDto,
        FillerObservationDto,
        LayoutPreferenceDto,
        miaotype_core::LearningSource,
        miaotype_core::LearningRuleState,
        miaotype_core::FillerAdaptLevel,
        StyleSuggestionDto,
        LearningRuleDto,
        LearningCenterDto,
        LearningActionResultDto,
        LearningSummaryDto,
        SettingsOverviewDto
    );
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/types/generated.ts");
    let types = types
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    let expected =
        format!("// Generated by the Rust desktop_bindings test. Do not edit.\n{types}\n");
    if std::env::var_os("MIAOTYPE_GENERATE_BINDINGS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
}

#[test]
fn desktop_theme() {
    // Read the exact properties used by the reference GTK widgets.
    let settings = include_str!("../../../../crates/app/src/settings_ui/css.rs");
    let overlay = include_str!("../../../../crates/app/src/ui/css.rs");
    let mut css = String::from("/* Generated by the Rust desktop_theme test. */\n:root {\n");
    for (key, source, selector, property) in [
        (
            "bg-window",
            settings,
            "window.miao-settings-window",
            "background-color",
        ),
        ("bg-sidebar", settings, ".miao-sidebar", "background-color"),
        ("text-primary", settings, ".miao-brand-title", "color"),
        ("text-secondary", settings, ".miao-muted", "color"),
        ("text-muted", settings, ".miao-brand-sub", "color"),
        ("green", settings, ".miao-metric-green", "color"),
        ("amber", settings, ".miao-metric-amber", "color"),
        ("bg-card", overlay, ".miao-capsule", "background-color"),
        ("capsule-radius", overlay, ".miao-capsule", "border-radius"),
        (
            "accent-gradient",
            settings,
            "button.miao-btn-accent",
            "background-image",
        ),
    ] {
        let (_, rule) = source.split_once(&format!("\n{selector} {{")).unwrap();
        let value = rule
            .split_once('}')
            .unwrap()
            .0
            .lines()
            .filter_map(|line| line.trim().split_once(": "))
            .find(|(name, _)| *name == property)
            .unwrap()
            .1;
        css.push_str(&format!("  --{key}: {value}\n"));
    }
    css.push_str("}\n");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/theme.css");
    if std::env::var_os("MIAOTYPE_GENERATE_BINDINGS").is_some() {
        std::fs::write(&path, &css).unwrap();
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), css);
}
