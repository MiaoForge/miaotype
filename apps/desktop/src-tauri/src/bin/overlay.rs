//! Dedicated, ephemeral overlay client. Only inherited pipes carry content.
//! No settings, filesystem, application shell or arbitrary clipboard commands.
use miaotype_runtime::{
    UiCommand, UiSnapshot,
    overlay::{OverlayAction, OverlayFrame, Revision},
};
use std::{
    io::{self, BufRead, Write},
    sync::Mutex,
};
use tauri::{
    Manager, PhysicalPosition, PhysicalSize, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

#[derive(Default)]
struct View {
    frame: Option<OverlayFrame>,
    // Actions from the same editor may span multiple text echo frames.
    revision: Revision,
}

impl View {
    fn accept(&mut self, frame: OverlayFrame) -> bool {
        if self
            .frame
            .as_ref()
            .is_some_and(|prev| prev.seq >= frame.seq)
        {
            return false;
        }
        self.revision.observe(self.frame.as_ref(), &frame);
        self.frame = Some(frame);
        true
    }

    fn permits(&self, action: &OverlayAction) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|frame| self.revision.permits(frame, action))
    }
}

#[tauri::command]
fn overlay_frame(after: u64, state: State<'_, Mutex<View>>) -> Option<OverlayFrame> {
    state
        .lock()
        .ok()?
        .frame
        .as_ref()
        .filter(|f| f.seq > after)
        .cloned()
}

#[tauri::command]
fn overlay_action(seq: u64, command: UiCommand, state: State<'_, Mutex<View>>) -> Result<(), ()> {
    let action = OverlayAction { seq, command };
    if !state.lock().map_err(|_| ())?.permits(&action) {
        return Err(());
    }
    // Only the runtime may collapse the editor after rechecking delivery.
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &action).map_err(|_| ())?;
    out.write_all(b"\n")
        .and_then(|_| out.flush())
        .map_err(|_| ())
}

#[tauri::command]
fn overlay_size(
    seq: u64,
    width: f64,
    height: f64,
    window: WebviewWindow,
    state: State<'_, Mutex<View>>,
) -> Result<(), ()> {
    if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
        return Err(());
    }
    let visible = state
        .lock()
        .map_err(|_| ())?
        .frame
        .as_ref()
        .is_some_and(|f| f.seq == seq && f.surface().is_some());
    if !visible {
        return Err(());
    }
    if let Some(monitor) = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
    {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let w = ((width * scale).ceil() as u32).min(area.size.width);
        let h = ((height * scale).ceil() as u32).min(area.size.height);
        let x = area.position.x + ((area.size.width - w) / 2) as i32;
        let y =
            area.position.y + (area.size.height - h).saturating_sub((28. * scale) as u32) as i32;
        window.set_size(PhysicalSize::new(w, h)).map_err(|_| ())?;
        // Wayland placement is compositor-controlled.
        let _ = window.set_position(PhysicalPosition::new(x, y));
    } else {
        window
            .set_size(tauri::LogicalSize::new(width, height))
            .map_err(|_| ())?;
    }
    if !window.is_visible().map_err(|_| ())? {
        window.show().map_err(|_| ())?;
        // Only emitted on first presentation, for the parent startup watchdog.
        let mut out = io::stdout().lock();
        out.write_all(b"ready\n")
            .and_then(|_| out.flush())
            .map_err(|_| ())?;
        if window.label() == "draft" {
            let _ = window.set_focus();
        }
    }
    Ok(())
}

fn main() {
    let surface = match std::env::args().nth(1).as_deref() {
        Some("draft") => "draft",
        Some("capsule") => "capsule",
        _ => return,
    };
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    // Never serve a draft to a development HTTP origin.
    context.config_mut().build.dev_url = None;
    tauri::Builder::default()
        .manage(Mutex::new(View::default()))
        .invoke_handler(tauri::generate_handler![
            overlay_frame,
            overlay_action,
            overlay_size
        ])
        .setup(move |app| {
            let draft = surface == "draft";
            let window = WebviewWindowBuilder::new(
                app,
                surface,
                WebviewUrl::App(format!("index.html#{surface}").into()),
            )
            .title(if draft {
                "MiaoType Draft"
            } else {
                "MiaoType Capsule"
            })
            .inner_size(
                if draft { 584. } else { 197. },
                if draft { 54. } else { 48. },
            )
            .visible(false)
            .focused(false)
            .focusable(draft)
            .transparent(true)
            .decorations(false)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .resizable(true)
            .incognito(true)
            .on_navigation(|url| {
                matches!(url.scheme(), "tauri" | "about")
                    || url.host_str() == Some("tauri.localhost")
            })
            .build()?;
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                for line in io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    let Ok(frame) = serde_json::from_str::<OverlayFrame>(&line) else {
                        break;
                    };
                    if frame.surface().is_some_and(|target| target != surface) {
                        break;
                    }
                    let view = window.clone();
                    if handle
                        .run_on_main_thread(move || {
                            let hidden = matches!(frame.snapshot, UiSnapshot::Hidden);
                            if view.state::<Mutex<View>>().lock().unwrap().accept(frame) && hidden {
                                let _ = view.hide();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                handle.exit(0);
            });
            Ok(())
        })
        .run(context)
        .expect("overlay could not start");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_frame_or_action_cannot_revive_closed_surface() {
        let mut state = View::default();
        let frame = |seq| OverlayFrame {
            seq,
            snapshot: UiSnapshot::CapsulePending {
                remaining_ttl_secs: 45,
                risk_flagged: false,
            },
        };
        assert!(state.accept(frame(1)));
        let stale = OverlayAction {
            seq: 1,
            command: UiCommand::Show,
        };
        assert!(state.permits(&stale));
        assert!(state.accept(OverlayFrame {
            seq: 3,
            snapshot: UiSnapshot::Hidden
        }));
        assert!(!state.accept(frame(2)));
        assert!(!state.permits(&stale));
        assert!(state.accept(frame(4)));
        assert!(!state.permits(&stale));
    }
}
