//! Pure Rust core for MiaoType: configuration, 3-layer text pipeline,
//! ordered-span risk hints, and deterministic session state machine.

pub mod config;
pub mod glossary;
pub mod learning;
pub mod models;
pub mod pipeline;
pub mod polish;
pub mod risk;
pub mod state;
pub mod stats;
pub mod updater;

pub use config::{
    Conciseness, Config, ConfigError, FeaturesConfig, GlossaryConfig, PolishConfig, RedactedSecret,
    StyleConfig, StyleExample, Tone, save_config_to_toml_file, upsert_glossary_in_toml_file,
};
pub use glossary::{
    Layer1Output, apply_layer1, extract_learned_alias, extract_learned_aliases,
    extract_learned_aliases_from_snippet, extract_removed_fillers, is_safe_auto_style_example,
};
pub use learning::{
    CandidateEntry, DEFAULT_AUTO_PROMOTE_THRESHOLD, LearningStore, TermUsage, default_learning_path,
};
pub use models::{
    DEFAULT_LOCAL_LLM_PORT, DownloadProgress, ModelKind, ModelSpec, builtin_model_catalog,
    default_models_dir, download_model, find_installed_asr_runtime_lib,
    find_installed_llama_server, find_installed_llm_gguf, find_model_spec, format_bytes_human,
    is_model_installed, model_local_path, render_llama_server_systemd_unit,
};
pub use pipeline::{
    PipelineResult, run_pipeline, run_pipeline_with_options, run_pipeline_with_style,
};
pub use polish::{
    FakePolishProvider, OpenAiCompatibleProvider, PolishDegradeReason, PolishOutcome,
    PolishProvider, PolishRequest, PolishResponse, SYSTEM_PROMPT, build_draft_edit_prompt,
    build_quick_ask_prompt, build_selection_command_prompt, build_system_prompt,
    polish_with_fallback, polish_with_fallback_styled, sanitize_polish_output,
    style_preview_sample,
};
pub use risk::{ChangeDirection, RiskAssessment, RiskFinding, RiskKind, assess_risk};
pub use state::{
    Action, BlockedReason, ClipboardState, DeliveryOutcome, DeliveryPlan, Draft, Event,
    NotSentReason, Notice, SessionError, SessionId, SessionPhase, SessionStateMachine,
    StateMachineConfig, StatusSnapshot, TargetTrust, UnknownReason,
};
pub use stats::{
    BASELINE_TYPING_CHARS_PER_MIN, DailyStat, UsageStats, default_stats_path,
    today_local_date_string,
};
pub use updater::{
    AppliedUpdate, DEFAULT_RELEASES_API_URL, GITHUB_REPO_URL, ReleaseAssetInfo, ReleaseInfo,
    UpdateCheckResult, UpdateProgress, check_latest_release, default_install_dir,
    default_update_staging_root, download_and_install_update, is_newer_version, parse_semver,
    parse_sha256_for_asset, target_archive_name, validate_download_url, validate_tar_listing,
};
