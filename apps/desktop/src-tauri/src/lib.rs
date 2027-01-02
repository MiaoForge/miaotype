//! Tauri v2 command layer for the MiaoType cross-platform settings client.
//!
//! Runs as an independent settings process (never loads a second ASR/LLM model).
//! Every IO, D-Bus, audio, update, or download command executes on
//! `tauri::async_runtime::spawn_blocking` so the WebView thread never stalls.

pub mod config_store;
pub mod dto;
pub mod probes;
#[cfg(target_os = "linux")]
mod shortcuts;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use miaotype_audio::{AudioCapture, AudioEvent, SystemAudioCapture};
use miaotype_core::{
    DEFAULT_RELEASES_API_URL, GITHUB_REPO_URL, ModelKind, UpdateCheckResult, UsageStats,
    builtin_model_catalog, check_latest_release, default_install_dir, default_models_dir,
    default_stats_path, default_update_staging_root, download_and_install_update, download_model,
};
use tauri::Emitter;

use config_store::{
    load_settings_from_path, resolve_config_path, resolve_socket_path, save_and_reload,
};
use dto::{
    AudioDevicesResultDto, AutostartStatusDto, LocalLlmServiceDto, MicTestResultDto,
    ModelDownloadResultDto, SaveSettingsResultDto, SettingsDto, SettingsOverviewDto,
    SettingsPatchDto, UpdateCheckDto, UpdateInstallResultDto, UsageStatsDto,
};
use probes::{
    check_updates, probe_asr_status, probe_audio_devices, probe_autostart_status,
    probe_capabilities, probe_daemon_status, probe_learning_summary, probe_local_llm_service,
    probe_models_catalog, probe_portal_status, restart_daemon_systemd_if_active,
    set_autostart_enabled, start_local_llm_service as start_local_llm_service_impl,
    stop_local_llm_service as stop_local_llm_service_impl,
};

#[derive(Clone, serde::Serialize)]
struct UpdateProgressPayload {
    downloaded_bytes: u64,
    total_bytes: u64,
    stage: String,
}

#[derive(Clone, serde::Serialize)]
struct DownloadProgressPayload {
    id: String,
    downloaded_bytes: u64,
    total_bytes: u64,
    stage: String,
}

#[derive(Clone, serde::Serialize)]
struct MicTestLevelPayload {
    current_rms: f32,
    peak_rms: f32,
    elapsed_ms: u64,
    got_frame: bool,
}

#[derive(Default)]
struct MicTestState {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl MicTestState {
    fn start_new(&self) -> Arc<AtomicBool> {
        let mut guard = self.cancel.lock().unwrap();
        if let Some(prev) = guard.take() {
            prev.store(true, Ordering::Release);
        }
        let flag = Arc::new(AtomicBool::new(false));
        *guard = Some(Arc::clone(&flag));
        flag
    }

    fn cancel_active(&self) {
        if let Some(flag) = self.cancel.lock().unwrap().take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn clear_if_same(&self, flag: &Arc<AtomicBool>) {
        let mut guard = self.cancel.lock().unwrap();
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, flag)) {
            *guard = None;
        }
    }
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|err| format!("后台任务执行失败：{err}"))?
}

#[tauri::command]
async fn get_settings() -> Result<SettingsDto, String> {
    run_blocking(|| {
        let path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (_, dto) = load_settings_from_path(&path)?;
        Ok(dto)
    })
    .await
}

#[tauri::command]
async fn save_settings(
    patch: SettingsPatchDto,
    base: SettingsPatchDto,
    glossary_only: Option<bool>,
) -> Result<SaveSettingsResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let sock_path = resolve_socket_path();
        save_and_reload(
            &cfg_path,
            &sock_path,
            &patch,
            &base,
            glossary_only.unwrap_or(false),
        )
    })
    .await
}

#[derive(Default)]
struct StylePreviewState {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl StylePreviewState {
    fn start_new(&self) -> Arc<AtomicBool> {
        let mut guard = self.cancel.lock().unwrap();
        if let Some(prev) = guard.take() {
            prev.store(true, Ordering::Release);
        }
        let flag = Arc::new(AtomicBool::new(false));
        *guard = Some(Arc::clone(&flag));
        flag
    }

    fn cancel_active(&self) {
        if let Some(flag) = self.cancel.lock().unwrap().take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn clear_if_same(&self, flag: &Arc<AtomicBool>) {
        let mut guard = self.cancel.lock().unwrap();
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, flag)) {
            *guard = None;
        }
    }
}

