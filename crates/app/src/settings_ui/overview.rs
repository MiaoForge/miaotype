//! Settings page 1: Overview (live readiness, built-in mic test, honest metrics,
//! scaled 7-day chart, and quick jumps).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Label, Orientation, ProgressBar};
use miaotype_audio::{AudioCapture, AudioEvent, CaptureHandle, SystemAudioCapture};
use miaotype_core::Config;

use crate::portal::PortalShortcutsStatus;
use crate::runtime::AsrEngineStatus;
use crate::ui::rms_to_normalized_level;

use super::OverviewRefresh;
use super::style::{conciseness_label, tone_label};
use super::widgets::{metric_card, quick_jump_card, row_divider, set_dot_state};

const MIC_TEST_DURATION_SECS: u64 = 5;

/// Pure summary of live readiness shown at the top of the Overview page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewReadinessSummary {
    pub asr_ok: bool,
    pub asr_detail: String,
    pub asr_action_label: Option<&'static str>,
    pub mic_label: String,
    pub shortcut_ok: bool,
    pub shortcut_detail: String,
    pub needs_recovery: bool,
}

/// Compute honest, user-facing readiness summary from live runtime status and config.
pub fn summarize_overview_readiness(
    cfg: &Config,
    asr: &AsrEngineStatus,
    portal: &PortalShortcutsStatus,
) -> OverviewReadinessSummary {
    let (asr_ok, asr_detail, asr_action_label) = match asr {
        AsrEngineStatus::Ready { .. } => {
            let polish_note = match &cfg.polish {
                Some(pc) if pc.enabled && pc.is_remote() => "已就绪 · 远端整理已配置",
                Some(pc) if pc.enabled => "已就绪 · 本地整理已启用",
                _ => "已就绪 · 纯离线规则",
            };
            (true, polish_note.to_owned(), None)
        }
        AsrEngineStatus::Loading => (false, "语音模型加载中…".to_owned(), None),
        AsrEngineStatus::Unconfigured => (false, "未配置语音模型".to_owned(), Some("去下载模型")),
        AsrEngineStatus::MissingFiles(missing) => (
            false,
            format!("模型文件缺失（{}）", missing.join(", ")),
            Some("去修复模型"),
        ),
        AsrEngineStatus::LoadFailed(reason) => {
            (false, format!("加载失败：{reason}"), Some("查看模型页"))
        }
    };

    let mic_label = cfg
        .audio_input_device
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("指定设备：{s}"))
        .unwrap_or_else(|| "系统默认麦克风".to_owned());

    let (shortcut_ok, shortcut_detail) =
        match (portal, cfg.features.global_shortcuts_portal_enabled) {
            (PortalShortcutsStatus::Bound, true) => (true, "Portal 已绑定（切换模式）".to_owned()),
            (PortalShortcutsStatus::Disabled, false) => {
                (true, "WM 外部快捷键（推荐右 Alt）".to_owned())
            }
            (PortalShortcutsStatus::Disabled, true) => {
                (false, "Portal 已配置，重启后生效".to_owned())
            }
            (PortalShortcutsStatus::Connecting, _) => (true, "正在连接桌面 Portal…".to_owned()),
            (PortalShortcutsStatus::Unavailable, _) => (
                false,
                "当前桌面不支持 Portal · 请改用 WM 外部绑定".to_owned(),
            ),
            (PortalShortcutsStatus::Failed(reason), _) => {
                (false, format!("Portal 未绑定：{reason}"))
            }
            (PortalShortcutsStatus::Bound, false) => {
                (true, "Portal 已绑定（重启后关闭）".to_owned())
            }
        };

    let needs_recovery = !asr_ok || !shortcut_ok;
    OverviewReadinessSummary {
        asr_ok,
        asr_detail,
        asr_action_label,
        mic_label,
        shortcut_ok,
        shortcut_detail,
        needs_recovery,
    }
}

