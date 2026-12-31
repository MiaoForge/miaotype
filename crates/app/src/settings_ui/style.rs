//! Settings page 2: Expression style sliders and 0ms live preview.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Label, Orientation, PositionType, Scale};
use miaotype_core::{Conciseness, Config, Tone, style_preview_sample};

use super::ConfigRefresh;
use super::widgets::{scale_tick_labels, switch_row};

pub(super) fn build_style_page(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
) -> (GtkBox, ConfigRefresh) {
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

    let c_scale = Scale::with_range(Orientation::Horizontal, 0.0, 2.0, 1.0);
    c_scale.add_css_class("miao-settings-scale");
    c_scale.set_draw_value(false);
    c_scale.set_round_digits(0);
    c_scale.set_increments(1.0, 1.0);
    for v in [0.0, 1.0, 2.0] {
        c_scale.add_mark(v, PositionType::Bottom, None);
    }
    let (c_ticks_row, c_tick_labels) = scale_tick_labels(&["原汁原味", "轻度顺句", "干练精简"]);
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
    preview.append(&preview_raw);
    preview.append(&preview_out);
    main_card.append(&preview);
    page.append(&main_card);

    // Single-row natural formatting switch card
    let fmt_card = GtkBox::new(Orientation::Vertical, 0);
    fmt_card.add_css_class("miao-card");
    let (sem_row, sem_switch) = switch_row("按语义自然分段与引述", None);
    sem_row.set_tooltip_text(Some("长口述自动换段，直接引述与报错自动补中文引号"));
    fmt_card.append(&sem_row);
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

    {
        let cfg_ref = Rc::clone(&current_cfg);
        let syncing = Rc::clone(&syncing);
        let commit = Rc::clone(&commit_config);
        sem_switch.connect_state_set(move |_, active| {
            if syncing.get() {
                return glib::Propagation::Proceed;
            }
            let mut next = cfg_ref.borrow().clone();
            if next.style.semantic_formatting != active {
                next.style.semantic_formatting = active;
                commit(next);
            }
            glib::Propagation::Proceed
        });
    }

    let refresh: Rc<dyn Fn(&Config)> = Rc::new(move |cfg| {
        c_scale.set_value(conciseness_to_scale(cfg.style.conciseness));
        t_scale.set_value(tone_to_scale(cfg.style.tone));
        sem_switch.set_active(cfg.style.semantic_formatting);
        update_preview(&cfg.style);
    });

    (page, refresh)
}

/// Map [`Conciseness`] onto discrete slider position (`0.0`, `1.0`, `2.0`).
pub fn conciseness_to_scale(c: Conciseness) -> f64 {
    match c {
        Conciseness::Verbatim => 0.0,
        Conciseness::Light => 1.0,
        Conciseness::Concise => 2.0,
    }
}

/// Map a slider value onto the nearest [`Conciseness`].
pub fn scale_to_conciseness(v: f64) -> Conciseness {
    match v.round() as i32 {
        i32::MIN..=0 => Conciseness::Verbatim,
        1 => Conciseness::Light,
        _ => Conciseness::Concise,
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
        Conciseness::Verbatim => "原汁原味",
        Conciseness::Light => "轻度顺句",
        Conciseness::Concise => "干练精简",
    }
}

pub fn tone_label(t: Tone) -> &'static str {
    match t {
        Tone::Casual => "活泼口语",
        Tone::Balanced => "平和适中",
        Tone::Formal => "正式严谨",
    }
}