#[tauri::command]
async fn preview_style_tiers(
    state: tauri::State<'_, Arc<StylePreviewState>>,
    input_text: String,
    style: dto::StyleDto,
    ui_is_remote: bool,
) -> Result<miaotype_core::StylePreviewResponse, String> {
    let preview_state = Arc::clone(&state);
    let cancel_flag = preview_state.start_new();
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (mut cfg, _) = load_settings_from_path(&cfg_path)?;
        let actual_is_remote = cfg
            .polish
            .as_ref()
            .is_some_and(|p| p.enabled && p.is_remote());
        if actual_is_remote != ui_is_remote {
            return Err("磁盘配置已变更（远端状态与界面提示不一致），请刷新后重试".to_owned());
        }
        cfg.style.conciseness = style.conciseness;
        cfg.style.tone = style.tone;
        cfg.style.semantic_formatting = style.semantic_formatting;
        cfg.style.preset = style.preset;
        cfg.style.clean_fillers = style.clean_fillers;
        cfg.style.dedupe_repetition = style.dedupe_repetition;
        cfg.style.allow_reorder = style.allow_reorder;
        cfg.style.merge_self_corrections = style.merge_self_corrections;
        cfg.style.auto_lists = style.auto_lists;
        cfg.style.auto_paragraphs = style.auto_paragraphs;
        let learning = default_stats_path()
            .as_deref()
            .and_then(|p| p.parent())
            .map(|d| d.join("learning.json"))
            .and_then(|p| miaotype_core::LearningStore::load_or_error(&p).ok());
        let provider: Option<miaotype_core::OpenAiCompatibleProvider> = cfg
            .polish
            .as_ref()
            .filter(|pc| pc.enabled)
            .and_then(|pc| miaotype_core::OpenAiCompatibleProvider::from_config(pc).ok());
        let provider_ref = provider
            .as_ref()
            .map(|p| p as &dyn miaotype_core::PolishProvider);
        let out = miaotype_core::run_real_style_preview(
            &input_text,
            &cfg,
            learning.as_ref(),
            provider_ref,
            Some(cancel_flag.as_ref()),
        );
        preview_state.clear_if_same(&cancel_flag);
        out
    })
    .await
}

#[tauri::command]
async fn cancel_style_preview(
    state: tauri::State<'_, Arc<StylePreviewState>>,
) -> Result<(), String> {
    state.cancel_active();
    Ok(())
}

#[tauri::command]
async fn start_try_dictate(
    state: tauri::State<'_, Arc<miaotype_runtime::TryDictateController>>,
) -> Result<miaotype_runtime::TryDictateSnapshot, String> {
    let ctrl = Arc::clone(&state);
    // Reserve the generation ticket synchronously BEFORE spawning blocking disk I/O
    // so a racing clear/cancel/window-close prevents ever opening the microphone.
    let ticket = ctrl.reserve_start_ticket()?;
    run_blocking(move || {
        let cfg_path = match resolve_config_path() {
            Some(p) => p,
            None => {
                let msg = "无法解析配置路径".to_owned();
                ctrl.abort_start_ticket(ticket, Some(msg.clone()));
                return Err(msg);
            }
        };
        let (cfg, _) = match load_settings_from_path(&cfg_path) {
            Ok(res) => res,
            Err(err) => {
                ctrl.abort_start_ticket(ticket, Some(err.clone()));
                return Err(err);
            }
        };
        let learning = resolve_learning_path()
            .and_then(|p| miaotype_core::LearningStore::load_or_error(&p).ok());
        ctrl.start_with_ticket(ticket, cfg, learning)
    })
    .await
}

#[tauri::command]
async fn stop_try_dictate(
    state: tauri::State<'_, Arc<miaotype_runtime::TryDictateController>>,
) -> Result<miaotype_runtime::TryDictateSnapshot, String> {
    let ctrl = Arc::clone(&state);
    run_blocking(move || ctrl.stop_and_transcribe()).await
}

#[tauri::command]
async fn cancel_try_dictate(
    state: tauri::State<'_, Arc<miaotype_runtime::TryDictateController>>,
    expected_generation: Option<u64>,
) -> Result<miaotype_runtime::TryDictateSnapshot, String> {
    Ok(match expected_generation {
        Some(g) => state.cancel_if_generation(g),
        None => state.cancel_if_active(),
    })
}

