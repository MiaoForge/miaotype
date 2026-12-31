//! Embedded GTK4 UI faithfully implementing the SVG visual spec:
//! - 4 non-focus-stealing floating capsules (recording / processing / dispatched / pending).
//! - Scheme B adaptive bottom-docked draft bar with editable `TextView`, amber risk
//!   comparison drawer, and keyboard-first bindings (`Ctrl+C`, `Tab`, `Esc`).
//! - Optional `layer-shell` feature (off by default on systems without `gtk4-layer-shell`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use gtk4::gdk::{Key, ModifierType, Texture};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider,
    EventControllerFocus, EventControllerKey, Image, Label, Orientation, PolicyType,
    PropagationPhase, ScrolledWindow, TextBuffer, TextView, WrapMode,
};

use crate::runtime::{UiCommand, UiSink, UiSnapshot};

const SYMBOLIC_ICON_SVG: &str = include_str!("../../../assets/icons/miaotype-symbolic.svg");

const MIAOTYPE_CSS: &str = r#"
window.miaotype-window {
    background-color: transparent;
    background-image: none;
}

.miao-capsule {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 23px;
    padding: 8px 18px;
    min-height: 30px;
}

.miao-capsule-dispatched {
    background-image: none;
    background-color: #13221D;
    border: 1px solid rgba(52, 211, 153, 0.32);
}

.miao-capsule-pending {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(167, 139, 250, 0.35);
}

.miao-capsule-risk {
    border-color: rgba(245, 158, 11, 0.45);
}

.miao-dot-recording {
    background-color: #F43F5E;
    border-radius: 999px;
    min-width: 11px;
    min-height: 11px;
}

.miao-wave-bar {
    background-color: #FB7185;
    border-radius: 2px;
    min-width: 3px;
}

.miao-dot-processing {
    background-color: #818CF8;
    border-radius: 999px;
    min-width: 11px;
    min-height: 11px;
}

.miao-check-dispatched {
    color: #34D399;
    font-weight: 700;
    font-size: 14px;
}

.miao-shield-pending {
    color: #A78BFA;
    font-size: 14px;
}

.miao-label-primary {
    color: #F8FAFC;
    font-size: 14px;
    font-weight: 500;
}

.miao-label-dispatched {
    color: #ECFDF5;
    font-size: 14px;
    font-weight: 500;
}

.miao-label-dispatched-link {
    color: #6EE7B7;
    font-size: 13px;
}

.miao-label-muted {
    color: #94A3B8;
    font-size: 13px;
}

.miao-label-mono {
    color: #94A3B8;
    font-family: "JetBrains Mono", "Fira Code", "Noto Sans Mono", monospace;
    font-size: 12.5px;
}

.miao-hint-muted {
    color: #94A3B8;
    font-size: 11.5px;
    padding-right: 4px;
}

.miao-draft-card {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 15px;
    min-width: 680px;
}

.miao-draft-card-risk {
    border-color: rgba(245, 158, 11, 0.35);
}

.miao-divider {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.12);
    min-width: 1px;
    min-height: 22px;
}

.miao-risk-drawer {
    background-image: none;
    background-color: #261E14;
    border-bottom: 1px solid rgba(245, 158, 11, 0.22);
    border-top-left-radius: 14px;
    border-top-right-radius: 14px;
    padding: 8px 14px;
}

.miao-risk-badge {
    background-image: none;
    background-color: rgba(245, 158, 11, 0.16);
    border: 1px solid rgba(245, 158, 11, 0.45);
    border-radius: 7px;
    color: #FBBF24;
    font-size: 12px;
    font-weight: 600;
    padding: 3px 9px;
}

.miao-risk-text {
    color: #FDE68A;
    font-size: 12.5px;
}

.miao-draft-row {
    padding: 8px 14px;
}

.miao-draft-textview,
.miao-draft-textview text {
    background-image: none;
    background-color: transparent;
    color: #F8FAFC;
    font-size: 15px;
    caret-color: #A78BFA;
}

