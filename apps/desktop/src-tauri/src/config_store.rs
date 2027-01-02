//! Lossless TOML config loader/writer using `toml_edit`.
//!
//! Preserves comments, formatting, unknown future keys/tables, and secret fields
//! (`polish.api_key`, `polish.api_key_env`) untouched on disk while never exposing
//! secret values to the WebView DTO.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use miaotype_core::Config;
use miaotype_ipc::{IpcError, IpcRequest, default_socket_path, send_request_with_timeout};
use toml_edit::{Array, DocumentMut, Item, Table, Value, value};

use crate::dto::{ReloadStatus, SaveSettingsResultDto, SettingsDto, SettingsPatchDto};

const KNOWN_TOP_KEYS: &[&str] = &[
    "recording_max_secs",
    "draft_ttl_secs",
    "quick_paste_enabled",
    "window_level_paste",
    "auto_expand_draft",
    "audio_input_device",
    "audio_fallback_to_default",
    "model_dir",
    "asr_runtime_lib",
    "asr_num_threads",
    "polish",
    "glossary",
    "style",
    "features",
];

const KNOWN_TABLE_KEYS: &[(&str, &[&str])] = &[
    (
        "style",
        &[
            "conciseness",
            "tone",
            "semantic_formatting",
            "preset",
            "clean_fillers",
            "dedupe_repetition",
            "allow_reorder",
            "merge_self_corrections",
            "auto_lists",
            "auto_paragraphs",
            "custom_prompt",
            "remove_fillers",
            "keep_words",
            "examples",
        ],
    ),
    (
        "features",
        &[
            "selection_command_enabled",
            "clipboard_learn_enabled",
            "atspi_inplace_learn_enabled",
            "offline_quick_ask_enabled",
            "mpris_pause_enabled",
            "global_shortcuts_portal_enabled",
        ],
    ),
    (
        "polish",
        &[
            "enabled",
            "endpoint",
            "model",
            "api_key_env",
            "api_key",
            "timeout_ms",
            "allow_remote",
        ],
    ),
    (
        "glossary",
        &[
            "terms",
            "aliases",
            "scene",
            "auto_scene_enabled",
            "hotword_budget",
        ],
    ),
];

pub fn resolve_config_path() -> Option<PathBuf> {
    resolve_config_path_from(
        std::env::var_os("MIAOTYPE_CONFIG").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("APPDATA").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::consts::OS,
    )
}

pub(crate) fn resolve_config_path_from(
    explicit: Option<&std::ffi::OsStr>,
    xdg_config_home: Option<&std::ffi::OsStr>,
    appdata: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    os: &str,
) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if os == "windows"
        && let Some(dir) = appdata.filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(dir).join("miaotype").join("config.toml"));
    }
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("miaotype").join("config.toml"));
    }
    let home = home.filter(|h| !h.is_empty()).map(PathBuf::from)?;
    if os == "macos" {
        return Some(
            home.join("Library")
                .join("Application Support")
                .join("miaotype")
                .join("config.toml"),
        );
    }
    Some(home.join(".config").join("miaotype").join("config.toml"))
}

pub fn resolve_socket_path() -> PathBuf {
    default_socket_path()
}

/// Detect whether a raw TOML document contains keys outside the current typed schema
/// (top-level OR inside known sub-tables `[style]`, `[features]`, `[polish]`, `[glossary]`).
fn has_unknown_keys(doc: &DocumentMut) -> bool {
    if doc.iter().any(|(k, _)| !KNOWN_TOP_KEYS.contains(&k)) {
        return true;
    }
    for (tbl_name, known_keys) in KNOWN_TABLE_KEYS {
        if let Some(tbl) = doc.get(tbl_name).and_then(Item::as_table_like)
            && tbl.iter().any(|(k, _)| !known_keys.contains(&k))
        {
            return true;
        }
    }
    false
}