#[tauri::command]
async fn clear_try_dictate(
    state: tauri::State<'_, Arc<miaotype_runtime::TryDictateController>>,
) -> Result<miaotype_runtime::TryDictateSnapshot, String> {
    Ok(state.clear())
}

#[tauri::command]
async fn get_try_dictate_status(
    state: tauri::State<'_, Arc<miaotype_runtime::TryDictateController>>,
) -> Result<miaotype_runtime::TryDictateSnapshot, String> {
    Ok(state.snapshot())
}

fn resolve_learning_path() -> Option<std::path::PathBuf> {
    default_stats_path()
        .as_deref()
        .and_then(|p| p.parent())
        .map(|d| d.join("learning.json"))
        .or_else(miaotype_core::default_learning_path)
}

fn load_learning_center_dto(
    learning_path: &std::path::Path,
    cfg: &miaotype_core::Config,
) -> dto::LearningCenterDto {
    let path_str = learning_path.to_string_lossy().into_owned();
    let mut store = match miaotype_core::LearningStore::load_or_error(learning_path) {
        Ok(s) => s,
        Err(err) => {
            return dto::LearningCenterDto {
                paused: true,
                corrupted: true,
                error: Some(format!("学习文件损坏，已停止自动写入以防覆盖：{err}")),
                learning_path: path_str,
                rules: Vec::new(),
                filler_observations: Vec::new(),
                layout_preferences: Vec::new(),
                style_suggestions: Vec::new(),
                adapted_filler_count: 0,
                adapted_layout_count: 0,
            };
        }
    };
    let _ = store.reconcile_with_manual(&cfg.glossary, None);
    let mut rules: Vec<dto::LearningRuleDto> = store
        .rules
        .values()
        .map(|r| dto::LearningRuleDto {
            from: r.from.clone(),
            to: r.to.clone(),
            source: r.source,
            source_label: r.source.label().to_owned(),
            state: r.state,
            state_label: r.state.label().to_owned(),
            count: r.count,
            threshold: miaotype_core::DEFAULT_AUTO_PROMOTE_THRESHOLD,
            last_seen_unix_ms: r.last_seen_unix_ms,
            last_seen_label: miaotype_core::format_unix_ms_utc(r.last_seen_unix_ms),
            reason: r.effective_reason().to_owned(),
            scope: r.effective_scope().to_owned(),
            auto_promotable: r.auto_promotable,
        })
        .collect();
    rules.sort_by(|a, b| {
        let rank = |s: miaotype_core::LearningRuleState| match s {
            miaotype_core::LearningRuleState::Conflict => 0,
            miaotype_core::LearningRuleState::Candidate => 1,
            miaotype_core::LearningRuleState::Active => 2,
            miaotype_core::LearningRuleState::Ignored => 3,
        };
        rank(a.state)
            .cmp(&rank(b.state))
            .then_with(|| {
                b.last_seen_unix_ms
                    .unwrap_or(0)
                    .cmp(&a.last_seen_unix_ms.unwrap_or(0))
            })
            .then_with(|| a.from.cmp(&b.from))
    });
    let style_suggestions: Vec<dto::StyleSuggestionDto> = store
        .build_style_suggestions(&cfg.style)
        .into_iter()
        .map(|s| dto::StyleSuggestionDto {
            kind: s.kind.to_owned(),
            key: s.key,
            label: s.label,
            count: s.count,
            reason: s.reason,
            scope: s.scope,
            adopted: s.adopted,
            level: s.level,
            overridden_by_setting: s.overridden_by_setting,
            override_note: s.override_note,
        })
        .collect();
    let adapted_filler_count = store.adapted_fillers.len();
    let adapted_layout_count = store.adapted_layouts.len();
    let mut filler_observations: Vec<dto::FillerObservationDto> = store
        .filler_removals
        .into_iter()
        .map(|(word, count)| dto::FillerObservationDto {
            word,
            count,
            threshold: miaotype_core::DEFAULT_AUTO_PROMOTE_THRESHOLD,
        })
        .collect();
    filler_observations.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.word.cmp(&b.word)));
    let mut layout_preferences: Vec<dto::LayoutPreferenceDto> = store
        .layout_preferences
        .into_iter()
        .map(|(key, count)| dto::LayoutPreferenceDto {
            label: miaotype_core::layout_preference_label(&key).to_owned(),
            key,
            count,
        })
        .collect();
    layout_preferences.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
    dto::LearningCenterDto {
        paused: store.paused,
        corrupted: false,
        error: None,
        learning_path: path_str,
        rules,
        filler_observations,
        layout_preferences,
        style_suggestions,
        adapted_filler_count,
        adapted_layout_count,
    }
}