.miao-btn-ghost {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 8px;
    color: #E2E8F0;
    font-size: 12.5px;
    padding: 4px 11px;
    min-height: 28px;
}

.miao-btn-ghost:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.11);
}

.miao-btn-amber {
    background-image: none;
    background-color: rgba(245, 158, 11, 0.14);
    border: 1px solid rgba(245, 158, 11, 0.34);
    border-radius: 8px;
    color: #FDE68A;
    font-size: 12.5px;
    padding: 4px 10px;
    min-height: 28px;
}

.miao-btn-primary {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border: none;
    border-radius: 8px;
    color: #FFFFFF;
    font-size: 12.5px;
    font-weight: 600;
    padding: 4px 12px;
    min-height: 28px;
}

.miao-btn-icon {
    background-image: none;
    background-color: transparent;
    border: none;
    color: #8B94A8;
    font-size: 14px;
    padding: 2px 6px;
    min-width: 24px;
    min-height: 24px;
}

.miao-btn-icon:hover {
    color: #F8FAFC;
}
"#;

/// Thread-safe [`UiSink`] forwarding snapshots into a channel polled on the GTK main loop.
pub struct ChannelUiSink {
    tx: mpsc::Sender<UiSnapshot>,
}

impl ChannelUiSink {
    pub fn pair() -> (Self, mpsc::Receiver<UiSnapshot>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx }, rx)
    }
}

impl UiSink for ChannelUiSink {
    fn send(&self, snapshot: UiSnapshot) {
        let _ = self.tx.send(snapshot);
    }
}

/// Callback invoked by GTK4 UI widgets to dispatch [`UiCommand`]s to the runtime.
pub type UiCommandHandler = Rc<dyn Fn(UiCommand)>;

/// Build a demo [`UiSnapshot`] for visual inspection via `--demo-ui`.
pub fn demo_snapshot(mode: &str) -> Option<UiSnapshot> {
    match mode {
        "recording" => Some(UiSnapshot::CapsuleRecording {
            elapsed_secs: 8,
            rms: 0.62,
        }),
        "processing" => Some(UiSnapshot::CapsuleProcessing),
        "dispatched" => Some(UiSnapshot::CapsuleDispatched {
            remaining_ttl_secs: 58,
        }),
        "pending" => Some(UiSnapshot::CapsulePending {
            remaining_ttl_secs: 60,
            risk_flagged: false,
        }),
        "draft-normal" => Some(UiSnapshot::ExpandedDraftBar {
            text: "帮我检查 Vivado 的 timing report，重点看 setup violation，不要修改 XDC 文件。"
                .to_owned(),
            original_text:
                "嗯那个帮我检查 vivado 的 timing report 重点看 setup violation 不要修改 xdc 文件"
                    .to_owned(),
            showing_original: false,
            risk_summaries: Vec::new(),
            pending_hint: None,
            remaining_ttl_secs: 54,
            editing: false,
            delivery_attempts: 0,
        }),
        "draft-multiline" => Some(UiSnapshot::ExpandedDraftBar {
            text: "请帮我重构 crates/core/src/risk.rs 中的小数与单位识别逻辑：\n1. 对无 v 前缀的单小数点数字优先检查单位绑定（如 3.5 秒 / 3.5ms）；\n2. 保持 v2.5.0 等多段版本号为 Version 类型；\n3. 补充对应的千倍单位错改回归测试并确保 clippy 零警告；\n4. 暂不修改公共 Config 结构。\n5. 完成后不要自行 commit。".to_owned(),
            original_text: "原始长文口述示例".to_owned(),
            showing_original: false,
            risk_summaries: Vec::new(),
            pending_hint: None,
            remaining_ttl_secs: 52,
            editing: false,
            delivery_attempts: 0,
        }),
        "draft-risk" => Some(UiSnapshot::ExpandedDraftBar {
            text: "仅将 staging 的超时改为 50 秒，不要修改 prod。".to_owned(),
            original_text: "先把超时改成十五秒，呃不，五十秒，只改 staging，别碰 prod".to_owned(),
            showing_original: false,
            risk_summaries: vec!["疑似删除数值与单位：「十五秒」".to_owned()],
            pending_hint: None,
            remaining_ttl_secs: 58,
            editing: false,
            delivery_attempts: 0,
        }),
        _ => None,
    }
}

