//! Pure Rust core for MiaoType: configuration, 3-layer text pipeline,
//! ordered-span risk hints, and deterministic session state machine.

pub mod config;
pub mod context_disambig;
pub mod glossary;
pub mod learning;
pub mod models;
pub mod pipeline;
pub mod polish;
pub mod repolish;
pub mod risk;
pub mod scene;
pub mod state;
pub mod stats;
pub mod updater;

pub use config::{
    Conciseness, Config, ConfigError, FeaturesConfig, GlossaryConfig, PolishConfig, RedactedSecret,
    StyleConfig, StyleExample, StylePreset, Tone, save_config_to_toml_file,
    upsert_glossary_in_toml_file, upsert_glossary_scene_in_toml_file,
};
pub use context_disambig::{ContextPreferenceCache, RankedCandidates};
pub use glossary::{
    ADOPTABLE_FILLERS, EditCategory, Layer1Output, apply_layer1, apply_layer1_fix_only,
    apply_layer1_with_style, classify_edit_changes, extract_layout_preferences,
    extract_learned_alias, extract_learned_aliases, extract_learned_aliases_from_snippet,
    extract_removed_fillers, is_adoptable_filler, is_safe_auto_alias, is_safe_auto_style_example,
    is_safe_manual_alias_suggestion, is_sensitive_text,
};
pub use learning::{
    AutoAliasDecision, AutoAliasRule, CandidateEntry, DEFAULT_AUTO_PROMOTE_THRESHOLD,
    FillerAdaptLevel, LearningRuleState, LearningSource, LearningStore, RecordAutoOutcome,
    StyleSuggestion, TermUsage, default_learning_path, find_intra_batch_conflicts,
    format_unix_ms_utc, layout_preference_label, normalize_learning_key, unix_now_ms,
};
pub use models::{
    DEFAULT_LOCAL_LLM_PORT, DownloadProgress, ModelKind, ModelSpec, builtin_model_catalog,
    default_models_dir, download_model, find_installed_asr_runtime_lib,
    find_installed_llama_server, find_installed_llm_gguf, find_model_spec, format_bytes_human,
    is_model_installed, model_local_path, render_llama_server_systemd_unit,
};
pub use pipeline::{
    PipelineResult, run_pipeline, run_pipeline_with_context, run_pipeline_with_context_prefs,
    run_pipeline_with_options, run_pipeline_with_style,
};
pub use polish::{
    FakePolishProvider, OpenAiCompatibleProvider, PolishDegradeReason, PolishOutcome,
    PolishProvider, PolishRequest, PolishResponse, PolishStatus, SYSTEM_PROMPT,
    build_draft_edit_prompt, build_quick_ask_prompt, build_selection_command_prompt,
    build_system_prompt, polish_with_fallback, polish_with_fallback_styled, sanitize_polish_output,
    style_preview_sample,
};
pub use repolish::{
    DraftRepolishMode, StylePreviewItem, StylePreviewResponse, adjacent_conciseness_tiers,
    build_repolish_style, run_real_style_preview, sanitize_style_for_remote,
    summarize_preview_diff, summarize_preview_diff_with_reason, validate_list_repolish_output,
};
pub use risk::{ChangeDirection, RiskAssessment, RiskFinding, RiskKind, assess_risk};
pub use scene::{
    DEFAULT_HOTWORD_BUDGET, DictationScene, DisambiguationOption, MAX_HOTWORD_BUDGET,
    apply_disambiguation_option, build_polish_alias_hints_for_sentence,
    build_polish_terms_for_sentence, detect_hotword_list_echo, find_disambiguation_options,
    find_disambiguation_options_with_context, find_disambiguation_options_with_learning,
    select_hotwords,
};
pub use state::{
    Action, BlockedReason, ClipboardState, DeliveryOutcome, DeliveryPlan, Draft, DraftRepolishUndo,
    Event, NotSentReason, Notice, SessionError, SessionId, SessionPhase, SessionStateMachine,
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