fn load_settings_dto_from_path(
    cfg_path: &std::path::Path,
) -> Result<(miaotype_core::Config, dto::SettingsDto), String> {
    load_settings_from_path(cfg_path)
}

fn combine_reload_status(
    a: (dto::ReloadStatus, Option<String>),
    b: (dto::ReloadStatus, Option<String>),
) -> (dto::ReloadStatus, Option<String>) {
    match (a.0, b.0) {
        (dto::ReloadStatus::ReloadFailed, _) => a,
        (_, dto::ReloadStatus::ReloadFailed) => b,
        (dto::ReloadStatus::DaemonOffline, _) => a,
        (_, dto::ReloadStatus::DaemonOffline) => b,
        _ => (dto::ReloadStatus::Reloaded, None),
    }
}

#[tauri::command]
async fn get_learning_center() -> Result<dto::LearningCenterDto, String> {
    run_blocking(|| {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        Ok(load_learning_center_dto(&learning_path, &cfg))
    })
    .await
}

#[tauri::command]
async fn learning_set_paused(paused: bool) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.paused = paused;
            true
        })?;
        let (reload_status, reload_msg) =
            config_store::notify_daemon_reload_learning(&resolve_socket_path());
        let base = if paused {
            "已暂停自动学习"
        } else {
            "已恢复自动学习"
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg.unwrap_or_else(|| base.to_owned()),
        })
    })
    .await
}

#[tauri::command]
async fn learning_revoke_rule(
    from: String,
    to: Option<String>,
) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.revoke_rule(&from, to.as_deref())
        })?;
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        let message = if changed {
            reload_msg.unwrap_or_else(|| "已撤销该条自动规则（手动词表不受影响）".to_owned())
        } else {
            "未找到可撤销的非忽略规则".to_owned()
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message,
        })
    })
    .await
}

#[tauri::command]
async fn learning_ignore_rule(
    from: String,
    to: String,
) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.ignore_rule(&from, &to, Some(miaotype_core::unix_now_ms()))
        })?;
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg.unwrap_or_else(|| "已永久忽略该词对".to_owned()),
        })
    })
    .await
}

#[tauri::command]
async fn learning_unignore_rule(
    from: String,
    to: String,
) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.unignore_rule(&from, &to)
        })?;
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg.unwrap_or_else(|| "已撤销忽略状态".to_owned()),
        })
    })
    .await
}

#[tauri::command]
async fn learning_clear_auto() -> Result<dto::LearningActionResultDto, String> {
    run_blocking(|| {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.clear_auto_data();
            true
        })?;
        let (reload_status, reload_msg) =
            config_store::notify_daemon_reload_learning(&resolve_socket_path());
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg
                .unwrap_or_else(|| "已清空自动学习数据（手动配置已保留）".to_owned()),
        })
    })
    .await
}

#[tauri::command]
async fn learning_as_term(
    from: String,
    to: String,
) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        miaotype_core::LearningStore::promote_rule_as_term(&learning_path, &cfg_path, &from, &to)?;
        let sock = resolve_socket_path();
        let (reload_status, reload_msg) = combine_reload_status(
            config_store::notify_daemon_reload(&sock, true),
            config_store::notify_daemon_reload_learning(&sock),
        );
        let (cfg, settings_dto) = load_settings_dto_from_path(&cfg_path)?;
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: Some(settings_dto),
            reload_status,
            message: reload_msg.unwrap_or_else(|| {
                format!("已将「{to}」作为术语加入手动词表（仅拼写提示，不全局替换）")
            }),
        })
    })
    .await
}

#[tauri::command]
async fn learning_always_replace(
    from: String,
    to: String,
) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        miaotype_core::LearningStore::promote_rule_always_replace(
            &learning_path,
            &cfg_path,
            &from,
            &to,
        )?;
        let sock = resolve_socket_path();
        let (reload_status, reload_msg) = combine_reload_status(
            config_store::notify_daemon_reload(&sock, true),
            config_store::notify_daemon_reload_learning(&sock),
        );
        let (cfg, settings_dto) = load_settings_dto_from_path(&cfg_path)?;
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: Some(settings_dto),
            reload_status,
            message: reload_msg
                .unwrap_or_else(|| format!("已将「{from} → {to}」写入手动词表并全局生效")),
        })
    })
    .await
}

