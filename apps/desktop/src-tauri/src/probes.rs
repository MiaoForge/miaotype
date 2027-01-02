//! Read-only host probes for the Tauri settings client.
//!
//! Delegates Linux capability & Portal D-Bus probing to the shared `miaotype-linux`
//! crate (which bounds transport handshakes). Never opens a microphone, never touches
//! the clipboard, and never starts a daemon.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(3);

/// Run a subprocess with a strict wall-clock timeout; kills and reaps the child on timeout
/// and drains stdout/stderr on background threads to avoid pipe deadlocks.
pub fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("启动 {program} 失败：{err}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = stderr_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(format!(
                        "{program} 执行超时（>{}ms），已终止进程",
                        timeout.as_millis()
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(format!("等待 {program} 失败：{err}"));
            }
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

use miaotype_asr::inspect_qwen3_asr_model_dir;
use miaotype_audio::list_input_devices;
use miaotype_core::{
    Config, DEFAULT_AUTO_PROMOTE_THRESHOLD, DEFAULT_LOCAL_LLM_PORT, DEFAULT_RELEASES_API_URL,
    LearningStore, ModelKind, UpdateCheckResult, builtin_model_catalog, check_latest_release,
    default_learning_path, default_models_dir, find_installed_llama_server,
    find_installed_llm_gguf, format_bytes_human, is_model_installed,
    render_llama_server_systemd_unit,
};
use miaotype_ipc::{IpcRequest, send_request_with_timeout};
use miaotype_runtime::PlatformCapabilityReport;
#[cfg(not(target_os = "linux"))]
use miaotype_runtime::{PlatformCapabilityInput, evaluate_platform_capabilities};

use crate::dto::{
    AsrStatusDto, AudioDeviceDto, AudioDevicesResultDto, AutostartStatusDto, DaemonStatusDto,
    FillerObservationDto, LearningCandidateDto, LearningSummaryDto, LocalLlmServiceDto,
    ModelEntryDto, PortalStatusDto, UpdateCheckDto,
};