/// Format three Y-axis numeric scale ticks `(top, mid, zero)` for the 7-day chart.
pub fn format_chart_scale_ticks(values: &[u64]) -> (String, String, String) {
    let max_val = values.iter().copied().max().unwrap_or(0);
    if max_val == 0 {
        return ("0 字".to_owned(), "".to_owned(), "0".to_owned());
    }
    let mid = max_val / 2;
    let top_lbl = format!("{max_val} 字");
    let mid_lbl = if mid > 0 && mid < max_val {
        format!("{mid}")
    } else {
        String::new()
    };
    (top_lbl, mid_lbl, "0".to_owned())
}

struct ActiveMicTest {
    handle: Option<CaptureHandle>,
    rms_bits: Arc<AtomicU32>,
    got_frame: Arc<AtomicBool>,
    peak_rms: f32,
    started_at: Instant,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_overview_page(
    switch_page: Rc<dyn Fn(&str)>,
    current_cfg: Rc<RefCell<Config>>,
    asr_status_fn: Rc<dyn Fn() -> AsrEngineStatus>,
    portal_status_fn: Rc<dyn Fn() -> PortalShortcutsStatus>,
    is_demo: bool,
) -> (GtkBox, OverviewRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("总览"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Priority Card 1: Live readiness, built-in mic test, shortcuts status & error recovery.
    let ready_card = GtkBox::new(Orientation::Vertical, 10);
    ready_card.add_css_class("miao-card");
    let ready_head = GtkBox::new(Orientation::Horizontal, 8);
    let ready_title = Label::new(Some("当前就绪状态"));
    ready_title.add_css_class("miao-card-title");
    ready_title.set_hexpand(true);
    ready_title.set_halign(Align::Start);
    let recovery_diag_btn = Button::with_label("诊断自检");
    recovery_diag_btn.add_css_class("miao-btn-secondary");
    recovery_diag_btn.set_valign(Align::Center);
    {
        let sw = Rc::clone(&switch_page);
        recovery_diag_btn.connect_clicked(move |_| sw("general"));
    }
    ready_head.append(&ready_title);
    ready_head.append(&recovery_diag_btn);
    ready_card.append(&ready_head);

    // Row 1: ASR & polish readiness
    let asr_row = GtkBox::new(Orientation::Horizontal, 10);
    let asr_dot = GtkBox::new(Orientation::Horizontal, 0);
    asr_dot.add_css_class("miao-dot-warn");
    asr_dot.set_valign(Align::Center);
    let asr_lbl = Label::new(Some("语音模型"));
    asr_lbl.add_css_class("miao-card-title");
    let asr_detail = Label::new(Some("检测中…"));
    asr_detail.add_css_class("miao-muted");
    asr_detail.set_hexpand(true);
    asr_detail.set_halign(Align::End);
    asr_detail.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let asr_fix_btn = Button::with_label("去下载模型");
    asr_fix_btn.add_css_class("miao-btn-accent");
    asr_fix_btn.set_valign(Align::Center);
    asr_fix_btn.set_visible(false);
    {
        let sw = Rc::clone(&switch_page);
        asr_fix_btn.connect_clicked(move |_| sw("models"));
    }
    asr_row.append(&asr_dot);
    asr_row.append(&asr_lbl);
    asr_row.append(&asr_detail);
    asr_row.append(&asr_fix_btn);
    ready_card.append(&asr_row);
    ready_card.append(&row_divider());

    // Row 2: Microphone + bounded 5s non-transcribing mic test (试音)
    let mic_box = GtkBox::new(Orientation::Vertical, 6);
    let mic_row = GtkBox::new(Orientation::Horizontal, 10);
    let mic_dot = GtkBox::new(Orientation::Horizontal, 0);
    mic_dot.add_css_class("miao-dot-ok");
    mic_dot.set_valign(Align::Center);
    let mic_lbl = Label::new(Some("麦克风"));
    mic_lbl.add_css_class("miao-card-title");
    let mic_detail = Label::new(Some("系统默认麦克风"));
    mic_detail.add_css_class("miao-muted");
    mic_detail.set_hexpand(true);
    mic_detail.set_halign(Align::End);
    mic_detail.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let mic_test_btn = Button::with_label("试音");
    mic_test_btn.add_css_class("miao-btn-secondary");
    mic_test_btn.set_valign(Align::Center);
    mic_test_btn.set_tooltip_text(Some("测试麦克风音量 5 秒（自动停止，不保存也不识别音频）"));
    mic_row.append(&mic_dot);
    mic_row.append(&mic_lbl);
    mic_row.append(&mic_detail);
    mic_row.append(&mic_test_btn);

    let mic_meter = ProgressBar::new();
    mic_meter.add_css_class("miao-mic-meter");
    mic_meter.set_fraction(0.0);
    mic_meter.set_visible(false);
    let mic_feedback = Label::new(None);
    mic_feedback.add_css_class("miao-subtle");
    mic_feedback.set_halign(Align::Start);
    mic_feedback.set_wrap(true);
    mic_feedback.set_visible(false);
    mic_box.append(&mic_row);
    mic_box.append(&mic_meter);
    mic_box.append(&mic_feedback);
    ready_card.append(&mic_box);
    ready_card.append(&row_divider());

    // Row 3: Shortcuts / Portal live status
    let sc_row = GtkBox::new(Orientation::Horizontal, 10);
    let sc_dot = GtkBox::new(Orientation::Horizontal, 0);
    sc_dot.add_css_class("miao-dot-ok");
    sc_dot.set_valign(Align::Center);
    let sc_lbl = Label::new(Some("快捷键"));
    sc_lbl.add_css_class("miao-card-title");
    let sc_detail = Label::new(Some("WM 外部快捷键（推荐右 Alt）"));
    sc_detail.add_css_class("miao-muted");
    sc_detail.set_hexpand(true);
    sc_detail.set_halign(Align::End);
    sc_detail.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let sc_btn = Button::with_label("去配置");
    sc_btn.add_css_class("miao-btn-secondary");
    sc_btn.set_valign(Align::Center);
    {
        let sw = Rc::clone(&switch_page);
        sc_btn.connect_clicked(move |_| sw("shortcuts"));
    }
    sc_row.append(&sc_dot);
    sc_row.append(&sc_lbl);
    sc_row.append(&sc_detail);
    sc_row.append(&sc_btn);
    ready_card.append(&sc_row);

    page.append(&ready_card);

    // Bounded non-transcribing mic test state & handler.
    let active_mic_test: Rc<RefCell<Option<ActiveMicTest>>> = Rc::new(RefCell::new(None));
    let mic_test_gen = Rc::new(Cell::new(0u64));
    {
        let active_ref = Rc::clone(&active_mic_test);
        let gen_ref = Rc::clone(&mic_test_gen);
        let cfg_ref = Rc::clone(&current_cfg);
        let meter = mic_meter.clone();
        let feedback = mic_feedback.clone();
        let dot = mic_dot.clone();
        mic_test_btn.clone().connect_clicked(move |btn| {
            // Stop an already-running test immediately.
            if let Some(mut running) = active_ref.borrow_mut().take() {
                gen_ref.set(gen_ref.get().wrapping_add(1));
                drop(running.handle.take());
                meter.set_fraction(0.0);
                meter.set_visible(false);
                btn.set_label("试音");
                feedback.set_text("已停止试音（音频未保存）");
                feedback.set_visible(true);
                return;
            }

            let my_gen = gen_ref.get().wrapping_add(1);
            gen_ref.set(my_gen);
            btn.set_label("停止试音");
            meter.set_fraction(0.0);
            meter.set_visible(true);
            feedback.remove_css_class("miao-error-text");
            feedback.set_visible(true);

            if is_demo {
                feedback.set_text("演示试音中（未实际打开麦克风，5 秒自动结束）…");
                let started = Instant::now();
                *active_ref.borrow_mut() = Some(ActiveMicTest {
                    handle: None,
                    rms_bits: Arc::new(AtomicU32::new(0)),
                    got_frame: Arc::new(AtomicBool::new(true)),
                    peak_rms: 0.0,
                    started_at: started,
                });
                let active_poll = Rc::clone(&active_ref);
                let gen_poll = Rc::clone(&gen_ref);
                let meter_poll = meter.clone();
                let feedback_poll = feedback.clone();
                let btn_poll = btn.clone();
                glib::timeout_add_local(Duration::from_millis(60), move || {
                    if gen_poll.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    let elapsed = started.elapsed().as_secs_f32();
                    if elapsed >= MIC_TEST_DURATION_SECS as f32 {
                        *active_poll.borrow_mut() = None;
                        meter_poll.set_fraction(0.0);
                        meter_poll.set_visible(false);
                        btn_poll.set_label("试音");
                        feedback_poll.set_text("演示试音完成（未打开真实麦克风）");
                        return glib::ControlFlow::Break;
                    }
                    let level = 0.25 + 0.55 * (elapsed * 4.2).sin().abs();
                    meter_poll.set_fraction(level as f64);
                    glib::ControlFlow::Continue
                });
                return;
            }

            feedback.set_text("正在打开麦克风（5 秒自动停止，不保存音频）…");
            let device = cfg_ref.borrow().audio_input_device.clone();
            let rms_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
            let got_frame = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel::<Result<CaptureHandle, String>>();
            {
                let rms_cb = Arc::clone(&rms_bits);
                let frame_cb = Arc::clone(&got_frame);
                thread::spawn(move || {
                    let capture = SystemAudioCapture::new();
                    let res = capture
                        .start_with_device(
                            device.as_deref(),
                            true,
                            Box::new(move |ev| match ev {
                                AudioEvent::FirstFrame => {
                                    frame_cb.store(true, Ordering::Release);
                                }
                                AudioEvent::Level { rms } => {
                                    rms_cb.store(rms.to_bits(), Ordering::Release);
                                }
                            }),
                        )
                        .map(|started| started.handle)
                        .map_err(|e| e.to_string());
                    let _ = tx.send(res);
                });
            }

            let active_poll = Rc::clone(&active_ref);
            let gen_poll = Rc::clone(&gen_ref);
            let meter_poll = meter.clone();
            let feedback_poll = feedback.clone();
            let btn_poll = btn.clone();
            let dot_poll = dot.clone();
            let rms_poll = Arc::clone(&rms_bits);
            let frame_poll = Arc::clone(&got_frame);
            let open_deadline = Instant::now() + Duration::from_secs(3);

            glib::timeout_add_local(Duration::from_millis(60), move || {
                if gen_poll.get() != my_gen {
                    if let Ok(Ok(h)) = rx.try_recv() {
                        drop(h);
                    }
                    return glib::ControlFlow::Break;
                }

                // Wait for capture startup if not yet stored.
                if active_poll.borrow().is_none() {
                    match rx.try_recv() {
                        Ok(Ok(handle)) => {
                            *active_poll.borrow_mut() = Some(ActiveMicTest {
                                handle: Some(handle),
                                rms_bits: Arc::clone(&rms_poll),
                                got_frame: Arc::clone(&frame_poll),
                                peak_rms: 0.0,
                                started_at: Instant::now(),
                            });
                            set_dot_state(&dot_poll, true);
                            feedback_poll.set_text("请正常说话，正在实时检测音量（不保存音频）…");
                        }
                        Ok(Err(err)) => {
                            set_dot_state(&dot_poll, false);
                            meter_poll.set_visible(false);
                            btn_poll.set_label("试音");
                            feedback_poll.add_css_class("miao-error-text");
                            feedback_poll.set_text(&format!("麦克风打开失败：{err}"));
                            return glib::ControlFlow::Break;
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            if Instant::now() >= open_deadline {
                                set_dot_state(&dot_poll, false);
                                meter_poll.set_visible(false);
                                btn_poll.set_label("试音");
                                feedback_poll.add_css_class("miao-error-text");
                                feedback_poll.set_text("麦克风启动超时，请检查音频服务或设备选择");
                                return glib::ControlFlow::Break;
                            }
                            return glib::ControlFlow::Continue;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            set_dot_state(&dot_poll, false);
                            meter_poll.set_visible(false);
                            btn_poll.set_label("试音");
                            feedback_poll.add_css_class("miao-error-text");
                            feedback_poll.set_text("试音启动异常中断");
                            return glib::ControlFlow::Break;
                        }
                    }
                }

                let mut guard = active_poll.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return glib::ControlFlow::Break;
                };
                let rms = f32::from_bits(state.rms_bits.load(Ordering::Acquire));
                if rms > state.peak_rms {
                    state.peak_rms = rms;
                }
                let norm = rms_to_normalized_level(rms);
                meter_poll.set_fraction(norm as f64);

                let elapsed = state.started_at.elapsed();
                if elapsed >= Duration::from_secs(MIC_TEST_DURATION_SECS) {
                    let got_any_frame = state.got_frame.load(Ordering::Acquire);
                    let peak = state.peak_rms;
                    drop(state.handle.take());
                    *guard = None;
                    meter_poll.set_fraction(0.0);
                    meter_poll.set_visible(false);
                    btn_poll.set_label("试音");
                    if !got_any_frame {
                        set_dot_state(&dot_poll, false);
                        feedback_poll.add_css_class("miao-error-text");
                        feedback_poll
                            .set_text("未收到麦克风音频帧，请检查设备权限或到通用页切换麦克风");
                    } else if peak >= 0.008 {
                        set_dot_state(&dot_poll, true);
                        feedback_poll.set_text("✓ 试音通过：已检测到清晰输入信号（音频未保存）");
                    } else {
                        set_dot_state(&dot_poll, false);
                        feedback_poll.set_text(
                            "已收到静音帧，未检测到明显人声（请检查麦克风静音或输入增益）",
                        );
                    }
                    return glib::ControlFlow::Break;
                }

                let remaining = MIC_TEST_DURATION_SECS.saturating_sub(elapsed.as_secs());
                if state.got_frame.load(Ordering::Acquire) {
                    feedback_poll.set_text(&format!(
                        "正在检测麦克风音量（剩余 {remaining}s，不保存音频）"
                    ));
                }
                glib::ControlFlow::Continue
            });
        });
    }

    // Stop any running mic test if the widget is hidden/unmapped.
    {
        let active_ref = Rc::clone(&active_mic_test);
        let gen_ref = Rc::clone(&mic_test_gen);
        let meter = mic_meter.clone();
        let btn = mic_test_btn.clone();
        page.connect_unmap(move |_| {
            if let Some(mut running) = active_ref.borrow_mut().take() {
                gen_ref.set(gen_ref.get().wrapping_add(1));
                drop(running.handle.take());
                meter.set_fraction(0.0);
                meter.set_visible(false);
                btn.set_label("试音");
            }
        });
    }

    // Top 3 honest metric cards
    let metrics = GtkBox::new(Orientation::Horizontal, 12);
    metrics.set_homogeneous(true);

    let (today_card, today_num, today_unit) = metric_card("今日听写", "0", "字", None);
    let (saved_card, saved_num, saved_unit) = metric_card("累计节省（估算）", "0", "秒", None);
    saved_card.set_tooltip_text(Some(
        "按 65 字/分钟基准打字速度减去口述时长估算，仅供参考，非实测计时",
    ));
    let (offline_card, offline_num, offline_unit) =
        metric_card("离线配置", "100% 本地", "", Some("miao-metric-green"));
    offline_card.set_tooltip_text(Some(
        "反映当前本地/远端整理配置状态；不代表对外部服务端或桌面剪贴板历史做零留存担保",
    ));
    metrics.append(&today_card);
    metrics.append(&saved_card);
    metrics.append(&offline_card);
    page.append(&metrics);

    // 7-day chart card with Y-axis numeric scale ticks
    let chart_card = GtkBox::new(Orientation::Vertical, 10);
    chart_card.add_css_class("miao-card");
    let chart_head = GtkBox::new(Orientation::Horizontal, 8);
    let chart_title = Label::new(Some("最近 7 天听写"));
    chart_title.add_css_class("miao-card-title");
    chart_title.set_hexpand(true);
    chart_title.set_halign(Align::Start);
    let chart_unit_note = Label::new(Some("单位：字"));
    chart_unit_note.add_css_class("miao-subtle");
    chart_head.append(&chart_title);
    chart_head.append(&chart_unit_note);
    chart_card.append(&chart_head);

    let chart_body = GtkBox::new(Orientation::Horizontal, 8);
    let y_axis = GtkBox::new(Orientation::Vertical, 0);
    y_axis.set_size_request(42, 112);
    let y_top = Label::new(Some("0 字"));
    y_top.add_css_class("miao-chart-axis");
    y_top.set_halign(Align::End);
    let y_sp1 = GtkBox::new(Orientation::Vertical, 0);
    y_sp1.set_vexpand(true);
    let y_mid = Label::new(Some(""));
    y_mid.add_css_class("miao-chart-axis");
    y_mid.set_halign(Align::End);
    let y_sp2 = GtkBox::new(Orientation::Vertical, 0);
    y_sp2.set_vexpand(true);
    let y_zero = Label::new(Some("0"));
    y_zero.add_css_class("miao-chart-axis");
    y_zero.set_halign(Align::End);
    y_axis.append(&y_top);
    y_axis.append(&y_sp1);
    y_axis.append(&y_mid);
    y_axis.append(&y_sp2);
    y_axis.append(&y_zero);

    let bars_col = GtkBox::new(Orientation::Vertical, 0);
    bars_col.set_hexpand(true);

    let bars_row = GtkBox::new(Orientation::Horizontal, 10);
    bars_row.set_homogeneous(true);
    bars_row.set_margin_top(4);

    let labels_row = GtkBox::new(Orientation::Horizontal, 10);
    labels_row.set_homogeneous(true);
    labels_row.set_margin_top(4);

    let bar_slots: Rc<Vec<(GtkBox, Label, Label)>> = Rc::new(
        (0..7)
            .map(|i| {
                // `top_spacer` expands downward so every bar stays anchored to the bottom baseline.
                let bar_area = GtkBox::new(Orientation::Vertical, 2);
                bar_area.set_size_request(-1, 110);
                let top_spacer = GtkBox::new(Orientation::Vertical, 0);
                top_spacer.set_vexpand(true);
                let val_lbl = Label::new(Some(""));
                val_lbl.add_css_class("miao-chart-val");
                val_lbl.set_halign(Align::Center);
                let bar = GtkBox::new(Orientation::Vertical, 0);
                bar.add_css_class("miao-chart-bar");
                if i == 6 {
                    bar.add_css_class("miao-chart-bar-today");
                }
                bar.set_halign(Align::Center);
                bar.set_valign(Align::End);
                bar.set_size_request(30, 8);
                bar_area.append(&top_spacer);
                bar_area.append(&val_lbl);
                bar_area.append(&bar);
                bars_row.append(&bar_area);

                let day_label = Label::new(Some("--/--"));
                day_label.add_css_class(if i == 6 {
                    "miao-tick-active"
                } else {
                    "miao-subtle"
                });
                day_label.set_halign(Align::Center);
                labels_row.append(&day_label);

                (bar, val_lbl, day_label)
            })
            .collect(),
    );
    let baseline = GtkBox::new(Orientation::Horizontal, 0);
    baseline.add_css_class("miao-chart-baseline");
    bars_col.append(&bars_row);
    bars_col.append(&baseline);
    bars_col.append(&labels_row);

    chart_body.append(&y_axis);
    chart_body.append(&bars_col);
    chart_card.append(&chart_body);
    page.append(&chart_card);

    // Bottom 2 quick-jump cards
    let jumps = GtkBox::new(Orientation::Horizontal, 12);
    jumps.set_homogeneous(true);

    let (style_jump, style_jump_val) = quick_jump_card("当前风格", "轻度顺句 · 平和适中");
    {
        let sw = Rc::clone(&switch_page);
        style_jump.connect_clicked(move |_| sw("style"));
    }
    let (glossary_jump, glossary_jump_val) = quick_jump_card("个人词表", "0 术语 · 0 纠错");
    {
        let sw = Rc::clone(&switch_page);
        glossary_jump.connect_clicked(move |_| sw("glossary"));
    }
    jumps.append(&style_jump);
    jumps.append(&glossary_jump);
    page.append(&jumps);

    let refresh: OverviewRefresh = Rc::new(move |cfg, stats| {
        let live_asr = asr_status_fn();
        let live_portal = portal_status_fn();
        let summary = summarize_overview_readiness(cfg, &live_asr, &live_portal);

        set_dot_state(&asr_dot, summary.asr_ok);
        asr_detail.set_text(&summary.asr_detail);
        if let Some(action_lbl) = summary.asr_action_label {
            asr_fix_btn.set_label(action_lbl);
            asr_fix_btn.set_visible(true);
        } else {
            asr_fix_btn.set_visible(false);
        }

        mic_detail.set_text(&summary.mic_label);

        set_dot_state(&sc_dot, summary.shortcut_ok);
        sc_detail.set_text(&summary.shortcut_detail);

        if summary.needs_recovery {
            recovery_diag_btn.add_css_class("miao-btn-accent");
            recovery_diag_btn.remove_css_class("miao-btn-secondary");
        } else {
            recovery_diag_btn.remove_css_class("miao-btn-accent");
            recovery_diag_btn.add_css_class("miao-btn-secondary");
        }

        let today = miaotype_core::today_local_date_string();
        today_num.set_text(&stats.today_chars(&today).to_string());
        today_unit.set_text("字");

        let saved_secs = stats.estimated_saved_secs();
        if saved_secs < 60 {
            saved_num.set_text(&saved_secs.to_string());
            saved_unit.set_text("秒");
        } else {
            saved_num.set_text(&(saved_secs / 60).to_string());
            saved_unit.set_text("分钟");
        }

        if is_fully_offline(cfg) {
            offline_num.set_text("100%");
            offline_num.add_css_class("miao-metric-green");
            offline_num.remove_css_class("miao-metric-amber");
            offline_unit.set_text("本地");
        } else {
            offline_num.set_text("含远端");
            offline_num.remove_css_class("miao-metric-green");
            offline_num.add_css_class("miao-metric-amber");
            offline_unit.set_text("");
        }

        let days = stats.last_7_days(&today);
        let values: Vec<u64> = days.iter().map(|(_, c)| *c).collect();
        let heights = normalize_bar_heights(&values);
        let (top_t, mid_t, zero_t) = format_chart_scale_ticks(&values);
        y_top.set_text(&top_t);
        y_mid.set_text(&mid_t);
        y_zero.set_text(&zero_t);
        for (idx, (bar, val_lbl, label)) in bar_slots.iter().enumerate() {
            let h = heights.get(idx).copied().unwrap_or(8);
            bar.set_size_request(30, h);
            if let Some((date, chars)) = days.get(idx) {
                label.set_text(&short_date_label(date));
                val_lbl.set_text(&if *chars > 0 {
                    chars.to_string()
                } else {
                    String::new()
                });
                bar.set_tooltip_text(Some(&format!("{date}：{chars} 字")));
            }
        }

        style_jump_val.set_text(&format!(
            "{} · {}",
            conciseness_label(cfg.style.conciseness),
            tone_label(cfg.style.tone)
        ));
        glossary_jump_val.set_text(&format!(
            "{} 术语 · {} 纠错",
            cfg.glossary.terms.len(),
            cfg.glossary.aliases.len()
        ));
    });

    (page, refresh)
}

/// Normalize daily counts into vertical chart bar heights in `[8, 92]` px.
pub fn normalize_bar_heights(values: &[u64]) -> Vec<i32> {
    const MIN_H: i32 = 8;
    const MAX_H: i32 = 92;
    let max_val = values.iter().copied().max().unwrap_or(0);
    if max_val == 0 {
        return vec![MIN_H; values.len()];
    }
    values
        .iter()
        .map(|&v| {
            let ratio = (v as f64 / max_val as f64).clamp(0.0, 1.0);
            let h = MIN_H as f64 + ratio * (MAX_H - MIN_H) as f64;
            (h.round() as i32).clamp(MIN_H, MAX_H)
        })
        .collect()
}

/// Format saved seconds (`< 60s` in seconds, otherwise whole minutes).
pub fn format_saved_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else {
        format!("{} 分钟", secs / 60)
    }
}

/// Shorten `YYYY-MM-DD` to `MM/DD` for compact chart axis labels.
pub fn short_date_label(ymd: &str) -> String {
    let mut parts = ymd.split('-');
    let _y = parts.next();
    match (parts.next(), parts.next()) {
        (Some(m), Some(d)) => format!("{m}/{d}"),
        _ => ymd.to_owned(),
    }
}

/// Return `true` when no remote (non-loopback) polish endpoint is actively enabled.
pub fn is_fully_offline(config: &Config) -> bool {
    match &config.polish {
        Some(pc) if pc.enabled => !pc.is_remote(),
        _ => true,
    }
}
