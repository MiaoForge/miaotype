//! Shared reusable GTK4 widgets and helper controls for settings pages.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Label, Orientation, PolicyType, ScrolledWindow, Switch};
use miaotype_core::Config;

pub(super) fn wrap_page_scroll(page: &GtkBox) -> ScrolledWindow {
    ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(page)
        .build()
}

pub(super) fn row_divider() -> GtkBox {
    let div = GtkBox::new(Orientation::Horizontal, 0);
    div.add_css_class("miao-row-divider");
    div
}

pub(super) fn metric_card(
    label: &str,
    number: &str,
    unit: &str,
    value_class: Option<&str>,
) -> (GtkBox, Label, Label) {
    let card = GtkBox::new(Orientation::Vertical, 6);
    card.add_css_class("miao-card");
    let lbl = Label::new(Some(label));
    lbl.add_css_class("miao-metric-label");
    lbl.set_halign(Align::Start);

    let val_row = GtkBox::new(Orientation::Horizontal, 5);
    val_row.set_halign(Align::Start);
    val_row.set_valign(Align::End);
    let num = Label::new(Some(number));
    num.add_css_class("miao-metric-num");
    if let Some(cls) = value_class {
        num.add_css_class(cls);
    }
    num.set_valign(Align::End);
    let unit_lbl = Label::new(Some(unit));
    unit_lbl.add_css_class("miao-metric-unit");
    unit_lbl.set_valign(Align::End);
    val_row.append(&num);
    val_row.append(&unit_lbl);

    card.append(&lbl);
    card.append(&val_row);
    (card, num, unit_lbl)
}

pub(super) fn quick_jump_card(title: &str, subtitle: &str) -> (Button, Label) {
    let btn = Button::new();
    btn.add_css_class("miao-card-clickable");
    let inner = GtkBox::new(Orientation::Vertical, 4);
    let row = GtkBox::new(Orientation::Horizontal, 6);
    let t = Label::new(Some(title));
    t.add_css_class("miao-card-title");
    t.set_hexpand(true);
    t.set_halign(Align::Start);
    let arrow = Label::new(Some("→"));
    arrow.add_css_class("miao-muted");
    row.append(&t);
    row.append(&arrow);
    let s = Label::new(Some(subtitle));
    s.add_css_class("miao-muted");
    s.set_halign(Align::Start);
    inner.append(&row);
    inner.append(&s);
    btn.set_child(Some(&inner));
    (btn, s)
}

pub(super) fn scale_tick_labels(labels: &[&str; 3]) -> (GtkBox, [Label; 3]) {
    let row = GtkBox::new(Orientation::Horizontal, 0);
    let left = Label::new(Some(labels[0]));
    left.add_css_class("miao-tick");
    left.set_halign(Align::Start);
    left.set_hexpand(true);

    let mid = Label::new(Some(labels[1]));
    mid.add_css_class("miao-tick");
    mid.set_halign(Align::Center);
    mid.set_hexpand(true);

    let right = Label::new(Some(labels[2]));
    right.add_css_class("miao-tick");
    right.set_halign(Align::End);
    right.set_hexpand(true);

    row.append(&left);
    row.append(&mid);
    row.append(&right);
    (row, [left, mid, right])
}

pub(super) fn bind_bool_switch(
    sw: &Switch,
    cfg_ref: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit: Rc<dyn Fn(Config)>,
    getter: fn(&Config) -> bool,
    setter: fn(&mut Config, bool),
) {
    sw.connect_state_set(move |_, active| {
        if syncing.get() {
            return glib::Propagation::Proceed;
        }
        let mut next = cfg_ref.borrow().clone();
        if getter(&next) != active {
            setter(&mut next, active);
            commit(next);
        }
        glib::Propagation::Proceed
    });
}

pub(super) fn switch_row(title: &str, subtitle: Option<&str>) -> (GtkBox, Switch) {
    let row = GtkBox::new(Orientation::Horizontal, 12);
    let text_col = GtkBox::new(Orientation::Vertical, 2);
    text_col.set_hexpand(true);
    let t = Label::new(Some(title));
    t.add_css_class("miao-card-title");
    t.set_halign(Align::Start);
    text_col.append(&t);
    if let Some(sub) = subtitle {
        let s = Label::new(Some(sub));
        s.add_css_class("miao-muted");
        s.set_halign(Align::Start);
        s.set_wrap(true);
        text_col.append(&s);
    }
    let sw = Switch::new();
    sw.add_css_class("miao-switch");
    sw.set_valign(Align::Center);
    row.append(&text_col);
    row.append(&sw);
    (row, sw)
}

pub(super) fn set_dot_state(dot: &GtkBox, ok: bool) {
    if ok {
        dot.add_css_class("miao-dot-ok");
        dot.remove_css_class("miao-dot-warn");
    } else {
        dot.add_css_class("miao-dot-warn");
        dot.remove_css_class("miao-dot-ok");
    }
}

pub(super) fn default_config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("miaotype");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(home).join(".config").join("miaotype");
    }
    PathBuf::from(".config").join("miaotype")
}

pub(super) fn open_external_target(target: String) {
    thread::spawn(move || {
        let _ = std::process::Command::new("xdg-open")
            .arg(&target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    });
}

pub(super) fn build_duration_seg_row(
    title: &str,
    options: &[u64],
    cfg_ref: Rc<RefCell<Config>>,
    commit: Rc<dyn Fn(Config)>,
    getter: fn(&Config) -> u64,
    setter: fn(&mut Config, u64),
) -> (GtkBox, Rc<Vec<(u64, Button)>>) {
    let row = GtkBox::new(Orientation::Horizontal, 12);
    let lbl = Label::new(Some(title));
    lbl.add_css_class("miao-card-title");
    lbl.set_hexpand(true);
    lbl.set_halign(Align::Start);
    lbl.set_valign(Align::Center);
    row.append(&lbl);

    let seg_group = GtkBox::new(Orientation::Horizontal, 2);
    seg_group.add_css_class("miao-seg-group");
    seg_group.set_valign(Align::Center);
    let buttons: Rc<Vec<(u64, Button)>> = Rc::new(
        options
            .iter()
            .map(|&secs| {
                let label = if secs == 0 {
                    "不限时".to_owned()
                } else {
                    format!("{secs}s")
                };
                let btn = Button::with_label(&label);
                btn.add_css_class("miao-seg-btn");
                seg_group.append(&btn);
                (secs, btn)
            })
            .collect(),
    );
    for &(secs, ref btn) in buttons.iter() {
        let cfg_c = Rc::clone(&cfg_ref);
        let commit_c = Rc::clone(&commit);
        btn.connect_clicked(move |_| {
            let mut next = cfg_c.borrow().clone();
            if getter(&next) != secs {
                setter(&mut next, secs);
                commit_c(next);
            }
        });
    }
    row.append(&seg_group);
    (row, buttons)
}

pub(super) fn sync_duration_seg(buttons: &[(u64, Button)], active_secs: u64) {
    for (secs, btn) in buttons {
        if *secs == active_secs {
            btn.add_css_class("miao-seg-active");
        } else {
            btn.remove_css_class("miao-seg-active");
        }
    }
}