pub fn probe_audio_devices() -> AudioDevicesResultDto {
    let devices: Vec<AudioDeviceDto> = list_input_devices()
        .into_iter()
        .map(|d| AudioDeviceDto {
            id: d.id,
            description: d.description,
            is_default: d.is_default,
        })
        .collect();
    #[cfg(target_os = "linux")]
    let error = if devices.is_empty() {
        match run_command_with_timeout(
            "pactl",
            &["list", "short", "sources"],
            Duration::from_secs(2),
        ) {
            Ok(out) if out.status.success() => None,
            _ => Some("无法列出输入设备，请检查音频服务或麦克风权限。".to_owned()),
        }
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let error: Option<String> = None;
    AudioDevicesResultDto { devices, error }
}

pub fn probe_daemon_status(socket_path: &Path, asr: &mut AsrStatusDto) -> DaemonStatusDto {
    #[cfg(unix)]
    {
        match send_request_with_timeout(socket_path, IpcRequest::Ping, Duration::from_millis(400)) {
            Ok(resp) if resp.ok => {
                if resp.asr_ready == Some(true) && asr.state == "files_present" {
                    asr.state = "ready".into();
                    asr.label = "已就绪".into();
                    asr.detail = format!(
                        "{} · 已就绪",
                        asr.model_name.as_deref().unwrap_or("本地模型")
                    );
                }
                let phase = resp.status.map(|s| format!("{:?}", s.phase));
                DaemonStatusDto {
                    online: true,
                    phase,
                    detail: "守护进程在线".to_owned(),
                }
            }
            Ok(resp) => DaemonStatusDto {
                online: false,
                phase: None,
                detail: resp
                    .message
                    .unwrap_or_else(|| "守护进程返回异常".to_owned()),
            },
            Err(_) => DaemonStatusDto {
                online: false,
                phase: None,
                detail: "守护进程未运行".to_owned(),
            },
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (socket_path, asr);
        DaemonStatusDto {
            online: false,
            phase: None,
            detail: "当前平台尚未接入 IPC".to_owned(),
        }
    }
}

pub fn probe_asr_status(cfg: &Config) -> AsrStatusDto {
    match cfg.model_dir.as_deref() {
        None => AsrStatusDto {
            state: "unconfigured".to_owned(),
            label: "未配置语音模型".to_owned(),
            detail: "请在模型库下载或配置本地模型目录".to_owned(),
            model_name: None,
        },
        Some(dir) => {
            let report = inspect_qwen3_asr_model_dir(dir);
            let name = dir.file_name().and_then(|n| n.to_str()).map(str::to_owned);
            if report.valid {
                AsrStatusDto {
                    state: "files_present".to_owned(),
                    label: "模型文件齐全（未确认已加载）".to_owned(),
                    detail: format!(
                        "{} · 文件齐全 · {} 线程（未确认守护进程已加载）",
                        name.as_deref().unwrap_or("local-model"),
                        cfg.asr_num_threads
                    ),
                    model_name: name,
                }
            } else {
                AsrStatusDto {
                    state: "missing_files".to_owned(),
                    label: "模型文件缺失".to_owned(),
                    detail: format!("缺少：{}", report.missing.join(", ")),
                    model_name: name,
                }
            }
        }
    }
}

pub fn probe_models_catalog(cfg: &Config) -> (Option<String>, Vec<ModelEntryDto>) {
    let models_dir = default_models_dir();
    let custom_asr_ready = cfg
        .model_dir
        .as_deref()
        .is_some_and(|d| inspect_qwen3_asr_model_dir(d).valid);
    let custom_asr_runtime_ready = cfg.asr_runtime_lib.as_deref().is_some_and(|p| p.is_file());

    let entries = builtin_model_catalog()
        .iter()
        .map(|spec| {
            let installed = models_dir
                .as_deref()
                .is_some_and(|d| is_model_installed(d, spec))
                || (spec.kind == ModelKind::AsrArchive && custom_asr_ready)
                || (spec.kind == ModelKind::AsrRuntime && custom_asr_runtime_ready);
            let kind = match spec.kind {
                ModelKind::AsrRuntime => "asr_runtime",
                ModelKind::LlmRuntime => "llm_runtime",
                ModelKind::AsrArchive => "asr_archive",
                ModelKind::LlmGguf => "llm_gguf",
            };
            ModelEntryDto {
                id: spec.id.to_owned(),
                display_name: spec.display_name.to_owned(),
                description: spec.description.to_owned(),
                kind: kind.to_owned(),
                size_bytes: spec.size_bytes,
                size_human: format_bytes_human(spec.size_bytes),
                installed,
                has_sha256: spec.sha256.is_some(),
            }
        })
        .collect();

    (
        models_dir.map(|p| p.to_string_lossy().into_owned()),
        entries,
    )
}

#[cfg(target_os = "linux")]
pub fn probe_portal_status(cfg: &Config) -> PortalStatusDto {
    let ver = miaotype_linux::portal_version();
    format_portal_status_for("linux", cfg.features.global_shortcuts_portal_enabled, ver)
}

#[cfg(not(target_os = "linux"))]
pub fn probe_portal_status(cfg: &Config) -> PortalStatusDto {
    format_portal_status_for(
        std::env::consts::OS,
        cfg.features.global_shortcuts_portal_enabled,
        None,
    )
}

pub(crate) fn format_portal_status_for(
    platform: &str,
    enabled: bool,
    ver: Option<u32>,
) -> PortalStatusDto {
    if platform != "linux" {
        return PortalStatusDto {
            state: "disabled".to_owned(),
            label: "由系统快捷键托管（当前平台尚未接入应用内注册）".to_owned(),
            version: None,
        };
    }
    match (enabled, ver) {
        (false, Some(v)) => PortalStatusDto {
            state: "disabled".to_owned(),
            label: "由桌面管理快捷键".into(),
            version: Some(v),
        },
        (false, None) => PortalStatusDto {
            state: "disabled".to_owned(),
            label: "由桌面管理快捷键".into(),
            version: None,
        },
        (true, Some(v)) if v >= 1 => PortalStatusDto {
            state: "probe_only".to_owned(),
            label: format!("已配置 · 仅探测到 Portal v{v}（未确认绑定）"),
            version: Some(v),
        },
        (true, _) => PortalStatusDto {
            state: "unavailable".to_owned(),
            label: "当前桌面不支持 GlobalShortcuts Portal".to_owned(),
            version: ver,
        },
    }
}

#[cfg(target_os = "linux")]
pub fn probe_capabilities(cfg: &Config) -> PlatformCapabilityReport {
    miaotype_linux::capabilities(cfg)
}

#[cfg(not(target_os = "linux"))]
pub fn probe_capabilities(cfg: &Config) -> PlatformCapabilityReport {
    let input = PlatformCapabilityInput {
        platform: std::env::consts::OS.to_owned(),
        quick_paste_enabled: cfg.quick_paste_enabled,
        window_level_paste_enabled: cfg.window_level_paste,
        global_shortcuts_enabled: cfg.features.global_shortcuts_portal_enabled,
        media_pause_enabled: cfg.features.mpris_pause_enabled,
        ..PlatformCapabilityInput::default()
    };
    evaluate_platform_capabilities(&input)
}

#[cfg(target_os = "linux")]
pub fn probe_autostart_status() -> AutostartStatusDto {
    let available = run_command_with_timeout("systemctl", &["--version"], SYSTEMCTL_TIMEOUT)
        .is_ok_and(|o| o.status.success());
    if !available {
        return AutostartStatusDto {
            available: false,
            enabled: false,
            detail: "未检测到 systemd 用户服务或探测超时".to_owned(),
        };
    }
    let enabled = match run_command_with_timeout(
        "systemctl",
        &["--user", "is-enabled", "miaotyped.service"],
        SYSTEMCTL_TIMEOUT,
    ) {
        Ok(o) => o.status.success(),
        Err(err) => {
            return AutostartStatusDto {
                available: false,
                enabled: false,
                detail: format!("探测开机自启状态失败：{err}"),
            };
        }
    };
    AutostartStatusDto {
        available: true,
        enabled,
        detail: if enabled {
            "已启用（miaotyped.service）".to_owned()
        } else {
            "未启用".to_owned()
        },
    }
}

#[cfg(not(target_os = "linux"))]
pub fn probe_autostart_status() -> AutostartStatusDto {
    AutostartStatusDto {
        available: false,
        enabled: false,
        detail: "当前平台尚未接入开机自启".to_owned(),
    }
}

#[cfg(target_os = "linux")]
pub fn set_autostart_enabled(enabled: bool) -> Result<AutostartStatusDto, String> {
    let action = if enabled { "enable" } else { "disable" };
    let out = run_command_with_timeout(
        "systemctl",
        &["--user", action, "miaotyped.service"],
        SYSTEMCTL_TIMEOUT,
    )?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("systemctl --user {action} 失败")
        } else {
            stderr
        });
    }
    Ok(probe_autostart_status())
}