#[tauri::command]
async fn learning_adopt_filler(
    word: String,
    level: miaotype_core::FillerAdaptLevel,
) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let mut rejected_reason: Option<String> = None;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            let trimmed = word.trim();
            if !miaotype_core::is_adoptable_filler(trimmed) {
                rejected_reason = Some(format!("「{trimmed}」不在可采纳口癖白名单内，已拒绝"));
                return false;
            }
            if !s.filler_removals.contains_key(trimmed) && !s.adapted_fillers.contains_key(trimmed)
            {
                rejected_reason = Some(format!("口癖建议「{trimmed}」已不存在或已清空，请刷新"));
                return false;
            }
            s.adopt_observed_filler(trimmed, level)
        })?;
        if let Some(err) = rejected_reason {
            return Err(err);
        }
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        let message = reload_msg.unwrap_or_else(|| {
            if changed {
                format!("已采纳口癖偏好「{word}」（{}，仅本机）", level.label())
            } else {
                format!("口癖偏好「{word}」已处于{}状态", level.label())
            }
        });
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message,
        })
    })
    .await
}

#[tauri::command]
async fn learning_revoke_filler(word: String) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.revoke_filler_adaptation(&word)
        })?;
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg
                .unwrap_or_else(|| format!("已撤销口癖偏好「{word}」（保留统计次数）")),
        })
    })
    .await
}

#[tauri::command]
async fn learning_adopt_layout(key: String) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let mut rejected_reason: Option<String> = None;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            let trimmed = key.trim();
            if !matches!(
                trimmed,
                "split_paragraph"
                    | "merge_paragraph"
                    | "format_list"
                    | "add_quotes"
                    | "remove_quotes"
            ) {
                rejected_reason = Some(format!("「{trimmed}」不是有效的排版偏好"));
                return false;
            }
            if !s.layout_preferences.contains_key(trimmed)
                && !s.adapted_layouts.iter().any(|x| x == trimmed)
            {
                rejected_reason = Some(format!(
                    "排版建议「{}」已不存在或已清空，请刷新",
                    miaotype_core::layout_preference_label(trimmed)
                ));
                return false;
            }
            s.adopt_observed_layout(trimmed)
        })?;
        if let Some(err) = rejected_reason {
            return Err(err);
        }
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        let message = reload_msg.unwrap_or_else(|| {
            let label = miaotype_core::layout_preference_label(&key);
            if changed {
                format!("已采纳排版偏好「{label}」（仅本机）")
            } else {
                format!("排版偏好「{label}」已处于采纳状态")
            }
        });
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message,
        })
    })
    .await
}

#[tauri::command]
async fn learning_revoke_layout(key: String) -> Result<dto::LearningActionResultDto, String> {
    run_blocking(move || {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.revoke_layout_adaptation(&key)
        })?;
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg.unwrap_or_else(|| {
                format!(
                    "已撤销排版偏好「{}」（保留统计次数）",
                    miaotype_core::layout_preference_label(&key)
                )
            }),
        })
    })
    .await
}

#[tauri::command]
async fn learning_reset_adaptations() -> Result<dto::LearningActionResultDto, String> {
    run_blocking(|| {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let learning_path =
            resolve_learning_path().ok_or_else(|| "无法解析学习文件路径".to_owned())?;
        let changed = miaotype_core::LearningStore::mutate_with_lock(&learning_path, |s| {
            s.reset_style_adaptations()
        })?;
        let (reload_status, reload_msg) = if changed {
            config_store::notify_daemon_reload_learning(&resolve_socket_path())
        } else {
            (dto::ReloadStatus::Reloaded, None)
        };
        Ok(dto::LearningActionResultDto {
            center: load_learning_center_dto(&learning_path, &cfg),
            settings: None,
            reload_status,
            message: reload_msg.unwrap_or_else(|| {
                "已恢复未适配状态（手动配置、术语、收藏示例与统计次数均已保留）".to_owned()
            }),
        })
    })
    .await
}

