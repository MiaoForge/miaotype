//! Settings page 2: Expression style sliders and 0ms live preview.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Entry, Expander, Label, Orientation, PositionType, ProgressBar,
    Scale,
};
use miaotype_core::{
    Conciseness, Config, DictationScene, OpenAiCompatibleProvider, PolishProvider, StylePreset,
    Tone, default_stats_path, run_real_style_preview, style_preview_sample,
};
use miaotype_runtime::{TryDictateController, TryDictatePhase, TryDictateSnapshot};

use super::ConfigRefresh;
use super::widgets::{scale_tick_labels, switch_row};

#[allow(clippy::too_many_arguments)]
fn schedule_try_poll_tick(
    ctrl: Arc<TryDictateController>,
    gen_cell: Rc<Cell<u64>>,
    my_gen: u64,
    render: Rc<dyn Fn(&TryDictateSnapshot)>,
    invalidate_preview: Rc<dyn Fn()>,
    copied_flag: Rc<Cell<bool>>,
    entry: Entry,
    delay_ms: u64,
) {
    glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
        if gen_cell.get() != my_gen {
            return;
        }
        let snap = ctrl.snapshot();
        render(&snap);
        if snap.phase == TryDictatePhase::Cancelled && snap.error_message.is_some() {
            if copied_flag.replace(false) {
                entry.set_text("");
            }
            invalidate_preview();
        }
        let next_delay = match snap.phase {
            TryDictatePhase::Recording | TryDictatePhase::Transcribing => Some(80),
            TryDictatePhase::Done => Some(1000),
            _ => None,
        };
        if let Some(d) = next_delay {
            schedule_try_poll_tick(
                ctrl,
                gen_cell,
                my_gen,
                render,
                invalidate_preview,
                copied_flag,
                entry,
                d,
            );
        }
    });
}

fn scene_label(scene: DictationScene) -> &'static str {
    match scene {
        DictationScene::General => "通用",
        DictationScene::AiCoding => "AI 编程",
        DictationScene::Linux => "Linux / 系统",
        DictationScene::Hardware => "硬件 / FPGA",
    }
}