/// Start the embedded GTK4 main loop, polling `rx` for snapshots and forwarding UI events.
pub fn run_gtk_loop<F, T>(
    rx: mpsc::Receiver<UiSnapshot>,
    initial_snapshot: Option<UiSnapshot>,
    stop_flag: Arc<AtomicBool>,
    on_command: F,
    on_tick: T,
) where
    F: Fn(UiCommand) + 'static,
    T: Fn() + 'static,
{
    let app = Application::builder()
        .application_id("io.github.miaoforge.miaotype")
        .build();

    let rx_cell = Rc::new(RefCell::new(Some(rx)));
    let on_cmd: UiCommandHandler = Rc::new(on_command);
    let on_tick = Rc::new(on_tick);
    let initial = Rc::new(RefCell::new(initial_snapshot));

    app.connect_activate(move |app| {
        load_css();

        // Separate windows so Hyprland can apply `no_initial_focus = true` strictly to
        // `MiaoType Capsule` while allowing `MiaoType Draft` to accept keyboard input.
        let capsule_window = ApplicationWindow::builder()
            .application(app)
            .title("MiaoType Capsule")
            .decorated(false)
            .resizable(false)
            .focusable(false)
            .build();
        capsule_window.add_css_class("miaotype-window");
        configure_layer_shell(&capsule_window, false);

        let capsule_root = GtkBox::new(Orientation::Vertical, 0);
        capsule_root.set_halign(Align::Center);
        capsule_root.set_valign(Align::End);
        capsule_window.set_child(Some(&capsule_root));

        let draft_window = ApplicationWindow::builder()
            .application(app)
            .title("MiaoType Draft")
            .decorated(false)
            .resizable(false)
            .focusable(true)
            .build();
        draft_window.add_css_class("miaotype-window");
        configure_layer_shell(&draft_window, true);

        let draft_root = GtkBox::new(Orientation::Vertical, 0);
        draft_root.set_halign(Align::Center);
        draft_root.set_valign(Align::End);
        draft_window.set_child(Some(&draft_root));

        let active_buffer: Rc<RefCell<Option<TextBuffer>>> = Rc::new(RefCell::new(None));
        let active_delivery_attempts = Rc::new(Cell::new(0u8));

        // Window-level Capture key controller so shortcuts work whether focus is in the
        // TextView or on any button inside `MiaoType Draft`.
        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(PropagationPhase::Capture);
        {
            let cb = Rc::clone(&on_cmd);
            let buf_ref = Rc::clone(&active_buffer);
            let attempts_ref = Rc::clone(&active_delivery_attempts);
            key_ctrl.connect_key_pressed(move |_, key, _, mods| {
                if mods.contains(ModifierType::CONTROL_MASK) && matches!(key, Key::c | Key::C) {
                    let selected = buf_ref.borrow().as_ref().and_then(|buf| {
                        let (start, end) = buf.selection_bounds()?;
                        Some(buf.text(&start, &end, false))
                    });
                    if let Some(text) = selected {
                        if let Some(display) = gtk4::gdk::Display::default() {
                            display.clipboard().set_text(&text);
                        }
                        // Selection copy MUST NOT clear the full draft.
                        cb(UiCommand::CopySelection);
                    } else {
                        cb(UiCommand::CopyFull);
                    }
                    return glib::Propagation::Stop;
                }
                if matches!(key, Key::Return | Key::KP_Enter) {
                    if mods.contains(ModifierType::SHIFT_MASK) {
                        // Allow Shift+Enter to insert a newline in the TextView.
                        return glib::Propagation::Proceed;
                    }
                    if attempts_ref.get() == 0 {
                        cb(UiCommand::RequestDelayedPaste);
                    } else {
                        cb(UiCommand::CopyFull);
                    }
                    return glib::Propagation::Stop;
                }
                if matches!(key, Key::Tab | Key::ISO_Left_Tab) {
                    cb(UiCommand::ToggleView);
                    return glib::Propagation::Stop;
                }
                if key == Key::Escape {
                    cb(UiCommand::Discard);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        draft_window.add_controller(key_ctrl);

        let updating_buffer = Rc::new(Cell::new(false));
        let last_kind = Rc::new(RefCell::new(String::new()));

        let apply_snapshot = {
            let capsule_window = capsule_window.clone();
            let capsule_root = capsule_root.clone();
            let draft_window = draft_window.clone();
            let draft_root = draft_root.clone();
            let active_buffer = Rc::clone(&active_buffer);
            let active_delivery_attempts = Rc::clone(&active_delivery_attempts);
            let on_cmd = Rc::clone(&on_cmd);
            let updating_buffer = Rc::clone(&updating_buffer);
            let last_kind = Rc::clone(&last_kind);
            Rc::new(move |snap: UiSnapshot| {
                render_snapshot(
                    &capsule_window,
                    &capsule_root,
                    &draft_window,
                    &draft_root,
                    snap,
                    &on_cmd,
                    &updating_buffer,
                    &last_kind,
                    &active_buffer,
                    &active_delivery_attempts,
                );
            })
        };

        if let Some(snap) = initial.borrow_mut().take() {
            apply_snapshot(snap);
        } else {
            capsule_window.set_visible(false);
            draft_window.set_visible(false);
        }

        if let Some(rx) = rx_cell.borrow_mut().take() {
            let apply_poll = Rc::clone(&apply_snapshot);
            glib::timeout_add_local(Duration::from_millis(50), move || {
                let mut latest = None;
                while let Ok(snap) = rx.try_recv() {
                    latest = Some(snap);
                }
                if let Some(snap) = latest {
                    apply_poll(snap);
                }
                glib::ControlFlow::Continue
            });
        }

        let tick_cb = Rc::clone(&on_tick);
        let app_quit = app.clone();
        let stop_check = Arc::clone(&stop_flag);
        glib::timeout_add_local(Duration::from_millis(200), move || {
            if stop_check.load(Ordering::Acquire) {
                app_quit.quit();
                return glib::ControlFlow::Break;
            }
            tick_cb();
            glib::ControlFlow::Continue
        });
    });

    // Pass empty args so GTK/GApplication does not reject miaotyped's own CLI flags.
    let _ = app.run_with_args::<&str>(&[]);
}

fn load_css() {
    let provider = CssProvider::new();
    provider.load_from_string(MIAOTYPE_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn load_symbolic_icon() -> Option<Image> {
    let tinted = SYMBOLIC_ICON_SVG.replace("currentColor", "#C4B5FD");
    let bytes = glib::Bytes::from_owned(tinted.into_bytes());
    let texture = Texture::from_bytes(&bytes).ok()?;
    let img = Image::from_paintable(Some(&texture));
    img.set_pixel_size(22);
    img.set_valign(Align::Center);
    Some(img)
}

#[cfg(feature = "layer-shell")]
fn configure_layer_shell(window: &ApplicationWindow, interactive: bool) {
    use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
    if !window.is_layer_window() {
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_anchor(Edge::Bottom, true);
        window.set_margin(Edge::Bottom, 28);
    }
    window.set_keyboard_mode(if interactive {
        KeyboardMode::OnDemand
    } else {
        KeyboardMode::None
    });
}

#[cfg(not(feature = "layer-shell"))]
fn configure_layer_shell(_window: &ApplicationWindow, _interactive: bool) {}

fn clear_box(container: &GtkBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_snapshot(
    capsule_window: &ApplicationWindow,
    capsule_root: &GtkBox,
    draft_window: &ApplicationWindow,
    draft_root: &GtkBox,
    snapshot: UiSnapshot,
    on_cmd: &UiCommandHandler,
    updating_buffer: &Rc<Cell<bool>>,
    last_kind: &Rc<RefCell<String>>,
    active_buffer: &Rc<RefCell<Option<TextBuffer>>>,
    active_delivery_attempts: &Rc<Cell<u8>>,
) {
    match snapshot {
        UiSnapshot::Hidden => {
            *last_kind.borrow_mut() = "hidden".to_owned();
            *active_buffer.borrow_mut() = None;
            active_delivery_attempts.set(0);
            clear_box(capsule_root);
            clear_box(draft_root);
            capsule_window.set_visible(false);
            draft_window.set_visible(false);
        }
        UiSnapshot::CapsuleRecording { elapsed_secs, rms } => {
            *last_kind.borrow_mut() = "recording".to_owned();
            *active_buffer.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            let pill = build_capsule_recording(elapsed_secs, rms, on_cmd);
            capsule_root.append(&pill);
            capsule_window.present();
        }
        UiSnapshot::CapsuleProcessing => {
            *last_kind.borrow_mut() = "processing".to_owned();
            *active_buffer.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_processing(on_cmd));
            capsule_window.present();
        }
        UiSnapshot::CapsuleDispatched { remaining_ttl_secs } => {
            *last_kind.borrow_mut() = "dispatched".to_owned();
            *active_buffer.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_dispatched(remaining_ttl_secs, on_cmd));
            capsule_window.present();
        }
        UiSnapshot::CapsulePending {
            remaining_ttl_secs,
            risk_flagged,
        } => {
            *last_kind.borrow_mut() = "pending".to_owned();
            *active_buffer.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_pending(
                remaining_ttl_secs,
                risk_flagged,
                on_cmd,
            ));
            capsule_window.present();
        }
        UiSnapshot::CapsuleNotice { text } => {
            *last_kind.borrow_mut() = "notice".to_owned();
            *active_buffer.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_notice(&text));
            capsule_window.present();
        }
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            showing_original,
            risk_summaries,
            pending_hint,
            remaining_ttl_secs,
            editing: _,
            delivery_attempts,
        } => {
            active_delivery_attempts.set(delivery_attempts);
            // Avoid rebuilding the TextView if already expanded so caret/selection stay intact.
            let already_expanded = last_kind.borrow().as_str() == "expanded";
            if !already_expanded {
                *last_kind.borrow_mut() = "expanded".to_owned();
                capsule_window.set_visible(false);
                clear_box(capsule_root);
                clear_box(draft_root);
                let (card, text_view) = build_expanded_draft_bar(
                    &text,
                    &original_text,
                    showing_original,
                    &risk_summaries,
                    pending_hint.as_deref(),
                    remaining_ttl_secs,
                    delivery_attempts,
                    on_cmd,
                    updating_buffer,
                );
                *active_buffer.borrow_mut() = Some(text_view.buffer());
                draft_root.append(&card);
                draft_window.present();
                text_view.grab_focus();
            } else {
                // Keep live text edits intact; only refresh TTL/text when toggled or externally changed.
                update_expanded_draft_bar(
                    draft_root,
                    &text,
                    showing_original,
                    remaining_ttl_secs,
                    updating_buffer,
                );
            }
        }
    }
}

fn build_capsule_recording(elapsed_secs: u64, rms: f32, on_cmd: &UiCommandHandler) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 10);
    pill.add_css_class("miao-capsule");
    pill.set_valign(Align::Center);

    let dot = GtkBox::new(Orientation::Horizontal, 0);
    dot.add_css_class("miao-dot-recording");
    dot.set_valign(Align::Center);
    pill.append(&dot);

    // 5 dynamic RMS waveform bars mirroring `capsule-recording.svg`.
    let wave = GtkBox::new(Orientation::Horizontal, 3);
    wave.set_valign(Align::Center);
    let weights = [0.45f32, 0.85, 0.38, 1.0, 0.62];
    for w in weights {
        let bar = GtkBox::new(Orientation::Vertical, 0);
        bar.add_css_class("miao-wave-bar");
        bar.set_valign(Align::Center);
        let h = (6.0 + (rms.clamp(0.08, 1.0) * w * 14.0)).round() as i32;
        bar.set_size_request(3, h);
        wave.append(&bar);
    }
    pill.append(&wave);

    let title = Label::new(Some("录音中"));
    title.add_css_class("miao-label-primary");
    pill.append(&title);

    let timer = Label::new(Some(&format!(
        "{:02}:{:02}",
        elapsed_secs / 60,
        elapsed_secs % 60
    )));
    timer.add_css_class("miao-label-mono");
    pill.append(&timer);

    let cancel_btn = Button::with_label("×");
    cancel_btn.add_css_class("miao-btn-icon");
    cancel_btn.set_focusable(false);
    let cb = Rc::clone(on_cmd);
    cancel_btn.connect_clicked(move |_| cb(UiCommand::Cancel));
    pill.append(&cancel_btn);

    pill
}