#[cfg(not(target_os = "linux"))]
pub fn set_autostart_enabled(_enabled: bool) -> Result<AutostartStatusDto, String> {
    Err("当前平台尚未接入开机自启".to_owned())
}

#[cfg(target_os = "linux")]
fn find_llama_server_in_path() -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("llama-server");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn user_systemd_dir() -> Option<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(xdg).join("systemd").join("user"));
    }
    std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| {
        std::path::PathBuf::from(h)
            .join(".config")
            .join("systemd")
            .join("user")
    })
}

#[cfg(target_os = "linux")]
pub fn probe_local_llm_service() -> LocalLlmServiceDto {
    let endpoint = format!("http://127.0.0.1:{DEFAULT_LOCAL_LLM_PORT}/v1");
    let models_dir = default_models_dir();
    let binary = models_dir
        .as_deref()
        .and_then(find_installed_llama_server)
        .or_else(find_llama_server_in_path);
    let gguf = models_dir.as_deref().and_then(find_installed_llm_gguf);
    let binary_ready = binary.is_some();
    let model_ready = gguf.is_some();
    let model_name = gguf.as_ref().map(|(spec, _)| spec.display_name.to_owned());

    let systemd_ok = run_command_with_timeout("systemctl", &["--version"], SYSTEMCTL_TIMEOUT)
        .is_ok_and(|o| o.status.success());
    if !systemd_ok {
        return LocalLlmServiceDto {
            available: false,
            binary_ready,
            model_ready,
            active: false,
            endpoint,
            model_name,
            detail: "未检测到 systemd 用户服务".to_owned(),
        };
    }

    let active = run_command_with_timeout(
        "systemctl",
        &["--user", "is-active", "miaotype-llm.service"],
        SYSTEMCTL_TIMEOUT,
    )
    .is_ok_and(|o| o.status.success());

    let detail = if active {
        format!("运行中 · 127.0.0.1:{DEFAULT_LOCAL_LLM_PORT}")
    } else if binary_ready && model_ready {
        "已就绪，可一键启动".to_owned()
    } else if !binary_ready && !model_ready {
        "请先下载 llama.cpp 后端与整理权重".to_owned()
    } else if !binary_ready {
        "请先在下方下载 llama.cpp 后端".to_owned()
    } else {
        "请先在下方下载一个整理权重（GGUF）".to_owned()
    };

    LocalLlmServiceDto {
        available: true,
        binary_ready,
        model_ready,
        active,
        endpoint,
        model_name,
        detail,
    }
}