#[tauri::command]
async fn get_usage_stats() -> Result<UsageStatsDto, String> {
    run_blocking(|| {
        let stats = default_stats_path()
            .as_deref()
            .and_then(|p| UsageStats::load_from_file(p).ok())
            .unwrap_or_default();
        Ok(UsageStatsDto::from_stats(&stats))
    })
    .await
}

#[tauri::command]
async fn get_overview() -> Result<SettingsOverviewDto, String> {
    run_blocking(|| {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        let sock_path = resolve_socket_path();
        let mut asr = probe_asr_status(&cfg);
        let daemon = probe_daemon_status(&sock_path, &mut asr);
        let portal = probe_portal_status(&cfg);
        let autostart = probe_autostart_status();
        let local_llm = probe_local_llm_service();
        let learning = probe_learning_summary();
        let (models_dir, models) = probe_models_catalog(&cfg);
        let capabilities = probe_capabilities(&cfg);

        Ok(SettingsOverviewDto {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            repo_url: GITHUB_REPO_URL.to_owned(),
            daemon,
            asr,
            portal,
            autostart,
            local_llm,
            learning,
            models_dir,
            models,
            capabilities,
        })
    })
    .await
}

#[tauri::command]
async fn list_audio_devices() -> Result<AudioDevicesResultDto, String> {
    run_blocking(|| Ok(probe_audio_devices())).await
}

#[tauri::command]
async fn set_autostart(enabled: bool) -> Result<AutostartStatusDto, String> {
    run_blocking(move || set_autostart_enabled(enabled)).await
}

#[tauri::command]
async fn start_local_llm_service() -> Result<LocalLlmServiceDto, String> {
    run_blocking(start_local_llm_service_impl).await
}

#[tauri::command]
async fn stop_local_llm_service() -> Result<LocalLlmServiceDto, String> {
    run_blocking(stop_local_llm_service_impl).await
}