fn build_capsule_processing(on_cmd: &UiCommandHandler) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 10);
    pill.add_css_class("miao-capsule");
    pill.set_valign(Align::Center);

    let dot = GtkBox::new(Orientation::Horizontal, 0);
    dot.add_css_class("miao-dot-processing");
    dot.set_valign(Align::Center);
    pill.append(&dot);

    let title = Label::new(Some("处理中"));
    title.add_css_class("miao-label-primary");
    pill.append(&title);

    let sub = Label::new(Some("· 可取消"));
    sub.add_css_class("miao-label-muted");
    pill.append(&sub);

    let cancel_btn = Button::with_label("×");
    cancel_btn.add_css_class("miao-btn-icon");
    cancel_btn.set_focusable(false);
    let cb = Rc::clone(on_cmd);
    cancel_btn.connect_clicked(move |_| cb(UiCommand::Cancel));
    pill.append(&cancel_btn);

    pill
}

fn build_capsule_dispatched(remaining_ttl_secs: u64, on_cmd: &UiCommandHandler) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 8);
    pill.add_css_class("miao-capsule");
    pill.add_css_class("miao-capsule-dispatched");
    pill.set_valign(Align::Center);

    let check = Label::new(Some("✓"));
    check.add_css_class("miao-check-dispatched");
    pill.append(&check);

    let title = Label::new(Some("已发出粘贴"));
    title.add_css_class("miao-label-dispatched");
    pill.append(&title);

    let view_btn = Button::with_label(&format!("· 查看草稿 ({remaining_ttl_secs}s)"));
    view_btn.add_css_class("miao-btn-icon");
    view_btn.add_css_class("miao-label-dispatched-link");
    view_btn.set_focusable(false);
    let cb = Rc::clone(on_cmd);
    view_btn.connect_clicked(move |_| cb(UiCommand::Show));
    pill.append(&view_btn);

    pill
}