pub(super) fn build_style_page_with_try_dictate(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
    try_ctrl: Arc<TryDictateController>,
) -> (GtkBox, ConfigRefresh, Rc<dyn Fn()>) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("表达风格"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    let main_card = GtkBox::new(Orientation::Vertical, 12);
    main_card.add_css_class("miao-card");

    // Conciseness slider
    let c_label = Label::new(Some("语言精炼度"));
    c_label.add_css_class("miao-card-title");
    c_label.set_halign(Align::Start);
    main_card.append(&c_label);

    let c_scale = Scale::with_range(Orientation::Horizontal, 0.0, 4.0, 1.0);
    c_scale.add_css_class("miao-settings-scale");
    c_scale.set_draw_value(false);
    c_scale.set_round_digits(0);
    c_scale.set_increments(1.0, 1.0);
    for v in [0.0, 1.0, 2.0, 3.0, 4.0] {
        c_scale.add_mark(v, PositionType::Bottom, None);
    }
    let (c_ticks_row, c_tick_labels) =
        scale_tick_labels(&["原声保留", "轻度清理", "自然顺句", "精简表达", "深度整理"]);
    main_card.append(&c_scale);
    main_card.append(&c_ticks_row);

    // Tone slider
    let t_label = Label::new(Some("语气严谨度"));
    t_label.add_css_class("miao-card-title");
    t_label.set_halign(Align::Start);
    t_label.set_margin_top(6);
    main_card.append(&t_label);

    let t_scale = Scale::with_range(Orientation::Horizontal, 0.0, 2.0, 1.0);
    t_scale.add_css_class("miao-settings-scale");
    t_scale.set_draw_value(false);
    t_scale.set_round_digits(0);
    t_scale.set_increments(1.0, 1.0);
    for v in [0.0, 1.0, 2.0] {
        t_scale.add_mark(v, PositionType::Bottom, None);
    }
    let (t_ticks_row, t_tick_labels) = scale_tick_labels(&["活泼口语", "平和适中", "正式严谨"]);
    main_card.append(&t_scale);
    main_card.append(&t_ticks_row);

    // Live 0ms preview inset card
    let preview = GtkBox::new(Orientation::Vertical, 8);
    preview.add_css_class("miao-preview-well");
    preview.set_margin_top(8);
    let preview_raw = Label::new(None);
    preview_raw.add_css_class("miao-preview-raw");
    preview_raw.set_halign(Align::Start);
    preview_raw.set_wrap(true);
    let preview_out = Label::new(None);
    preview_out.add_css_class("miao-preview-out");
    preview_out.set_halign(Align::Start);
    preview_out.set_wrap(true);
    let preview_note = Label::new(Some(
        "以上为静态示例（非实时模型输出）；未启用整理模型时仅运行基础词表与安全规则，不会全局删除口癖。",
    ));
    preview_note.add_css_class("miao-muted");
    preview_note.set_halign(Align::Start);
    preview_note.set_wrap(true);
    preview.append(&preview_raw);
    preview.append(&preview_out);
    preview.append(&preview_note);
    main_card.append(&preview);
    page.append(&main_card);

    // Batch 10: Isolated "试说一次" local dictation verification card.
    let try_card = GtkBox::new(Orientation::Vertical, 8);
    try_card.add_css_class("miao-card");
    let try_header = GtkBox::new(Orientation::Horizontal, 8);
    let try_title = Label::new(Some("试说一次（本地听写验证）"));
    try_title.add_css_class("miao-card-title");
    try_title.set_halign(Align::Start);
    try_title.set_hexpand(true);
    let try_start_btn = Button::with_label("试说一次");
    try_start_btn.add_css_class("miao-btn-accent");
    let try_stop_btn = Button::with_label("停止并识别");
    try_stop_btn.add_css_class("miao-btn-accent");
    try_stop_btn.set_visible(false);
    let try_cancel_btn = Button::with_label("取消");
    try_cancel_btn.add_css_class("miao-btn-secondary");
    try_cancel_btn.set_visible(false);
    let try_clear_btn = Button::with_label("清除结果");
    try_clear_btn.add_css_class("miao-btn-secondary");
    try_clear_btn.set_visible(false);
    try_header.append(&try_title);
    try_header.append(&try_start_btn);
    try_header.append(&try_stop_btn);
    try_header.append(&try_cancel_btn);
    try_header.append(&try_clear_btn);
    try_card.append(&try_header);

    let try_note = Label::new(Some(
        "仅点击「试说一次」后开启麦克风（最长 15 秒自动停止）；仅运行本地识别与基础规则，绝不自动外发、投递、写入统计、触发学习或影响普通听写。切页、隐藏或关闭窗口立即释放麦克风并丢弃迟到结果。",
    ));
    try_note.add_css_class("miao-muted");
    try_note.set_halign(Align::Start);
    try_note.set_wrap(true);
    try_card.append(&try_note);

    let try_status_lbl = Label::new(None);
    try_status_lbl.add_css_class("miao-subtle");
    try_status_lbl.set_halign(Align::Start);
    try_status_lbl.set_wrap(true);
    try_status_lbl.set_visible(false);
    try_card.append(&try_status_lbl);

    let try_level_bar = ProgressBar::new();
    try_level_bar.set_fraction(0.0);
    try_level_bar.set_visible(false);
    try_card.append(&try_level_bar);

    let try_err_lbl = Label::new(None);
    try_err_lbl.add_css_class("miao-error-text");
    try_err_lbl.set_halign(Align::Start);
    try_err_lbl.set_wrap(true);
    try_err_lbl.set_visible(false);
    try_card.append(&try_err_lbl);

    let try_result_box = GtkBox::new(Orientation::Vertical, 6);
    try_result_box.add_css_class("miao-preview-well");
    try_result_box.set_visible(false);
    let try_meta_lbl = Label::new(None);
    try_meta_lbl.add_css_class("miao-subtle");
    try_meta_lbl.set_halign(Align::Start);
    try_meta_lbl.set_wrap(true);
    let try_orig_lbl = Label::new(None);
    try_orig_lbl.add_css_class("miao-preview-raw");
    try_orig_lbl.set_halign(Align::Start);
    try_orig_lbl.set_wrap(true);
    let try_echo_lbl = Label::new(None);
    try_echo_lbl.add_css_class("miao-error-text");
    try_echo_lbl.set_halign(Align::Start);
    try_echo_lbl.set_wrap(true);
    try_echo_lbl.set_visible(false);
    let try_l1_lbl = Label::new(None);
    try_l1_lbl.add_css_class("miao-preview-out");
    try_l1_lbl.set_halign(Align::Start);
    try_l1_lbl.set_wrap(true);
    let try_fill_btn = Button::with_label("填入原文到下方预览");
    try_fill_btn.add_css_class("miao-btn-secondary");
    try_fill_btn.set_halign(Align::Start);
    try_result_box.append(&try_meta_lbl);
    try_result_box.append(&try_orig_lbl);
    try_result_box.append(&try_echo_lbl);
    try_result_box.append(&try_l1_lbl);
    try_result_box.append(&try_fill_btn);
    try_card.append(&try_result_box);
    page.append(&try_card);

    // Real on-demand preview card (current + adjacent tiers only; side-effect free).
    let real_card = GtkBox::new(Orientation::Vertical, 8);
    real_card.add_css_class("miao-card");
    let real_title = Label::new(Some("真实试跑预览（当前档与相邻档）"));
    real_title.add_css_class("miao-card-title");
    real_title.set_halign(Align::Start);
    real_card.append(&real_title);

    let real_entry = Entry::new();
    real_entry.set_placeholder_text(Some("输入样本文字或一次转写，按需对比当前档与相邻档…"));
    real_entry.set_text(
        "呃，然后就是我觉得先分析一下，暂时不要改代码，看看 staging 和 prod 的超时配置有什么区别。",
    );
    real_card.append(&real_entry);

    let real_btn_row = GtkBox::new(Orientation::Horizontal, 8);
    let run_btn = Button::with_label("试跑对比");
    let cancel_btn = Button::with_label("取消");
    cancel_btn.set_sensitive(false);
    let confirm_remote_btn = Button::with_label("确认发送到远端");
    confirm_remote_btn.add_css_class("miao-btn-accent");
    confirm_remote_btn.set_visible(false);
    let cancel_remote_btn = Button::with_label("取消发送");
    cancel_remote_btn.add_css_class("miao-btn-secondary");
    cancel_remote_btn.set_visible(false);
    real_btn_row.append(&run_btn);
    real_btn_row.append(&confirm_remote_btn);
    real_btn_row.append(&cancel_remote_btn);
    real_btn_row.append(&cancel_btn);
    real_card.append(&real_btn_row);

    let real_output = Label::new(Some(
        "仅按需运行当前档与相邻档，不会写入学习记录或统计；远端需已授权且不外发个人记录。",
    ));
    real_output.add_css_class("miao-muted");
    real_output.set_halign(Align::Start);
    real_output.set_wrap(true);
    real_card.append(&real_output);
    page.append(&real_card);

    let last_try_orig: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let copied_from_try: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let try_poll_gen: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let render_try_snap: Rc<dyn Fn(&TryDictateSnapshot)> = {
        let start_b = try_start_btn.clone();
        let stop_b = try_stop_btn.clone();
        let cancel_b = try_cancel_btn.clone();
        let clear_b = try_clear_btn.clone();
        let status_l = try_status_lbl.clone();
        let level_b = try_level_bar.clone();
        let err_l = try_err_lbl.clone();
        let res_box = try_result_box.clone();
        let meta_l = try_meta_lbl.clone();
        let orig_l = try_orig_lbl.clone();
        let echo_l = try_echo_lbl.clone();
        let l1_l = try_l1_lbl.clone();
        let last_orig = Rc::clone(&last_try_orig);
        Rc::new(move |snap: &TryDictateSnapshot| match snap.phase {
            TryDictatePhase::Idle => {
                start_b.set_visible(true);
                start_b.set_sensitive(true);
                stop_b.set_visible(false);
                cancel_b.set_visible(false);
                clear_b.set_visible(false);
                status_l.set_visible(false);
                level_b.set_visible(false);
                err_l.set_visible(false);
                res_box.set_visible(false);
                *last_orig.borrow_mut() = None;
            }
            TryDictatePhase::Recording => {
                start_b.set_visible(false);
                stop_b.set_visible(true);
                cancel_b.set_visible(true);
                clear_b.set_visible(false);
                status_l.set_text(&format!(
                    "● 正在录音… {:.1}s / {:.0}s · 场景：{} · 热词 {} 个{}",
                    snap.elapsed_ms as f64 / 1000.0,
                    snap.max_duration_ms as f64 / 1000.0,
                    scene_label(snap.scene),
                    snap.hotword_count,
                    if snap.fell_back_to_default_mic {
                        "（已回退默认麦克风）"
                    } else {
                        ""
                    }
                ));
                status_l.set_visible(true);
                level_b.set_fraction((snap.level_rms as f64 * 2.5).clamp(0.0, 1.0));
                level_b.set_visible(true);
                err_l.set_visible(false);
                res_box.set_visible(false);
            }
            TryDictatePhase::Transcribing => {
                start_b.set_visible(false);
                stop_b.set_visible(false);
                cancel_b.set_visible(true);
                clear_b.set_visible(false);
                status_l.set_text("正在本地识别…（可随时取消）");
                status_l.set_visible(true);
                level_b.set_visible(false);
                err_l.set_visible(false);
                res_box.set_visible(false);
            }
            TryDictatePhase::Done => {
                start_b.set_visible(true);
                start_b.set_sensitive(true);
                stop_b.set_visible(false);
                cancel_b.set_visible(false);
                clear_b.set_visible(true);
                status_l.set_visible(false);
                level_b.set_visible(false);
                err_l.set_visible(false);
                let orig = snap.original_text.clone().unwrap_or_default();
                let l1 = snap.layer1_text.clone().unwrap_or_else(|| orig.clone());
                meta_l.set_text(&format!(
                    "识别耗时：{}ms · 场景：{} · 热词 {} 个（无整理模型）",
                    snap.asr_elapsed_ms.unwrap_or(0),
                    scene_label(snap.scene),
                    snap.hotword_count
                ));
                orig_l.set_text(&format!("1. 识别原文（固定基准）：{orig}"));
                if snap.hotword_echo_warning {
                    echo_l.set_text("⚠ 疑似热词表回显，请先核对识别原文后再用于下方预览。");
                    echo_l.set_visible(true);
                } else {
                    echo_l.set_visible(false);
                }
                l1_l.set_text(&format!("2. 基础规则结果：{l1}"));
                *last_orig.borrow_mut() = Some(orig);
                res_box.set_visible(true);
            }
            TryDictatePhase::Cancelled => {
                start_b.set_visible(true);
                start_b.set_sensitive(true);
                stop_b.set_visible(false);
                cancel_b.set_visible(false);
                clear_b.set_visible(true);
                status_l.set_text(
                    snap.error_message
                        .as_deref()
                        .unwrap_or("已取消试说并释放麦克风。"),
                );
                status_l.set_visible(true);
                level_b.set_visible(false);
                err_l.set_visible(false);
                res_box.set_visible(false);
                *last_orig.borrow_mut() = None;
            }
            TryDictatePhase::Error => {
                start_b.set_visible(true);
                start_b.set_sensitive(true);
                stop_b.set_visible(false);
                cancel_b.set_visible(false);
                clear_b.set_visible(true);
                status_l.set_visible(false);
                level_b.set_visible(false);
                err_l.set_text(
                    snap.error_message
                        .as_deref()
                        .unwrap_or("试说失败，请检查模型与麦克风后重试"),
                );
                err_l.set_visible(true);
                res_box.set_visible(false);
                *last_orig.borrow_mut() = None;
            }
        })
    };
    // Build preview invalidation BEFORE try-dictate poll so lock-screen clearing
    // also cancels/invalidates any preview derived from the try-dictate text.
    let active_preview_cancel: Rc<RefCell<Option<Arc<AtomicBool>>>> = Rc::new(RefCell::new(None));
    let active_preview_gen: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let invalidate_preview: Rc<dyn Fn()> = {
        let cancel_slot = Rc::clone(&active_preview_cancel);
        let gen_cell = Rc::clone(&active_preview_gen);
        let out_lbl = real_output.clone();
        let run_b = run_btn.clone();
        let cancel_b = cancel_btn.clone();
        let confirm_b = confirm_remote_btn.clone();
        let cancel_rem_b = cancel_remote_btn.clone();
        Rc::new(move || {
            gen_cell.set(gen_cell.get().wrapping_add(1));
            if let Some(flag) = cancel_slot.borrow_mut().take() {
                flag.store(true, Ordering::Release);
            }
            run_b.set_visible(true);
            run_b.set_sensitive(true);
            confirm_b.set_visible(false);
            cancel_rem_b.set_visible(false);
            cancel_b.set_sensitive(false);
            out_lbl.set_text("样本或设置已变更，请重新点击「试跑对比」。");
        })
    };

    // Acyclic recursive one-shot polling (no self-referential Rc cycle leaking widgets/ASR model).
    let schedule_try_poll: Rc<dyn Fn()> = {
        let ctrl = Arc::clone(&try_ctrl);
        let gen_cell = Rc::clone(&try_poll_gen);
        let render = Rc::clone(&render_try_snap);
        let inv = Rc::clone(&invalidate_preview);
        let copied_flag = Rc::clone(&copied_from_try);
        let entry = real_entry.clone();
        Rc::new(move || {
            let my_gen = gen_cell.get().wrapping_add(1);
            gen_cell.set(my_gen);
            schedule_try_poll_tick(
                Arc::clone(&ctrl),
                Rc::clone(&gen_cell),
                my_gen,
                Rc::clone(&render),
                Rc::clone(&inv),
                Rc::clone(&copied_flag),
                entry.clone(),
                80,
            );
        })
    };
    {
        let ctrl = Arc::clone(&try_ctrl);
        let cfg_ref = Rc::clone(&current_cfg);
        let gen_cell = Rc::clone(&try_poll_gen);
        let render = Rc::clone(&render_try_snap);
        let start_b = try_start_btn.clone();
        let cancel_b = try_cancel_btn.clone();
        let status_l = try_status_lbl.clone();
        let err_l = try_err_lbl.clone();
        let clear_b = try_clear_btn.clone();
        let poll = Rc::clone(&schedule_try_poll);
        try_start_btn.connect_clicked(move |_| {
            let ticket = match ctrl.reserve_start_ticket() {
                Ok(t) => t,
                Err(msg) => {
                    err_l.set_text(&msg);
                    err_l.set_visible(true);
                    clear_b.set_visible(true);
                    return;
                }
            };
            let my_gen = gen_cell.get().wrapping_add(1);
            gen_cell.set(my_gen);
            start_b.set_sensitive(false);
            cancel_b.set_visible(true);
            status_l.set_text("正在打开麦克风…");
            status_l.set_visible(true);
            err_l.set_visible(false);

            let cfg_snap = cfg_ref.borrow().clone();
            let ctrl_bg = Arc::clone(&ctrl);
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let learning = default_stats_path()
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(|d| d.join("learning.json"))
                    .and_then(|p| miaotype_core::LearningStore::load_or_error(&p).ok());
                let res = ctrl_bg.start_with_ticket(ticket, cfg_snap, learning);
                let _ = tx.send(res);
            });

            let ctrl_ui = Arc::clone(&ctrl);
            let gen_ui = Rc::clone(&gen_cell);
            let render_ui = Rc::clone(&render);
            let start_ui = start_b.clone();
            let err_ui = err_l.clone();
            let clear_ui = clear_b.clone();
            let poll_ui = Rc::clone(&poll);
            glib::timeout_add_local(Duration::from_millis(20), move || match rx.try_recv() {
                Ok(res) => {
                    if gen_ui.get() != my_gen {
                        if let Ok(snap) = res {
                            ctrl_ui.cancel_if_generation(snap.generation);
                        }
                        return glib::ControlFlow::Break;
                    }
                    start_ui.set_sensitive(true);
                    match res {
                        Ok(snap) => {
                            render_ui(&snap);
                            poll_ui();
                        }
                        Err(msg) => {
                            render_ui(&ctrl_ui.snapshot());
                            err_ui.set_text(&msg);
                            err_ui.set_visible(true);
                            clear_ui.set_visible(true);
                        }
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if gen_ui.get() != my_gen {
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if gen_ui.get() == my_gen {
                        start_ui.set_sensitive(true);
                    }
                    glib::ControlFlow::Break
                }
            });
        });
    }
    {
        let ctrl = Arc::clone(&try_ctrl);
        let gen_cell = Rc::clone(&try_poll_gen);
        let render = Rc::clone(&render_try_snap);
        let stop_b = try_stop_btn.clone();
        let status_l = try_status_lbl.clone();
        let err_l = try_err_lbl.clone();
        let clear_b = try_clear_btn.clone();
        let poll = Rc::clone(&schedule_try_poll);
        try_stop_btn.connect_clicked(move |_| {
            let my_gen = gen_cell.get().wrapping_add(1);
            gen_cell.set(my_gen);
            stop_b.set_sensitive(false);
            status_l.set_text("正在停止录音并识别…");
            status_l.set_visible(true);

            let ctrl_bg = Arc::clone(&ctrl);
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let res = ctrl_bg.stop_and_transcribe();
                let _ = tx.send(res);
            });

            let gen_ui = Rc::clone(&gen_cell);
            let render_ui = Rc::clone(&render);
            let stop_ui = stop_b.clone();
            let err_ui = err_l.clone();
            let clear_ui = clear_b.clone();
            let poll_ui = Rc::clone(&poll);
            glib::timeout_add_local(Duration::from_millis(20), move || match rx.try_recv() {
                Ok(res) => {
                    stop_ui.set_sensitive(true);
                    if gen_ui.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    match res {
                        Ok(snap) => {
                            render_ui(&snap);
                            poll_ui();
                        }
                        Err(msg) => {
                            err_ui.set_text(&msg);
                            err_ui.set_visible(true);
                            clear_ui.set_visible(true);
                        }
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if gen_ui.get() != my_gen {
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    stop_ui.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            });
        });
    }
    {
        let ctrl = Arc::clone(&try_ctrl);
        let gen_cell = Rc::clone(&try_poll_gen);
        let render = Rc::clone(&render_try_snap);
        try_cancel_btn.connect_clicked(move |_| {
            gen_cell.set(gen_cell.get().wrapping_add(1));
            let snap = ctrl.cancel();
            render(&snap);
        });
    }
    {
        let ctrl = Arc::clone(&try_ctrl);
        let gen_cell = Rc::clone(&try_poll_gen);
        let render = Rc::clone(&render_try_snap);
        let copied_flag = Rc::clone(&copied_from_try);
        let entry = real_entry.clone();
        let inv = Rc::clone(&invalidate_preview);
        try_clear_btn.connect_clicked(move |_| {
            gen_cell.set(gen_cell.get().wrapping_add(1));
            let snap = ctrl.clear();
            render(&snap);
            if copied_flag.replace(false) {
                entry.set_text("");
                inv();
            }
        });
    }
    {
        let last_orig = Rc::clone(&last_try_orig);
        let copied_flag = Rc::clone(&copied_from_try);
        let entry = real_entry.clone();
        try_fill_btn.connect_clicked(move |_| {
            if let Some(text) = last_orig.borrow().as_ref() {
                entry.set_text(text);
                copied_flag.set(true);
            }
        });
    }

    {
        let inv = Rc::clone(&invalidate_preview);
        let copied_flag = Rc::clone(&copied_from_try);
        real_entry.connect_changed(move |e| {
            // Keep `copied_flag` set even after minor edits to copied try-dictate text
            // so page switch/hide/lock/clear still wipes it; reset only when cleared empty.
            if e.text().trim().is_empty() {
                copied_flag.set(false);
            }
            inv();
        });
    }
    let execute_preview: Rc<dyn Fn()> = {
        let cfg_ref = Rc::clone(&current_cfg);
        let entry = real_entry.clone();
        let out_lbl = real_output.clone();
        let run_b = run_btn.clone();
        let cancel_b = cancel_btn.clone();
        let confirm_b = confirm_remote_btn.clone();
        let cancel_rem_b = cancel_remote_btn.clone();
        let cancel_slot = Rc::clone(&active_preview_cancel);
        let gen_cell = Rc::clone(&active_preview_gen);
        Rc::new(move || {
            let input_text = entry.text().to_string();
            if input_text.trim().is_empty() {
                out_lbl.set_text("请输入要试跑的样本文字");
                return;
            }
            if let Some(prev) = cancel_slot.borrow_mut().take() {
                prev.store(true, Ordering::Release);
            }
            let my_gen = gen_cell.get().wrapping_add(1);
            gen_cell.set(my_gen);
            let cancel_flag = Arc::new(AtomicBool::new(false));
            *cancel_slot.borrow_mut() = Some(Arc::clone(&cancel_flag));
            run_b.set_visible(true);
            run_b.set_sensitive(false);
            confirm_b.set_visible(false);
            cancel_rem_b.set_visible(false);
            cancel_b.set_sensitive(true);
            out_lbl.set_text("正在试跑当前档与相邻档…");

            let cfg_snap = cfg_ref.borrow().clone();
            let (tx, rx) = mpsc::channel();
            let flag_bg = Arc::clone(&cancel_flag);
            std::thread::spawn(move || {
                let learning = default_stats_path()
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(|d| d.join("learning.json"))
                    .and_then(|p| miaotype_core::LearningStore::load_or_error(&p).ok());
                let provider = cfg_snap
                    .polish
                    .as_ref()
                    .filter(|p| p.enabled)
                    .and_then(|p| OpenAiCompatibleProvider::from_config(p).ok());
                let provider_ref = provider.as_ref().map(|p| p as &dyn PolishProvider);
                let res = run_real_style_preview(
                    &input_text,
                    &cfg_snap,
                    learning.as_ref(),
                    provider_ref,
                    Some(flag_bg.as_ref()),
                );
                let _ = tx.send(res);
            });

            let out_ui = out_lbl.clone();
            let run_ui = run_b.clone();
            let cancel_ui = cancel_b.clone();
            let slot_ui = Rc::clone(&cancel_slot);
            let gen_ui = Rc::clone(&gen_cell);
            glib::timeout_add_local(Duration::from_millis(40), move || match rx.try_recv() {
                Ok(res) => {
                    if gen_ui.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    run_ui.set_sensitive(true);
                    cancel_ui.set_sensitive(false);
                    if slot_ui
                        .borrow()
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, &cancel_flag))
                    {
                        *slot_ui.borrow_mut() = None;
                    }
                    if cancel_flag.load(Ordering::Acquire) {
                        out_ui.set_text("已取消预览");
                        return glib::ControlFlow::Break;
                    }
                    match res {
                        Ok(resp) => {
                            let mut lines = Vec::new();
                            if let Some(notice) = resp.remote_notice {
                                lines.push(notice);
                            }
                            for item in resp.items {
                                let tag = if item.is_current { "（当前）" } else { "" };
                                let risk = if item.risk_flagged {
                                    " · ⚠ 需核对"
                                } else {
                                    ""
                                };
                                lines.push(format!(
                                    "[{:?}{tag}] {} · {} · {}ms{risk}\n{}",
                                    item.conciseness,
                                    item.polish_status.short_label(),
                                    item.diff_summary,
                                    item.elapsed_ms,
                                    item.text
                                ));
                            }
                            out_ui.set_text(&lines.join("\n\n"));
                        }
                        Err(err) => out_ui.set_text(&err),
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if gen_ui.get() != my_gen {
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if gen_ui.get() == my_gen {
                        run_ui.set_sensitive(true);
                        cancel_ui.set_sensitive(false);
                    }
                    glib::ControlFlow::Break
                }
            });
        })
    };
    {
        let cfg_ref = Rc::clone(&current_cfg);
        let run_b = run_btn.clone();
        let confirm_b = confirm_remote_btn.clone();
        let cancel_rem_b = cancel_remote_btn.clone();
        let out_lbl = real_output.clone();
        let exec = Rc::clone(&execute_preview);
        run_btn.connect_clicked(move |_| {
            let needs_remote_confirm = cfg_ref
                .borrow()
                .polish
                .as_ref()
                .is_some_and(|p| p.enabled && p.is_remote() && p.allow_remote);
            if needs_remote_confirm {
                run_b.set_visible(false);
                confirm_b.set_visible(true);
                cancel_rem_b.set_visible(true);
                out_lbl.set_text(
                    "将发送到已授权的远端整理服务（不含个人示例、提示词或未命中词表）。请确认是否继续。",
                );
                return;
            }
            exec();
        });
    }
    {
        let exec = Rc::clone(&execute_preview);
        confirm_remote_btn.connect_clicked(move |_| exec());
    }
    {
        let run_b = run_btn.clone();
        let confirm_b = confirm_remote_btn.clone();
        let cancel_rem_b = cancel_remote_btn.clone();
        let out_lbl = real_output.clone();
        cancel_remote_btn.connect_clicked(move |_| {
            run_b.set_visible(true);
            confirm_b.set_visible(false);
            cancel_rem_b.set_visible(false);
            out_lbl.set_text("已取消远端试跑。");
        });
    }
    {
        let cancel_slot = Rc::clone(&active_preview_cancel);
        let gen_cell = Rc::clone(&active_preview_gen);
        let run_b = run_btn.clone();
        let cancel_b = cancel_btn.clone();
        let out_lbl = real_output.clone();
        cancel_btn.connect_clicked(move |_| {
            gen_cell.set(gen_cell.get().wrapping_add(1));
            if let Some(flag) = cancel_slot.borrow_mut().take() {
                flag.store(true, Ordering::Release);
            }
            run_b.set_sensitive(true);
            cancel_b.set_sensitive(false);
            out_lbl.set_text("已取消预览");
        });
    }

    // Preset + semantic formatting + advanced switches card
    let fmt_card = GtkBox::new(Orientation::Vertical, 4);
    fmt_card.add_css_class("miao-card");
    let (preset_row, preset_switch) = switch_row("AI 输入预设（保留“先分析、暂时不要改”）", None);
    fmt_card.append(&preset_row);
    let (sem_row, sem_switch) = switch_row("按语义自然分段与引述", None);
    sem_row.set_tooltip_text(Some("长口述自动换段，直接引述与报错自动补中文引号"));
    fmt_card.append(&sem_row);

    let adv_expander = Expander::new(Some("高级整理选项"));
    let adv_box = GtkBox::new(Orientation::Vertical, 2);
    let (clean_row, clean_switch) = switch_row("清理纯口癖", None);
    let (dedupe_row, dedupe_switch) = switch_row("合并卡顿重复", None);
    let (reorder_row, reorder_switch) = switch_row("允许高档微调语序", None);
    let (merge_row, merge_switch) = switch_row("合并明确口语改口", None);
    let (lists_row, lists_switch) = switch_row("自动整理明确列举为列表", None);
    let (para_row, para_switch) = switch_row("长口述自动换行分段", None);
    for r in [
        clean_row,
        dedupe_row,
        reorder_row,
        merge_row,
        lists_row,
        para_row,
    ] {
        adv_box.append(&r);
    }
    adv_expander.set_child(Some(&adv_box));
    fmt_card.append(&adv_expander);
    page.append(&fmt_card);

    let update_preview = {
        let preview_raw = preview_raw.clone();
        let preview_out = preview_out.clone();
        Rc::new(move |style: &miaotype_core::StyleConfig| {
            let c_idx = conciseness_to_scale(style.conciseness) as usize;
            let t_idx = tone_to_scale(style.tone) as usize;
            for (i, lbl) in c_tick_labels.iter().enumerate() {
                if i == c_idx {
                    lbl.add_css_class("miao-tick-active");
                } else {
                    lbl.remove_css_class("miao-tick-active");
                }
            }
            for (i, lbl) in t_tick_labels.iter().enumerate() {
                if i == t_idx {
                    lbl.add_css_class("miao-tick-active");
                } else {
                    lbl.remove_css_class("miao-tick-active");
                }
            }
            let (raw, out) = style_preview_sample(style);
            preview_raw.set_text(&format!("口述：{raw}"));
            preview_out.set_text(&format!("整理：{out}"));
        })
    };

    {
        let cfg_ref = Rc::clone(&current_cfg);
        let syncing = Rc::clone(&syncing);
        let commit = Rc::clone(&commit_config);
        let update_preview = Rc::clone(&update_preview);
        c_scale.connect_value_changed(move |sc| {
            if syncing.get() {
                return;
            }
            let mut next = cfg_ref.borrow().clone();
            let chosen = scale_to_conciseness(sc.value());
            if next.style.conciseness == chosen {
                return;
            }
            next.style.conciseness = chosen;
            update_preview(&next.style);
            commit(next);
        });
    }

    {
        let cfg_ref = Rc::clone(&current_cfg);
        let syncing = Rc::clone(&syncing);
        let commit = Rc::clone(&commit_config);
        let update_preview = Rc::clone(&update_preview);
        t_scale.connect_value_changed(move |sc| {
            if syncing.get() {
                return;
            }
            let mut next = cfg_ref.borrow().clone();
            let chosen = scale_to_tone(sc.value());
            if next.style.tone == chosen {
                return;
            }
            next.style.tone = chosen;
            update_preview(&next.style);
            commit(next);
        });
    }

    macro_rules! wire_style_bool {
        ($sw:expr, $field:ident) => {{
            let cfg_ref = Rc::clone(&current_cfg);
            let syncing = Rc::clone(&syncing);
            let commit = Rc::clone(&commit_config);
            $sw.connect_state_set(move |_, active| {
                if syncing.get() {
                    return glib::Propagation::Proceed;
                }
                let mut next = cfg_ref.borrow().clone();
                if next.style.$field != active {
                    next.style.$field = active;
                    commit(next);
                }
                glib::Propagation::Proceed
            });
        }};
    }
    {
        let cfg_ref = Rc::clone(&current_cfg);
        let syncing = Rc::clone(&syncing);
        let commit = Rc::clone(&commit_config);
        preset_switch.connect_state_set(move |_, active| {
            if syncing.get() {
                return glib::Propagation::Proceed;
            }
            let mut next = cfg_ref.borrow().clone();
            let chosen = if active {
                StylePreset::AiPrompt
            } else {
                StylePreset::Default
            };
            if next.style.preset != chosen {
                next.style.preset = chosen;
                commit(next);
            }
            glib::Propagation::Proceed
        });
    }
    wire_style_bool!(sem_switch, semantic_formatting);
    wire_style_bool!(clean_switch, clean_fillers);
    wire_style_bool!(dedupe_switch, dedupe_repetition);
    wire_style_bool!(reorder_switch, allow_reorder);
    wire_style_bool!(merge_switch, merge_self_corrections);
    wire_style_bool!(lists_switch, auto_lists);
    wire_style_bool!(para_switch, auto_paragraphs);

    let real_output_refresh = real_output.clone();
    let inv_refresh = Rc::clone(&invalidate_preview);
    let render_try_refresh = Rc::clone(&render_try_snap);
    let ctrl_refresh = Arc::clone(&try_ctrl);
    let refresh: Rc<dyn Fn(&Config)> = Rc::new(move |cfg| {
        inv_refresh();
        render_try_refresh(&ctrl_refresh.snapshot());
        c_scale.set_value(conciseness_to_scale(cfg.style.conciseness));
        t_scale.set_value(tone_to_scale(cfg.style.tone));
        preset_switch.set_active(cfg.style.preset == StylePreset::AiPrompt);
        sem_switch.set_active(cfg.style.semantic_formatting);
        clean_switch.set_active(cfg.style.clean_fillers);
        dedupe_switch.set_active(cfg.style.dedupe_repetition);
        reorder_switch.set_active(cfg.style.allow_reorder);
        merge_switch.set_active(cfg.style.merge_self_corrections);
        lists_switch.set_active(cfg.style.auto_lists);
        para_switch.set_active(cfg.style.auto_paragraphs);
        let hint = match &cfg.polish {
            Some(p) if p.enabled && p.is_remote() && p.allow_remote => {
                "仅按需运行当前档与相邻档，不会写入学习记录或统计。当前将发送到已授权远端（不含个人示例、提示词或未命中词表）。"
            }
            Some(p) if p.enabled && p.is_remote() => {
                "当前为远端地址且未开启 allow_remote，试跑将被拒绝。"
            }
            _ => {
                "仅按需运行当前档与相邻档，不会写入学习记录或统计（使用本机模型或未启用整理模型）。"
            }
        };
        real_output_refresh.set_text(hint);
        update_preview(&cfg.style);
    });

    let clear_try_and_preview: Rc<dyn Fn()> = {
        let ctrl = Arc::clone(&try_ctrl);
        let gen_cell = Rc::clone(&try_poll_gen);
        let render = Rc::clone(&render_try_snap);
        let copied_flag = Rc::clone(&copied_from_try);
        let entry = real_entry.clone();
        let inv = Rc::clone(&invalidate_preview);
        Rc::new(move || {
            gen_cell.set(gen_cell.get().wrapping_add(1));
            let snap = ctrl.clear();
            render(&snap);
            if copied_flag.replace(false) {
                entry.set_text("");
                inv();
            }
        })
    };

    (page, refresh, clear_try_and_preview)
}

/// Map [`Conciseness`] onto discrete slider position (`0.0`..=`4.0`).
pub fn conciseness_to_scale(c: Conciseness) -> f64 {
    match c {
        Conciseness::Verbatim => 0.0,
        Conciseness::Light => 1.0,
        Conciseness::Natural => 2.0,
        Conciseness::Concise => 3.0,
        Conciseness::Structured => 4.0,
    }
}

/// Map a slider value onto the nearest [`Conciseness`].
pub fn scale_to_conciseness(v: f64) -> Conciseness {
    match v.round() as i32 {
        i32::MIN..=0 => Conciseness::Verbatim,
        1 => Conciseness::Light,
        2 => Conciseness::Natural,
        3 => Conciseness::Concise,
        _ => Conciseness::Structured,
    }
}

/// Map [`Tone`] onto discrete slider position (`0.0`, `1.0`, `2.0`).
pub fn tone_to_scale(t: Tone) -> f64 {
    match t {
        Tone::Casual => 0.0,
        Tone::Balanced => 1.0,
        Tone::Formal => 2.0,
    }
}

/// Map a slider value onto the nearest [`Tone`].
pub fn scale_to_tone(v: f64) -> Tone {
    match v.round() as i32 {
        i32::MIN..=0 => Tone::Casual,
        1 => Tone::Balanced,
        _ => Tone::Formal,
    }
}

pub fn conciseness_label(c: Conciseness) -> &'static str {
    match c {
        Conciseness::Verbatim => "原声保留",
        Conciseness::Light => "轻度清理",
        Conciseness::Natural => "自然顺句",
        Conciseness::Concise => "精简表达",
        Conciseness::Structured => "深度整理",
    }
}

