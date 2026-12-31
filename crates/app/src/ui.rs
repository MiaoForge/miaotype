//! Embedded GTK4 UI faithfully implementing the SVG visual spec:
//! - 4 non-focus-stealing floating capsules (recording / processing / dispatched / pending).
//! - Scheme B adaptive bottom-docked draft bar with editable `TextView`, amber risk
//!   comparison drawer, and keyboard-first bindings (`Ctrl+C`, `Tab`, `Esc`).
//! - Optional `layer-shell` feature (off by default on systems without `gtk4-layer-shell`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use gtk4::gdk::{Key, ModifierType, Texture};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider,
    EventControllerFocus, EventControllerKey, Image, Label, Orientation, PolicyType,
    PropagationPhase, ScrolledWindow, Spinner, TextBuffer, TextView, WrapMode,
};

use crate::runtime::{UiCommand, UiSink, UiSnapshot};
use crate::settings_ui::{SettingsBackend, SettingsWindow};

const WAVE_MIN_DB: f32 = -56.0;
const WAVE_MAX_DB: f32 = -18.0;
const WAVE_BAR_MIN_PX: i32 = 4;
const WAVE_BAR_MAX_PX: i32 = 20;
const WAVE_ENVELOPE: [f32; 5] = [0.62, 0.88, 1.0, 0.84, 0.58];

/// Map linear RMS energy (`0.0..=1.0`) onto a perceptual `[0.0, 1.0]` level using dB scaling.
///
/// Maps quiet noise floors (`~-56 dB`, `rms ≈ 0.0016`) to `0.0` and loud speech (`~-18 dB`,
/// `rms ≈ 0.126`) to `1.0` so low-sensitivity USB microphones show clear waveform dynamics.
pub fn rms_to_normalized_level(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db - WAVE_MIN_DB) / (WAVE_MAX_DB - WAVE_MIN_DB)).clamp(0.0, 1.0)
}

/// Compute 5 waveform bar heights in `[4, 20]` px from smoothed energy history and wave phase.
pub fn compute_wave_bar_heights(history: &[f32; 5], phase: f32) -> [i32; 5] {
    let mut heights = [WAVE_BAR_MIN_PX; 5];
    for (i, slot) in heights.iter_mut().enumerate() {
        let level = if history[i].is_finite() {
            history[i].clamp(0.0, 1.0)
        } else {
            0.0
        };
        let env = WAVE_ENVELOPE[i];
        let wave_amp = 0.04 + level * 0.14;
        let ripple = ((phase + i as f32 * 0.85).sin() * 0.5 + 0.5) * wave_amp;
        let combined = (level * env + ripple * env).clamp(0.0, 1.0);
        let h = WAVE_BAR_MIN_PX as f32 + combined * (WAVE_BAR_MAX_PX - WAVE_BAR_MIN_PX) as f32;
        *slot = (h.round() as i32).clamp(WAVE_BAR_MIN_PX, WAVE_BAR_MAX_PX);
    }
    heights
}

struct RecordingWidgets {
    dot: GtkBox,
    bars: [GtkBox; 5],
    timer: Label,
}

struct WaveAnimState {
    history: [f32; 5],
    smoothed: f32,
    phase: f32,
}

impl Default for WaveAnimState {
    fn default() -> Self {
        Self {
            history: [0.0; 5],
            smoothed: 0.0,
            phase: 0.0,
        }
    }
}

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
    box-shadow: none;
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

.miao-spinner-processing {
    color: #818CF8;
    min-width: 14px;
    min-height: 14px;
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
    box-shadow: none;
    min-width: 580px;
}

.miao-draft-card-stacked {
    min-width: 640px;
}

.miao-draft-card-risk {
    border-color: rgba(245, 158, 11, 0.30);
}

.miao-divider {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.12);
    min-width: 1px;
    min-height: 22px;
}

.miao-risk-strip {
    background-image: none;
    background-color: rgba(245, 158, 11, 0.08);
    border-bottom: 1px solid rgba(245, 158, 11, 0.18);
    border-top-left-radius: 14px;
    border-top-right-radius: 14px;
    padding: 9px 16px;
}

.miao-risk-accent {
    background-image: none;
    background-color: #F59E0B;
    border-radius: 2px;
    min-width: 3px;
    min-height: 15px;
}

.miao-risk-title {
    color: #FBBF24;
    font-size: 12.5px;
    font-weight: 600;
}

.miao-risk-text {
    color: rgba(253, 230, 138, 0.90);
    font-size: 12.5px;
    font-weight: 400;
}