fn build_capsule_pending(
    remaining_ttl_secs: u64,
    risk_flagged: bool,
    on_cmd: &UiCommandHandler,
) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 8);
    pill.add_css_class("miao-capsule");
    pill.add_css_class("miao-capsule-pending");
    if risk_flagged {
        pill.add_css_class("miao-capsule-risk");
    }
    pill.set_valign(Align::Center);

    let badge = Label::new(Some(if risk_flagged { "⚠" } else { "◈" }));
    badge.add_css_class("miao-shield-pending");
    pill.append(&badge);

    // Strictly hide draft content in the pending capsule.
    let title = Label::new(Some(if risk_flagged {
        "草稿待确认"
    } else {
        "草稿就绪"
    }));
    title.add_css_class("miao-label-primary");
    pill.append(&title);

    let expand_btn = Button::with_label("展开");
    expand_btn.add_css_class("miao-btn-icon");
    expand_btn.set_focusable(false);
    let cb_show = Rc::clone(on_cmd);
    expand_btn.connect_clicked(move |_| cb_show(UiCommand::Show));
    pill.append(&expand_btn);

    let discard_btn = Button::with_label("丢弃");
    discard_btn.add_css_class("miao-btn-icon");
    discard_btn.set_focusable(false);
    let cb_disc = Rc::clone(on_cmd);
    discard_btn.connect_clicked(move |_| cb_disc(UiCommand::Discard));
    pill.append(&discard_btn);

    let timer = Label::new(Some(&format!("({remaining_ttl_secs}s)")));
    timer.add_css_class("miao-label-mono");
    pill.append(&timer);

    pill
}

