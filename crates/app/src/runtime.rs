//! Re-exports the platform-neutral [`miaotype_runtime`] crate and provides the
//! Unix Domain Socket IPC server adapter used by `miaotyped`.

pub use miaotype_runtime::*;

#[cfg(unix)]
mod unix_ipc {
    use std::io::{self, BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use miaotype_ipc::{IpcRequest, IpcResponse};

    use super::DaemonRuntime;

    const ACCEPT_POLL_MS: u64 = 50;

    /// Serve newline-delimited JSON IPC requests on a local Unix socket until `stop_flag` is set.
    pub fn serve_unix_socket(
        runtime: &DaemonRuntime,
        socket_path: &Path,
        stop_flag: Arc<AtomicBool>,
    ) -> io::Result<()> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(socket_path);

        let listener = UnixListener::bind(socket_path)?;
        listener.set_nonblocking(true)?;

        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = handle_client_stream(runtime, stream);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(ACCEPT_POLL_MS));
                }
                Err(_) if stop_flag.load(Ordering::Acquire) => break,
                Err(err) => {
                    let _ = std::fs::remove_file(socket_path);
                    return Err(err);
                }
            }
        }

        let _ = std::fs::remove_file(socket_path);
        Ok(())
    }

    fn handle_client_stream(runtime: &DaemonRuntime, stream: UnixStream) -> io::Result<()> {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str::<IpcRequest>(line.trim_end()) {
            Ok(req) => runtime.handle_ipc(req),
            Err(err) => IpcResponse::error(format!("invalid ipc request: {err}")),
        };
        let mut payload = serde_json::to_vec(&response)?;
        payload.push(b'\n');
        let mut writer = &stream;
        writer.write_all(&payload)?;
        writer.flush()
    }
}

#[cfg(unix)]
pub use unix_ipc::serve_unix_socket;
