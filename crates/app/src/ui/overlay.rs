//! Optional editor surface. One private pair of inherited pipes per draft.
//! Dropping a surface closes its command queue and terminates its WebView.
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, mpsc::TrySendError};
use std::time::{Duration, Instant};

use super::UiCommandHandler;
use miaotype_runtime::{
    UiSnapshot,
    overlay::{OverlayAction, OverlayFrame, Revision},
};

enum Event {
    Ready,
    Action(OverlayAction),
}

struct Client {
    child: Child,
    frames: Arc<Mutex<Option<OverlayFrame>>>,
    wake: SyncSender<()>,
    events: Receiver<Event>,
    started: Instant,
    ready: bool,
    revision: Revision,
    latest: OverlayFrame,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Client {
    fn launch(frame: OverlayFrame) -> Option<Self> {
        let exe = PathBuf::from(std::env::var_os("MIAOTYPE_OVERLAY_BIN")?);
        if !exe.is_absolute() {
            return None;
        }
        let mut child = Command::new(exe)
            .arg(frame.surface()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut writer = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let frames = Arc::new(Mutex::new(None::<OverlayFrame>));
        let pending = frames.clone();
        let (wake, rx) = sync_channel(1);
        let (tx, events) = sync_channel::<Event>(64);
        // Don't let a hung client delay cancellation, lock screen or GTK event handling.
        std::thread::spawn(move || {
            for () in rx {
                let Some(frame) = pending.lock().unwrap().take() else {
                    continue;
                };
                if serde_json::to_writer(&mut writer, &frame).is_err()
                    || writer
                        .write_all(b"\n")
                        .and_then(|_| writer.flush())
                        .is_err()
                {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                let event = if line == "ready" {
                    Event::Ready
                } else if let Ok(action) = serde_json::from_str(&line) {
                    Event::Action(action)
                } else {
                    continue;
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            child,
            frames,
            wake,
            events,
            started: Instant::now(),
            ready: false,
            revision: Revision::default(),
            latest: frame,
        })
    }
}

#[derive(Default)]
pub(super) struct EditorHost {
    client: Option<Client>,
    fallback: bool,
}

impl EditorHost {
    /// Linux keeps the native non-activating capsule in live sessions.
    /// Capsule previews may exercise the shared renderer with synthetic data.
    pub fn route(&mut self, seq: u64, snapshot: UiSnapshot, demo: bool) -> UiSnapshot {
        if !matches!(snapshot, UiSnapshot::ExpandedDraftBar { .. }) && !demo
            || matches!(snapshot, UiSnapshot::Hidden)
        {
            self.client = None;
            self.fallback = false;
            return snapshot;
        }
        if self.fallback {
            return snapshot;
        }
        let frame = OverlayFrame { seq, snapshot };
        if self
            .client
            .as_ref()
            .is_none_or(|c| c.latest.surface() != frame.surface())
        {
            self.client = Client::launch(frame.clone());
        }
        if let Some(client) = self.client.as_mut()
            && {
                *client.frames.lock().unwrap() = Some(frame.clone());
                !matches!(
                    client.wake.try_send(()),
                    Err(TrySendError::Disconnected(()))
                )
            }
        {
            client.revision.observe(
                (client.latest.seq != frame.seq).then_some(&client.latest),
                &frame,
            );
            client.latest = frame;
            return UiSnapshot::Hidden;
        }
        self.client = None;
        self.fallback = true;
        frame.snapshot
    }

    pub fn pump(&mut self, on_cmd: &UiCommandHandler) -> Option<UiSnapshot> {
        let client = self.client.as_mut()?;
        while let Ok(event) = client.events.try_recv() {
            match event {
                Event::Ready => client.ready = true,
                Event::Action(action) if client.revision.permits(&client.latest, &action) => {
                    on_cmd(action.command)
                }
                _ => {}
            }
        }
        if client.child.try_wait().ok().flatten().is_some()
            || !client.ready && client.started.elapsed() > Duration::from_secs(4)
        {
            let snapshot = client.latest.snapshot.clone();
            self.client = None;
            self.fallback = true;
            return Some(snapshot);
        }
        None
    }
}
