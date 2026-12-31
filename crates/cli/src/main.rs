//! Thin CLI control client and read-only `doctor` command for MiaoType.
//!
//! `doctor` never opens the microphone, never initiates network requests, and
//! explicitly distinguishes `Ready` / `Unconfigured` / `Unavailable` / `Untested`.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use miaotype_asr::{inspect_qwen3_asr_model_dir, probe_sherpa_runtime};
use miaotype_audio::{AudioProbeStatus, probe_audio_capability};
use miaotype_core::{
    Config, builtin_model_catalog, default_models_dir, download_model, find_model_spec,
    format_bytes_human, is_model_installed, upsert_glossary_in_toml_file,
};
use miaotype_delivery::{DeliveryBackend, WaylandDeliveryBackend};
use miaotype_ipc::{
    EXIT_DAEMON_OFFLINE, EXIT_ERROR, EXIT_OK, EXIT_USAGE, IpcError, IpcRequest, IpcResponse,
    default_socket_path, format_waybar_status, send_request,
};
use miaotype_runtime::{
    FocusScope, LockScreenState, OverlaySupport, PermissionState, PlatformCapabilityInput,
    PlatformCapabilityReport, SelectionProbe, ShortcutState, evaluate_platform_capabilities,
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CheckStatus {
    Ready,
    Unconfigured,
    Unavailable,
    Untested,
}

impl CheckStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Ready => "READY",
            Self::Unconfigured => "UNCONFIGURED",
            Self::Unavailable => "UNAVAILABLE",
            Self::Untested => "UNTESTED",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct DoctorCheck {
    name: &'static str,
    status: CheckStatus,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
struct DoctorReport {
    checks: Vec<DoctorCheck>,
    mic_opened: bool,
    network_used: bool,
}

fn default_config_path() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("miaotype").join("config.toml"));
    }
    env::var_os("HOME").filter(|h| !h.is_empty()).map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("miaotype")
            .join("config.toml")
    })
}