#[cfg(not(target_os = "linux"))]
pub fn probe_local_llm_service() -> LocalLlmServiceDto {
    LocalLlmServiceDto {
        available: false,
        binary_ready: false,
        model_ready: false,
        active: false,
        endpoint: format!("http://127.0.0.1:{DEFAULT_LOCAL_LLM_PORT}/v1"),
        model_name: None,
        detail: "当前平台暂不支持托管本地整理服务".to_owned(),
    }
}

#[cfg(target_os = "linux")]
pub fn start_local_llm_service() -> Result<LocalLlmServiceDto, String> {
    let models_dir = default_models_dir().ok_or_else(|| "无法解析默认模型目录".to_owned())?;
    let bin = find_installed_llama_server(&models_dir)
        .or_else(find_llama_server_in_path)
        .ok_or_else(|| "未找到 llama-server，请先在下方下载 llama.cpp 后端".to_owned())?;
    let (spec, gguf_path) = find_installed_llm_gguf(&models_dir)
        .ok_or_else(|| "未找到已安装的整理权重（GGUF），请先在下方下载".to_owned())?;
    let unit_dir = user_systemd_dir().ok_or_else(|| "无法解析 systemd 用户目录".to_owned())?;
    std::fs::create_dir_all(&unit_dir)
        .map_err(|err| format!("创建 systemd 用户目录失败：{err}"))?;
    let unit_content = render_llama_server_systemd_unit(&bin, &gguf_path, DEFAULT_LOCAL_LLM_PORT);
    let unit_path = unit_dir.join("miaotype-llm.service");
    std::fs::write(&unit_path, unit_content)
        .map_err(|err| format!("写入 miaotype-llm.service 失败：{err}"))?;

    let reload =
        run_command_with_timeout("systemctl", &["--user", "daemon-reload"], SYSTEMCTL_TIMEOUT)?;
    if !reload.status.success() {
        let stderr = String::from_utf8_lossy(&reload.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "systemctl --user daemon-reload 失败".to_owned()
        } else {
            stderr
        });
    }

    let start = run_command_with_timeout(
        "systemctl",
        &["--user", "enable", "--now", "miaotype-llm.service"],
        Duration::from_secs(10),
    )?;
    if !start.status.success() {
        let stderr = String::from_utf8_lossy(&start.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "启动 miaotype-llm.service 失败".to_owned()
        } else {
            stderr
        });
    }

    let endpoint = format!("http://127.0.0.1:{DEFAULT_LOCAL_LLM_PORT}/v1");
    crate::config_store::configure_local_polish_endpoint(&endpoint, spec.id)?;
    Ok(probe_local_llm_service())
}

#[cfg(not(target_os = "linux"))]
pub fn start_local_llm_service() -> Result<LocalLlmServiceDto, String> {
    Err("当前平台暂不支持托管本地整理服务".to_owned())
}

#[cfg(target_os = "linux")]
pub fn stop_local_llm_service() -> Result<LocalLlmServiceDto, String> {
    let out = run_command_with_timeout(
        "systemctl",
        &["--user", "disable", "--now", "miaotype-llm.service"],
        Duration::from_secs(10),
    )?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "停止 miaotype-llm.service 失败".to_owned()
        } else {
            stderr
        });
    }
    Ok(probe_local_llm_service())
}

#[cfg(not(target_os = "linux"))]
pub fn stop_local_llm_service() -> Result<LocalLlmServiceDto, String> {
    Err("当前平台暂不支持托管本地整理服务".to_owned())
}