button.miao-risk-tab-btn {
    background-image: none;
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 7px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FDE68A;
    font-size: 12px;
    font-weight: 500;
    padding: 3px 8px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-risk-tab-btn:hover {
    background-color: rgba(245, 158, 11, 0.14);
    border-color: rgba(245, 158, 11, 0.28);
}

.miao-draft-body {
    padding: 13px 16px 11px 16px;
}

.miao-draft-footer {
    border-top: 1px solid rgba(255, 255, 255, 0.08);
    background-color: rgba(255, 255, 255, 0.02);
    border-bottom-left-radius: 14px;
    border-bottom-right-radius: 14px;
    padding: 8px 14px 8px 16px;
}

.miao-mode-badge {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border-radius: 6px;
    color: #94A3B8;
    font-size: 11.5px;
    padding: 2px 7px;
}

.miao-draft-row {
    padding: 10px 14px;
}

.miao-draft-textview,
.miao-draft-textview text {
    background-image: none;
    background-color: transparent;
    color: #F8FAFC;
    font-size: 15px;
    caret-color: #A78BFA;
}

button.miao-btn-ghost {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #E2E8F0;
    font-size: 12.5px;
    padding: 4px 11px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-ghost:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.11);
}

button.miao-btn-amber {
    background-image: none;
    background-color: rgba(245, 158, 11, 0.14);
    border: 1px solid rgba(245, 158, 11, 0.34);
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FDE68A;
    font-size: 12.5px;
    padding: 4px 10px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-learn {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.16);
    border: 1px solid rgba(167, 139, 250, 0.42);
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #DDD6FE;
    font-size: 12px;
    font-weight: 500;
    padding: 4px 9px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-learn:hover {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.28);
}

button.miao-btn-primary {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border: none;
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FFFFFF;
    font-size: 12.5px;
    font-weight: 600;
    padding: 4px 12px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-icon {
    background-image: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #8B94A8;
    font-size: 14px;
    padding: 2px 6px;
    min-width: 24px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-btn-icon:hover {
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
            mode_label: None,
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
            suggested_alias: None,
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
            suggested_alias: None,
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
            suggested_alias: None,
            remaining_ttl_secs: 58,
            editing: false,
            delivery_attempts: 0,
        }),
        "draft-risk-long" => Some(UiSnapshot::ExpandedDraftBar {
            text: "这次发布前先确认三个地方：\n1. 把 staging 环境的 API 超时调到 50 秒，不要改 prod 的 15 秒配置；\n2. 在 crates/core/src/risk.rs 里保留小数单位检查，例如 3.5 秒 和 3.5 毫秒 必须分开识别，版本号 v2.5.0 继续按 Version 处理；\n3. 更新 README.md 和 docs/configuration.md 里的 Hyprland 0.57 Lua 示例，确保没有遗留旧路径。\n\n另外，明天灰度窗口到底是 15 分钟还是 50 分钟，先不定，等和后端对齐后再决定。".to_owned(),
            original_text: "呃这次发布前先确认三个地方：\n第一，把 staging 环境的 API 超时调到五十秒，别改 prod 的十五秒配置；\n第二，在 crates/core/src/risk.rs 里保留小数单位检查，比如三点五秒和三点五毫秒必须分开识别，版本号 v2.5.0 继续按 Version 处理；\n第三，更新 README.md 和 docs/configuration.md 里的 Hyprland 0.57 Lua 示例，确保没有遗留旧路径。\n另外，明天灰度窗口到底是十五分钟还是五十分钟，先不定，等和后端对齐后再决定。".to_owned(),
            showing_original: false,
            risk_summaries: vec![
                "疑似改动数值与单位：「15 秒」与「50 秒」".to_owned(),
                "疑似变更否定/约束词：「别改」→「不要改」".to_owned(),
                "检测到实体与数值配对需复核：「staging / prod」".to_owned(),
            ],
            pending_hint: None,
            suggested_alias: None,
            remaining_ttl_secs: 56,
            editing: false,
            delivery_attempts: 0,
        }),
        _ => None,
    }
}