pub fn tone_label(t: Tone) -> &'static str {
    match t {
        Tone::Casual => "活泼口语",
        Tone::Balanced => "平和适中",
        Tone::Formal => "正式严谨",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_asr::{AsrEngine, AsrError};
    use miaotype_audio::FakeAudioCapture;
    use miaotype_runtime::TryAsrLoaderFn;
    use std::time::Duration;

    struct FakeAsr;
    impl AsrEngine for FakeAsr {
        fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, AsrError> {
            Ok("呃，检查 code 和 tool call。".to_owned())
        }
    }

    fn find_button(root: &gtk4::Widget, label: &str) -> Option<Button> {
        if let Ok(btn) = root.clone().downcast::<Button>()
            && btn.label().as_deref() == Some(label)
        {
            return Some(btn);
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            if let Some(found) = find_button(&c, label) {
                return Some(found);
            }
            child = c.next_sibling();
        }
        None
    }

    #[test]
    #[ignore = "requires GTK display (e.g. isolated gtk4-broadwayd)"]
    fn try_dictate_gtk_buttons_record_stop_cancel_and_clear_in_isolation() {
        gtk4::init().expect("init gtk4");
        let pcm: Vec<f32> = (0..2560).map(|i| ((i as f32 * 0.1).sin()) * 0.4).collect();
        let capture = Arc::new(FakeAudioCapture::with_chunks(vec![pcm]));
        let loader: TryAsrLoaderFn = Arc::new(|_cfg, _hw| Ok(Arc::new(FakeAsr)));
        let ctrl = Arc::new(TryDictateController::with_deps(
            capture.clone(),
            loader,
            Duration::from_secs(5),
        ));

        let cfg = Rc::new(RefCell::new(Config::default()));
        let syncing = Rc::new(Cell::new(false));
        let commit: Rc<dyn Fn(Config)> = Rc::new(|_| {});
        let (page, refresh, _clear_try) =
            build_style_page_with_try_dictate(cfg.clone(), syncing, commit, ctrl.clone());
        refresh(&cfg.borrow());
        let root: gtk4::Widget = page.upcast();

        let start_btn = find_button(&root, "试说一次").expect("start button");
        let cancel_btn = find_button(&root, "取消").expect("cancel button");
        let clear_btn = find_button(&root, "清除结果").expect("clear button");
        assert!(start_btn.is_visible());
        assert_eq!(
            capture.active_streams(),
            0,
            "must never auto-record on mount"
        );

        start_btn.emit_clicked();
        // `start_with_ticket` runs off the GTK main thread; pump briefly until Recording.
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while ctrl.snapshot().phase != TryDictatePhase::Recording {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for background start"
            );
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(capture.active_streams(), 1);
        assert_eq!(ctrl.snapshot().phase, TryDictatePhase::Recording);

        cancel_btn.emit_clicked();
        assert_eq!(capture.active_streams(), 0);
        assert_eq!(ctrl.snapshot().phase, TryDictatePhase::Cancelled);

        clear_btn.emit_clicked();
        assert_eq!(ctrl.snapshot().phase, TryDictatePhase::Idle);
    }
}