/// Parse a [`Config`] leniently for reading into the UI: if the file contains unknown
/// future fields at top level or inside `[style]`/`[features]`/`[polish]`/`[glossary]`,
/// strip only unknown keys on an in-memory clone before calling `Config::from_toml_str`
/// (disk bytes remain completely untouched!).
fn parse_config_preserving_unknown(raw: &str) -> Result<(Config, bool), String> {
    let doc = raw
        .parse::<DocumentMut>()
        .map_err(|_| "配置 TOML 语法错误，请检查配置文件".to_owned())?;
    let unknown = has_unknown_keys(&doc);
    if !unknown {
        let cfg =
            Config::from_toml_str(raw).map_err(|_| "配置值无效，请检查配置文件".to_owned())?;
        return Ok((cfg, false));
    }
    let mut filtered = doc.clone();
    let to_remove: Vec<String> = filtered
        .iter()
        .filter(|(k, _)| !KNOWN_TOP_KEYS.contains(k))
        .map(|(k, _)| k.to_owned())
        .collect();
    for k in to_remove {
        filtered.remove(&k);
    }
    for (tbl_name, known_keys) in KNOWN_TABLE_KEYS {
        if let Some(tbl) = filtered.get_mut(tbl_name).and_then(Item::as_table_like_mut) {
            let sub_remove: Vec<String> = tbl
                .iter()
                .filter(|(k, _)| !known_keys.contains(k))
                .map(|(k, _)| k.to_owned())
                .collect();
            for k in sub_remove {
                tbl.remove(&k);
            }
        }
    }
    let cfg = Config::from_toml_str(&filtered.to_string())
        .map_err(|_| "配置值无效，请检查配置文件".to_owned())?;
    Ok((cfg, true))
}

pub fn load_settings_from_path(path: &Path) -> Result<(Config, SettingsDto), String> {
    let config_dir = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path_str = path.to_string_lossy().into_owned();
    if !path.is_file() {
        let cfg = Config::default();
        let dto = SettingsDto::from_config(&cfg, &path_str, &config_dir, false, false);
        return Ok((cfg, dto));
    }
    let raw = fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let (cfg, unknown) = parse_config_preserving_unknown(&raw)?;
    let dto = SettingsDto::from_config(&cfg, &path_str, &config_dir, true, unknown);
    Ok((cfg, dto))
}

fn ensure_table<'a>(doc: &'a mut DocumentMut, name: &str) -> &'a mut Table {
    if !doc.contains_key(name) || !doc[name].is_table() {
        let old = doc.remove(name).unwrap_or_default();
        doc[name] = Item::Table(old.into_table().unwrap_or_default());
    }
    doc[name].as_table_mut().expect("ensured table")
}

