//! The optional WebView settings window is a client of the existing daemon.
//! Keep the GTK fallback available if loading the client fails.
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

pub struct SettingsClient {
    executable: PathBuf,
    config: PathBuf,
    socket: PathBuf,
    child: Option<Child>,
}

impl SettingsClient {
    pub fn configured(config: Option<PathBuf>, socket: PathBuf) -> Option<Self> {
        let executable = PathBuf::from(std::env::var_os("MIAOTYPE_DESKTOP_BIN")?);
        Self::new(executable, config?, socket)
    }

    fn new(executable: PathBuf, config: PathBuf, socket: PathBuf) -> Option<Self> {
        if !executable.is_absolute() || !executable.is_file() {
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

    #[test]
    fn settings_client_forwards_paths_and_prevents_duplicate_instances() {
        let dir = std::env::temp_dir().join(format!("miaotype-settings-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let bin = dir.join("client");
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
}