#[tauri::command]
async fn check_for_updates() -> Result<UpdateCheckDto, String> {
    run_blocking(|| Ok(check_updates())).await
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<UpdateInstallResultDto, String> {
    run_blocking(move || {
        let current = env!("CARGO_PKG_VERSION");
        let release = match check_latest_release(current, DEFAULT_RELEASES_API_URL)? {
            UpdateCheckResult::UpdateAvailable { release, .. } => release,
            UpdateCheckResult::UpToDate { .. } => {
                return Err("当前已是最新版本".to_owned());
            }
            UpdateCheckResult::NoReleasePublished { .. } => {
                return Err("暂无可下载的发布版本".to_owned());
            }
        };
        let install_dir = default_install_dir();
        let staging_root = default_update_staging_root();
        let app_handle = app.clone();
        let applied =
            download_and_install_update(&release, &install_dir, &staging_root, move |p| {
                let _ = app_handle.emit(
                    "app-update-progress",
                    UpdateProgressPayload {
                        downloaded_bytes: p.downloaded_bytes,
                        total_bytes: p.total_bytes.unwrap_or(0),
                        stage: p.stage.to_owned(),
                    },
                );
            })?;
        let restarted_daemon = restart_daemon_systemd_if_active();
        let message = if restarted_daemon {
            format!(
                "已更新至 v{} 并重启守护进程，重开设置窗口即可使用新版本",
                applied.version
            )
        } else {
            format!(
                "已更新至 v{}（安装于 {}），重启 miaotyped 与设置窗口生效",
                applied.version,
                applied.install_dir.display()
            )
        };
        Ok(UpdateInstallResultDto {
            version: applied.version,
            install_dir: applied.install_dir.to_string_lossy().into_owned(),
            restarted_daemon,
            message,
        })
    })
    .await
}

#[tauri::command]
async fn run_diagnostics() -> Result<miaotype_runtime::PlatformCapabilityReport, String> {
    run_blocking(|| {
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let (cfg, _) = load_settings_from_path(&cfg_path)?;
        Ok(probe_capabilities(&cfg))
    })
    .await
}

/// Stop an active mic test immediately and release the capture handle.
#[tauri::command]
async fn stop_mic_test(state: tauri::State<'_, Arc<MicTestState>>) -> Result<(), String> {
    state.cancel_active();
    Ok(())
}

/// Bounded 5-second non-transcribing mic test (never saves or sends audio).
/// Streams live RMS levels via `mic-test-level` and supports immediate cancellation.
#[tauri::command]
async fn run_mic_test(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<MicTestState>>,
    device_id: Option<String>,
) -> Result<MicTestResultDto, String> {
    let mic_state = Arc::clone(&state);
    run_blocking(move || {
        if std::env::var_os("MIAOTYPE_DESKTOP_NO_MIC").is_some_and(|v| v == "1") {
            return Ok(MicTestResultDto {
                status: "blocked".to_owned(),
                peak_rms: "0.000".to_owned(),
                duration_ms: 0,
                saved_audio: false,
                message: "已由安全开关禁用麦克风试音（未打开设备）".to_owned(),
            });
        }
        let cancel = mic_state.start_new();
        let started_at = Instant::now();
        let rms_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let got_frame = Arc::new(AtomicBool::new(false));
        let capture = SystemAudioCapture::new();
        let rms_cb = Arc::clone(&rms_bits);
        let frame_cb = Arc::clone(&got_frame);
        let started = match capture.start_with_device(
            device_id.as_deref(),
            true,
            Box::new(move |ev| match ev {
                AudioEvent::FirstFrame => frame_cb.store(true, Ordering::Release),
                AudioEvent::Level { rms } => rms_cb.store(rms.to_bits(), Ordering::Release),
            }),
        ) {
            Ok(s) => s,
            Err(err) => {
                mic_state.clear_if_same(&cancel);
                return Err(err.to_string());
            }
        };

        let mut peak = 0.0f32;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut cancelled = false;
        while Instant::now() < deadline {
            if cancel.load(Ordering::Acquire) {
                cancelled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(60));
            let cur = f32::from_bits(rms_bits.load(Ordering::Acquire));
            if cur > peak {
                peak = cur;
            }
            let _ = app.emit(
                "mic-test-level",
                MicTestLevelPayload {
                    current_rms: cur,
                    peak_rms: peak,
                    elapsed_ms: started_at.elapsed().as_millis() as u64,
                    got_frame: got_frame.load(Ordering::Acquire),
                },
            );
        }
        drop(started.handle);
        mic_state.clear_if_same(&cancel);

        let duration_ms = started_at.elapsed().as_millis() as u64;
        let has_frame = got_frame.load(Ordering::Acquire);
        let (status, message) = if cancelled {
            ("stopped", "已停止试音（音频未保存）")
        } else if !has_frame {
            (
                "no_frames",
                "未收到麦克风音频帧，请检查设备权限或切换麦克风",
            )
        } else if peak >= 0.008 {
            ("passed", "试音通过：已检测到清晰输入信号（音频未保存）")
        } else {
            ("silence", "仅收到静音帧，请检查麦克风静音开关或输入增益")
        };

        Ok(MicTestResultDto {
            status: status.to_owned(),
            peak_rms: format!("{peak:.3}"),
            duration_ms,
            saved_audio: false,
            message: message.to_owned(),
        })
    })
    .await
}

#[tauri::command]
async fn start_model_download(
    app: tauri::AppHandle,
    id: String,
    mirror_first: bool,
) -> Result<ModelDownloadResultDto, String> {
    run_blocking(move || {
        let spec = builtin_model_catalog()
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| format!("未知模型 ID：{id}"))?;
        let models_dir = default_models_dir().ok_or_else(|| "无法解析默认模型目录".to_owned())?;
        let model_id = id.clone();
        let app_handle = app.clone();
        let installed_path = download_model(spec, &models_dir, mirror_first, move |p| {
            let _ = app_handle.emit(
                "model-download-progress",
                DownloadProgressPayload {
                    id: model_id.clone(),
                    downloaded_bytes: p.downloaded_bytes,
                    total_bytes: p.total_bytes,
                    stage: p.stage,
                },
            );
        })?;

        Ok(ModelDownloadResultDto {
            id,
            installed_path: installed_path.to_string_lossy().into_owned(),
            auto_configured_asr: spec.kind == ModelKind::AsrArchive,
        })
    })
    .await
}

/// Open the config directory in the OS file manager (creates it if missing).
/// Skipped safely when `MIAOTYPE_DESKTOP_NO_OPEN=1` (CI/tests).
#[tauri::command]
async fn open_config_dir() -> Result<(), String> {
    run_blocking(|| {
        if std::env::var_os("MIAOTYPE_DESKTOP_NO_OPEN").is_some_and(|v| v == "1") {
            return Ok(());
        }
        let cfg_path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
        let dir = cfg_path
            .parent()
            .ok_or_else(|| "无法解析配置目录".to_owned())?;
        std::fs::create_dir_all(dir).map_err(|err| format!("创建配置目录失败：{err}"))?;
        spawn_os_opener(&dir.to_string_lossy())
    })
    .await
}