/// Apply ONLY the WebView-editable fields into `doc`, leaving comments, unknown keys,
/// and all secret fields (`polish.api_key`, `polish.api_key_env`, `endpoint`, `allow_remote`)
/// completely untouched.
fn apply_patch_to_doc(doc: &mut DocumentMut, patch: &SettingsPatchDto) -> Result<(), String> {
    doc["recording_max_secs"] = value(patch.recording_max_secs as i64);
    doc["draft_ttl_secs"] = value(patch.draft_ttl_secs as i64);
    doc["quick_paste_enabled"] = value(patch.quick_paste_enabled);
    doc["window_level_paste"] = value(patch.window_level_paste);
    doc["auto_expand_draft"] = value(patch.auto_expand_draft);
    doc["audio_fallback_to_default"] = value(patch.audio_fallback_to_default);

    match patch
        .audio_input_device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dev) => doc["audio_input_device"] = value(dev),
        None => {
            doc.remove("audio_input_device");
        }
    }

    match patch
        .model_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => doc["model_dir"] = value(dir),
        None => {
            doc.remove("model_dir");
        }
    }

    // Only toggle `polish.enabled` when `[polish]` already exists on disk;
    // never overwrite or strip `api_key`, `api_key_env`, `endpoint`, or `allow_remote`.
    if let Some(enabled) = patch.polish_enabled
        && doc.contains_key("polish")
    {
        ensure_table(doc, "polish")["enabled"] = value(enabled);
    }

    {
        let style = ensure_table(doc, "style");
        let c_str = match patch.style.conciseness {
            miaotype_core::Conciseness::Verbatim => "verbatim",
            miaotype_core::Conciseness::Light => "light",
            miaotype_core::Conciseness::Natural => "natural",
            miaotype_core::Conciseness::Concise => "concise",
            miaotype_core::Conciseness::Structured => "structured",
        };
        let t_str = match patch.style.tone {
            miaotype_core::Tone::Casual => "casual",
            miaotype_core::Tone::Balanced => "balanced",
            miaotype_core::Tone::Formal => "formal",
        };
        style["conciseness"] = value(c_str);
        style["tone"] = value(t_str);
        style["semantic_formatting"] = value(patch.style.semantic_formatting);
        match patch.style.preset {
            miaotype_core::StylePreset::Default => {
                style.remove("preset");
            }
            miaotype_core::StylePreset::AiPrompt => {
                style["preset"] = value("ai_prompt");
            }
        }
        for (key, enabled) in [
            ("clean_fillers", patch.style.clean_fillers),
            ("dedupe_repetition", patch.style.dedupe_repetition),
            ("allow_reorder", patch.style.allow_reorder),
            ("merge_self_corrections", patch.style.merge_self_corrections),
            ("auto_lists", patch.style.auto_lists),
            ("auto_paragraphs", patch.style.auto_paragraphs),
        ] {
            if enabled {
                style.remove(key);
            } else {
                style[key] = value(false);
            }
        }
        if let Some(custom) = patch
            .style
            .custom_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            style["custom_prompt"] = value(custom);
        } else {
            style.remove("custom_prompt");
        }
        if patch.style.remove_fillers.is_empty() {
            style.remove("remove_fillers");
        } else {
            let mut arr = Array::new();
            for item in patch
                .style
                .remove_fillers
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .take(20)
            {
                arr.push(item);
            }
            style["remove_fillers"] = value(arr);
        }
        if patch.style.keep_words.is_empty() {
            style.remove("keep_words");
        } else {
            let mut arr = Array::new();
            for item in patch
                .style
                .keep_words
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .take(20)
            {
                arr.push(item);
            }
            style["keep_words"] = value(arr);
        }
        if patch.style.examples.is_empty() {
            style.remove("examples");
        } else {
            let mut aot = toml_edit::ArrayOfTables::new();
            for ex in patch
                .style
                .examples
                .iter()
                .filter(|e| !e.spoken.trim().is_empty() && !e.polished.trim().is_empty())
                .take(8)
            {
                let mut t = Table::new();
                t["spoken"] = value(ex.spoken.trim());
                t["polished"] = value(ex.polished.trim());
                if !ex.enabled {
                    t["enabled"] = value(false);
                }
                aot.push(t);
            }
            if aot.is_empty() {
                style.remove("examples");
            } else {
                style["examples"] = Item::ArrayOfTables(aot);
            }
        }
    }

    {
        let features = ensure_table(doc, "features");
        features["selection_command_enabled"] = value(patch.features.selection_command_enabled);
        features["clipboard_learn_enabled"] = value(patch.features.clipboard_learn_enabled);
        features["atspi_inplace_learn_enabled"] = value(patch.features.atspi_inplace_learn_enabled);
        features["offline_quick_ask_enabled"] = value(patch.features.offline_quick_ask_enabled);
        features["mpris_pause_enabled"] = value(patch.features.mpris_pause_enabled);
        features["global_shortcuts_portal_enabled"] =
            value(patch.features.global_shortcuts_portal_enabled);
    }

    {
        let glossary = ensure_table(doc, "glossary");
        let mut terms_arr = Array::new();
        for term in &patch.glossary.terms {
            let clean = term.trim();
            if !clean.is_empty() && !terms_arr.iter().any(|v| v.as_str() == Some(clean)) {
                terms_arr.push(Value::from(clean));
            }
        }
        glossary["terms"] = value(terms_arr);

        let mut aliases_tbl = Table::new();
        aliases_tbl.set_implicit(false);
        for (from, to) in &patch.glossary.aliases {
            let f = from.trim();
            let t = to.trim();
            if !f.is_empty() && !t.is_empty() && f != t {
                aliases_tbl[f] = value(t);
            }
        }
        glossary["aliases"] = Item::Table(aliases_tbl);
    }

    Ok(())
}

// Compare only editable fields. Different clients may update a glossary or a device
// while the settings window is open. Preserve unrelated changes and reject conflicts.
fn merge_settings(
    base: &SettingsPatchDto,
    edit: &SettingsPatchDto,
    disk: &SettingsPatchDto,
) -> Result<SettingsPatchDto, String> {
    let mut merged = disk.clone();
    macro_rules! merge {
        ($($field:ident),*) => {$(
            if edit.$field != base.$field {
                if disk.$field != base.$field && disk.$field != edit.$field {
                    return Err("此项已在其他窗口修改，请重新打开设置后再试。".to_owned());
                }
                merged.$field=edit.$field.clone();
            }
        )*};
    }
    merge!(
        recording_max_secs,
        draft_ttl_secs,
        quick_paste_enabled,
        window_level_paste,
        auto_expand_draft,
        audio_input_device,
        audio_fallback_to_default,
        model_dir,
        polish_enabled,
        style,
        features,
        glossary
    );
    Ok(merged)
}

