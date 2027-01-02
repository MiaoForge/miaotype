//! Minimal floating GTK4 UI for MiaoType (status capsules + expanded draft bar).

mod capsule;
mod css;
mod draft_bar;
mod overlay;

pub use capsule::{compute_wave_bar_heights, rms_to_normalized_level};
pub use draft_bar::{
    clamp_cursor_selection_offsets, format_risk_drawer_reasons, format_risk_tab_hint,
    is_stacked_draft_layout,
};

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use gtk4::gdk::{Key, ModifierType};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, EventControllerKey, Orientation,
    PropagationPhase, TextBuffer,
};

use crate::runtime::{DraftCapabilities, UiCommand, UiSink, UiSnapshot};
use crate::settings_ui::{SettingsBackend, SettingsWindow};

use capsule::{
    RecordingWidgets, WaveAnimState, build_capsule_dispatched, build_capsule_learn_suggestion,
    build_capsule_notice, build_capsule_pending, build_capsule_processing, build_capsule_recording,
};
use css::load_css;
use draft_bar::{build_expanded_draft_bar, update_expanded_draft_bar};

/// Thread-safe [`UiSink`] forwarding sequenced snapshots into a channel polled by the GTK main loop.
pub struct ChannelUiSink {
    tx: mpsc::Sender<(u64, UiSnapshot)>,
}

impl ChannelUiSink {
    pub fn pair() -> (Self, mpsc::Receiver<(u64, UiSnapshot)>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx }, rx)
    }
}

impl UiSink for ChannelUiSink {
    fn send(&self, snapshot: UiSnapshot) {
        let _ = self.tx.send((0, snapshot));
    }

    fn send_sequenced(&self, seq: u64, snapshot: UiSnapshot) {
        let _ = self.tx.send((seq, snapshot));
    }
}