/// Open a validated project HTTPS URL in the OS default browser.
#[tauri::command]
async fn open_external_url(url: String) -> Result<(), String> {
    run_blocking(move || {
        let allowed = url == GITHUB_REPO_URL || url.starts_with(&format!("{GITHUB_REPO_URL}/"));
        if !allowed {
            return Err("仅允许打开项目官方链接".to_owned());
        }
        if std::env::var_os("MIAOTYPE_DESKTOP_NO_OPEN").is_some_and(|v| v == "1") {
            return Ok(());
        }
        spawn_os_opener(&url)
    })
    .await
}

fn spawn_os_opener(target: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("无法打开目标：{err}"))
}

#[tauri::command]
async fn desktop_shortcuts(
    change: Option<([String; 4], [String; 4])>,
) -> Result<[String; 4], String> {
    #[cfg(target_os = "linux")]
    return run_blocking(move || shortcuts::configure(change)).await;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = change;
        Err("当前系统尚未接入应用内改键".into())
    }
}

fn build_tauri_try_dictate_controller() -> miaotype_runtime::TryDictateController {
    let ctrl = miaotype_runtime::TryDictateController::system_default();
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::AtomicU64;
        use std::time::{SystemTime, UNIX_EPOCH};
        let last_check_ms = Arc::new(AtomicU64::new(0));
        let last_locked = Arc::new(AtomicBool::new(false));
        ctrl.with_lock_check(Arc::new(move || {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let prev = last_check_ms.load(Ordering::Acquire);
            if prev == 0 || now_ms.saturating_sub(prev) >= 500 {
                let locked = miaotype_linux::query_lock_screen_state_readonly().is_blocking();
                last_locked.store(locked, Ordering::Release);
                last_check_ms.store(now_ms, Ordering::Release);
                locked
            } else {
                last_locked.load(Ordering::Acquire)
            }
        }))
    }
    #[cfg(not(target_os = "linux"))]
    {
        ctrl
    }
}

pub fn run() {
    tauri::Builder::default()
        .manage(Arc::new(MicTestState::default()))
        .manage(Arc::new(StylePreviewState::default()))
        .manage(Arc::new(build_tauri_try_dictate_controller()))
        .on_window_event(|window, event| {
            if matches!(
                event,
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
            ) {
                use tauri::Manager;
                window.state::<Arc<MicTestState>>().cancel_active();
                window.state::<Arc<StylePreviewState>>().cancel_active();
                window
                    .state::<Arc<miaotype_runtime::TryDictateController>>()
                    .clear();
            }
        })
        .setup(|app| {
            let monitor = app
                .cursor_position()
                .ok()
                .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
                .or_else(|| app.primary_monitor().ok().flatten());
            let area = monitor.map(|m| {
                let size = m.work_area().size.to_logical::<f64>(m.scale_factor());
                (size.width.floor() as i32, size.height.floor() as i32)
            });
            let size = miaotype_runtime::settings_window::SettingsWindow::fit(area);
            tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                .inner_size(size.initial.0.into(), size.initial.1.into())
                .min_inner_size(size.minimum.0.into(), size.minimum.1.into())
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            desktop_shortcuts,
            get_settings,
            save_settings,
            preview_style_tiers,
            cancel_style_preview,
            start_try_dictate,
            stop_try_dictate,
            cancel_try_dictate,
            clear_try_dictate,
            get_try_dictate_status,
            get_usage_stats,
            get_overview,
            get_learning_center,
            learning_set_paused,
            learning_revoke_rule,
            learning_ignore_rule,
            learning_unignore_rule,
            learning_clear_auto,
            learning_as_term,
            learning_always_replace,
            learning_adopt_filler,
            learning_revoke_filler,
            learning_adopt_layout,
            learning_revoke_layout,
            learning_reset_adaptations,
            list_audio_devices,
            set_autostart,
            start_local_llm_service,
            stop_local_llm_service,
            check_for_updates,
            install_update,
            run_diagnostics,
            run_mic_test,
            stop_mic_test,
            start_model_download,
            open_config_dir,
            open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running miaotype settings");
}