fn disk_patch(cfg: &Config) -> SettingsPatchDto {
    let dto = SettingsDto::from_config(cfg, "", "", true, false);
    SettingsPatchDto {
        recording_max_secs: dto.recording_max_secs,
        draft_ttl_secs: dto.draft_ttl_secs,
        quick_paste_enabled: dto.quick_paste_enabled,
        window_level_paste: dto.window_level_paste,
        auto_expand_draft: dto.auto_expand_draft,
        audio_input_device: dto.audio_input_device,
        audio_fallback_to_default: dto.audio_fallback_to_default,
        model_dir: dto.model_dir,
        polish_enabled: dto.polish.configured.then_some(dto.polish.enabled),
        style: dto.style,
        features: dto.features,
        glossary: dto.glossary,
    }
}

pub fn save_settings_to_path(
    path: &Path,
    patch: &SettingsPatchDto,
    base: &SettingsPatchDto,
) -> Result<(Config, SettingsDto), String> {
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE_LOCK.lock().map_err(|_| "配置保存不可用")?;
    let existing = if path.is_file() {
        fs::read_to_string(path).map_err(|err| format!("读取原配置失败：{err}"))?
    } else {
        String::new()
    };

    let mut doc = existing
        .parse::<DocumentMut>()
        .map_err(|_| "无法解析原配置，请检查配置文件".to_owned())?;
    let (current, _) = parse_config_preserving_unknown(&existing)?;
    let merged = merge_settings(base, patch, &disk_patch(&current))?;
    apply_patch_to_doc(&mut doc, &merged)?;

    let rendered = doc.to_string();
    // Validate the resulting config before writing anything to disk.
    let (validated, unknown) = parse_config_preserving_unknown(&rendered)?;
    validated
        .validate()
        .map_err(|_| "配置值无效，请检查配置文件".to_owned())?;

    atomic_write_private(path, rendered.as_bytes())?;

    let config_dir = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dto = SettingsDto::from_config(
        &validated,
        &path.to_string_lossy(),
        &config_dir,
        true,
        unknown,
    );
    Ok((validated, dto))
}

/// Configure `[polish]` to point at MiaoType's managed local loopback `llama-server`
/// when `[polish]` is not yet configured or already points to a loopback endpoint.
/// Never overwrites an explicitly configured remote endpoint or secret fields.
pub fn configure_local_polish_endpoint(endpoint: &str, model: &str) -> Result<(), String> {
    let path = resolve_config_path().ok_or_else(|| "无法解析配置路径".to_owned())?;
    let existing = if path.is_file() {
        fs::read_to_string(&path).map_err(|err| format!("读取原配置失败：{err}"))?
    } else {
        String::new()
    };
    let (current, _) = parse_config_preserving_unknown(&existing)?;
    if let Some(existing_polish) = &current.polish
        && existing_polish.is_remote()
    {
        return Ok(());
    }
    let mut doc = existing
        .parse::<DocumentMut>()
        .map_err(|_| "无法解析原配置，请检查配置文件".to_owned())?;
    let tbl = ensure_table(&mut doc, "polish");
    tbl["enabled"] = value(true);
    tbl["endpoint"] = value(endpoint);
    tbl["model"] = value(model);
    let rendered = doc.to_string();
    let (validated, _) = parse_config_preserving_unknown(&rendered)?;
    validated
        .validate()
        .map_err(|_| "配置值无效，请检查配置文件".to_owned())?;
    atomic_write_private(&path, rendered.as_bytes())?;
    let _ = notify_daemon_reload(&resolve_socket_path(), false);
    Ok(())
}

pub(crate) fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("创建配置目录失败：{err}"))?;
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
        return Err(format!("写入临时配置失败：{err}"));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("原子替换配置失败：{err}"));
    }
    Ok(())
}