fn run_doctor(config_override: Option<PathBuf>) -> DoctorReport {
    let mut checks = Vec::new();
    let explicit_config = config_override.is_some();
    let config_path = config_override.or_else(default_config_path);

    let loaded_config = match config_path.as_deref() {
        Some(path) if path.is_file() => match Config::from_toml_file(path) {
            Ok(cfg) => {
                checks.push(DoctorCheck {
                    name: "config",
                    status: CheckStatus::Ready,
                    detail: format!("loaded valid config from {}", path.display()),
                });
                Some(cfg)
            }
            Err(err) => {
                checks.push(DoctorCheck {
                    name: "config",
                    status: CheckStatus::Unavailable,
                    detail: err.to_string(),
                });
                None
            }
        },
        Some(path) if explicit_config => {
            checks.push(DoctorCheck {
                name: "config",
                status: CheckStatus::Unavailable,
                detail: format!("explicit config file not found: {}", path.display()),
            });
            None
        }
        Some(path) => {
            checks.push(DoctorCheck {
                name: "config",
                status: CheckStatus::Unconfigured,
                detail: format!("no config file at {} (using defaults)", path.display()),
            });
            Some(Config::default())
        }
        None => {
            checks.push(DoctorCheck {
                name: "config",
                status: CheckStatus::Unconfigured,
                detail: "no config path resolved (using defaults)".to_owned(),
            });
            Some(Config::default())
        }
    };

    // ASR model directory (strictly read-only).
    match loaded_config.as_ref().and_then(|c| c.model_dir.as_deref()) {
        Some(model_dir) => {
            let report = inspect_qwen3_asr_model_dir(model_dir);
            if report.valid {
                checks.push(DoctorCheck {
                    name: "asr_model_dir",
                    status: CheckStatus::Ready,
                    detail: format!(
                        "read-only check passed (encoder={}, decoder={})",
                        report.encoder_file.unwrap_or_default(),
                        report.decoder_file.unwrap_or_default()
                    ),
                });
            } else {
                checks.push(DoctorCheck {
                    name: "asr_model_dir",
                    status: CheckStatus::Unavailable,
                    detail: format!("missing: {}", report.missing.join(", ")),
                });
            }
        }
        None => {
            checks.push(DoctorCheck {
                name: "asr_model_dir",
                status: CheckStatus::Unconfigured,
                detail: "model_dir is not set in config".to_owned(),
            });
        }
    }

    // ASR runtime library (dynamic probe with 2.x ABI version check, zero compile-time hard dep).
    let rt_path = loaded_config
        .as_ref()
        .and_then(|c| c.asr_runtime_lib.as_deref());
    let rt_report = probe_sherpa_runtime(rt_path);
    checks.push(DoctorCheck {
        name: "asr_runtime",
        status: if rt_report.available {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: rt_report.detail,
    });

    // Audio stack probe (never opens microphone!).
    let audio_probe = probe_audio_capability();
    checks.push(DoctorCheck {
        name: "audio_tools",
        status: if audio_probe.backend.is_some() {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: format!(
            "pw-record={}, parecord={}",
            audio_probe.pw_record_available, audio_probe.parecord_available
        ),
    });
    checks.push(DoctorCheck {
        name: "audio_capture_path",
        status: match audio_probe.capture_path_status {
            AudioProbeStatus::Untested => CheckStatus::Untested,
            AudioProbeStatus::Unavailable => CheckStatus::Unavailable,
            AudioProbeStatus::Ready => CheckStatus::Ready,
        },
        detail: audio_probe.note,
    });

    // Optional polish endpoint (config inspection only — zero network traffic!).
    match loaded_config.as_ref().and_then(|c| c.polish.as_ref()) {
        None => checks.push(DoctorCheck {
            name: "polish_endpoint",
            status: CheckStatus::Unconfigured,
            detail: "disabled (offline rule-only mode)".to_owned(),
        }),
        Some(polish) => {
            let scope = if polish.is_remote() {
                "remote (allow_remote=true)"
            } else {
                "loopback"
            };
            checks.push(DoctorCheck {
                name: "polish_endpoint",
                status: CheckStatus::Untested,
                detail: format!(
                    "configured ({scope}, model={}); not probed over network",
                    polish.model
                ),
            });
        }
    }

    // Wayland / Hyprland / Layer-Shell / clipboard / paste trigger capabilities.
    let caps = WaylandDeliveryBackend::new().probe_capabilities();
    checks.push(DoctorCheck {
        name: "wayland_session",
        status: if caps.wayland_display {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: if caps.wayland_display {
            "WAYLAND_DISPLAY is set".to_owned()
        } else {
            "WAYLAND_DISPLAY is not set".to_owned()
        },
    });
    checks.push(DoctorCheck {
        name: "hyprctl",
        status: if caps.hyprctl_available {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: if caps.hyprctl_available {
            "hyprctl found in PATH".to_owned()
        } else {
            "hyprctl missing (window focus/terminal detection unavailable)".to_owned()
        },
    });
    checks.push(DoctorCheck {
        name: "wl_clipboard",
        status: if caps.wl_copy_available && caps.wl_paste_available {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: format!(
            "wl-copy={}, wl-paste={}",
            caps.wl_copy_available, caps.wl_paste_available
        ),
    });
    checks.push(DoctorCheck {
        name: "layer_shell",
        status: if caps.layer_shell_available {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: if caps.layer_shell_available {
            "gtk4-layer-shell detected".to_owned()
        } else {
            "gtk4-layer-shell not installed (UI will fall back to standard popup/notification)"
                .to_owned()
        },
    });
    let quick_paste_enabled = loaded_config
        .as_ref()
        .is_some_and(|c| c.quick_paste_enabled);
    let has_trigger = caps.hyprctl_available || caps.wtype_available;
    checks.push(DoctorCheck {
        name: "quick_paste_trigger",
        status: if has_trigger {
            CheckStatus::Untested
        } else if quick_paste_enabled {
            CheckStatus::Unavailable
        } else {
            CheckStatus::Unconfigured
        },
        detail: format!(
            "hyprctl={}, wtype={}, quick_paste_enabled={}, quick_paste_ready={}",
            caps.hyprctl_available,
            caps.wtype_available,
            quick_paste_enabled,
            caps.quick_paste_ready
        ),
    });

    let portal_enabled = loaded_config
        .as_ref()
        .is_some_and(|c| c.features.global_shortcuts_portal_enabled);
    let portal_version = bounded_probe(query_global_shortcuts_portal_version).flatten();
    checks.push(DoctorCheck {
        name: "portal_shortcuts",
        status: if !portal_enabled {
            CheckStatus::Unconfigured
        } else if portal_version.is_some_and(|v| v >= 1) {
            CheckStatus::Ready
        } else {
            CheckStatus::Unavailable
        },
        detail: match (portal_enabled, portal_version) {
            (false, Some(v)) => {
                format!("disabled in config (portal GlobalShortcuts v{v} available)")
            }
            (false, None) => "disabled in config (portal GlobalShortcuts not detected)".to_owned(),
            (true, Some(v)) if v >= 1 => {
                format!("portal GlobalShortcuts v{v} available (read-only probe)")
            }
            (true, Some(v)) => format!("portal GlobalShortcuts v{v} is older than v1"),
            (true, None) => "enabled in config, but portal GlobalShortcuts not detected".to_owned(),
        },
    });

    // Daemon IPC socket reachability (read-only ping).
    let sock = default_socket_path();
    let daemon_status = match send_request(&sock, IpcRequest::Ping) {
        Ok(resp) if resp.ok => DoctorCheck {
            name: "daemon_ipc",
            status: CheckStatus::Ready,
            detail: format!("reachable at {}", sock.display()),
        },
        Ok(resp) => DoctorCheck {
            name: "daemon_ipc",
            status: CheckStatus::Unavailable,
            detail: resp
                .message
                .unwrap_or_else(|| format!("unexpected error at {}", sock.display())),
        },
        Err(IpcError::Offline) => DoctorCheck {
            name: "daemon_ipc",
            status: CheckStatus::Unavailable,
            detail: format!("offline (no listener at {})", sock.display()),
        },
        Err(err) => DoctorCheck {
            name: "daemon_ipc",
            status: CheckStatus::Unavailable,
            detail: err.to_string(),
        },
    };
    checks.push(daemon_status);

    DoctorReport {
        checks,
        mic_opened: false,
        network_used: false,
    }
}

fn print_doctor_table(report: &DoctorReport) {
    println!("{:<22} {:<13} DETAIL", "CHECK", "STATUS");
    println!("{}", "-".repeat(78));
    for c in &report.checks {
        println!("{:<22} {:<13} {}", c.name, c.status.label(), c.detail);
    }
    println!("{}", "-".repeat(78));
    println!(
        "safety: mic_opened={} network_used={}",
        report.mic_opened, report.network_used
    );
}

fn dispatch_ipc(request: IpcRequest, json_output: bool) -> ExitCode {
    dispatch_ipc_to(None, request, json_output)
}

fn dispatch_ipc_to(
    socket_override: Option<PathBuf>,
    request: IpcRequest,
    json_output: bool,
) -> ExitCode {
    let sock = socket_override.unwrap_or_else(default_socket_path);
    match send_request(&sock, request) {
        Ok(resp) => {
            print_ipc_response(&resp, json_output);
            exit_code_from_i32(resp.exit_code)
        }
        Err(IpcError::Offline) => {
            if json_output {
                let err_resp = IpcResponse {
                    ok: false,
                    exit_code: EXIT_DAEMON_OFFLINE,
                    notice: None,
                    message: Some("miaotyped is offline".to_owned()),
                    status: None,
                };
                println!(
                    "{}",
                    serde_json::to_string(&err_resp).expect("serialize offline response")
                );
            } else {
                eprintln!("miaotyped is offline (socket: {})", sock.display());
            }
            exit_code_from_i32(EXIT_DAEMON_OFFLINE)
        }
        Err(err) => {
            eprintln!("ipc error: {err}");
            exit_code_from_i32(EXIT_ERROR)
        }
    }
}

fn print_ipc_response(resp: &IpcResponse, json_output: bool) {
    if json_output {
        println!(
            "{}",
            serde_json::to_string(resp).expect("serialize IPC response")
        );
        return;
    }
    if let Some(status) = &resp.status {
        println!("phase={:?}", status.phase);
        if let Some(id) = status.active_session_id {
            println!("session_id={}", id.0);
        }
        if let Some(elapsed) = status.recording_elapsed_ms {
            println!("recording_elapsed_ms={elapsed}");
        }
        if let Some(ttl) = status.draft_remaining_ttl_ms {
            println!("draft_remaining_ttl_ms={ttl}");
        }
        if status.draft_risk_flagged {
            println!("draft_risk_flagged=true");
        }
    } else if let Some(msg) = &resp.message {
        if resp.ok {
            println!("{msg}");
        } else {
            eprintln!("{msg}");
        }
    } else if let Some(notice) = &resp.notice {
        println!("{notice:?}");
    } else {
        println!("{}", if resp.ok { "ok" } else { "error" });
    }
}

fn exit_code_from_i32(code: i32) -> ExitCode {
    ExitCode::from(code.clamp(0, 255) as u8)
}

fn print_usage() {
    eprintln!(
        "usage: miaotype <start|stop|toggle|command [--socket <path>]|cancel|status [--json|--waybar] [--watch] [--socket <path>]|show|paste|discard|settings [--socket <path>]|doctor [--config <path>] [--json]|capabilities [--config <path>] [--json]|glossary <add <term>|alias <from> <to>|list> [--config <path>] [--socket <path>]|models <list|download <id> [--mirror]> [--models-dir <dir>]>"
    );
}

// A zbus method timeout does not bound the initial transport handshake.
// These probes run only in short-lived CLI processes and never mutate the session.
fn bounded_probe<T: Send + 'static>(probe: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(probe());
    });
    rx.recv_timeout(std::time::Duration::from_millis(1500)).ok()
}

fn query_lock_screen_state_readonly() -> LockScreenState {
    let Ok(conn) = zbus::blocking::connection::Builder::system().and_then(|b| {
        b.method_timeout(std::time::Duration::from_millis(500))
            .build()
    }) else {
        return LockScreenState::Unavailable;
    };
    let pid = std::process::id();
    let session_path = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "GetSessionByPID",
            &(pid,),
        )
        .ok()
        .and_then(|r| {
            r.body()
                .deserialize::<zbus::zvariant::OwnedObjectPath>()
                .ok()
        })
        .or_else(|| {
            conn.call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "GetSession",
                &("auto",),
            )
            .ok()
            .and_then(|r| {
                r.body()
                    .deserialize::<zbus::zvariant::OwnedObjectPath>()
                    .ok()
            })
        });
    let Some(path) = session_path else {
        return LockScreenState::Unavailable;
    };
    let reply = conn
        .call_method(
            Some("org.freedesktop.login1"),
            path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.login1.Session", "LockedHint"),
        )
        .ok();
    let Some(reply) = reply else {
        return LockScreenState::Unknown;
    };
    match reply
        .body()
        .deserialize::<zbus::zvariant::OwnedValue>()
        .ok()
        .and_then(|v| v.downcast_ref::<bool>().ok())
    {
        Some(true) => LockScreenState::Locked,
        Some(false) => LockScreenState::Unlocked,
        None => LockScreenState::Unknown,
    }
}

fn collect_linux_capabilities(
    config_override: Option<PathBuf>,
) -> Result<PlatformCapabilityReport, String> {
    let explicit = config_override.is_some();
    let cfg_path = config_override.or_else(default_config_path);
    let config = match cfg_path.as_deref() {
        Some(p) if p.is_file() => Config::from_toml_file(p).map_err(|e| e.to_string())?,
        Some(p) if explicit => {
            return Err(format!("explicit config file not found: {}", p.display()));
        }
        _ => Config::default(),
    };
    let audio_probe = probe_audio_capability();
    let delivery_caps = WaylandDeliveryBackend::new().probe_capabilities();
    let (portal_version, lock_state, session_bus_available) = bounded_probe(|| {
        let portal = query_global_shortcuts_portal_version();
        let lock = query_lock_screen_state_readonly();
        let bus = portal.is_some() || zbus::blocking::Connection::session().is_ok();
        (portal, lock, Some(bus))
    })
    .unwrap_or((None, LockScreenState::Unknown, None));

    let input = PlatformCapabilityInput {
        platform: std::env::consts::OS.to_owned(),
        display_session_available: delivery_caps.wayland_display,
        overlay_support: if !delivery_caps.wayland_display {
            OverlaySupport::Unavailable
        } else {
            // Disk presence of `libgtk4-layer-shell` does NOT prove `miaotyped` was
            // compiled with `--features layer-shell` or behaves non-activating on the
            // active compositor, so keep this conservatively as StandardPopup.
            OverlaySupport::StandardPopup
        },
        audio_tools_available: audio_probe.backend.is_some(),
        audio_permission: PermissionState::Unknown,
        // Never open the microphone in a read-only capability probe.
        audio_capture_verified: false,
        focus_scope: if delivery_caps.hyprctl_available {
            FocusScope::WindowLevelOnly
        } else {
            FocusScope::None
        },
        window_level_paste_enabled: config.window_level_paste,
        primary_selection: if !delivery_caps.wayland_display || !delivery_caps.wl_paste_available {
            SelectionProbe::Unsupported
        } else {
            SelectionProbe::Ready
        },
        clipboard_tools_available: delivery_caps.wl_copy_available
            && delivery_caps.wl_paste_available,
        clipboard_permission: PermissionState::Unknown,
        paste_trigger_available: delivery_caps.hyprctl_available || delivery_caps.wtype_available,
        paste_trigger_permission: PermissionState::Unknown,
        // Never claim target app insertion succeeded without live observation.
        paste_delivery_verified: false,
        global_shortcuts_enabled: config.features.global_shortcuts_portal_enabled,
        global_shortcuts_state: match portal_version {
            Some(v) if v >= 1 => ShortcutState::AvailableUnbound,
            Some(_) => ShortcutState::Unsupported,
            None => ShortcutState::Unknown,
        },
        lock_monitor_state: lock_state,
        // One-shot CLI probe does not hold a continuous lock-signal subscription.
        lock_monitor_verified: false,
        media_pause_enabled: config.features.mpris_pause_enabled,
        media_pause_available: session_bus_available,
        quick_paste_enabled: config.quick_paste_enabled,
    };

    Ok(evaluate_platform_capabilities(&input))
}

fn print_capabilities_table(report: &PlatformCapabilityReport) {
    println!(
        "{:<24} {:<13} {:<9} REASON",
        "CAPABILITY", "STATUS", "VERIFIED"
    );
    println!("{}", "-".repeat(88));
    for cap in &report.capabilities {
        println!(
            "{:<24} {:<13} {:<9} {}",
            cap.id,
            cap.status.label_en(),
            if cap.verified { "yes" } else { "no" },
            cap.reason
        );
        if let Some(hint) = &cap.recovery_hint {
            println!("{:<24} {:<13} {:<9} 恢复: {}", "", "", "", hint);
        }
    }
    println!("{}", "-".repeat(88));
    println!(
        "platform={} auto_paste_safe={} mic_opened={} clipboard_touched={}",
        report.platform, report.auto_paste_safe, report.mic_opened, report.clipboard_touched
    );
}

fn query_global_shortcuts_portal_version() -> Option<u32> {
    let conn = zbus::blocking::connection::Builder::session()
        .and_then(|b| {
            b.method_timeout(std::time::Duration::from_millis(500))
                .build()
        })
        .ok()?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.portal.GlobalShortcuts", "version"),
        )
        .ok()?;
    let val: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    val.downcast_ref::<u32>().ok()
}