fn build_capsule_notice(text: &str) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 8);
    pill.add_css_class("miao-capsule");
    pill.set_valign(Align::Center);

    let label = Label::new(Some(text));
    label.add_css_class("miao-label-primary");
    pill.append(&label);

    pill
}

#[allow(clippy::too_many_arguments)]
fn build_expanded_draft_bar(
    text: &str,
    original_text: &str,
    showing_original: bool,
    risk_summaries: &[String],
    pending_hint: Option<&str>,
    remaining_ttl_secs: u64,
    delivery_attempts: u8,
    on_cmd: &UiCommandHandler,
    updating_buffer: &Rc<Cell<bool>>,
) -> (GtkBox, TextView) {
    let card = GtkBox::new(Orientation::Vertical, 0);
    card.add_css_class("miao-draft-card");
    if !risk_summaries.is_empty() {
        card.add_css_class("miao-draft-card-risk");
    }

    // Amber risk comparison drawer slides above the edit bar when risk hints are present.
    if !risk_summaries.is_empty() {
        let drawer = GtkBox::new(Orientation::Horizontal, 10);
        drawer.add_css_class("miao-risk-drawer");
        drawer.set_valign(Align::Center);

        let badge = Label::new(Some("⚠ 风险提示"));
        badge.add_css_class("miao-risk-badge");
        badge.set_valign(Align::Center);
        drawer.append(&badge);

        let summary_text = format!("{} · 原文：{original_text}", risk_summaries.join("；"));
        let risk_label = Label::new(Some(&summary_text));
        risk_label.add_css_class("miao-risk-text");
        risk_label.set_hexpand(true);
        risk_label.set_halign(Align::Start);
        risk_label.set_valign(Align::Center);
        risk_label.set_wrap(true);
        drawer.append(&risk_label);

        let use_orig_btn = Button::with_label("改用原文 Tab");
        use_orig_btn.add_css_class("miao-btn-amber");
        use_orig_btn.set_valign(Align::Center);
        let cb = Rc::clone(on_cmd);
        use_orig_btn.connect_clicked(move |_| cb(UiCommand::ToggleView));
        drawer.append(&use_orig_btn);

        card.append(&drawer);
    }

    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.add_css_class("miao-draft-row");
    row.set_valign(Align::Center);

    if let Some(icon) = load_symbolic_icon() {
        row.append(&icon);
    } else {
        let fallback = Label::new(Some("◈"));
        fallback.add_css_class("miao-shield-pending");
        fallback.set_valign(Align::Center);
        row.append(&fallback);
    }

    let divider = GtkBox::new(Orientation::Vertical, 0);
    divider.add_css_class("miao-divider");
    divider.set_valign(Align::Center);
    row.append(&divider);

    // Editable plain-text TextView with adaptive height (1–2 lines compact, ~5 lines max then scroll).
    let text_view = TextView::new();
    text_view.set_widget_name("miao-draft-textview");
    text_view.add_css_class("miao-draft-textview");
    text_view.set_wrap_mode(WrapMode::WordChar);
    text_view.set_accepts_tab(false);
    text_view.set_hexpand(true);
    text_view.set_valign(Align::Center);
    let buffer = text_view.buffer();
    updating_buffer.set(true);
    buffer.set_text(text);
    updating_buffer.set(false);

    // Sync inline edits without overwriting `original_text`.
    {
        let cb = Rc::clone(on_cmd);
        let guard = Rc::clone(updating_buffer);
        buffer.connect_changed(move |buf| {
            if guard.get() {
                return;
            }
            let start = buf.start_iter();
            let end = buf.end_iter();
            cb(UiCommand::UpdateText(
                buf.text(&start, &end, false).to_string(),
            ));
        });
    }

    // Pause/resume 60s TTL while user is actively editing.
    let focus_ctrl = EventControllerFocus::new();
    {
        let cb = Rc::clone(on_cmd);
        focus_ctrl.connect_enter(move |_| cb(UiCommand::SetEditing(true)));
    }
    {
        let cb = Rc::clone(on_cmd);
        focus_ctrl.connect_leave(move |_| cb(UiCommand::SetEditing(false)));
    }
    text_view.add_controller(focus_ctrl);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .propagate_natural_height(true)
        .min_content_height(26)
        .max_content_height(130)
        .hexpand(true)
        .valign(Align::Center)
        .child(&text_view)
        .build();
    row.append(&scroller);

    if let Some(hint) = pending_hint {
        let hint_label = Label::new(Some(hint));
        hint_label.add_css_class("miao-hint-muted");
        hint_label.set_valign(Align::Center);
        row.append(&hint_label);
    }

    let toggle_btn = Button::with_label(if showing_original {
        "整理版 Tab"
    } else {
        "原文 Tab"
    });
    toggle_btn.set_widget_name("miao-toggle-btn");
    toggle_btn.add_css_class("miao-btn-ghost");
    toggle_btn.set_valign(Align::Center);
    let cb_tab = Rc::clone(on_cmd);
    toggle_btn.connect_clicked(move |_| cb_tab(UiCommand::ToggleView));
    row.append(&toggle_btn);

    let copy_btn = Button::with_label("复制 ^C");
    copy_btn.add_css_class("miao-btn-ghost");
    copy_btn.set_valign(Align::Center);
    let cb_copy = Rc::clone(on_cmd);
    copy_btn.connect_clicked(move |_| cb_copy(UiCommand::CopyFull));
    row.append(&copy_btn);

    // Clicking `粘贴 ↵` hides the draft bar immediately so compositor focus returns to
    // the previous target window, then re-checks target/clipboard after ~90ms before
    // emitting at most one Ctrl+V.
    if delivery_attempts == 0 {
        let paste_btn = Button::with_label("粘贴 ↵");
        paste_btn.add_css_class("miao-btn-primary");
        paste_btn.set_valign(Align::Center);
        let cb_paste = Rc::clone(on_cmd);
        paste_btn.connect_clicked(move |_| cb_paste(UiCommand::RequestDelayedPaste));
        row.append(&paste_btn);
    }

    let ttl_label = Label::new(Some(&format!("{remaining_ttl_secs}s")));
    ttl_label.set_widget_name("miao-ttl-label");
    ttl_label.add_css_class("miao-label-mono");
    ttl_label.set_valign(Align::Center);
    row.append(&ttl_label);

    let close_btn = Button::with_label("×");
    close_btn.add_css_class("miao-btn-icon");
    close_btn.set_valign(Align::Center);
    let cb_close = Rc::clone(on_cmd);
    close_btn.connect_clicked(move |_| cb_close(UiCommand::Discard));
    row.append(&close_btn);

    card.append(&row);
    (card, text_view)
}