/// Notify a running `miaotyped` daemon to hot-reload config or glossary.
pub fn notify_daemon_reload(
    socket_path: &Path,
    glossary_only: bool,
) -> (ReloadStatus, Option<String>) {
    #[cfg(unix)]
    {
        let req = if glossary_only {
            IpcRequest::ReloadGlossary
        } else {
            IpcRequest::ReloadConfig
        };
        match send_request_with_timeout(socket_path, req, Duration::from_millis(800)) {
            Ok(resp) if resp.ok => (ReloadStatus::Reloaded, None),
            Ok(_) => (
                ReloadStatus::ReloadFailed,
                Some("守护进程拒绝重载".to_owned()),
            ),
            Err(IpcError::Offline) => (
                ReloadStatus::DaemonOffline,
                Some("已保存；守护进程当前离线，下次启动生效".to_owned()),
            ),
            Err(err) => (ReloadStatus::ReloadFailed, Some(err.to_string())),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (socket_path, glossary_only);
        (
            ReloadStatus::DaemonOffline,
            Some("当前平台尚未接入 IPC 热重载，已保存到配置文件".to_owned()),
        )
    }
}

/// Notify a running `miaotyped` daemon to hot-reload `learning.json`.
pub fn notify_daemon_reload_learning(socket_path: &Path) -> (ReloadStatus, Option<String>) {
    #[cfg(unix)]
    {
        match send_request_with_timeout(
            socket_path,
            IpcRequest::ReloadLearning,
            Duration::from_millis(800),
        ) {
            Ok(resp) if resp.ok => (ReloadStatus::Reloaded, None),
            Ok(_) => (
                ReloadStatus::ReloadFailed,
                Some("守护进程拒绝重载学习数据".to_owned()),
            ),
            Err(IpcError::Offline) => (
                ReloadStatus::DaemonOffline,
                Some("已保存；守护进程当前离线，下次启动生效".to_owned()),
            ),
            Err(err) => (ReloadStatus::ReloadFailed, Some(err.to_string())),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = socket_path;
        (
            ReloadStatus::DaemonOffline,
            Some("当前平台尚未接入 IPC 热重载，已保存到学习文件".to_owned()),
        )
    }
}

pub fn save_and_reload(
    config_path: &Path,
    socket_path: &Path,
    patch: &SettingsPatchDto,
    base: &SettingsPatchDto,
    glossary_only: bool,
) -> Result<SaveSettingsResultDto, String> {
    let (_, settings) = save_settings_to_path(config_path, patch, base)?;
    let (reload_status, reload_message) = notify_daemon_reload(socket_path, glossary_only);
    Ok(SaveSettingsResultDto {
        settings,
        reload_status,
        reload_message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_core::{Conciseness, Tone};
    use std::collections::BTreeMap;

    fn temp_config_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "miaotype-desktop-cfg-{label}-{}-{nanos}",
                std::process::id()
            ))
            .join("config.toml")
    }

    #[test]
    fn unrelated_changes_merge_but_conflicting_word_lists_do_not() {
        let base = disk_patch(&Config::default());
        let mut disk = base.clone();
        disk.glossary.terms.push("external".into());
        let mut edit = base.clone();
        edit.quick_paste_enabled = true;
        let merged = merge_settings(&base, &edit, &disk).unwrap();
        assert!(merged.quick_paste_enabled);
        assert_eq!(merged.glossary, disk.glossary);
        edit.glossary.terms.push("local".into());
        assert!(merge_settings(&base, &edit, &disk).is_err());
    }

    #[test]
    fn inline_table_keeps_future_fields_and_parse_errors_are_private() {
        let raw = r#"style = { tone = "casual", future_option = "keep" }"#;
        let (cfg, unknown) = parse_config_preserving_unknown(raw).unwrap();
        assert!(unknown);
        let mut doc = raw.parse::<DocumentMut>().unwrap();
        apply_patch_to_doc(&mut doc, &disk_patch(&cfg)).unwrap();
        assert_eq!(doc["style"]["future_option"].as_str(), Some("keep"));
        let error =
            parse_config_preserving_unknown("recording_max_secs = 'private-marker'").unwrap_err();
        assert!(!error.contains("private-marker"));
    }

    #[test]
    fn load_and_save_preserves_unknown_keys_comments_and_never_leaks_secrets() {
        let path = temp_config_path("preserve");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let initial = r#"# User top comment
recording_max_secs = 60
draft_ttl_secs = 60
quick_paste_enabled = false
unknown_future_flag = true

[custom_section]
note = "keep-me"

[style]
conciseness = "light"
tone = "balanced"
semantic_formatting = true
future_style_knob = "keep-style"

[features]
selection_command_enabled = true
future_feature_flag = true

[polish]
enabled = true
endpoint = "https://example.invalid/v1"
model = "custom-model"
api_key = "sk-TOPSECRET-VALUE-NEVER-EXPOSE-12345"
api_key_env = "MY_SECRET_ENV"
timeout_ms = 8000
allow_remote = true
future_polish_option = 42

[glossary]
terms = ["Qwen3"]
future_glossary_tag = "keep-glossary"

[glossary.aliases]
"昆山" = "Qwen3"
"#;
        fs::write(&path, initial).unwrap();

        let (_, dto) = load_settings_from_path(&path).unwrap();
        assert!(dto.unknown_keys_preserved);
        assert!(dto.polish.configured);
        assert!(dto.polish.has_api_key);
        assert!(dto.polish.has_api_key_env);
        assert!(!dto.is_fully_offline);

        // Secrets MUST NEVER appear anywhere in the serialized DTO sent to WebView.
        let json = serde_json::to_string(&dto).unwrap();
        assert!(!json.contains("sk-TOPSECRET-VALUE"));
        assert!(!json.contains("MY_SECRET_ENV"));

        // Save edits (change style, glossary, disable polish).
        let mut aliases = BTreeMap::new();
        aliases.insert("昆山".to_owned(), "Qwen3".to_owned());
        aliases.insert("Typelise".to_owned(), "Typeless".to_owned());
        let patch = SettingsPatchDto {
            recording_max_secs: 120,
            draft_ttl_secs: 60,
            quick_paste_enabled: true,
            window_level_paste: false,
            auto_expand_draft: true,
            audio_input_device: Some("alsa_input.usb-mic".to_owned()),
            audio_fallback_to_default: true,
            model_dir: None,
            polish_enabled: Some(false),
            style: crate::dto::StyleDto {
                conciseness: Conciseness::Concise,
                tone: Tone::Formal,
                semantic_formatting: false,
                preset: miaotype_core::StylePreset::AiPrompt,
                clean_fillers: true,
                dedupe_repetition: true,
                allow_reorder: false,
                merge_self_corrections: true,
                auto_lists: true,
                auto_paragraphs: true,
                custom_prompt: None,
                remove_fillers: Vec::new(),
                keep_words: Vec::new(),
                examples: Vec::new(),
            },
            features: dto.features.clone(),
            glossary: crate::dto::GlossaryDto {
                terms: vec!["Qwen3".to_owned(), "Typeless".to_owned()],
                aliases,
            },
        };

        let (_, after_dto) = save_settings_to_path(
            &path,
            &patch,
            &disk_patch(&load_settings_from_path(&path).unwrap().0),
        )
        .unwrap();
        assert!(!after_dto.polish.enabled);
        assert!(after_dto.is_fully_offline);
        assert!(after_dto.polish.has_api_key);
        assert!(after_dto.unknown_keys_preserved);

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("# User top comment"));
        assert!(on_disk.contains("unknown_future_flag = true"));
        assert!(on_disk.contains("[custom_section]"));
        assert!(on_disk.contains("note = \"keep-me\""));
        assert!(on_disk.contains("future_style_knob = \"keep-style\""));
        assert!(on_disk.contains("future_feature_flag = true"));
        assert!(on_disk.contains("future_polish_option = 42"));
        assert!(on_disk.contains("future_glossary_tag = \"keep-glossary\""));
        assert!(on_disk.contains("sk-TOPSECRET-VALUE-NEVER-EXPOSE-12345"));
        assert!(on_disk.contains("api_key_env = \"MY_SECRET_ENV\""));
        assert!(on_disk.contains("endpoint = \"https://example.invalid/v1\""));
        assert!(on_disk.contains("enabled = false"));
        assert!(on_disk.contains("Typelise"));

        let after_json = serde_json::to_string(&after_dto).unwrap();
        assert!(!after_json.contains("sk-TOPSECRET-VALUE"));
        assert!(!after_json.contains("MY_SECRET_ENV"));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn save_and_reload_notifies_mock_daemon_socket_and_handles_offline() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let path = temp_config_path("reload");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sock = path.parent().unwrap().join("miaotyped.sock");

        let seen = Arc::new(Mutex::new(Vec::<IpcRequest>::new()));
        let seen_srv = Arc::clone(&seen);
        let listener = UnixListener::bind(&sock).unwrap();
        let srv = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: IpcRequest = serde_json::from_str(line.trim()).unwrap();
            seen_srv.lock().unwrap().push(req);
            let resp = miaotype_ipc::IpcResponse {
                asr_ready: None,
                ok: true,
                exit_code: miaotype_ipc::EXIT_OK,
                notice: None,
                message: Some("config reloaded".to_owned()),
                status: None,
            };
            let mut writer = &stream;
            writer
                .write_all(serde_json::to_string(&resp).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
        });

        let (_, dto) = load_settings_from_path(&path).unwrap();
        let patch = SettingsPatchDto {
            recording_max_secs: 60,
            draft_ttl_secs: 60,
            quick_paste_enabled: false,
            window_level_paste: false,
            auto_expand_draft: true,
            audio_input_device: None,
            audio_fallback_to_default: true,
            model_dir: None,
            polish_enabled: None,
            style: dto.style,
            features: dto.features,
            glossary: dto.glossary,
        };
        let res =
            save_and_reload(&path, &sock, &patch, &disk_patch(&Config::default()), false).unwrap();
        assert_eq!(res.reload_status, ReloadStatus::Reloaded);
        srv.join().unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![IpcRequest::ReloadConfig]);

        // Offline socket returns honest DaemonOffline without failing save.
        let offline_sock = path.parent().unwrap().join("missing.sock");
        let res_off = save_and_reload(&path, &offline_sock, &patch, &patch, true).unwrap();
        assert_eq!(res_off.reload_status, ReloadStatus::DaemonOffline);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn resolve_config_path_supports_linux_macos_and_windows() {
        use std::ffi::OsStr;

        assert_eq!(
            resolve_config_path_from(
                Some(OsStr::new("/custom/config.toml")),
                Some(OsStr::new("/xdg")),
                Some(OsStr::new("C:\\AppData")),
                Some(OsStr::new("/home/u")),
                "linux",
            ),
            Some(PathBuf::from("/custom/config.toml"))
        );
        assert_eq!(
            resolve_config_path_from(
                None,
                None,
                Some(OsStr::new("C:\\Users\\u\\AppData\\Roaming")),
                None,
                "windows",
            ),
            Some(
                PathBuf::from("C:\\Users\\u\\AppData\\Roaming")
                    .join("miaotype")
                    .join("config.toml")
            )
        );
        assert_eq!(
            resolve_config_path_from(None, None, None, Some(OsStr::new("/Users/u")), "macos"),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/miaotype/config.toml"
            ))
        );
        assert_eq!(
            resolve_config_path_from(None, Some(OsStr::new("/xdg")), None, None, "linux"),
            Some(PathBuf::from("/xdg/miaotype/config.toml"))
        );
        assert_eq!(
            resolve_config_path_from(None, None, None, Some(OsStr::new("/home/u")), "linux"),
            Some(PathBuf::from("/home/u/.config/miaotype/config.toml"))
        );
    }

    #[test]
    fn style_example_enabled_toggle_roundtrips_and_defaults_true() {
        let cfg_path = temp_config_path("ex-enabled");
        let dir = cfg_path.parent().unwrap().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        // Legacy TOML omitting `enabled` must default to `enabled = true`.
        fs::write(
            &cfg_path,
            "[[style.examples]]\nspoken = \"旧原话\"\npolished = \"旧成稿。\"\n",
        )
        .unwrap();
        let (loaded, dto) = load_settings_from_path(&cfg_path).unwrap();
        assert_eq!(loaded.style.examples.len(), 1);
        assert!(loaded.style.examples[0].enabled);
        assert!(dto.style.examples[0].enabled);

        // Save with `enabled = false` and reload to verify persistence.
        let base = disk_patch(&loaded);
        let mut patch = base.clone();
        patch.style.examples[0].enabled = false;
        let (saved_cfg, saved_dto) = save_settings_to_path(&cfg_path, &patch, &base).unwrap();
        assert!(!saved_cfg.style.examples[0].enabled);
        assert!(!saved_dto.style.examples[0].enabled);

        let (reloaded, reloaded_dto) = load_settings_from_path(&cfg_path).unwrap();
        assert_eq!(reloaded.style.examples.len(), 1);
        assert!(!reloaded.style.examples[0].enabled);
        assert!(!reloaded_dto.style.examples[0].enabled);

        let _ = fs::remove_dir_all(&dir);
    }
}