/// Filter a batch of incoming `(seq, UiSnapshot)` updates, returning only the newest
/// snapshot strictly advancing `last_seq` (unsequenced `seq == 0` entries always pass).
fn select_latest_sequenced(
    last_seq: &mut u64,
    incoming: impl IntoIterator<Item = (u64, UiSnapshot)>,
) -> Option<UiSnapshot> {
    let mut latest = None;
    for (seq, snap) in incoming {
        if seq == 0 {
            latest = Some(snap);
        } else if seq > *last_seq {
            *last_seq = seq;
            latest = Some(snap);
        }
    }
    latest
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
            draft_revision: 1,
            text: "检查 Vivado 的 timing report。"
                .to_owned(),
            original_text:
                "嗯检查 vivado 的 timing report"
                    .to_owned(),
            showing_original: false,
            risk_summaries: Vec::new(),
            pending_hint: None,
            polish_status: Some(miaotype_core::PolishStatus::Polished),
            suggested_alias: None,
            disambiguations: Vec::new(),
            repolish_busy: false,
            can_undo_repolish: false,
            repolish_remote_warning: false,
            remaining_ttl_secs: 54,
            editing: false,
            delivery_attempts: 0,
            capabilities: DraftCapabilities::default(),
        }),
        "draft-multiline" => Some(UiSnapshot::ExpandedDraftBar {
            draft_revision: 1,
            text: "请帮我重构 crates/core/src/risk.rs 中的小数与单位识别逻辑：\n1. 对无 v 前缀的单小数点数字优先检查单位绑定（如 3.5 秒 / 3.5ms）；\n2. 保持 v2.5.0 等多段版本号为 Version 类型；\n3. 补充对应的千倍单位错改回归测试并确保 clippy 零警告；\n4. 暂不修改公共 Config 结构。\n5. 完成后不要自行 commit。".to_owned(),
            original_text: "原始长文口述示例".to_owned(),
            showing_original: false,
            risk_summaries: Vec::new(),
            pending_hint: None,
            polish_status: Some(miaotype_core::PolishStatus::Polished),
            suggested_alias: None,
            disambiguations: Vec::new(),
            repolish_busy: false,
            can_undo_repolish: false,
            repolish_remote_warning: false,
            remaining_ttl_secs: 52,
            editing: false,
            delivery_attempts: 0,
            capabilities: DraftCapabilities::default(),
        }),
        "draft-risk" => Some(UiSnapshot::ExpandedDraftBar {
            draft_revision: 1,
            text: "仅将 staging 的超时改为 50 秒，不要修改 prod。".to_owned(),
            original_text: "先把超时改成十五秒，呃不，五十秒，只改 staging，别碰 prod".to_owned(),
            showing_original: false,
            risk_summaries: vec!["疑似删除数值与单位：「十五秒」".to_owned()],
            pending_hint: None,
            polish_status: Some(miaotype_core::PolishStatus::Polished),
            suggested_alias: None,
            disambiguations: Vec::new(),
            repolish_busy: false,
            can_undo_repolish: false,
            repolish_remote_warning: false,
            remaining_ttl_secs: 58,
            editing: false,
            delivery_attempts: 0,
            capabilities: DraftCapabilities::default(),
        }),
        "draft-risk-long" => Some(UiSnapshot::ExpandedDraftBar {
            draft_revision: 1,
            text: "这次发布前先确认三个地方：\n1. 把 staging 环境的 API 超时调到 50 秒，不要改 prod 的 15 秒配置；\n2. 在 crates/core/src/risk.rs 里保留小数单位检查，例如 3.5 秒 和 3.5 毫秒 必须分开识别，版本号 v2.5.0 继续按 Version 处理；\n3. 更新 README.md 和 docs/configuration.md 里的 Hyprland 0.57 Lua 示例，确保没有遗留旧路径。\n\n另外，明天灰度窗口到底是 15 分钟还是 50 分钟，先不定，等和后端对齐后再决定。".to_owned(),
            original_text: "呃这次发布前先确认三个地方：\n第一，把 staging 环境的 API 超时调到五十秒，别改 prod 的十五秒配置；\n第二，在 crates/core/src/risk.rs 里保留小数单位检查，比如三点五秒和三点五毫秒必须分开识别，版本号 v2.5.0 继续按 Version 处理；\n第三，更新 README.md 和 docs/configuration.md 里的 Hyprland 0.57 Lua 示例，确保没有遗留旧路径。\n另外，明天灰度窗口到底是十五分钟还是五十分钟，先不定，等和后端对齐后再决定。".to_owned(),
            showing_original: false,
            risk_summaries: vec![
                "疑似改动数值与单位：「15 秒」与「50 秒」".to_owned(),
                "疑似变更否定/约束词：「别改」→「不要改」".to_owned(),
                "检测到实体与数值配对需复核：「staging / prod」".to_owned(),
            ],
            pending_hint: None,
            polish_status: Some(miaotype_core::PolishStatus::Polished),
            suggested_alias: None,
            disambiguations: Vec::new(),
            repolish_busy: false,
            can_undo_repolish: false,
            repolish_remote_warning: false,
            remaining_ttl_secs: 56,
            editing: false,
            delivery_attempts: 0,
            capabilities: DraftCapabilities::default(),
        }),
        "recording-voice-edit" => Some(UiSnapshot::CapsuleRecording {
            elapsed_secs: 4,
            rms: 0.48,
            mode_label: Some("追说修改".to_owned()),
        }),
        "draft-pending-hint" => Some(UiSnapshot::ExpandedDraftBar {
            draft_revision: 1,
            text: "好的，明天下午三点同步。".to_owned(),
            original_text: "嗯好的明天下午三点同步".to_owned(),
            showing_original: false,
            risk_summaries: Vec::new(),
            pending_hint: Some("锁屏监听不可用 · 请手动复制".to_owned()),
            polish_status: Some(miaotype_core::PolishStatus::Disabled),
            suggested_alias: None,
            disambiguations: Vec::new(),
            repolish_busy: false,
            can_undo_repolish: false,
            repolish_remote_warning: false,
            remaining_ttl_secs: 55,
            editing: false,
            delivery_attempts: 0,
            capabilities: DraftCapabilities {
                can_paste: false,
                paste_blocked_reason: Some("锁屏监听不可用 · 请手动复制".to_owned()),
                ..DraftCapabilities::default()
            },
        }),
        "learn-suggestion" => Some(UiSnapshot::CapsuleLearnSuggestion {
            from: "昆山".to_owned(),
            to: "Qwen3".to_owned(),
        }),
        "notice-error" => Some(UiSnapshot::CapsuleNotice {
            text: "无法读取当前选区，未触发离线快问".to_owned(),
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
    rx: mpsc::Receiver<(u64, UiSnapshot)>,
    initial_snapshot: Option<UiSnapshot>,
    stop_flag: Arc<AtomicBool>,
    live_rms: Arc<AtomicU32>,
    open_settings_flag: Arc<AtomicBool>,
    settings_backend: Option<SettingsBackend>,
    settings_client: Option<crate::settings_client::SettingsClient>,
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
    let settings_client = RefCell::new(settings_client);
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
        let active_can_paste = Rc::new(Cell::new(false));
        let active_suggested_alias: Rc<RefCell<Option<(String, String)>>> =
            Rc::new(RefCell::new(None));
        let active_draft_revision = Rc::new(Cell::new(0u64));

        // Window-level Capture key controller so shortcuts work whether focus is in the
        // TextView or on any button inside `MiaoType Draft`.
        let composing = Rc::new(Cell::new(false));
        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(PropagationPhase::Capture);
        {
            let cb = Rc::clone(&on_cmd);
            let buf_ref = Rc::clone(&active_buffer);
            let can_paste_ref = Rc::clone(&active_can_paste);
            let preedit = Rc::clone(&composing);
            key_ctrl.connect_key_pressed(move |_, key, _, mods| {
                // Let the IM context handle candidate selection, confirmation and cancellation.
                if preedit.get() {
                    return glib::Propagation::Proceed;
                }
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
                    if can_paste_ref.get() {
                        cb(UiCommand::RequestDelayedPaste);
                    } else {
                        // When quick-paste is disabled/unavailable, Enter stays explicit and safe:
                        // trigger CopyFull (matching the promoted primary `复制` button) instead of
                        // hiding the draft bar and getting rejected.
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
                if mods.contains(ModifierType::ALT_MASK) && matches!(key, Key::z | Key::Z) {
                    cb(UiCommand::UndoDraftVoiceEdit);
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
        let draft_layout_meta: DraftLayoutMeta = Rc::new(RefCell::new(None));
        let rec_widgets: Rc<RefCell<Option<RecordingWidgets>>> = Rc::new(RefCell::new(None));
        let wave_state = Rc::new(RefCell::new(WaveAnimState::default()));

        let apply_snapshot = {
            let capsule_window = capsule_window.clone();
            let capsule_root = capsule_root.clone();
            let draft_window = draft_window.clone();
            let draft_root = draft_root.clone();
            let active_buffer = Rc::clone(&active_buffer);
            let active_can_paste = Rc::clone(&active_can_paste);
            let active_suggested_alias = Rc::clone(&active_suggested_alias);
            let active_draft_revision = Rc::clone(&active_draft_revision);
            let on_cmd = Rc::clone(&on_cmd);
            let updating_buffer = Rc::clone(&updating_buffer);
            let last_kind = Rc::clone(&last_kind);
            let draft_layout_meta = Rc::clone(&draft_layout_meta);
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
                    &draft_layout_meta,
                    &active_buffer,
                    &active_can_paste,
                    &active_suggested_alias,
                    &active_draft_revision,
                    &rec_widgets,
                    &wave_state,
                    &composing,
                );
            })
        };

        let mut editor_host = overlay::EditorHost::default();
        if let Some(snap) = initial.borrow_mut().take() {
            apply_snapshot(editor_host.route(1, snap, true));
        } else {
            capsule_window.set_visible(false);
            draft_window.set_visible(false);
        }

        if let Some(rx) = rx_cell.borrow_mut().take() {
            let apply_poll = Rc::clone(&apply_snapshot);
            let route_cmd = on_cmd.clone();
            let anim_kind = Rc::clone(&last_kind);
            let anim_widgets = Rc::clone(&rec_widgets);
            let anim_state = Rc::clone(&wave_state);
            let rms_atomic = Arc::clone(&live_rms);
            let settings_flag = Arc::clone(&open_settings_flag);
            let settings_win = settings_window.clone();
            let mut external = settings_client.borrow_mut().take();
            let last_seq = Cell::new(0u64);
            let poll_source = glib::timeout_add_local(Duration::from_millis(50), move || {
                let requested = settings_flag.swap(false, Ordering::AcqRel);
                if external
                    .as_mut()
                    .map_or(requested, |client| client.poll(requested))
                    && let Some(sw) = settings_win.as_ref()
                {
                    // Opening settings must never disturb active capsules or draft bars.
                    sw.present();
                }

                let mut seq = last_seq.get();
                let mut latest = None;
                for item in rx.try_iter() {
                    if let Some(snap) = select_latest_sequenced(&mut seq, [item]) {
                        // Route every boundary, even when hide and show arrive in one GTK tick.
                        latest = Some(editor_host.route(seq, snap, is_demo));
                    }
                }
                last_seq.set(seq);
                if let Some(snap) = editor_host.pump(&route_cmd).or(latest) {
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
            // Explicitly release private child pipes and settings processes before
            // the main context stops dispatching timers.
            let source = Cell::new(Some(poll_source));
            app.connect_shutdown(move |_| {
                if let Some(id) = source.take() {
                    id.remove();
                }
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

#[cfg(feature = "layer-shell")]
fn configure_layer_shell(window: &ApplicationWindow, interactive: bool) {
    use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
    if !gtk4_layer_shell::is_supported() {
        return;
    }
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

type DraftLayoutMeta = Rc<
    RefCell<
        Option<(
            bool,
            Vec<String>,
            Vec<miaotype_core::DisambiguationOption>,
            bool,
            bool,
            bool,
        )>,
    >,
>;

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
    draft_layout_meta: &DraftLayoutMeta,
    active_buffer: &Rc<RefCell<Option<TextBuffer>>>,
    active_can_paste: &Rc<Cell<bool>>,
    active_suggested_alias: &Rc<RefCell<Option<(String, String)>>>,
    active_draft_revision: &Rc<Cell<u64>>,
    rec_widgets: &Rc<RefCell<Option<RecordingWidgets>>>,
    wave_state: &Rc<RefCell<WaveAnimState>>,
    composing: &Rc<Cell<bool>>,
) {
    if !matches!(snapshot, UiSnapshot::ExpandedDraftBar { .. }) {
        composing.set(false);
    }
    match snapshot {
        UiSnapshot::Hidden => {
            *last_kind.borrow_mut() = "hidden".to_owned();
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(false);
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
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            active_can_paste.set(false);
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
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(false);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_processing(on_cmd));
            capsule_window.present();
        }
        UiSnapshot::CapsuleDispatched { remaining_ttl_secs } => {
            *last_kind.borrow_mut() = "dispatched".to_owned();
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(false);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_dispatched(remaining_ttl_secs, on_cmd));
            capsule_window.present();
        }
        UiSnapshot::CapsuleLearnSuggestion { from, to } => {
            *last_kind.borrow_mut() = "learn-suggestion".to_owned();
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(false);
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
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(false);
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
            *draft_layout_meta.borrow_mut() = None;
            *active_buffer.borrow_mut() = None;
            *active_suggested_alias.borrow_mut() = None;
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(false);
            draft_window.set_visible(false);
            clear_box(draft_root);
            clear_box(capsule_root);
            capsule_root.append(&build_capsule_notice(&text));
            capsule_window.present();
        }
        UiSnapshot::ExpandedDraftBar {
            draft_revision,
            text,
            original_text: _,
            showing_original,
            risk_summaries,
            pending_hint,
            polish_status,
            suggested_alias,
            disambiguations,
            repolish_busy,
            can_undo_repolish,
            repolish_remote_warning,
            remaining_ttl_secs,
            editing: _,
            delivery_attempts: _,
            capabilities,
        } => {
            *rec_widgets.borrow_mut() = None;
            active_can_paste.set(capabilities.can_paste);
            *active_suggested_alias.borrow_mut() = suggested_alias.clone();
            active_draft_revision.set(draft_revision);
            let next_stacked = pending_hint.is_some()
                || !disambiguations.is_empty()
                || is_stacked_draft_layout(&text, &risk_summaries);
            let already_expanded = last_kind.borrow().as_str() == "expanded";
            // A refresh during preedit would detach the IM context from its TextView.
            // Hidden and other non-editor states always bypass this guard.
            if already_expanded && composing.get() {
                return;
            }
            let needs_structural_rebuild = !already_expanded
                || draft_layout_meta.borrow().as_ref().is_none_or(
                    |(prev_stacked, prev_risks, prev_disambig, prev_busy, prev_undo, prev_rem)| {
                        *prev_stacked != next_stacked
                            || *prev_risks != risk_summaries
                            || *prev_disambig != disambiguations
                            || *prev_busy != repolish_busy
                            || *prev_undo != can_undo_repolish
                            || *prev_rem != repolish_remote_warning
                    },
                );
            if needs_structural_rebuild {
                // Preserve exact cursor & selection offsets across layout/risk rebuilds!
                let saved_cursor = if already_expanded {
                    active_buffer.borrow().as_ref().map(|buf| {
                        let ins = buf.iter_at_mark(&buf.get_insert()).offset();
                        let bnd = buf.iter_at_mark(&buf.selection_bound()).offset();
                        (ins, bnd)
                    })
                } else {
                    None
                };
                *last_kind.borrow_mut() = "expanded".to_owned();
                *draft_layout_meta.borrow_mut() = Some((
                    next_stacked,
                    risk_summaries.clone(),
                    disambiguations.clone(),
                    repolish_busy,
                    can_undo_repolish,
                    repolish_remote_warning,
                ));
                capsule_window.set_visible(false);
                clear_box(capsule_root);
                clear_box(draft_root);
                let (card, text_view) = build_expanded_draft_bar(
                    &text,
                    showing_original,
                    &risk_summaries,
                    pending_hint.as_deref(),
                    polish_status,
                    suggested_alias.as_ref(),
                    &disambiguations,
                    repolish_busy,
                    can_undo_repolish,
                    repolish_remote_warning,
                    remaining_ttl_secs,
                    &capabilities,
                    on_cmd,
                    updating_buffer,
                    active_suggested_alias,
                    active_draft_revision,
                );
                let preedit = Rc::clone(composing);
                text_view.connect_preedit_changed(move |_, text| preedit.set(!text.is_empty()));
                // Reuse the buffer (including undo history and its single changed handler)
                // across layout-only transitions. Never carry it over to a different draft.
                if already_expanded
                    && let Some(previous) = active_buffer.borrow().as_ref()
                    && previous
                        .text(&previous.start_iter(), &previous.end_iter(), false)
                        .as_str()
                        == text
                {
                    text_view.set_buffer(Some(previous));
                }
                let new_buf = text_view.buffer();
                if let Some((ins, bnd)) = saved_cursor {
                    let max_off = new_buf.char_count();
                    let ins_iter = new_buf.iter_at_offset(ins.clamp(0, max_off));
                    let bnd_iter = new_buf.iter_at_offset(bnd.clamp(0, max_off));
                    new_buf.select_range(&ins_iter, &bnd_iter);
                }
                *active_buffer.borrow_mut() = Some(new_buf);
                draft_root.append(&card);
                draft_window.present();
                text_view.grab_focus();
            } else {
                // Keep live text edits & caret intact while refreshing hints, capabilities, TTL, and mode.
                update_expanded_draft_bar(
                    draft_root,
                    &text,
                    showing_original,
                    pending_hint.as_deref(),
                    polish_status,
                    suggested_alias.as_ref(),
                    remaining_ttl_secs,
                    &capabilities,
                    updating_buffer,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires isolated GTK display"]
    fn layout_transition_preserves_undo_and_preedit_but_lock_clears() {
        gtk4::init().unwrap();
        let capsule = ApplicationWindow::builder().build();
        let draft = ApplicationWindow::builder().build();
        let capsule_root = GtkBox::new(Orientation::Vertical, 0);
        let root = GtkBox::new(Orientation::Vertical, 0);
        draft.set_child(Some(&root));
        let cmd_log: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
        let cmd_capture = Rc::clone(&cmd_log);
        let cmd: UiCommandHandler = Rc::new(move |c| cmd_capture.borrow_mut().push(c));
        let guard = Rc::new(Cell::new(false));
        let kind = Rc::new(RefCell::new(String::new()));
        let layout = Rc::new(RefCell::new(None));
        let buffer = Rc::new(RefCell::new(None));
        let active_rev = Rc::new(Cell::new(0u64));
        let composing = Rc::new(Cell::new(false));
        let render = |snapshot| {
            render_snapshot(
                &capsule,
                &capsule_root,
                &draft,
                &root,
                snapshot,
                &cmd,
                &guard,
                &kind,
                &layout,
                &buffer,
                &Default::default(),
                &Default::default(),
                &active_rev,
                &Default::default(),
                &Default::default(),
                &composing,
            )
        };
        render(demo_snapshot("draft-normal").unwrap());
        // Short draft stays compact (not stacked) even with repolish menu available.
        assert!(!layout.borrow().as_ref().unwrap().0);
        // Simulate non-rebuilding manual edit advancing `draft_revision` from 1 -> 7.
        let mut edited_snap = demo_snapshot("draft-normal").unwrap();
        if let UiSnapshot::ExpandedDraftBar {
            draft_revision,
            text,
            ..
        } = &mut edited_snap
        {
            *draft_revision = 7;
            *text = "检查 Vivado。".to_owned();
        }
        render(edited_snap);
        assert_eq!(active_rev.get(), 7);
        assert!(!layout.borrow().as_ref().unwrap().0);
        // Clicking a repolish button inside the popover MUST emit the live revision `7`, not stale `1`!
        fn find_by_name(w: &gtk4::Widget, target: &str) -> Option<gtk4::Widget> {
            if w.widget_name() == target {
                return Some(w.clone());
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if let Some(found) = find_by_name(&child, target) {
                    return Some(found);
                }
                c = child.next_sibling();
            }
            None
        }
        let menu_btn = find_by_name(root.upcast_ref(), "miao-repolish-menu-btn")
            .unwrap()
            .downcast::<gtk4::MenuButton>()
            .unwrap();
        let pop = menu_btn.popover().unwrap();
        let tighter_btn = find_by_name(
            pop.child().unwrap().upcast_ref(),
            "miao-repolish-btn-tighter",
        )
        .unwrap()
        .downcast::<gtk4::Button>()
        .unwrap();
        tighter_btn.emit_clicked();
        assert!(matches!(
            cmd_log.borrow().last(),
            Some(UiCommand::RepolishDraft {
                draft_revision: 7,
                mode: miaotype_core::DraftRepolishMode::Tighter
            })
        ));

        let first = buffer.borrow().clone().unwrap();
        first.insert_at_cursor("0123456789012345678901234567890123456789");
        let mut next = demo_snapshot("draft-normal").unwrap();
        if let UiSnapshot::ExpandedDraftBar { text, .. } = &mut next {
            *text = first
                .text(&first.start_iter(), &first.end_iter(), false)
                .to_string();
        }
        composing.set(true);
        render(next.clone());
        assert!(!layout.borrow().as_ref().unwrap().0);
        composing.set(false);
        render(next);
        assert!(layout.borrow().as_ref().unwrap().0);
        assert_eq!(buffer.borrow().as_ref().unwrap(), &first);
        assert!(first.can_undo());
        composing.set(true);
        render(UiSnapshot::Hidden);
        assert!(buffer.borrow().is_none());
        assert!(!composing.get());
        assert!(!draft.is_visible());
    }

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
        assert!(is_stacked_draft_layout(&"长".repeat(20), &[]));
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

    #[test]
    fn cursor_selection_offsets_clamp_cleanly_across_draft_rebuilds() {
        assert_eq!(clamp_cursor_selection_offsets(3, 8, 20), (3, 8));
        assert_eq!(clamp_cursor_selection_offsets(12, 4, 20), (12, 4));
        assert_eq!(clamp_cursor_selection_offsets(-5, 99, 10), (0, 10));
        assert_eq!(clamp_cursor_selection_offsets(5, 5, 0), (0, 0));
    }

    #[test]
    fn select_latest_sequenced_drops_stale_snapshots() {
        let mut last_seq = 0u64;
        let first = select_latest_sequenced(
            &mut last_seq,
            [
                (2, UiSnapshot::CapsuleProcessing),
                (1, UiSnapshot::Hidden),
                (
                    2,
                    UiSnapshot::CapsuleNotice {
                        text: "dup".to_owned(),
                    },
                ),
            ],
        );
        assert_eq!(last_seq, 2);
        assert_eq!(first, Some(UiSnapshot::CapsuleProcessing));

        // Late older snapshot arriving in the next poll batch must be dropped.
        let stale = select_latest_sequenced(&mut last_seq, [(1, UiSnapshot::Hidden)]);
        assert_eq!(last_seq, 2);
        assert!(stale.is_none());

        // Newer snapshot advances last_seq and passes through.
        let newer = select_latest_sequenced(&mut last_seq, [(3, UiSnapshot::Hidden)]);
        assert_eq!(last_seq, 3);
        assert_eq!(newer, Some(UiSnapshot::Hidden));
    }

    #[test]
    fn demo_snapshot_covers_all_overlay_and_draft_states() {
        for mode in [
            "recording",
            "recording-voice-edit",
            "processing",
            "dispatched",
            "pending",
            "learn-suggestion",
            "notice-error",
            "draft-normal",
            "draft-pending-hint",
            "draft-multiline",
            "draft-risk",
            "draft-risk-long",
        ] {
            assert!(demo_snapshot(mode).is_some(), "missing demo mode: {mode}");
        }
        assert!(matches!(
            demo_snapshot("recording-voice-edit"),
            Some(UiSnapshot::CapsuleRecording { mode_label: Some(l), .. }) if l == "追说修改"
        ));
        assert!(matches!(
            demo_snapshot("draft-pending-hint"),
            Some(UiSnapshot::ExpandedDraftBar {
                pending_hint: Some(_),
                ..
            })
        ));
    }
}