pub fn probe_learning_summary() -> LearningSummaryDto {
    let store = default_learning_path()
        .as_deref()
        .and_then(|p| LearningStore::load_or_error(p).ok())
        .unwrap_or_default();
    let mut alias_candidates: Vec<LearningCandidateDto> = store
        .candidates
        .values()
        .map(|c| LearningCandidateDto {
            from: c.from.clone(),
            to: c.to.clone(),
            count: c.count,
            threshold: DEFAULT_AUTO_PROMOTE_THRESHOLD,
        })
        .collect();
    alias_candidates.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.from.cmp(&b.from)));
    alias_candidates.truncate(12);

    let mut filler_observations: Vec<FillerObservationDto> = store
        .filler_removals
        .into_iter()
        .map(|(word, count)| FillerObservationDto {
            word,
            count,
            threshold: DEFAULT_AUTO_PROMOTE_THRESHOLD,
        })
        .collect();
    filler_observations.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.word.cmp(&b.word)));
    filler_observations.truncate(12);

    LearningSummaryDto {
        alias_candidates,
        filler_observations,
    }
}

pub fn check_updates() -> UpdateCheckDto {
    let current = env!("CARGO_PKG_VERSION").to_owned();
    let can_self_update = cfg!(target_os = "linux");
    match check_latest_release(&current, DEFAULT_RELEASES_API_URL) {
        Ok(UpdateCheckResult::UpToDate { .. }) => UpdateCheckDto {
            current_version: current,
            status: "up_to_date".to_owned(),
            latest_version: None,
            release_url: None,
            can_self_update: false,
            message: "已是最新".to_owned(),
        },
        Ok(UpdateCheckResult::NoReleasePublished { .. }) => UpdateCheckDto {
            current_version: current,
            status: "no_release".to_owned(),
            latest_version: None,
            release_url: None,
            can_self_update: false,
            message: "暂无发布版".to_owned(),
        },
        Ok(UpdateCheckResult::UpdateAvailable { release, .. }) => UpdateCheckDto {
            current_version: current,
            status: "update_available".to_owned(),
            latest_version: Some(release.version.clone()),
            release_url: Some(release.html_url),
            can_self_update: can_self_update && release.asset.is_some(),
            message: format!("发现 v{}", release.version),
        },
        Err(err) => UpdateCheckDto {
            current_version: current,
            status: "error".to_owned(),
            latest_version: None,
            release_url: None,
            can_self_update: false,
            message: format!("检查失败：{err}"),
        },
    }
}

#[cfg(target_os = "linux")]
pub fn restart_daemon_systemd_if_active() -> bool {
    let active = run_command_with_timeout(
        "systemctl",
        &["--user", "is-active", "miaotyped.service"],
        SYSTEMCTL_TIMEOUT,
    )
    .is_ok_and(|o| o.status.success());
    if !active {
        return false;
    }
    run_command_with_timeout(
        "systemctl",
        &["--user", "restart", "miaotyped.service"],
        Duration::from_secs(10),
    )
    .is_ok_and(|o| o.status.success())
}

#[cfg(not(target_os = "linux"))]
pub fn restart_daemon_systemd_if_active() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_captures_output_and_reaps_timed_out_child() {
        let ok_out =
            run_command_with_timeout("sh", &["-c", "printf hello"], Duration::from_secs(2))
                .expect("fast command should succeed");
        assert!(ok_out.status.success());
        assert_eq!(ok_out.stdout, b"hello");

        let started = Instant::now();
        let err = run_command_with_timeout("sleep", &["5"], Duration::from_millis(120))
            .expect_err("slow command should time out");
        assert!(err.contains("超时"));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout kill/reap took too long: {:?}",
            started.elapsed()
        );

        let missing = run_command_with_timeout(
            "miaotype-definitely-nonexistent-binary-12345",
            &[],
            Duration::from_secs(1),
        );
        assert!(missing.is_err());
    }

    #[test]
    fn portal_status_avoids_linux_jargon_on_windows_and_macos() {
        let win = format_portal_status_for("windows", false, None);
        assert_eq!(win.state, "disabled");
        assert!(!win.label.contains("WM"));
        assert!(!win.label.contains("Portal"));

        let mac = format_portal_status_for("macos", true, None);
        assert_eq!(mac.state, "disabled");
        assert!(!mac.label.contains("Portal"));

        let linux = format_portal_status_for("linux", false, Some(1));
        assert_eq!(linux.label, "由桌面管理快捷键");
        assert_eq!(linux.version, Some(1));
    }
}