/// Run a standalone read-only preview of the four-page "喵言设置" window (`--demo-ui settings*`).
pub fn run_settings_demo(
    backend: SettingsBackend,
    initial_page: &'static str,
    stop_flag: Arc<AtomicBool>,
) {
    let app = Application::builder()
        .application_id("io.github.miaoforge.miaotype.settings-demo")
        .build();
    let backend_cell = Rc::new(RefCell::new(Some(backend)));
    app.connect_activate(move |app| {
        if let Some(backend) = backend_cell.borrow_mut().take() {
            let sw = SettingsWindow::build(app, backend);
            sw.present_page(initial_page);
        }
        let app_quit = app.clone();
        let stop_check = Arc::clone(&stop_flag);
        glib::timeout_add_local(Duration::from_millis(200), move || {
            if stop_check.load(Ordering::Acquire) {
                app_quit.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    });
    let _ = app.run_with_args::<&str>(&[]);
}

/// Start the embedded GTK4 main loop, polling `rx` for snapshots and forwarding UI events.
#[allow(clippy::too_many_arguments)]
pub fn run_gtk_loop<F, T>(
    rx: mpsc::Receiver<UiSnapshot>,
    initial_snapshot: Option<UiSnapshot>,
    stop_flag: Arc<AtomicBool>,
    live_rms: Arc<AtomicU32>,
    open_settings_flag: Arc<AtomicBool>,
    settings_backend: Option<SettingsBackend>,
    on_command: F,
    on_tick: T,
) where
    F: Fn(UiCommand) + 'static,
    T: Fn() + 'static,
{
    let is_demo = initial_snapshot.is_some();
    let app = if is_demo {
        Application::builder()
            .application_id("io.github.miaoforge.miaotype.demo")
            .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
            .build()
    } else {
        Application::builder()
            .application_id("io.github.miaoforge.miaotype")
            .build()
    };

    let demo_recording = matches!(initial_snapshot, Some(UiSnapshot::CapsuleRecording { .. }));
    let rx_cell = Rc::new(RefCell::new(Some(rx)));
    let settings_cell = Rc::new(RefCell::new(settings_backend));
    let on_cmd: UiCommandHandler = Rc::new(on_command);
    let on_tick = Rc::new(on_tick);
    let initial = Rc::new(RefCell::new(initial_snapshot));

    app.connect_activate(move |app| {
        load_css();

        let settings_window = settings_cell
            .borrow_mut()
            .take()
            .map(|backend| Rc::new(SettingsWindow::build(app, backend)));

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
        let active_suggested_alias: Rc<RefCell<Option<(String, String)>>> =
            Rc::new(RefCell::new(None));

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
                if mods.contains(ModifierType::ALT_MASK) && matches!(key, Key::r | Key::R) {
                    cb(UiCommand::ToggleDraftVoiceEdit);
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
        let rec_widgets: Rc<RefCell<Option<RecordingWidgets>>> = Rc::new(RefCell::new(None));
        let wave_state = Rc::new(RefCell::new(WaveAnimState::default()));

        let apply_snapshot = {
            let capsule_window = capsule_window.clone();
            let capsule_root = capsule_root.clone();
            let draft_window = draft_window.clone();
            let draft_root = draft_root.clone();
            let active_buffer = Rc::clone(&active_buffer);
            let active_delivery_attempts = Rc::clone(&active_delivery_attempts);
            let active_suggested_alias = Rc::clone(&active_suggested_alias);
            let on_cmd = Rc::clone(&on_cmd);
            let updating_buffer = Rc::clone(&updating_buffer);
            let last_kind = Rc::clone(&last_kind);
            let rec_widgets = Rc::clone(&rec_widgets);
            let wave_state = Rc::clone(&wave_state);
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
                    &active_suggested_alias,
                    &rec_widgets,
                    &wave_state,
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
            let anim_kind = Rc::clone(&last_kind);
            let anim_widgets = Rc::clone(&rec_widgets);
            let anim_state = Rc::clone(&wave_state);
            let rms_atomic = Arc::clone(&live_rms);
            let settings_flag = Arc::clone(&open_settings_flag);
            let settings_win = settings_window.clone();
            glib::timeout_add_local(Duration::from_millis(50), move || {
                if settings_flag.swap(false, Ordering::AcqRel)
                    && let Some(sw) = settings_win.as_ref()
                {
                    // Opening settings must never disturb active capsules or draft bars.
                    sw.present();
                }

                let mut latest = None;
                while let Ok(snap) = rx.try_recv() {
                    latest = Some(snap);
                }
                if let Some(snap) = latest {
                    apply_poll(snap);
                }

                // In-place 20 FPS waveform + breathing dot update without rebuilding GTK widgets.
                if anim_kind.borrow().starts_with("recording")
                    && let Some(widgets) = anim_widgets.borrow().as_ref()
                {
                    let mut st = anim_state.borrow_mut();
                    let raw_rms = if demo_recording {
                        let synth = (st.phase * 1.3).sin().abs() * 0.035
                            + (st.phase * 2.9).cos().abs() * 0.015;
                        0.004 + synth
                    } else {
                        f32::from_bits(rms_atomic.load(Ordering::Acquire))
                    };
                    let target = rms_to_normalized_level(raw_rms);
                    let alpha = if target > st.smoothed { 0.55 } else { 0.25 };
                    st.smoothed += (target - st.smoothed) * alpha;
                    st.history.rotate_left(1);
                    st.history[4] = st.smoothed;
                    st.phase = (st.phase + 0.34) % std::f32::consts::TAU;

                    let heights = compute_wave_bar_heights(&st.history, st.phase);
                    for (bar, h) in widgets.bars.iter().zip(heights) {
                        bar.set_size_request(3, h);
                    }
                    let opacity = 0.55 + (st.phase.sin() * 0.5 + 0.5) * 0.45;
                    widgets.dot.set_opacity(opacity as f64);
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
    active_suggested_alias: &Rc<RefCell<Option<(String, String)>>>,
    rec_widgets: &Rc<RefCell<Option<RecordingWidgets>>>,
    wave_state: &Rc<RefCell<WaveAnimState>>,
) {
    match snapshot {
        UiSnapshot::Hidden => {
            *last_kind.borrow_mut() = "hidden".to_owned();
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_delivery_attempts.set(0);
            clear_box(capsule_root);
            clear_box(draft_root);
            capsule_window.set_visible(false);
            draft_window.set_visible(false);
        }
        UiSnapshot::CapsuleRecording {
            elapsed_secs,
            rms,
            mode_label,
        } => {
            let timer_text = format!("{:02}:{:02}", elapsed_secs / 60, elapsed_secs % 60);
            let kind_key = match mode_label.as_deref() {
                Some(label) => format!("recording:{label}"),
                None => "recording".to_owned(),
            };
            if last_kind.borrow().as_str() == kind_key
                && let Some(widgets) = rec_widgets.borrow().as_ref()
            {
                // Keep the capsule widget tree alive so 20 FPS waveform updates stay smooth.
                widgets.timer.set_text(&timer_text);
                return;
            }
            *last_kind.borrow_mut() = kind_key;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            let level = rms_to_normalized_level(rms);
            *wave_state.borrow_mut() = WaveAnimState {
                history: [level; 5],
                smoothed: level,
                phase: 0.0,
            };
            let (pill, widgets) =
                build_capsule_recording(&timer_text, level, mode_label.as_deref(), on_cmd);
            *rec_widgets.borrow_mut() = Some(widgets);
            capsule_root.append(&pill);
            capsule_window.present();
        }
        UiSnapshot::CapsuleProcessing => {
            if last_kind.borrow().as_str() == "processing" {
                // Do not rebuild processing capsule on 200ms ticks (preserves Spinner phase).
                return;
            }
            *last_kind.borrow_mut() = "processing".to_owned();
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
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
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_dispatched(remaining_ttl_secs, on_cmd));
            capsule_window.present();
        }
        UiSnapshot::CapsuleLearnSuggestion { from, to } => {
            *last_kind.borrow_mut() = "learn-suggestion".to_owned();
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_learn_suggestion(&from, &to, on_cmd));
            capsule_window.present();
        }
        UiSnapshot::CapsulePending {
            remaining_ttl_secs,
            risk_flagged,
        } => {
            *last_kind.borrow_mut() = "pending".to_owned();
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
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
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_delivery_attempts.set(0);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_notice(&text));
            capsule_window.present();
        }
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text: _,
            showing_original,
            risk_summaries,
            pending_hint,
            suggested_alias,
            remaining_ttl_secs,
            editing: _,
            delivery_attempts,
        } => {
            *rec_widgets.borrow_mut() = None;
            active_delivery_attempts.set(delivery_attempts);
            *active_suggested_alias.borrow_mut() = suggested_alias.clone();
            // Avoid rebuilding the TextView if already expanded so caret/selection stay intact.
            let already_expanded = last_kind.borrow().as_str() == "expanded";
            if !already_expanded {
                *last_kind.borrow_mut() = "expanded".to_owned();
                capsule_window.set_visible(false);
                clear_box(capsule_root);
                clear_box(draft_root);
                let (card, text_view) = build_expanded_draft_bar(
                    &text,
                    showing_original,
                    &risk_summaries,
                    pending_hint.as_deref(),
                    suggested_alias.as_ref(),
                    remaining_ttl_secs,
                    delivery_attempts,
                    on_cmd,
                    updating_buffer,
                    active_suggested_alias,
                );
                *active_buffer.borrow_mut() = Some(text_view.buffer());
                draft_root.append(&card);
                draft_window.present();
                text_view.grab_focus();
            } else {
                // Keep live text edits intact; only refresh TTL/learn chip/mode/text when toggled or externally changed.
                update_expanded_draft_bar(
                    draft_root,
                    &text,
                    showing_original,
                    suggested_alias.as_ref(),
                    remaining_ttl_secs,
                    updating_buffer,
                );
            }
        }
    }
}

fn build_capsule_recording(
    timer_text: &str,
    initial_level: f32,
    mode_label: Option<&str>,
    on_cmd: &UiCommandHandler,
) -> (GtkBox, RecordingWidgets) {
    let pill = GtkBox::new(Orientation::Horizontal, 10);
    pill.add_css_class("miao-capsule");
    pill.set_valign(Align::Center);

    let dot = GtkBox::new(Orientation::Horizontal, 0);
    dot.add_css_class("miao-dot-recording");
    dot.set_valign(Align::Center);
    pill.append(&dot);

    if let Some(label) = mode_label {
        let mode = Label::new(Some(label));
        mode.add_css_class("miao-label-primary");
        mode.set_valign(Align::Center);
        pill.append(&mode);
    }

    // Fixed-height wave container prevents capsule vertical jitter as bars animate.
    let wave = GtkBox::new(Orientation::Horizontal, 3);
    wave.set_valign(Align::Center);
    wave.set_size_request(-1, 22);
    let heights = compute_wave_bar_heights(&[initial_level; 5], 0.0);
    let bars: [GtkBox; 5] = std::array::from_fn(|i| {
        let bar = GtkBox::new(Orientation::Vertical, 0);
        bar.add_css_class("miao-wave-bar");
        bar.set_valign(Align::Center);
        bar.set_size_request(3, heights[i]);
        wave.append(&bar);
        bar
    });
    pill.append(&wave);

    let timer = Label::new(Some(timer_text));
    timer.add_css_class("miao-label-mono");
    timer.set_valign(Align::Center);
    pill.append(&timer);

    let cancel_btn = Button::with_label("×");
    cancel_btn.add_css_class("miao-btn-icon");
    cancel_btn.set_tooltip_text(Some("取消"));
    cancel_btn.set_valign(Align::Center);
    cancel_btn.set_focusable(false);
    let cb = Rc::clone(on_cmd);
    cancel_btn.connect_clicked(move |_| cb(UiCommand::Cancel));
    pill.append(&cancel_btn);

    (pill, RecordingWidgets { dot, bars, timer })
}

fn build_capsule_processing(on_cmd: &UiCommandHandler) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 10);
    pill.add_css_class("miao-capsule");
    pill.set_valign(Align::Center);

    let spinner = Spinner::new();
    spinner.add_css_class("miao-spinner-processing");
    spinner.set_size_request(14, 14);
    spinner.set_valign(Align::Center);
    spinner.set_spinning(true);
    pill.append(&spinner);

    let title = Label::new(Some("整理中"));
    title.add_css_class("miao-label-primary");
    title.set_valign(Align::Center);
    pill.append(&title);

    let cancel_btn = Button::with_label("×");
    cancel_btn.add_css_class("miao-btn-icon");
    cancel_btn.set_tooltip_text(Some("取消"));
    cancel_btn.set_valign(Align::Center);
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

fn build_capsule_learn_suggestion(from: &str, to: &str, on_cmd: &UiCommandHandler) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 8);
    pill.add_css_class("miao-capsule");
    pill.add_css_class("miao-capsule-pending");
    pill.set_valign(Align::Center);

    let learn_btn = Button::with_label(&format!("+ 记词 {from}→{to}"));
    learn_btn.add_css_class("miao-btn-learn");
    learn_btn.set_tooltip_text(Some("记住该词修正并立即生效"));
    learn_btn.set_valign(Align::Center);
    learn_btn.set_focusable(false);
    let from_owned = from.to_owned();
    let to_owned = to.to_owned();
    let cb_learn = Rc::clone(on_cmd);
    learn_btn.connect_clicked(move |_| {
        cb_learn(UiCommand::LearnAlias {
            from: from_owned.clone(),
            to: to_owned.clone(),
        });
    });
    pill.append(&learn_btn);

    let close_btn = Button::with_label("×");
    close_btn.add_css_class("miao-btn-icon");
    close_btn.set_tooltip_text(Some("忽略"));
    close_btn.set_valign(Align::Center);
    close_btn.set_focusable(false);
    let cb_close = Rc::clone(on_cmd);
    close_btn.connect_clicked(move |_| cb_close(UiCommand::DismissLearnSuggestion));
    pill.append(&close_btn);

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

/// Format the risk drawer's primary reason line (at most two items inline, summary count beyond).
pub fn format_risk_drawer_reasons(risk_summaries: &[String]) -> String {
    if risk_summaries.len() <= 2 {
        risk_summaries.join("；")
    } else {
        format!(
            "{} 等 {} 项风险",
            risk_summaries[..2].join("；"),
            risk_summaries.len()
        )
    }
}

/// Decide whether the expanded draft bar uses the stacked full-width card layout.
///
/// Only clean single-line sentences up to 38 characters stay in the compact horizontal
/// bar; anything with risk hints, newlines, or longer text switches to the stacked card.
pub fn is_stacked_draft_layout(text: &str, risk_summaries: &[String]) -> bool {
    !risk_summaries.is_empty() || text.contains('\n') || text.chars().count() > 38
}

/// Format the clickable Tab-toggle hint in the top risk strip.
pub fn format_risk_tab_hint(showing_original: bool) -> &'static str {
    if showing_original {
        "返回整理 ⇥"
    } else {
        "对照原文 ⇥"
    }
}

#[allow(clippy::too_many_arguments)]
fn append_draft_action_controls(
    container: &GtkBox,
    showing_original: bool,
    suggested_alias: Option<&(String, String)>,
    remaining_ttl_secs: u64,
    delivery_attempts: u8,
    on_cmd: &UiCommandHandler,
    active_suggested_alias: &Rc<RefCell<Option<(String, String)>>>,
) {
    let learn_btn = Button::with_label("");
    learn_btn.set_widget_name("miao-learn-btn");
    learn_btn.add_css_class("miao-btn-learn");
    learn_btn.set_tooltip_text(Some("记住该词修正并立即生效"));
    learn_btn.set_valign(Align::Center);
    if let Some((from, to)) = suggested_alias {
        learn_btn.set_label(&format!("+ 记词 {from}→{to}"));
        learn_btn.set_visible(true);
    } else {
        learn_btn.set_visible(false);
    }
    {
        let cb_learn = Rc::clone(on_cmd);
        let alias_ref = Rc::clone(active_suggested_alias);
        learn_btn.connect_clicked(move |_| {
            if let Some((from, to)) = alias_ref.borrow().clone() {
                cb_learn(UiCommand::LearnAlias { from, to });
            }
        });
    }
    container.append(&learn_btn);

    let voice_edit_btn = Button::with_label("追说");
    voice_edit_btn.add_css_class("miao-btn-ghost");
    voice_edit_btn.set_tooltip_text(Some("追说一句修改草稿 (Alt+R)"));
    voice_edit_btn.set_valign(Align::Center);
    let cb_voice_edit = Rc::clone(on_cmd);
    voice_edit_btn.connect_clicked(move |_| cb_voice_edit(UiCommand::ToggleDraftVoiceEdit));
    container.append(&voice_edit_btn);

    let toggle_btn = Button::with_label(if showing_original { "整理" } else { "原文" });
    toggle_btn.set_widget_name("miao-toggle-btn");
    toggle_btn.add_css_class("miao-btn-ghost");
    toggle_btn.set_tooltip_text(Some("切换原文 / 整理版 (Tab)"));
    toggle_btn.set_valign(Align::Center);
    let cb_tab = Rc::clone(on_cmd);
    toggle_btn.connect_clicked(move |_| cb_tab(UiCommand::ToggleView));
    container.append(&toggle_btn);

    let copy_btn = Button::with_label("复制");
    copy_btn.add_css_class("miao-btn-ghost");
    copy_btn.set_tooltip_text(Some("复制全文或选区 (Ctrl+C)"));
    copy_btn.set_valign(Align::Center);
    let cb_copy = Rc::clone(on_cmd);
    copy_btn.connect_clicked(move |_| cb_copy(UiCommand::CopyFull));
    container.append(&copy_btn);

    // Clicking `粘贴 ↵` hides the draft bar immediately so compositor focus returns to
    // the previous target window, then re-checks target/clipboard after ~90ms before
    // emitting at most one Ctrl+V.
    if delivery_attempts == 0 {
        let paste_btn = Button::with_label("粘贴 ↵");
        paste_btn.add_css_class("miao-btn-primary");
        paste_btn.set_tooltip_text(Some("粘贴到目标窗口 (Enter)"));
        paste_btn.set_valign(Align::Center);
        let cb_paste = Rc::clone(on_cmd);
        paste_btn.connect_clicked(move |_| cb_paste(UiCommand::RequestDelayedPaste));
        container.append(&paste_btn);
    }

    let ttl_label = Label::new(Some(&format!("{remaining_ttl_secs}s")));
    ttl_label.set_widget_name("miao-ttl-label");
    ttl_label.add_css_class("miao-label-mono");
    ttl_label.set_valign(Align::Center);
    ttl_label.set_visible(remaining_ttl_secs <= 15);
    container.append(&ttl_label);

    let close_btn = Button::with_label("×");
    close_btn.add_css_class("miao-btn-icon");
    close_btn.set_tooltip_text(Some("丢弃草稿 (Esc)"));
    close_btn.set_valign(Align::Center);
    let cb_close = Rc::clone(on_cmd);
    close_btn.connect_clicked(move |_| cb_close(UiCommand::Discard));
    container.append(&close_btn);
}

#[allow(clippy::too_many_arguments)]
fn build_expanded_draft_bar(
    text: &str,
    showing_original: bool,
    risk_summaries: &[String],
    pending_hint: Option<&str>,
    suggested_alias: Option<&(String, String)>,
    remaining_ttl_secs: u64,
    delivery_attempts: u8,
    on_cmd: &UiCommandHandler,
    updating_buffer: &Rc<Cell<bool>>,
    active_suggested_alias: &Rc<RefCell<Option<(String, String)>>>,
) -> (GtkBox, TextView) {
    let stacked = is_stacked_draft_layout(text, risk_summaries);
    let card = GtkBox::new(Orientation::Vertical, 0);
    card.add_css_class("miao-draft-card");
    if stacked {
        card.add_css_class("miao-draft-card-stacked");
    }
    if !risk_summaries.is_empty() {
        card.add_css_class("miao-draft-card-risk");
    }

    // Editable plain-text TextView shared by both layouts.
    let text_view = TextView::new();
    text_view.set_widget_name("miao-draft-textview");
    text_view.add_css_class("miao-draft-textview");
    text_view.set_wrap_mode(WrapMode::WordChar);
    text_view.set_accepts_tab(false);
    text_view.set_hexpand(true);
    text_view.set_valign(if stacked { Align::Fill } else { Align::Center });
    text_view.set_top_margin(2);
    text_view.set_bottom_margin(2);
    if stacked {
        text_view.set_pixels_above_lines(2);
        text_view.set_pixels_below_lines(4);
        text_view.set_pixels_inside_wrap(3);
    }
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

    if stacked {
        // Slim top risk strip (replaces heavy brown block + redundant truncated original line).
        if !risk_summaries.is_empty() {
            let strip = GtkBox::new(Orientation::Horizontal, 10);
            strip.add_css_class("miao-risk-strip");
            strip.set_halign(Align::Fill);
            strip.set_valign(Align::Center);

            let accent = GtkBox::new(Orientation::Vertical, 0);
            accent.add_css_class("miao-risk-accent");
            accent.set_valign(Align::Center);
            strip.append(&accent);

            let title = Label::new(Some("⚠ 核对"));
            title.add_css_class("miao-risk-title");
            title.set_valign(Align::Center);
            strip.append(&title);

            let full_reasons = risk_summaries.join("；");
            let reason_text = format_risk_drawer_reasons(risk_summaries);
            let risk_label = Label::new(Some(&reason_text));
            risk_label.add_css_class("miao-risk-text");
            risk_label.set_hexpand(true);
            risk_label.set_halign(Align::Fill);
            risk_label.set_valign(Align::Center);
            risk_label.set_xalign(0.0);
            risk_label.set_wrap(true);
            risk_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            risk_label.set_max_width_chars(50);
            risk_label.set_lines(2);
            risk_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            risk_label.set_tooltip_text(Some(&full_reasons));
            strip.append(&risk_label);

            let risk_tab_btn = Button::with_label(format_risk_tab_hint(showing_original));
            risk_tab_btn.set_widget_name("miao-risk-tab-btn");
            risk_tab_btn.add_css_class("miao-risk-tab-btn");
            risk_tab_btn.set_valign(Align::Center);
            risk_tab_btn.set_tooltip_text(Some("切换对照原文与整理版 (Tab)"));
            let cb_risk_tab = Rc::clone(on_cmd);
            risk_tab_btn.connect_clicked(move |_| cb_risk_tab(UiCommand::ToggleView));
            strip.append(&risk_tab_btn);

            card.append(&strip);
        }

        // Full-width editable body spanning the entire card.
        let body = GtkBox::new(Orientation::Vertical, 0);
        body.add_css_class("miao-draft-body");
        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .propagate_natural_width(false)
            .propagate_natural_height(true)
            .min_content_width(608)
            .min_content_height(30)
            .max_content_height(184)
            .hexpand(true)
            .child(&text_view)
            .build();
        body.append(&scroller);
        card.append(&body);

        // Refined bottom action footer.
        let footer = GtkBox::new(Orientation::Horizontal, 8);
        footer.add_css_class("miao-draft-footer");
        footer.set_valign(Align::Center);

        let info_group = GtkBox::new(Orientation::Horizontal, 8);
        info_group.set_hexpand(true);
        info_group.set_halign(Align::Start);
        info_group.set_valign(Align::Center);

        if let Some(icon) = load_symbolic_icon() {
            icon.set_pixel_size(18);
            info_group.append(&icon);
        } else {
            let fallback = Label::new(Some("◈"));
            fallback.add_css_class("miao-shield-pending");
            fallback.set_valign(Align::Center);
            info_group.append(&fallback);
        }

        let mode_badge = Label::new(Some(if showing_original {
            "说话原文"
        } else {
            "整理版"
        }));
        mode_badge.set_widget_name("miao-view-mode-label");
        mode_badge.add_css_class("miao-mode-badge");
        mode_badge.set_valign(Align::Center);
        info_group.append(&mode_badge);

        if let Some(hint) = pending_hint {
            let hint_label = Label::new(Some(hint));
            hint_label.add_css_class("miao-hint-muted");
            hint_label.set_valign(Align::Center);
            info_group.append(&hint_label);
        }

        let actions = GtkBox::new(Orientation::Horizontal, 7);
        actions.set_halign(Align::End);
        actions.set_valign(Align::Center);
        append_draft_action_controls(
            &actions,
            showing_original,
            suggested_alias,
            remaining_ttl_secs,
            delivery_attempts,
            on_cmd,
            active_suggested_alias,
        );

        footer.append(&info_group);
        footer.append(&actions);
        card.append(&footer);
    } else {
        // Compact single-line Spotlight bar for clean short sentences.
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

        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .propagate_natural_width(false)
            .propagate_natural_height(true)
            .min_content_width(320)
            .min_content_height(26)
            .max_content_height(144)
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

        append_draft_action_controls(
            &row,
            showing_original,
            suggested_alias,
            remaining_ttl_secs,
            delivery_attempts,
            on_cmd,
            active_suggested_alias,
        );

        card.append(&row);
    }

    (card, text_view)
}

fn update_expanded_draft_bar(
    root: &GtkBox,
    text: &str,
    showing_original: bool,
    suggested_alias: Option<&(String, String)>,
    remaining_ttl_secs: u64,
    updating_buffer: &Rc<Cell<bool>>,
) {
    if let Some(tab_btn) = find_widget_by_name(root.upcast_ref(), "miao-risk-tab-btn")
        && let Ok(button) = tab_btn.downcast::<Button>()
    {
        button.set_label(format_risk_tab_hint(showing_original));
    }
    if let Some(mode) = find_widget_by_name(root.upcast_ref(), "miao-view-mode-label")
        && let Ok(label) = mode.downcast::<Label>()
    {
        label.set_text(if showing_original {
            "说话原文"
        } else {
            "整理版"
        });
    }
    if let Some(ttl) = find_widget_by_name(root.upcast_ref(), "miao-ttl-label")
        && let Ok(label) = ttl.downcast::<Label>()
    {
        label.set_text(&format!("{remaining_ttl_secs}s"));
        label.set_visible(remaining_ttl_secs <= 15);
    }
    if let Some(learn) = find_widget_by_name(root.upcast_ref(), "miao-learn-btn")
        && let Ok(button) = learn.downcast::<Button>()
    {
        if let Some((from, to)) = suggested_alias {
            button.set_label(&format!("+ 记词 {from}→{to}"));
            button.set_visible(true);
        } else {
            button.set_visible(false);
        }
    }
    if let Some(btn) = find_widget_by_name(root.upcast_ref(), "miao-toggle-btn")
        && let Ok(button) = btn.downcast::<Button>()
    {
        button.set_label(if showing_original { "整理" } else { "原文" });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_mapping_separates_quiet_usb_mic_speech_levels() {
        assert_eq!(rms_to_normalized_level(0.0), 0.0);
        assert_eq!(rms_to_normalized_level(0.001), 0.0);
        assert_eq!(rms_to_normalized_level(-0.5), 0.0);
        assert_eq!(rms_to_normalized_level(f32::NAN), 0.0);
        assert_eq!(rms_to_normalized_level(1.0), 1.0);

        let l_quiet = rms_to_normalized_level(0.006);
        let l_normal = rms_to_normalized_level(0.02);
        let l_loud = rms_to_normalized_level(0.05);
        assert!(
            l_quiet > 0.2,
            "quiet speech should lift above floor: {l_quiet}"
        );
        assert!(
            l_normal > l_quiet + 0.15,
            "normal > quiet: {l_normal} vs {l_quiet}"
        );
        assert!(
            l_loud > l_normal + 0.15,
            "loud > normal: {l_loud} vs {l_normal}"
        );
    }

    #[test]
    fn wave_bar_heights_are_monotonic_and_clamped_to_4_20_px() {
        let silent = compute_wave_bar_heights(&[0.0; 5], 0.0);
        assert!(silent.iter().all(|&h| (4..=6).contains(&h)));

        let h_quiet = compute_wave_bar_heights(&[rms_to_normalized_level(0.006); 5], 0.0);
        let h_normal = compute_wave_bar_heights(&[rms_to_normalized_level(0.02); 5], 0.0);
        let h_loud = compute_wave_bar_heights(&[rms_to_normalized_level(0.05); 5], 0.0);
        assert!(
            h_normal[2] > h_quiet[2],
            "center bar must rise: {h_quiet:?} -> {h_normal:?}"
        );
        assert!(
            h_loud[2] > h_normal[2],
            "center bar must rise: {h_normal:?} -> {h_loud:?}"
        );

        for extreme in [0.0, 1.0, 2.5, -1.0, f32::NAN] {
            let heights = compute_wave_bar_heights(&[extreme; 5], 1.2);
            assert!(
                heights.iter().all(|&h| (4..=20).contains(&h)),
                "heights out of [4, 20] for {extreme}: {heights:?}"
            );
        }
    }

    #[test]
    fn format_risk_drawer_reasons_joins_up_to_two_and_summarizes_more() {
        assert_eq!(format_risk_drawer_reasons(&[]), "");
        assert_eq!(format_risk_drawer_reasons(&["风险 A".to_owned()]), "风险 A");
        assert_eq!(
            format_risk_drawer_reasons(&["风险 A".to_owned(), "风险 B".to_owned()]),
            "风险 A；风险 B"
        );
        assert_eq!(
            format_risk_drawer_reasons(&[
                "风险 A".to_owned(),
                "风险 B".to_owned(),
                "风险 C".to_owned(),
            ]),
            "风险 A；风险 B 等 3 项风险"
        );
        assert_eq!(
            format_risk_drawer_reasons(&[
                "风险 A".to_owned(),
                "风险 B".to_owned(),
                "风险 C".to_owned(),
                "风险 D".to_owned(),
            ]),
            "风险 A；风险 B 等 4 项风险"
        );
    }

    #[test]
    fn stacked_draft_layout_and_risk_tab_hint_behave_as_specified() {
        // Short clean single line stays compact.
        assert!(!is_stacked_draft_layout(
            "今天先把接口超时改到 50 秒。",
            &[]
        ));
        let exactly_38 = "a".repeat(38);
        assert!(!is_stacked_draft_layout(&exactly_38, &[]));

        // Over 38 chars, newline, or any risk summary switches to stacked full-width card.
        let chars_39 = "a".repeat(39);
        assert!(is_stacked_draft_layout(&chars_39, &[]));
        assert!(is_stacked_draft_layout("第一行\n第二行", &[]));
        assert!(is_stacked_draft_layout("短句", &["需复核".to_owned()]));

        assert_eq!(format_risk_tab_hint(false), "对照原文 ⇥");
        assert_eq!(format_risk_tab_hint(true), "返回整理 ⇥");

        let Some(UiSnapshot::ExpandedDraftBar {
            text,
            risk_summaries,
            ..
        }) = demo_snapshot("draft-risk-long")
        else {
            panic!("draft-risk-long demo snapshot missing");
        };
        assert!(is_stacked_draft_layout(&text, &risk_summaries));
        assert!(risk_summaries.len() >= 3);
    }
}