struct StatusArgs {
    json: bool,
    waybar: bool,
    watch: bool,
    socket: Option<PathBuf>,
}

fn parse_status_args(args: &[String]) -> Result<StatusArgs, String> {
    let mut out = StatusArgs {
        json: false,
        waybar: false,
        watch: false,
        socket: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                out.json = true;
                i += 1;
            }
            "--waybar" => {
                out.waybar = true;
                i += 1;
            }
            "--watch" => {
                out.watch = true;
                i += 1;
            }
            "--socket" => {
                let next = args.get(i + 1).ok_or("--socket requires a path")?;
                if next.trim().is_empty() {
                    return Err("--socket requires a non-empty path".to_owned());
                }
                out.socket = Some(PathBuf::from(next));
                i += 2;
            }
            other => return Err(format!("unknown status flag: {other}")),
        }
    }
    if out.json && out.waybar {
        return Err("cannot combine --json and --waybar".to_owned());
    }
    Ok(out)
}

fn run_status(args: StatusArgs) -> ExitCode {
    use std::io::Write;
    let sock = args.socket.unwrap_or_else(default_socket_path);
    let write_line = |line: &str| -> bool {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{line}").is_ok() && stdout.flush().is_ok()
    };

    if args.waybar {
        if !args.watch {
            let resp = send_request(&sock, IpcRequest::Status).ok();
            let wb = format_waybar_status(resp.as_ref().and_then(|r| r.status.as_ref()));
            let line = serde_json::to_string(&wb).expect("serialize waybar status");
            let _ = write_line(&line);
            return exit_code_from_i32(EXIT_OK);
        }
        let mut last_line: Option<String> = None;
        loop {
            let resp = send_request(&sock, IpcRequest::Status).ok();
            let wb = format_waybar_status(resp.as_ref().and_then(|r| r.status.as_ref()));
            let line = serde_json::to_string(&wb).expect("serialize waybar status");
            if last_line.as_deref() != Some(line.as_str()) {
                if !write_line(&line) {
                    return exit_code_from_i32(EXIT_OK);
                }
                last_line = Some(line);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    if args.watch {
        let mut last_key: Option<(bool, i32, String)> = None;
        loop {
            let resp = match send_request(&sock, IpcRequest::Status) {
                Ok(r) => r,
                Err(IpcError::Offline) => IpcResponse {
                    ok: false,
                    exit_code: EXIT_DAEMON_OFFLINE,
                    notice: None,
                    message: Some("miaotyped is offline".to_owned()),
                    status: None,
                },
                Err(err) => IpcResponse::error(err.to_string()),
            };
            let phase_key = match &resp.status {
                Some(s) => format!(
                    "{:?}:{}:{}:{}:{}",
                    s.phase,
                    s.active_session_id.map(|id| id.0).unwrap_or(0),
                    s.draft_risk_flagged,
                    s.draft_editing,
                    s.delivery_attempts
                ),
                None => "none".to_owned(),
            };
            let key = (resp.ok, resp.exit_code, phase_key);
            if last_key.as_ref() != Some(&key) {
                if args.json {
                    let line = serde_json::to_string(&resp).expect("serialize status response");
                    if !write_line(&line) {
                        return exit_code_from_i32(EXIT_OK);
                    }
                } else {
                    let mut out = String::new();
                    if let Some(status) = &resp.status {
                        out.push_str(&format!("phase={:?}", status.phase));
                        if let Some(id) = status.active_session_id {
                            out.push_str(&format!("\nsession_id={}", id.0));
                        }
                        if let Some(elapsed) = status.recording_elapsed_ms {
                            out.push_str(&format!("\nrecording_elapsed_ms={elapsed}"));
                        }
                        if let Some(ttl) = status.draft_remaining_ttl_ms {
                            out.push_str(&format!("\ndraft_remaining_ttl_ms={ttl}"));
                        }
                        if status.draft_risk_flagged {
                            out.push_str("\ndraft_risk_flagged=true");
                        }
                    } else if let Some(msg) = &resp.message {
                        out.push_str(msg);
                    } else if let Some(notice) = &resp.notice {
                        out.push_str(&format!("{notice:?}"));
                    } else {
                        out.push_str(if resp.ok { "ok" } else { "error" });
                    }
                    if !write_line(&out) {
                        return exit_code_from_i32(EXIT_OK);
                    }
                }
                last_key = Some(key);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    dispatch_ipc_to(Some(sock), IpcRequest::Status, args.json)
}

enum ModelsSubcmd {
    List {
        models_dir: Option<PathBuf>,
    },
    Download {
        id: String,
        mirror_first: bool,
        models_dir: Option<PathBuf>,
    },
}

fn parse_models_args(args: &[String]) -> Result<ModelsSubcmd, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err("models requires a subcommand: list | download".to_owned());
    };
    let rest = &args[1..];
    let mut positionals = Vec::new();
    let mut mirror_first = false;
    let mut models_dir: Option<PathBuf> = None;
    let mut i = 0usize;
    while i < rest.len() {
        match rest[i].as_str() {
            "--mirror" => {
                mirror_first = true;
                i += 1;
            }
            "--models-dir" => {
                let next = rest.get(i + 1).ok_or("--models-dir requires a path")?;
                if next.trim().is_empty() {
                    return Err("--models-dir requires a non-empty path".to_owned());
                }
                models_dir = Some(PathBuf::from(next));
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown models flag: {other}"));
            }
            val => {
                positionals.push(val.to_owned());
                i += 1;
            }
        }
    }

    match sub {
        "list" => {
            if !positionals.is_empty() || mirror_first {
                return Err("usage: miaotype models list [--models-dir <dir>]".to_owned());
            }
            Ok(ModelsSubcmd::List { models_dir })
        }
        "download" => {
            if positionals.len() != 1 || positionals[0].trim().is_empty() {
                return Err(
                    "usage: miaotype models download <id> [--mirror] [--models-dir <dir>]"
                        .to_owned(),
                );
            }
            Ok(ModelsSubcmd::Download {
                id: positionals.remove(0),
                mirror_first,
                models_dir,
            })
        }
        other => Err(format!("unknown models subcommand: {other}")),
    }
}

fn run_models(subcmd: ModelsSubcmd) -> ExitCode {
    match subcmd {
        ModelsSubcmd::List { models_dir } => {
            let dir = models_dir.or_else(default_models_dir);
            println!(
                "{:<30} {:<4} {:<10} {:<10} NAME",
                "ID", "TYPE", "SIZE", "STATUS"
            );
            println!("{}", "-".repeat(86));
            for spec in builtin_model_catalog() {
                let installed = dir.as_deref().is_some_and(|d| is_model_installed(d, spec));
                let status = if installed { "INSTALLED" } else { "MISSING" };
                println!(
                    "{:<30} {:<4} {:<10} {:<10} {}",
                    spec.id,
                    spec.kind.label(),
                    format_bytes_human(spec.size_bytes),
                    status,
                    spec.display_name
                );
            }
            exit_code_from_i32(EXIT_OK)
        }
        ModelsSubcmd::Download {
            id,
            mirror_first,
            models_dir,
        } => {
            let Some(spec) = find_model_spec(&id) else {
                eprintln!("unknown model id: {id}");
                eprintln!("run `miaotype models list` to view available models");
                return exit_code_from_i32(EXIT_USAGE);
            };
            let Some(dir) = models_dir.or_else(default_models_dir) else {
                eprintln!("could not resolve models directory; pass --models-dir <dir>");
                return exit_code_from_i32(EXIT_ERROR);
            };
            match download_model(spec, &dir, mirror_first, |progress| {
                let pct = progress
                    .downloaded_bytes
                    .saturating_mul(100)
                    .checked_div(progress.total_bytes)
                    .unwrap_or(0)
                    .min(100);
                eprint!(
                    "\r[{}] {}% ({}/{})   ",
                    progress.stage,
                    pct,
                    format_bytes_human(progress.downloaded_bytes),
                    format_bytes_human(progress.total_bytes)
                );
            }) {
                Ok(path) => {
                    eprintln!();
                    println!("{}", path.display());
                    exit_code_from_i32(EXIT_OK)
                }
                Err(err) => {
                    eprintln!();
                    eprintln!("download failed: {err}");
                    exit_code_from_i32(EXIT_ERROR)
                }
            }
        }
    }
}

fn parse_socket_flag(args: &[String], usage: &str) -> Result<Option<PathBuf>, String> {
    match args {
        [] => Ok(None),
        [flag, value] if flag == "--socket" => {
            if value.trim().is_empty() {
                return Err("--socket requires a non-empty path".to_owned());
            }
            Ok(Some(PathBuf::from(value)))
        }
        _ => Err(usage.to_owned()),
    }
}

enum GlossarySubcmd {
    Add {
        term: String,
        config: Option<PathBuf>,
        socket: Option<PathBuf>,
    },
    Alias {
        from: String,
        to: String,
        config: Option<PathBuf>,
        socket: Option<PathBuf>,
    },
    List {
        config: Option<PathBuf>,
    },
}

fn parse_glossary_args(args: &[String]) -> Result<GlossarySubcmd, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err("glossary requires a subcommand: add | alias | list".to_owned());
    };
    let rest = &args[1..];
    let mut positionals: Vec<String> = Vec::new();
    let mut config: Option<PathBuf> = None;
    let mut socket: Option<PathBuf> = None;
    let mut i = 0usize;
    while i < rest.len() {
        match rest[i].as_str() {
            "--config" => {
                let next = rest.get(i + 1).ok_or("--config requires a file path")?;
                if next.trim().is_empty() {
                    return Err("--config requires a non-empty file path".to_owned());
                }
                config = Some(PathBuf::from(next));
                i += 2;
            }
            "--socket" => {
                let next = rest.get(i + 1).ok_or("--socket requires a path")?;
                if next.trim().is_empty() {
                    return Err("--socket requires a non-empty path".to_owned());
                }
                socket = Some(PathBuf::from(next));
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown glossary flag: {other}"));
            }
            val => {
                positionals.push(val.to_owned());
                i += 1;
            }
        }
    }

    match sub {
        "add" => {
            if positionals.len() != 1 || positionals[0].trim().is_empty() {
                return Err(
                    "usage: miaotype glossary add <term> [--config <path>] [--socket <path>]"
                        .to_owned(),
                );
            }
            Ok(GlossarySubcmd::Add {
                term: positionals.remove(0),
                config,
                socket,
            })
        }
        "alias" => {
            if positionals.len() != 2
                || positionals[0].trim().is_empty()
                || positionals[1].trim().is_empty()
            {
                return Err(
                    "usage: miaotype glossary alias <from> <to> [--config <path>] [--socket <path>]"
                        .to_owned(),
                );
            }
            let to = positionals.pop().unwrap();
            let from = positionals.pop().unwrap();
            Ok(GlossarySubcmd::Alias {
                from,
                to,
                config,
                socket,
            })
        }
        "list" => {
            if !positionals.is_empty() || socket.is_some() {
                return Err("usage: miaotype glossary list [--config <path>]".to_owned());
            }
            Ok(GlossarySubcmd::List { config })
        }
        other => Err(format!("unknown glossary subcommand: {other}")),
    }
}

fn notify_daemon_reload_glossary(socket_override: Option<PathBuf>) {
    let sock = socket_override.unwrap_or_else(default_socket_path);
    match send_request(&sock, IpcRequest::ReloadGlossary) {
        Ok(resp) if resp.ok => println!("daemon reloaded glossary"),
        Ok(resp) => {
            eprintln!(
                "warning: config updated, but daemon reload failed: {}",
                resp.message.unwrap_or_else(|| "unknown error".to_owned())
            );
        }
        Err(IpcError::Offline) => {
            println!("config updated (miaotyped offline; will load on next start)");
        }
        Err(err) => {
            eprintln!("warning: config updated, but failed to reach daemon: {err}");
        }
    }
}

fn run_glossary(subcmd: GlossarySubcmd) -> ExitCode {
    match subcmd {
        GlossarySubcmd::Add {
            term,
            config,
            socket,
        } => {
            let Some(cfg_path) = config.or_else(default_config_path) else {
                eprintln!("could not resolve config path; pass --config <path>");
                return exit_code_from_i32(EXIT_ERROR);
            };
            match upsert_glossary_in_toml_file(&cfg_path, None, Some(&term)) {
                Ok(_) => {
                    println!("added term `{}` to {}", term.trim(), cfg_path.display());
                    notify_daemon_reload_glossary(socket);
                    exit_code_from_i32(EXIT_OK)
                }
                Err(err) => {
                    eprintln!("glossary update failed: {err}");
                    exit_code_from_i32(EXIT_ERROR)
                }
            }
        }
        GlossarySubcmd::Alias {
            from,
            to,
            config,
            socket,
        } => {
            let Some(cfg_path) = config.or_else(default_config_path) else {
                eprintln!("could not resolve config path; pass --config <path>");
                return exit_code_from_i32(EXIT_ERROR);
            };
            match upsert_glossary_in_toml_file(&cfg_path, Some((&from, &to)), Some(&to)) {
                Ok(_) => {
                    println!(
                        "saved alias `{}` -> `{}` in {}",
                        from.trim(),
                        to.trim(),
                        cfg_path.display()
                    );
                    notify_daemon_reload_glossary(socket);
                    exit_code_from_i32(EXIT_OK)
                }
                Err(err) => {
                    eprintln!("glossary update failed: {err}");
                    exit_code_from_i32(EXIT_ERROR)
                }
            }
        }
        GlossarySubcmd::List { config } => {
            let explicit = config.is_some();
            let cfg_path = config.or_else(default_config_path);
            let cfg = match cfg_path.as_deref() {
                Some(p) if p.is_file() => match Config::from_toml_file(p) {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("config error: {err}");
                        return exit_code_from_i32(EXIT_ERROR);
                    }
                },
                Some(p) if explicit => {
                    eprintln!("config file not found: {}", p.display());
                    return exit_code_from_i32(EXIT_ERROR);
                }
                _ => Config::default(),
            };
            println!("terms ({}):", cfg.glossary.terms.len());
            for term in &cfg.glossary.terms {
                println!("  - {term}");
            }
            println!("aliases ({}):", cfg.glossary.aliases.len());
            for (from, to) in &cfg.glossary.aliases {
                println!("  - {from} -> {to}");
            }
            exit_code_from_i32(EXIT_OK)
        }
    }
}

fn parse_doctor_args(args: &[String]) -> Result<(Option<PathBuf>, bool), String> {
    let mut config: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                let next = args.get(i + 1).ok_or("--config requires a file path")?;
                if next.trim().is_empty() {
                    return Err("--config requires a non-empty file path".to_owned());
                }
                config = Some(PathBuf::from(next));
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other => return Err(format!("unknown doctor flag: {other}")),
        }
    }
    Ok((config, json))
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        return exit_code_from_i32(EXIT_USAGE);
    };
    let rest = &args[1..];

    match cmd {
        "start" if rest.is_empty() => dispatch_ipc(IpcRequest::Start, false),
        "stop" if rest.is_empty() => dispatch_ipc(IpcRequest::Stop, false),
        "toggle" if rest.is_empty() => dispatch_ipc(IpcRequest::Toggle, false),
        "command" => match parse_socket_flag(rest, "usage: miaotype command [--socket <path>]") {
            Ok(sock_override) => dispatch_ipc_to(sock_override, IpcRequest::CommandToggle, false),
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "cancel" if rest.is_empty() => dispatch_ipc(IpcRequest::Cancel, false),
        "show" if rest.is_empty() => dispatch_ipc(IpcRequest::Show, false),
        "paste" if rest.is_empty() => dispatch_ipc(IpcRequest::Paste, false),
        "discard" if rest.is_empty() => dispatch_ipc(IpcRequest::Discard, false),
        "settings" => match parse_socket_flag(rest, "usage: miaotype settings [--socket <path>]") {
            Ok(sock_override) => dispatch_ipc_to(sock_override, IpcRequest::OpenSettings, false),
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "status" => match parse_status_args(rest) {
            Ok(status_args) => run_status(status_args),
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "doctor" => match parse_doctor_args(rest) {
            Ok((config, json)) => {
                let report = run_doctor(config);
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).expect("serialize doctor report")
                    );
                } else {
                    print_doctor_table(&report);
                }
                exit_code_from_i32(EXIT_OK)
            }
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "capabilities" => match parse_doctor_args(rest) {
            Ok((config, json)) => match collect_linux_capabilities(config) {
                Ok(report) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report)
                                .expect("serialize capability report")
                        );
                    } else {
                        print_capabilities_table(&report);
                    }
                    exit_code_from_i32(EXIT_OK)
                }
                Err(err) => {
                    eprintln!("capabilities error: {err}");
                    exit_code_from_i32(EXIT_ERROR)
                }
            },
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "glossary" => match parse_glossary_args(rest) {
            Ok(subcmd) => run_glossary(subcmd),
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "models" => match parse_models_args(rest) {
            Ok(subcmd) => run_models(subcmd),
            Err(msg) => {
                eprintln!("{msg}");
                print_usage();
                exit_code_from_i32(EXIT_USAGE)
            }
        },
        "-h" | "--help" | "help" => {
            print_usage();
            exit_code_from_i32(EXIT_OK)
        }
        _ => {
            print_usage();
            exit_code_from_i32(EXIT_USAGE)
        }
    }
}