fn update_expanded_draft_bar(
    root: &GtkBox,
    text: &str,
    showing_original: bool,
    remaining_ttl_secs: u64,
    updating_buffer: &Rc<Cell<bool>>,
) {
    if let Some(ttl) = find_widget_by_name(root.upcast_ref(), "miao-ttl-label")
        && let Ok(label) = ttl.downcast::<Label>()
    {
        label.set_text(&format!("{remaining_ttl_secs}s"));
    }
    if let Some(btn) = find_widget_by_name(root.upcast_ref(), "miao-toggle-btn")
        && let Ok(button) = btn.downcast::<Button>()
    {
        button.set_label(if showing_original {
            "整理版 Tab"
        } else {
            "原文 Tab"
        });
    }
    if let Some(tv) = find_widget_by_name(root.upcast_ref(), "miao-draft-textview")
        && let Ok(view) = tv.downcast::<TextView>()
    {
        let buf = view.buffer();
        let current = buf
            .text(&buf.start_iter(), &buf.end_iter(), false)
            .to_string();
        if current != text {
            updating_buffer.set(true);
            buf.set_text(text);
            updating_buffer.set(false);
        }
    }
}

fn find_widget_by_name(widget: &gtk4::Widget, target: &str) -> Option<gtk4::Widget> {
    if widget.widget_name() == target {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(found) = find_widget_by_name(&c, target) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}
