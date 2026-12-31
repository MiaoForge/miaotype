//! `systemd --user` autostart management for `miaotyped` and optional `miaotype-llm.service`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MIAOTYPED_UNIT: &str = "miaotyped.service";
pub const MIAOTYPE_LLM_UNIT: &str = "miaotype-llm.service";

/// Render a `systemd --user` unit file for `miaotyped`.
///
/// Properly quotes and escapes spaces, quotes, backslashes, and `%` specifiers
/// in `exec_path`.
pub fn render_miaotyped_service_unit(exec_path: &Path) -> String {
    let exec_start = format_systemd_exec_arg(&exec_path.to_string_lossy());
    format!(
        "\
[Unit]
Description=MiaoType resident voice dictation daemon
After=graphical-session.target pipewire.service {MIAOTYPE_LLM_UNIT}
Wants={MIAOTYPE_LLM_UNIT}
PartOf=graphical-session.target

[Service]
Type=simple
ExecStart={exec_start}
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
"
    )
}

fn format_systemd_exec_arg(raw: &str) -> String {
    // Double `%` so literal percent signs in paths are not expanded as systemd specifiers.
    let spec_escaped = raw.replace('%', "%%");
    let needs_quotes = spec_escaped
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'));
    if !needs_quotes {
        return spec_escaped;
    }
    let mut out = String::with_capacity(spec_escaped.len() + 2);
    out.push('"');
    for ch in spec_escaped.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Return `true` if `systemctl` is executable in `PATH`.
pub fn is_autostart_available() -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join("systemctl");
        candidate.is_file() && is_executable(&candidate)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

fn user_systemd_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("systemd").join("user"));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("systemd")
                .join("user")
        })
}

/// Check whether `miaotyped.service` is currently enabled in `systemd --user`.
pub fn is_autostart_enabled() -> bool {
    if !is_autostart_available() {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "is-enabled", MIAOTYPED_UNIT])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Enable or disable `systemd --user` autostart for `miaotyped.service`
/// (and `miaotype-llm.service` when present). Never stops a running session.
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    if !is_autostart_available() {
        return Err("未找到 systemctl，无法管理开机自启".to_owned());
    }
    let unit_dir = user_systemd_dir()
        .ok_or_else(|| "无法解析用户 systemd 目录（HOME/XDG_CONFIG_HOME 未设置）".to_owned())?;
    let daemon_unit_path = unit_dir.join(MIAOTYPED_UNIT);
    let llm_unit_path = unit_dir.join(MIAOTYPE_LLM_UNIT);

    if enabled {
        if !daemon_unit_path.is_file() {
            let exe = std::env::current_exe()
                .map_err(|err| format!("无法获取当前可执行文件路径：{err}"))?;
            fs::create_dir_all(&unit_dir)
                .map_err(|err| format!("创建 systemd 用户目录失败：{err}"))?;
            let unit_content = render_miaotyped_service_unit(&exe);
            fs::write(&daemon_unit_path, unit_content)
                .map_err(|err| format!("写入 {MIAOTYPED_UNIT} 失败：{err}"))?;
        }
        run_systemctl(&["--user", "daemon-reload"])?;
        run_systemctl(&["--user", "enable", MIAOTYPED_UNIT])?;
        if llm_unit_path.is_file()
            && let Err(err) = run_systemctl(&["--user", "enable", MIAOTYPE_LLM_UNIT])
        {
            let _ = run_systemctl(&["--user", "disable", MIAOTYPED_UNIT]);
            return Err(err);
        }
        Ok(())
    } else {
        // Strictly `disable` only — never stop or kill the currently running session.
        run_systemctl(&["--user", "disable", MIAOTYPED_UNIT])?;
        if llm_unit_path.is_file()
            && let Err(err) = run_systemctl(&["--user", "disable", MIAOTYPE_LLM_UNIT])
        {
            let _ = run_systemctl(&["--user", "enable", MIAOTYPED_UNIT]);
            return Err(err);
        }
        Ok(())
    }
}

/// Check whether `miaotyped.service` is currently active in `systemd --user`.
pub fn is_daemon_systemd_active() -> bool {
    if !is_autostart_available() {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", MIAOTYPED_UNIT])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Restart `miaotyped.service` non-blockingly when running under `systemd --user`.
///
/// Returns `Ok(true)` if a restart was dispatched, or `Ok(false)` when not managed
/// by an active `systemd --user` service (so the UI can ask the user to restart manually).
pub fn restart_daemon_if_systemd() -> Result<bool, String> {
    if !is_daemon_systemd_active() {
        return Ok(false);
    }
    run_systemctl(&["--user", "restart", "--no-block", MIAOTYPED_UNIT])?;
    Ok(true)
}

fn run_systemctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("systemctl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("执行 systemctl 失败：{err}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if stderr.is_empty() {
        Err(format!("systemctl {:?} 退出码：{}", args, out.status))
    } else {
        Err(stderr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_standard_systemd_user_unit() {
        let unit = render_miaotyped_service_unit(Path::new("/usr/local/bin/miaotyped"));
        assert!(
            unit.contains("After=graphical-session.target pipewire.service miaotype-llm.service")
        );
        assert!(unit.contains("Wants=miaotype-llm.service"));
        assert!(unit.contains("PartOf=graphical-session.target"));
        assert!(unit.contains("ExecStart=/usr/local/bin/miaotyped\n"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=graphical-session.target"));
    }

    #[test]
    fn quotes_and_escapes_spaces_quotes_and_percent_in_exec_start() {
        let unit =
            render_miaotyped_service_unit(Path::new(r#"/opt/my apps/100% "miao"/miaotyped"#));
        assert!(unit.contains(r#"ExecStart="/opt/my apps/100%% \"miao\"/miaotyped""#));
    }
}
