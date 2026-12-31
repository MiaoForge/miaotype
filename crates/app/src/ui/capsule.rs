//! Compact status capsules (recording waveform, processing, dispatched, pending, learn, notice).

use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Label, Orientation, Spinner};

use crate::runtime::UiCommand;

use super::UiCommandHandler;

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

pub(super) struct RecordingWidgets {
    pub(super) dot: GtkBox,
    pub(super) bars: [GtkBox; 5],
    pub(super) timer: Label,
}

pub(super) struct WaveAnimState {
    pub(super) history: [f32; 5],
    pub(super) smoothed: f32,
    pub(super) phase: f32,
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

pub(super) fn build_capsule_recording(
    timer_text: &str,
    initial_level: f32,
    mode_label: Option<&str>,
    on_cmd: &UiCommandHandler,
) -> (GtkBox, RecordingWidgets) {
    let pill = GtkBox::new(Orientation::Horizontal, 10);
    pill.add_css_class("miao-capsule");
    pill.add_css_class("miao-recording");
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

    let actions = GtkBox::new(Orientation::Horizontal, 4);
    let cancel_btn = Button::from_icon_name("window-close-symbolic");
    cancel_btn.add_css_class("miao-cancel");
    cancel_btn.set_tooltip_text(Some("取消并丢弃录音"));
    cancel_btn.update_property(&[gtk4::accessible::Property::Label("取消并丢弃录音")]);
    cancel_btn.set_focusable(false);
    let stop_btn = Button::from_icon_name("object-select-symbolic");
    stop_btn.add_css_class("miao-finish");
    stop_btn.set_tooltip_text(Some("结束录音并开始处理"));
    stop_btn.update_property(&[gtk4::accessible::Property::Label("结束录音并开始处理")]);
    stop_btn.set_focusable(false);
    let cb_stop = Rc::clone(on_cmd);
    stop_btn.connect_clicked(move |_| cb_stop(UiCommand::StopRecording));
    actions.append(&cancel_btn);
    actions.append(&stop_btn);
    pill.append(&actions);

    let cb = Rc::clone(on_cmd);
    cancel_btn.connect_clicked(move |_| cb(UiCommand::Cancel));

    (pill, RecordingWidgets { dot, bars, timer })
}

pub(super) fn build_capsule_processing(on_cmd: &UiCommandHandler) -> GtkBox {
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
    cancel_btn.update_property(&[gtk4::accessible::Property::Label("取消并丢弃录音")]);
    cancel_btn.set_focusable(false);
    let cb = Rc::clone(on_cmd);
    cancel_btn.connect_clicked(move |_| cb(UiCommand::Cancel));
    pill.append(&cancel_btn);

    pill
}

pub(super) fn build_capsule_dispatched(
    remaining_ttl_secs: u64,
    on_cmd: &UiCommandHandler,
) -> GtkBox {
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

pub(super) fn build_capsule_learn_suggestion(
    from: &str,
    to: &str,
    on_cmd: &UiCommandHandler,
) -> GtkBox {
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

pub(super) fn build_capsule_pending(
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

pub(super) fn build_capsule_notice(text: &str) -> GtkBox {
    let pill = GtkBox::new(Orientation::Horizontal, 8);
    pill.add_css_class("miao-capsule");
    pill.set_valign(Align::Center);

    let label = Label::new(Some(text));
    label.add_css_class("miao-label-primary");
    pill.append(&label);

    pill
}
