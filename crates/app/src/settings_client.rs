//! The optional WebView settings window is a client of the existing daemon.
//! Keep the GTK fallback available if loading the client fails.
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub(crate) const DESKTOP_BIN_NAME: &str = "miaotype-desktop";
pub(crate) const OVERLAY_BIN_NAME: &str = "miaotype-overlay";

const PACKAGED_BIN_DIRS: &[&str] = &["/usr/bin", "/usr/local/bin"];

pub struct SettingsClient {
    executable: PathBuf,
    config: PathBuf,
    socket: PathBuf,
    child: Option<Child>,
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolve a trusted MiaoType-branded client executable without searching `PATH`.
/// Priority:
/// 1. Explicit absolute env override (must exist and be executable; never silently falls back if set).
/// 2. Sibling binary with the exact `branded_name` next to the running daemon executable.
/// 3. Fixed packaged directories (`/usr/bin`, `/usr/local/bin`) with the exact `branded_name`.
pub(crate) fn discover_branded_client_in(
    branded_name: &str,
    env_override: Option<PathBuf>,
    sibling_dir: Option<&Path>,
    packaged_dirs: &[&Path],
) -> Option<PathBuf> {
    if let Some(explicit) = env_override {
        return (explicit.is_absolute() && is_executable_file(&explicit)).then_some(explicit);
    }
    if let Some(dir) = sibling_dir {
        let candidate = dir.join(branded_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    for dir in packaged_dirs {
        let candidate = dir.join(branded_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub(crate) fn discover_branded_client(env_var: &str, branded_name: &str) -> Option<PathBuf> {
    let env_override = std::env::var_os(env_var).map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let sibling_dir = current_exe.as_deref().and_then(Path::parent);
    let packaged_dirs: Vec<&Path> = PACKAGED_BIN_DIRS.iter().map(Path::new).collect();
    discover_branded_client_in(branded_name, env_override, sibling_dir, &packaged_dirs)
}

impl SettingsClient {
    pub fn configured(config: Option<PathBuf>, socket: PathBuf) -> Option<Self> {
        let executable = discover_branded_client("MIAOTYPE_DESKTOP_BIN", DESKTOP_BIN_NAME)?;
        Self::new(executable, config?, socket)
    }

    fn new(executable: PathBuf, config: PathBuf, socket: PathBuf) -> Option<Self> {
        if !executable.is_absolute() || !is_executable_file(&executable) {
            return None;
        }
        Some(Self {
            executable,
            config,
            socket,
            child: None,
        })
    }

    /// Called from the GTK timer. Never wait for WebKit or inference here.
    /// Returns true only when the caller should present native settings.
    pub fn poll(&mut self, requested: bool) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return false,
                Ok(Some(status)) => {
                    self.child = None;
                    if !status.success() {
                        return true;
                    }
                }
                Err(_) => return requested,
            }
        }
        if !requested {
            return false;
        }
        match Command::new(&self.executable)
            .env("MIAOTYPE_CONFIG", &self.config)
            .env("MIAOTYPE_SOCKET", &self.socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.child = Some(child);
                false
            }
            Err(_) => true,
        }
    }
}

impl Drop for SettingsClient {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn make_exec(path: &Path) {
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn settings_client_forwards_paths_and_prevents_duplicate_instances() {
        let dir = std::env::temp_dir().join(format!("miaotype-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let bin = dir.join(DESKTOP_BIN_NAME);
        let config = dir.join("config with spaces");
        let socket = dir.join("control.sock");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
printf '%s' "$MIAOTYPE_SOCKET" > "$MIAOTYPE_CONFIG"
exec /bin/sleep 10
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut host = SettingsClient::new(bin.clone(), config.clone(), socket.clone()).unwrap();
        assert!(!host.poll(true));
        let pid = host.child.as_ref().unwrap().id();
        assert!(!host.poll(true));
        assert_eq!(pid, host.child.as_ref().unwrap().id());
        for _ in 0..100 {
            if std::fs::read(&config).ok().as_deref() == Some(socket.as_os_str().as_encoded_bytes())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read(&config).unwrap(),
            socket.as_os_str().as_encoded_bytes()
        );
        drop(host);
        let mut broken = SettingsClient::new(bin, config, socket).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(broken.poll(true));
    }

    #[test]
    fn discovery_accepts_only_explicit_sibling_or_packaged_branded_binary() {
        let dir =
            std::env::temp_dir().join(format!("miaotype-client-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sibling = dir.join("sibling");
        let packaged = dir.join("packaged");
        let override_dir = dir.join("override");
        for d in [&sibling, &packaged, &override_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let sibling_desktop = sibling.join(DESKTOP_BIN_NAME);
        let packaged_desktop = packaged.join(DESKTOP_BIN_NAME);
        let override_bin = override_dir.join("custom-client");
        make_exec(&sibling_desktop);
        make_exec(&packaged_desktop);
        make_exec(&override_bin);

        // Generic `overlay` in sibling/packaged dirs MUST NEVER be selected.
        make_exec(&sibling.join("overlay"));
        make_exec(&packaged.join("overlay"));
        assert_eq!(
            discover_branded_client_in(OVERLAY_BIN_NAME, None, Some(&sibling), &[&packaged]),
            None
        );

        let branded_overlay = packaged.join(OVERLAY_BIN_NAME);
        make_exec(&branded_overlay);
        assert_eq!(
            discover_branded_client_in(OVERLAY_BIN_NAME, None, Some(&sibling), &[&packaged]),
            Some(branded_overlay)
        );

        // Non-executable file must be rejected.
        let non_exec = dir.join("not-exec");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(
            discover_branded_client_in(
                DESKTOP_BIN_NAME,
                Some(override_bin.clone()),
                Some(&sibling),
                &[&packaged],
            ),
            Some(override_bin)
        );
        // Invalid or relative override must NOT silently fall back.
        assert_eq!(
            discover_branded_client_in(
                DESKTOP_BIN_NAME,
                Some(PathBuf::from("relative/miaotype-desktop")),
                Some(&sibling),
                &[&packaged],
            ),
            None
        );
        assert_eq!(
            discover_branded_client_in(
                DESKTOP_BIN_NAME,
                Some(non_exec),
                Some(&sibling),
                &[&packaged],
            ),
            None
        );
        // Sibling wins over packaged directory.
        assert_eq!(
            discover_branded_client_in(DESKTOP_BIN_NAME, None, Some(&sibling), &[&packaged]),
            Some(sibling_desktop)
        );
        // Packaged directory works when sibling is absent.
        assert_eq!(
            discover_branded_client_in(DESKTOP_BIN_NAME, None, None, &[&packaged]),
            Some(packaged_desktop)
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
