//! Four-page GTK4 "喵言设置" window (`MiaoType Settings`).
//!
//! Decoupled from [`crate::runtime::DaemonRuntime`] via [`SettingsBackend`] so the
//! same UI can run live against `miaotyped` or read-only via `--demo-ui settings`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::autostart::{is_autostart_available, is_autostart_enabled, set_autostart_enabled};
use gtk4::gdk::Texture;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, CssProvider, Entry,
    FlowBox, HeaderBar, Image, Label, Orientation, PolicyType, PositionType, ProgressBar, Scale,
    ScrolledWindow, SelectionMode, Stack, StackTransitionType, Switch,
};
use miaotype_asr::{inspect_qwen3_asr_model_dir, probe_sherpa_runtime};
use miaotype_audio::probe_audio_capability;
use miaotype_core::{
    Conciseness, Config, DownloadProgress, ModelKind, Tone, UsageStats, builtin_model_catalog,
    default_models_dir, download_model, format_bytes_human, is_model_installed,
    style_preview_sample,
};
use miaotype_delivery::{DeliveryBackend, WaylandDeliveryBackend};

const SYMBOLIC_ICON_SVG: &str = include_str!("../../../assets/icons/miaotype-symbolic.svg");

const SETTINGS_CSS: &str = r#"
window.miao-settings-window {
    background-image: none;
    background-color: #12141E;
    color: #F8FAFC;
    border: 1px solid rgba(255, 255, 255, 0.08);
}

headerbar.miao-headerbar {
    background-image: none;
    background-color: #12141E;
    border: none;
    border-bottom: 1px solid rgba(255, 255, 255, 0.06);
    box-shadow: none;
    min-height: 36px;
    padding: 0 10px;
}

headerbar.miao-headerbar windowcontrols button {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: none;
    box-shadow: none;
    outline: none;
    border-radius: 999px;
    color: #94A3B8;
    min-width: 24px;
    min-height: 24px;
    padding: 0;
    margin: 0 2px;
    transition: all 140ms ease;
}

headerbar.miao-headerbar windowcontrols button:hover {
    background-color: rgba(244, 63, 94, 0.24);
    color: #FFE4E6;
}

.miao-header-title {
    color: #94A3B8;
    font-size: 12px;
    font-weight: 600;
}

.miao-settings-root {
    background-image: none;
    background-color: #12141E;
    border-top: 1px solid rgba(167, 139, 250, 0.30);
}

.miao-sidebar {
    background-image: none;
    background-color: #151824;
    border-right: 1px solid rgba(255, 255, 255, 0.07);
    padding: 16px 12px 14px 12px;
    min-width: 178px;
}

.miao-brand-title {
    color: #F8FAFC;
    font-size: 13.5px;
    font-weight: 700;
}

.miao-brand-sub {
    color: #64748B;
    font-size: 11px;
}

button.miao-nav-btn {
    background-image: none;
    background-color: transparent;
    border: 1px solid transparent;
    border-left: 3px solid transparent;
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #94A3B8;
    font-size: 13px;
    font-weight: 500;
    padding: 6px 10px;
    min-height: 34px;
    transition: all 140ms ease;
}

button.miao-nav-btn:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.05);
    color: #E2E8F0;
}

button.miao-nav-active {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.18);
    border: 1px solid rgba(167, 139, 250, 0.28);
    border-left: 3px solid #A78BFA;
    color: #EDE9FE;
    font-weight: 600;
}

.miao-status-pill {
    background-image: none;
    background-color: rgba(52, 211, 153, 0.10);
    border: 1px solid rgba(52, 211, 153, 0.28);
    border-radius: 999px;
    color: #6EE7B7;
    font-size: 11.5px;
    padding: 5px 10px;
}

.miao-status-pill-warn {
    background-image: none;
    background-color: rgba(251, 191, 36, 0.10);
    border: 1px solid rgba(251, 191, 36, 0.32);
    color: #FDE68A;
}

.miao-page {
    padding: 20px 24px 20px 24px;
}

.miao-page-title {
    color: #F8FAFC;
    font-size: 18px;
    font-weight: 700;
}

.miao-card {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    box-shadow: none;
    padding: 14px 16px;
}

.miao-card-dictation {
    border-color: rgba(167, 139, 250, 0.36);
}

.miao-card-command {
    border-color: rgba(34, 211, 238, 0.32);
}

button.miao-card-clickable {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    padding: 13px 15px;
    transition: all 140ms ease;
}

button.miao-card-clickable:hover {
    background-image: none;
    background-color: #1E2231;
    border-color: rgba(167, 139, 250, 0.40);
}

.miao-card-title {
    color: #E2E8F0;
    font-size: 13px;
    font-weight: 600;
}

.miao-row-divider {
    background-color: rgba(255, 255, 255, 0.06);
    min-height: 1px;
    margin: 1px 0;
}

.miao-metric-label {
    color: #94A3B8;
    font-size: 12px;
    font-weight: 500;
}

.miao-metric-num {
    color: #F8FAFC;
    font-size: 28px;
    font-weight: 700;
}

.miao-metric-unit {
    color: #94A3B8;
    font-size: 13px;
    font-weight: 500;
    margin-bottom: 4px;
}

.miao-metric-green {
    color: #34D399;
}

.miao-metric-amber {
    color: #FBBF24;
}

.miao-muted {
    color: #94A3B8;
    font-size: 12px;
}

.miao-subtle {
    color: #64748B;
    font-size: 11.5px;
}

.miao-tick {
    color: #64748B;
    font-size: 11.5px;
    font-weight: 500;
    transition: all 140ms ease;
}

.miao-tick-active {
    color: #EDE9FE;
    font-weight: 600;
}

.miao-preview-well {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.07);
    border-left: 3px solid #7B68FF;
    border-radius: 9px;
    padding: 13px 16px;
}

.miao-preview-raw {
    color: #94A3B8;
    font-size: 12.5px;
}

.miao-preview-out {
    color: #F8FAFC;
    font-size: 13.5px;
    font-weight: 500;
}

.miao-chart-bar {
    background-image: none;
    background-color: #2B3046;
    border-radius: 6px 6px 3px 3px;
    min-width: 30px;
    transition: all 140ms ease;
}

.miao-chart-bar:hover {
    background-color: #3B425E;
}

.miao-chart-bar-today {
    background-image: linear-gradient(180deg, #A78BFA, #6366F1);
}

.miao-chart-baseline {
    background-color: rgba(255, 255, 255, 0.06);
    min-height: 1px;
}

.miao-badge-green {
    background-image: none;
    background-color: rgba(52, 211, 153, 0.14);
    border: 1px solid rgba(52, 211, 153, 0.36);
    border-radius: 999px;
    color: #6EE7B7;
    font-size: 11.5px;
    font-weight: 600;
    padding: 3px 9px;
}

.miao-badge-muted {
    background-image: none;
    background-color: rgba(148, 163, 184, 0.12);
    border: 1px solid rgba(148, 163, 184, 0.24);
    border-radius: 999px;
    color: #CBD5E1;
    font-size: 11px;
    padding: 2px 8px;
}

.miao-keycap {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-bottom: 2px solid rgba(255, 255, 255, 0.22);
    border-radius: 7px;
    color: #E2E8F0;
    font-family: "JetBrains Mono", "Fira Code", "Noto Sans Mono", monospace;
    font-size: 11.5px;
    font-weight: 600;
    padding: 3px 9px;
}

.miao-dot-ok {
    background-color: #34D399;
    border-radius: 999px;
    min-width: 8px;
    min-height: 8px;
}

.miao-dot-warn {
    background-color: #FBBF24;
    border-radius: 999px;
    min-width: 8px;
    min-height: 8px;
}

switch.miao-switch {
    min-width: 40px;
    min-height: 22px;
    border-radius: 999px;
    background-image: none;
    background-color: #2A2F42;
    border: 1px solid rgba(255, 255, 255, 0.12);
    padding: 2px;
    box-shadow: none;
    outline: none;
    transition: all 140ms ease;
}

switch.miao-switch:checked {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border-color: rgba(167, 139, 250, 0.65);
}

switch.miao-switch:disabled {
    opacity: 0.45;
}

switch.miao-switch slider {
    min-width: 16px;
    min-height: 16px;
    border-radius: 999px;
    background-image: none;
    background-color: #F8FAFC;
    border: none;
    box-shadow: 0 1px 3px rgba(0, 0, 0, 0.35);
    margin: 0;
    transition: all 140ms ease;
}

entry.miao-entry {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 8px;
    box-shadow: none;
    outline: none;
    color: #F8FAFC;
    padding: 4px 10px;
    min-height: 30px;
    font-size: 12.5px;
    transition: all 140ms ease;
}

entry.miao-entry:focus-within {
    border-color: rgba(167, 139, 250, 0.55);
}

button.miao-btn-accent {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border: none;
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FFFFFF;
    font-size: 12.5px;
    font-weight: 600;
    padding: 5px 12px;
    min-height: 30px;
    transition: all 140ms ease;
}

button.miao-btn-accent:hover {
    background-image: linear-gradient(135deg, #8B7AFF, #6B78E0);
}

button.miao-btn-secondary {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.12);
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

button.miao-btn-secondary:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.12);
}

flowbox,
flowboxchild {
    background-image: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    outline: none;
    padding: 0;
    margin: 0;
}

.miao-chip {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 999px;
    padding: 3px 6px 3px 11px;
    transition: all 140ms ease;
}

.miao-chip:hover {
    background-color: rgba(123, 104, 255, 0.09);
    border-color: rgba(167, 139, 250, 0.45);
}

.miao-chip-label {
    color: #F1F5F9;
    font-size: 12.5px;
    font-weight: 500;
}

button.miao-chip-remove {
    background-image: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #94A3B8;
    font-size: 12px;
    padding: 0 4px;
    min-width: 18px;
    min-height: 18px;
    transition: all 140ms ease;
}

button.miao-chip-remove:hover {
    color: #FCA5A5;
}

.miao-alias-item {
    padding: 7px 4px;
}

.miao-alias-from {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.04);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 6px;
    color: #94A3B8;
    font-size: 12.5px;
    padding: 2px 8px;
}

.miao-alias-arrow {
    color: #A78BFA;
    font-size: 13px;
    font-weight: 600;
}

.miao-alias-to {
    color: #F8FAFC;
    font-size: 13px;
    font-weight: 600;
}

.miao-count-badge {
    background-image: none;
    background-color: rgba(148, 163, 184, 0.12);
    border: 1px solid rgba(148, 163, 184, 0.22);
    border-radius: 999px;
    color: #CBD5E1;
    font-size: 11px;
    font-weight: 600;
    padding: 1px 8px;
}

.miao-empty-hint {
    color: #64748B;
    font-size: 12.5px;
    padding: 8px 2px;
}

button.miao-btn-download {
    min-height: 28px;
    padding: 3px 14px;
}

scale.miao-settings-scale {
    padding: 4px 0;
    outline: none;
}

scale.miao-settings-scale trough {
    background-image: none;
    background-color: #2A2F42;
    border-radius: 999px;
    border: none;
    box-shadow: none;
    min-height: 6px;
}

scale.miao-settings-scale highlight {
    background-image: linear-gradient(90deg, #7B68FF, #A78BFA);
    border-radius: 999px;
    border: none;
}

scale.miao-settings-scale slider {
    background-image: none;
    background-color: #EDE9FE;
    border: 2px solid #7B68FF;
    border-radius: 999px;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.4);
    min-width: 16px;
    min-height: 16px;
    transition: all 140ms ease;
}

scale.miao-settings-scale marks mark indicator {
    background-color: rgba(255, 255, 255, 0.18);
    min-width: 2px;
    min-height: 5px;
}

.miao-diag-panel {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 9px;
    padding: 10px 12px;
}

.miao-error-text {
    color: #FCA5A5;
    font-size: 12px;
}

.miao-model-row {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.03);
    border: 1px solid rgba(255, 255, 255, 0.06);
    border-radius: 9px;
    padding: 9px 11px;
}

progressbar.miao-model-progress trough {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.08);
    border-radius: 999px;
    border: none;
    min-height: 6px;
}

progressbar.miao-model-progress progress {
    background-image: linear-gradient(90deg, #7B68FF, #A78BFA);
    border-radius: 999px;
    border: none;
    min-height: 6px;
}
"#;

/// Backend callbacks backing the settings window (live daemon or read-only demo).
pub struct SettingsBackend {
    pub load_config: Rc<dyn Fn() -> Config>,
    pub save_config: Rc<dyn Fn(Config) -> Result<(), String>>,
    pub load_stats: Rc<dyn Fn() -> UsageStats>,
    pub is_demo: bool,
}

type RefreshFn = Rc<dyn Fn()>;
type ConfigRefresh = Rc<dyn Fn(&Config)>;
type OverviewRefresh = Rc<dyn Fn(&Config, &UsageStats)>;

/// Handle to the lazily shown `MiaoType Settings` window.
pub struct SettingsWindow {
    window: ApplicationWindow,
    refresh: RefreshFn,
    switch_page: Rc<dyn Fn(&str)>,
}

impl SettingsWindow {
    pub fn build(app: &Application, backend: SettingsBackend) -> Self {
        load_settings_css();

        let header_bar = HeaderBar::builder().show_title_buttons(true).build();
        header_bar.add_css_class("miao-headerbar");
        header_bar.set_decoration_layout(Some(":close"));
        let title_widget = Label::new(Some("喵言设置"));
        title_widget.add_css_class("miao-header-title");
        header_bar.set_title_widget(Some(&title_widget));

        let window = ApplicationWindow::builder()
            .application(app)
            .title("MiaoType Settings")
            .default_width(840)
            .default_height(650)
            .resizable(true)
            .hide_on_close(!backend.is_demo)
            .build();
        window.add_css_class("miao-settings-window");
        window.set_titlebar(Some(&header_bar));

        let root = GtkBox::new(Orientation::Horizontal, 0);
        root.add_css_class("miao-settings-root");
        window.set_child(Some(&root));

        let current_cfg = Rc::new(RefCell::new((backend.load_config)()));
        let syncing = Rc::new(Cell::new(false));
        let save_fn = Rc::clone(&backend.save_config);
        let load_cfg_fn = Rc::clone(&backend.load_config);
        let load_stats_fn = Rc::clone(&backend.load_stats);

        let stack = Stack::new();
        stack.set_transition_type(StackTransitionType::Crossfade);
        stack.set_transition_duration(120);
        stack.set_vhomogeneous(false);
        stack.set_hexpand(true);
        stack.set_vexpand(true);

        // Sidebar
        let sidebar = GtkBox::new(Orientation::Vertical, 4);
        sidebar.add_css_class("miao-sidebar");

        let brand = GtkBox::new(Orientation::Horizontal, 9);
        brand.set_margin_bottom(16);
        brand.set_margin_start(4);
        if let Some(icon) = load_symbolic_icon(22) {
            brand.append(&icon);
        }
        let brand_text = GtkBox::new(Orientation::Vertical, 1);
        let title = Label::new(Some("MiaoType 喵言"));
        title.add_css_class("miao-brand-title");
        title.set_halign(Align::Start);
        let sub = Label::new(Some(&format!(
            "v{} · 本地语音草稿",
            env!("CARGO_PKG_VERSION")
        )));
        sub.add_css_class("miao-brand-sub");
        sub.set_halign(Align::Start);
        brand_text.append(&title);
        brand_text.append(&sub);
        brand.append(&brand_text);
        sidebar.append(&brand);

        let nav_specs = [
            ("overview", "◈  总览"),
            ("style", "✦  表达风格"),
            ("shortcuts", "⌘  快捷键与指令"),
            ("glossary", "◫  个人词表"),
            ("models", "◎  本地模型"),
        ];
        let nav_buttons: Rc<Vec<(&'static str, Button)>> = Rc::new(
            nav_specs
                .iter()
                .map(|&(name, label)| {
                    let btn = Button::with_label(label);
                    btn.add_css_class("miao-nav-btn");
                    btn.set_halign(Align::Fill);
                    if let Some(child) = btn.child() {
                        child.set_halign(Align::Start);
                    }
                    sidebar.append(&btn);
                    (name, btn)
                })
                .collect(),
        );

        let spacer = GtkBox::new(Orientation::Vertical, 0);
        spacer.set_vexpand(true);
        sidebar.append(&spacer);

        let sidebar_status = Label::new(Some("● 本地离线就绪"));
        sidebar_status.add_css_class("miao-status-pill");
        sidebar_status.set_halign(Align::Fill);
        sidebar_status.set_justify(gtk4::Justification::Center);
        sidebar.append(&sidebar_status);

        root.append(&sidebar);
        root.append(&stack);

        let switch_page: Rc<dyn Fn(&str)> = {
            let stack = stack.clone();
            let nav_buttons = Rc::clone(&nav_buttons);
            Rc::new(move |page: &str| {
                stack.set_visible_child_name(page);
                for (name, btn) in nav_buttons.iter() {
                    if *name == page {
                        btn.add_css_class("miao-nav-active");
                    } else {
                        btn.remove_css_class("miao-nav-active");
                    }
                }
            })
        };

        for (name, btn) in nav_buttons.iter() {
            let sw = Rc::clone(&switch_page);
            let target = *name;
            btn.connect_clicked(move |_| sw(target));
        }

        // Per-page error labels (synced so whichever page triggers a save error displays it).
        let glossary_error_label = Label::new(None);
        glossary_error_label.add_css_class("miao-error-text");
        glossary_error_label.set_halign(Align::Start);
        glossary_error_label.set_wrap(true);
        glossary_error_label.set_visible(false);

        let models_error_label = Label::new(None);
        models_error_label.add_css_class("miao-error-text");
        models_error_label.set_halign(Align::Start);
        models_error_label.set_wrap(true);
        models_error_label.set_visible(false);

        let error_labels = [glossary_error_label.clone(), models_error_label.clone()];
        let refresh_cell: Rc<RefCell<Option<RefreshFn>>> = Rc::new(RefCell::new(None));

        let commit_config: Rc<dyn Fn(Config)> = {
            let current_cfg = Rc::clone(&current_cfg);
            let save_fn = Rc::clone(&save_fn);
            let refresh_cell = Rc::clone(&refresh_cell);
            Rc::new(move |next: Config| match save_fn(next.clone()) {
                Ok(()) => {
                    *current_cfg.borrow_mut() = next;
                    for lbl in &error_labels {
                        lbl.set_visible(false);
                        lbl.set_text("");
                    }
                    if let Some(rf) = refresh_cell.borrow().as_ref() {
                        rf();
                    }
                }
                Err(msg) => {
                    let text = format!("保存失败：{msg}");
                    for lbl in &error_labels {
                        lbl.set_text(&text);
                        lbl.set_visible(true);
                    }
                }
            })
        };

        // --- Page 1: 总览 ---
        let (overview_page, refresh_overview) = build_overview_page(Rc::clone(&switch_page));
        stack.add_named(&wrap_page_scroll(&overview_page), Some("overview"));

        // --- Page 2: 表达风格 ---
        let (style_page, refresh_style) = build_style_page(
            Rc::clone(&current_cfg),
            Rc::clone(&syncing),
            Rc::clone(&commit_config),
        );
        stack.add_named(&wrap_page_scroll(&style_page), Some("style"));

        // --- Page 3: 快捷键与指令 ---
        let (shortcuts_page, refresh_shortcuts) = build_shortcuts_page(
            Rc::clone(&current_cfg),
            Rc::clone(&syncing),
            Rc::clone(&commit_config),
            backend.is_demo,
        );
        stack.add_named(&wrap_page_scroll(&shortcuts_page), Some("shortcuts"));

        // --- Page 4: 个人词表 ---
        let (glossary_page, refresh_glossary) = build_glossary_page(
            Rc::clone(&current_cfg),
            Rc::clone(&commit_config),
            glossary_error_label,
        );
        stack.add_named(&wrap_page_scroll(&glossary_page), Some("glossary"));

        // --- Page 5: 本地模型 ---
        let (models_page, refresh_models) = build_models_page(
            Rc::clone(&current_cfg),
            Rc::clone(&syncing),
            Rc::clone(&commit_config),
            models_error_label,
        );
        stack.add_named(&wrap_page_scroll(&models_page), Some("models"));

        let refresh: Rc<dyn Fn()> = {
            let current_cfg = Rc::clone(&current_cfg);
            let syncing = Rc::clone(&syncing);
            let sidebar_status = sidebar_status.clone();
            Rc::new(move || {
                let cfg = load_cfg_fn();
                let stats = load_stats_fn();
                *current_cfg.borrow_mut() = cfg.clone();

                let offline = is_fully_offline(&cfg);
                let model_ready = cfg
                    .model_dir
                    .as_deref()
                    .is_some_and(|p| inspect_qwen3_asr_model_dir(p).valid);
                if model_ready && offline {
                    sidebar_status.set_text("● 本地离线就绪");
                    sidebar_status.remove_css_class("miao-status-pill-warn");
                } else if !offline {
                    sidebar_status.set_text("● 已启用远端整理");
                    sidebar_status.add_css_class("miao-status-pill-warn");
                } else {
                    sidebar_status.set_text("● 本地模型待配置");
                    sidebar_status.add_css_class("miao-status-pill-warn");
                }

                syncing.set(true);
                refresh_overview(&cfg, &stats);
                refresh_style(&cfg);
                refresh_shortcuts(&cfg);
                refresh_glossary(&cfg);
                refresh_models(&cfg);
                syncing.set(false);
            })
        };

        *refresh_cell.borrow_mut() = Some(Rc::clone(&refresh));
        switch_page("overview");
        refresh();

        Self {
            window,
            refresh,
            switch_page,
        }
    }

    /// Refresh live config/stats and bring the settings window to the front.
    pub fn present(&self) {
        (self.refresh)();
        self.window.present();
    }

    /// Refresh, switch to `page` (`overview` | `style` | `shortcuts` | `glossary` | `models`), and present.
    pub fn present_page(&self, page: &str) {
        (self.switch_page)(page);
        (self.refresh)();
        self.window.present();
    }
}

fn wrap_page_scroll(page: &GtkBox) -> ScrolledWindow {
    ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(page)
        .build()
}

fn row_divider() -> GtkBox {
    let div = GtkBox::new(Orientation::Horizontal, 0);
    div.add_css_class("miao-row-divider");
    div
}

fn build_overview_page(switch_page: Rc<dyn Fn(&str)>) -> (GtkBox, OverviewRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("总览"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Top 3 metric cards
    let metrics = GtkBox::new(Orientation::Horizontal, 12);
    metrics.set_homogeneous(true);

    let (today_card, today_num, today_unit) = metric_card("今日听写", "0", "字", None);
    let (saved_card, saved_num, saved_unit) = metric_card("累计节省", "0", "秒", None);
    let (offline_card, offline_num, offline_unit) =
        metric_card("本地离线", "100%", "", Some("miao-metric-green"));
    metrics.append(&today_card);
    metrics.append(&saved_card);
    metrics.append(&offline_card);
    page.append(&metrics);

    // 7-day chart card
    let chart_card = GtkBox::new(Orientation::Vertical, 10);
    chart_card.add_css_class("miao-card");
    let chart_title = Label::new(Some("最近 7 天听写"));
    chart_title.add_css_class("miao-card-title");
    chart_title.set_halign(Align::Start);
    chart_card.append(&chart_title);

    let bars_row = GtkBox::new(Orientation::Horizontal, 10);
    bars_row.set_homogeneous(true);
    bars_row.set_margin_top(6);

    let labels_row = GtkBox::new(Orientation::Horizontal, 10);
    labels_row.set_homogeneous(true);

    let bar_slots: Rc<Vec<(GtkBox, Label)>> = Rc::new(
        (0..7)
            .map(|i| {
                // `top_spacer` expands downward so every bar stays anchored to the bottom baseline.
                let bar_area = GtkBox::new(Orientation::Vertical, 0);
                bar_area.set_size_request(-1, 96);
                let top_spacer = GtkBox::new(Orientation::Vertical, 0);
                top_spacer.set_vexpand(true);
                let bar = GtkBox::new(Orientation::Vertical, 0);
                bar.add_css_class("miao-chart-bar");
                if i == 6 {
                    bar.add_css_class("miao-chart-bar-today");
                }
                bar.set_halign(Align::Center);
                bar.set_valign(Align::End);
                bar.set_size_request(30, 8);
                bar_area.append(&top_spacer);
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

                (bar, day_label)
            })
            .collect(),
    );
    let baseline = GtkBox::new(Orientation::Horizontal, 0);
    baseline.add_css_class("miao-chart-baseline");
    chart_card.append(&bars_row);
    chart_card.append(&baseline);
    chart_card.append(&labels_row);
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

    let spacer = GtkBox::new(Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    page.append(&spacer);

    let footer = Label::new(Some("仅本地统计字数与时长，绝不保存任何说话原文"));
    footer.add_css_class("miao-subtle");
    footer.set_halign(Align::Start);
    page.append(&footer);

    let refresh: OverviewRefresh = Rc::new(move |cfg, stats| {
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
            offline_unit.set_text("");
        } else {
            offline_num.set_text("含远端");
            offline_num.remove_css_class("miao-metric-green");
            offline_num.add_css_class("miao-metric-amber");
            offline_unit.set_text("");
        }

        let days = stats.last_7_days(&today);
        let values: Vec<u64> = days.iter().map(|(_, c)| *c).collect();
        let heights = normalize_bar_heights(&values);
        for (idx, (bar, label)) in bar_slots.iter().enumerate() {
            let h = heights.get(idx).copied().unwrap_or(8);
            bar.set_size_request(30, h);
            if let Some((date, chars)) = days.get(idx) {
                label.set_text(&short_date_label(date));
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

fn metric_card(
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

fn quick_jump_card(title: &str, subtitle: &str) -> (Button, Label) {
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

fn build_style_page(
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
    let card_title = Label::new(Some("表达风格微调"));
    card_title.add_css_class("miao-card-title");
    card_title.set_halign(Align::Start);
    main_card.append(&card_title);

    // Conciseness slider
    let c_head = GtkBox::new(Orientation::Horizontal, 8);
    let c_label = Label::new(Some("语言精炼度"));
    c_label.add_css_class("miao-card-title");
    c_label.set_hexpand(true);
    c_label.set_halign(Align::Start);
    let c_value = Label::new(Some("轻度顺句"));
    c_value.add_css_class("miao-muted");
    c_head.append(&c_label);
    c_head.append(&c_value);
    main_card.append(&c_head);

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
    let t_head = GtkBox::new(Orientation::Horizontal, 8);
    t_head.set_margin_top(6);
    let t_label = Label::new(Some("语气严谨度"));
    t_label.add_css_class("miao-card-title");
    t_label.set_hexpand(true);
    t_label.set_halign(Align::Start);
    let t_value = Label::new(Some("平和适中"));
    t_value.add_css_class("miao-muted");
    t_head.append(&t_label);
    t_head.append(&t_value);
    main_card.append(&t_head);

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
    let preview_title = Label::new(Some("实时效果预览"));
    preview_title.add_css_class("miao-subtle");
    preview_title.set_halign(Align::Start);
    let preview_raw = Label::new(None);
    preview_raw.add_css_class("miao-preview-raw");
    preview_raw.set_halign(Align::Start);
    preview_raw.set_wrap(true);
    let preview_out = Label::new(None);
    preview_out.add_css_class("miao-preview-out");
    preview_out.set_halign(Align::Start);
    preview_out.set_wrap(true);
    preview.append(&preview_title);
    preview.append(&preview_raw);
    preview.append(&preview_out);
    main_card.append(&preview);
    page.append(&main_card);

    // Natural formatting & safety card
    let fmt_card = GtkBox::new(Orientation::Vertical, 10);
    fmt_card.add_css_class("miao-card");
    let fmt_title = Label::new(Some("自然排版与保护"));
    fmt_title.add_css_class("miao-card-title");
    fmt_title.set_halign(Align::Start);
    fmt_card.append(&fmt_title);

    let (sem_row, sem_switch) = switch_row(
        "按语义自然分段与引述",
        Some("长口述自动换段，直接引述与报错自动补中文引号"),
    );
    fmt_card.append(&sem_row);
    fmt_card.append(&row_divider());

    let guard_row = GtkBox::new(Orientation::Horizontal, 12);
    let guard_text = GtkBox::new(Orientation::Vertical, 2);
    guard_text.set_hexpand(true);
    let guard_title = Label::new(Some("安全风险守护"));
    guard_title.add_css_class("miao-card-title");
    guard_title.set_halign(Align::Start);
    let guard_sub = Label::new(Some("守住否定词、数字与实体配对"));
    guard_sub.add_css_class("miao-muted");
    guard_sub.set_halign(Align::Start);
    guard_text.append(&guard_title);
    guard_text.append(&guard_sub);
    let guard_badge = Label::new(Some("始终开启"));
    guard_badge.add_css_class("miao-badge-green");
    guard_badge.set_valign(Align::Center);
    guard_row.append(&guard_text);
    guard_row.append(&guard_badge);
    fmt_card.append(&guard_row);

    page.append(&fmt_card);

    let update_preview = {
        let c_value = c_value.clone();
        let t_value = t_value.clone();
        let preview_raw = preview_raw.clone();
        let preview_out = preview_out.clone();
        Rc::new(move |style: &miaotype_core::StyleConfig| {
            c_value.set_text(conciseness_label(style.conciseness));
            t_value.set_text(tone_label(style.tone));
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

fn scale_tick_labels(labels: &[&str; 3]) -> (GtkBox, [Label; 3]) {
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

fn build_shortcuts_page(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
    is_demo: bool,
) -> (GtkBox, ConfigRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("快捷键与指令"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Top two mode cards
    let modes = GtkBox::new(Orientation::Horizontal, 12);
    modes.set_homogeneous(true);

    let dict_card = GtkBox::new(Orientation::Vertical, 8);
    dict_card.add_css_class("miao-card");
    dict_card.add_css_class("miao-card-dictation");
    let dict_top = GtkBox::new(Orientation::Horizontal, 8);
    let dict_title = Label::new(Some("纯听写模式"));
    dict_title.add_css_class("miao-card-title");
    dict_title.set_hexpand(true);
    dict_title.set_halign(Align::Start);
    let dict_badge = Label::new(Some("单击切换"));
    dict_badge.add_css_class("miao-badge-muted");
    dict_top.append(&dict_title);
    dict_top.append(&dict_badge);
    let dict_key = Label::new(Some("右 Alt"));
    dict_key.add_css_class("miao-keycap");
    dict_key.set_halign(Align::Start);
    let dict_sub = Label::new(Some("语音即文本，直出到光标处"));
    dict_sub.add_css_class("miao-muted");
    dict_sub.set_halign(Align::Start);
    dict_sub.set_wrap(true);
    dict_card.append(&dict_top);
    dict_card.append(&dict_key);
    dict_card.append(&dict_sub);

    let cmd_card = GtkBox::new(Orientation::Vertical, 8);
    cmd_card.add_css_class("miao-card");
    cmd_card.add_css_class("miao-card-command");
    let cmd_top = GtkBox::new(Orientation::Horizontal, 8);
    let cmd_title = Label::new(Some("划词语音指令"));
    cmd_title.add_css_class("miao-card-title");
    cmd_title.set_hexpand(true);
    cmd_title.set_halign(Align::Start);
    let cmd_switch = Switch::new();
    cmd_switch.add_css_class("miao-switch");
    cmd_switch.set_valign(Align::Center);
    cmd_top.append(&cmd_title);
    cmd_top.append(&cmd_switch);
    let cmd_key_row = GtkBox::new(Orientation::Horizontal, 6);
    cmd_key_row.set_halign(Align::Start);
    let cmd_key_alt = Label::new(Some("右 Alt"));
    cmd_key_alt.add_css_class("miao-keycap");
    let cmd_key_plus = Label::new(Some("+"));
    cmd_key_plus.add_css_class("miao-muted");
    let cmd_key_space = Label::new(Some("Space"));
    cmd_key_space.add_css_class("miao-keycap");
    cmd_key_row.append(&cmd_key_alt);
    cmd_key_row.append(&cmd_key_plus);
    cmd_key_row.append(&cmd_key_space);
    let cmd_sub = Label::new(Some("划选后说“翻译 / 改写 / 解释”"));
    cmd_sub.add_css_class("miao-muted");
    cmd_sub.set_halign(Align::Start);
    cmd_sub.set_wrap(true);
    cmd_card.append(&cmd_top);
    cmd_card.append(&cmd_key_row);
    cmd_card.append(&cmd_sub);

    modes.append(&dict_card);
    modes.append(&cmd_card);
    page.append(&modes);

    // Middle delivery & system card
    let deliv_card = GtkBox::new(Orientation::Vertical, 12);
    deliv_card.add_css_class("miao-card");
    let deliv_title = Label::new(Some("投递与系统"));
    deliv_title.add_css_class("miao-card-title");
    deliv_title.set_halign(Align::Start);
    deliv_card.append(&deliv_title);

    let (qp_row, qp_switch) = switch_row("自动粘贴到输入框", None);
    let (expand_row, expand_switch) = switch_row("待取时自动展开草稿条", None);
    let (clip_row, clip_switch) = switch_row(
        "直出后 10 秒复制改词提示记词",
        Some("不监控键盘，仅比对主动复制的修正句"),
    );
    let (autostart_row, autostart_switch) = switch_row(
        "开机自动启动",
        Some("登录桌面后自动常驻，并同步启动本地整理模型"),
    );
    let autostart_err = Label::new(None);
    autostart_err.add_css_class("miao-error-text");
    autostart_err.set_halign(Align::Start);
    autostart_err.set_wrap(true);
    autostart_err.set_visible(false);
    deliv_card.append(&qp_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&expand_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&clip_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&autostart_row);
    deliv_card.append(&autostart_err);
    page.append(&deliv_card);

    // Bottom offline quick-ask card
    let ask_card = GtkBox::new(Orientation::Horizontal, 12);
    ask_card.add_css_class("miao-card");
    let ask_left = GtkBox::new(Orientation::Horizontal, 8);
    ask_left.set_hexpand(true);
    ask_left.set_valign(Align::Center);
    let ask_title = Label::new(Some("本地离线快问"));
    ask_title.add_css_class("miao-card-title");
    let ask_badge = Label::new(Some("可选"));
    ask_badge.add_css_class("miao-badge-muted");
    ask_left.append(&ask_title);
    ask_left.append(&ask_badge);
    let ask_switch = Switch::new();
    ask_switch.add_css_class("miao-switch");
    ask_switch.set_valign(Align::Center);
    ask_card.append(&ask_left);
    ask_card.append(&ask_switch);
    page.append(&ask_card);

    bind_bool_switch(
        &cmd_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.features.selection_command_enabled,
        |c, v| c.features.selection_command_enabled = v,
    );
    bind_bool_switch(
        &qp_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.quick_paste_enabled,
        |c, v| c.quick_paste_enabled = v,
    );
    bind_bool_switch(
        &expand_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.auto_expand_draft,
        |c, v| c.auto_expand_draft = v,
    );
    bind_bool_switch(
        &clip_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.features.clipboard_learn_enabled,
        |c, v| c.features.clipboard_learn_enabled = v,
    );
    bind_bool_switch(
        &ask_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.features.offline_quick_ask_enabled,
        |c, v| c.features.offline_quick_ask_enabled = v,
    );

    {
        let syncing = Rc::clone(&syncing);
        let err_lbl = autostart_err.clone();
        autostart_switch.connect_state_set(move |sw, active| {
            if syncing.get() || is_demo {
                return glib::Propagation::Proceed;
            }
            sw.set_sensitive(false);
            err_lbl.set_visible(false);
            err_lbl.set_text("");

            let (tx, rx) = mpsc::channel::<Result<(), String>>();
            thread::spawn(move || {
                let _ = tx.send(set_autostart_enabled(active));
            });

            let sw_poll = sw.clone();
            let syncing_poll = Rc::clone(&syncing);
            let err_poll = err_lbl.clone();
            glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
                Ok(Ok(())) => {
                    sw_poll.set_sensitive(true);
                    glib::ControlFlow::Break
                }
                Ok(Err(msg)) => {
                    syncing_poll.set(true);
                    sw_poll.set_active(!active);
                    syncing_poll.set(false);
                    sw_poll.set_sensitive(true);
                    err_poll.set_text(&format!("设置开机自启失败：{msg}"));
                    err_poll.set_visible(true);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    syncing_poll.set(true);
                    sw_poll.set_active(!active);
                    syncing_poll.set(false);
                    sw_poll.set_sensitive(true);
                    err_poll.set_text("设置开机自启失败：后台任务异常中断");
                    err_poll.set_visible(true);
                    glib::ControlFlow::Break
                }
            });
            glib::Propagation::Proceed
        });
    }

    let refresh: ConfigRefresh = Rc::new(move |cfg| {
        cmd_switch.set_active(cfg.features.selection_command_enabled);
        qp_switch.set_active(cfg.quick_paste_enabled);
        expand_switch.set_active(cfg.auto_expand_draft);
        clip_switch.set_active(cfg.features.clipboard_learn_enabled);
        ask_switch.set_active(cfg.features.offline_quick_ask_enabled);
        if is_demo {
            autostart_switch.set_sensitive(false);
            autostart_switch.set_active(false);
        } else {
            let available = is_autostart_available();
            autostart_switch.set_sensitive(available);
            autostart_switch.set_active(available && is_autostart_enabled());
        }
    });

    (page, refresh)
}

fn bind_bool_switch(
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

fn switch_row(title: &str, subtitle: Option<&str>) -> (GtkBox, Switch) {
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

fn build_glossary_page(
    current_cfg: Rc<RefCell<Config>>,
    commit_config: Rc<dyn Fn(Config)>,
    error_label: Label,
) -> (GtkBox, ConfigRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("个人词表"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Card 1: quick add alias
    let add_card = GtkBox::new(Orientation::Vertical, 9);
    add_card.add_css_class("miao-card");
    let add_title = Label::new(Some("快速添加错词修正"));
    add_title.add_css_class("miao-card-title");
    add_title.set_halign(Align::Start);
    add_card.append(&add_title);

    let add_row = GtkBox::new(Orientation::Horizontal, 8);
    let from_entry = Entry::new();
    from_entry.add_css_class("miao-entry");
    from_entry.set_placeholder_text(Some("听错词，如 昆山"));
    from_entry.set_hexpand(true);
    let arrow = Label::new(Some("→"));
    arrow.add_css_class("miao-alias-arrow");
    let to_entry = Entry::new();
    to_entry.add_css_class("miao-entry");
    to_entry.set_placeholder_text(Some("正确词，如 Qwen3"));
    to_entry.set_hexpand(true);
    let add_alias_btn = Button::with_label("+ 添加");
    add_alias_btn.add_css_class("miao-btn-accent");
    add_row.append(&from_entry);
    add_row.append(&arrow);
    add_row.append(&to_entry);
    add_row.append(&add_alias_btn);
    add_card.append(&add_row);

    let add_hint = Label::new(Some(
        "识别到左边错词时自动替换，同时增强右边术语的听写准确度",
    ));
    add_hint.add_css_class("miao-subtle");
    add_hint.set_halign(Align::Start);
    add_card.append(&add_hint);
    page.append(&add_card);

    // Card 2: canonical terms flow wall (no nested ScrolledWindow)
    let terms_card = GtkBox::new(Orientation::Vertical, 10);
    terms_card.add_css_class("miao-card");

    let terms_head = GtkBox::new(Orientation::Horizontal, 8);
    let terms_title_group = GtkBox::new(Orientation::Horizontal, 7);
    terms_title_group.set_hexpand(true);
    terms_title_group.set_valign(Align::Center);
    let terms_title = Label::new(Some("常用术语"));
    terms_title.add_css_class("miao-card-title");
    let terms_count = Label::new(Some("0"));
    terms_count.add_css_class("miao-count-badge");
    terms_count.set_valign(Align::Center);
    terms_title_group.append(&terms_title);
    terms_title_group.append(&terms_count);

    let term_entry = Entry::new();
    term_entry.add_css_class("miao-entry");
    term_entry.set_placeholder_text(Some("输入新术语"));
    term_entry.set_width_chars(16);
    let add_term_btn = Button::with_label("+ 添加");
    add_term_btn.add_css_class("miao-btn-secondary");
    add_term_btn.set_valign(Align::Center);

    terms_head.append(&terms_title_group);
    terms_head.append(&term_entry);
    terms_head.append(&add_term_btn);
    terms_card.append(&terms_head);

    let term_flow = FlowBox::new();
    term_flow.set_selection_mode(SelectionMode::None);
    term_flow.set_column_spacing(7);
    term_flow.set_row_spacing(7);
    term_flow.set_homogeneous(false);
    term_flow.set_max_children_per_line(24);
    term_flow.set_halign(Align::Start);
    term_flow.set_valign(Align::Start);
    terms_card.append(&term_flow);

    let terms_empty = Label::new(Some(
        "还没有常用术语，添加你的专有名词（如 Qwen3、Typeless、Vivado）",
    ));
    terms_empty.add_css_class("miao-empty-hint");
    terms_empty.set_halign(Align::Start);
    terms_empty.set_wrap(true);
    terms_card.append(&terms_empty);
    page.append(&terms_card);

    // Card 3: alias replacement rules (no nested ScrolledWindow)
    let aliases_card = GtkBox::new(Orientation::Vertical, 10);
    aliases_card.add_css_class("miao-card");

    let aliases_head = GtkBox::new(Orientation::Horizontal, 7);
    let aliases_title = Label::new(Some("错词自动修正"));
    aliases_title.add_css_class("miao-card-title");
    let aliases_count = Label::new(Some("0"));
    aliases_count.add_css_class("miao-count-badge");
    aliases_count.set_valign(Align::Center);
    aliases_head.append(&aliases_title);
    aliases_head.append(&aliases_count);
    aliases_card.append(&aliases_head);

    let alias_list = GtkBox::new(Orientation::Vertical, 0);
    aliases_card.append(&alias_list);

    let aliases_empty = Label::new(Some(
        "还没有错词规则，可在上方添加，或在草稿条改词时一键记词",
    ));
    aliases_empty.add_css_class("miao-empty-hint");
    aliases_empty.set_halign(Align::Start);
    aliases_empty.set_wrap(true);
    aliases_card.append(&aliases_empty);
    page.append(&aliases_card);

    page.append(&error_label);

    let footer = Label::new(Some(
        "草稿条内改词或直出后 10 秒复制也可一键记词 · 改完自动保存并热生效",
    ));
    footer.add_css_class("miao-subtle");
    footer.set_halign(Align::Start);
    page.append(&footer);

    // Submit alias handler
    let submit_alias: Rc<dyn Fn()> = {
        let from_entry = from_entry.clone();
        let to_entry = to_entry.clone();
        let cfg_ref = Rc::clone(&current_cfg);
        let commit = Rc::clone(&commit_config);
        Rc::new(move || {
            let from = from_entry.text().trim().to_owned();
            let to = to_entry.text().trim().to_owned();
            if from.is_empty() || to.is_empty() || from == to {
                return;
            }
            let mut next = cfg_ref.borrow().clone();
            next.glossary.aliases.insert(from, to.clone());
            if !next.glossary.terms.iter().any(|t| t == &to) {
                next.glossary.terms.push(to);
            }
            from_entry.set_text("");
            to_entry.set_text("");
            commit(next);
        })
    };
    {
        let f = Rc::clone(&submit_alias);
        add_alias_btn.connect_clicked(move |_| f());
    }
    {
        let f = Rc::clone(&submit_alias);
        from_entry.connect_activate(move |_| f());
    }
    {
        let f = Rc::clone(&submit_alias);
        to_entry.connect_activate(move |_| f());
    }

    // Submit term handler
    let submit_term: Rc<dyn Fn()> = {
        let entry = term_entry.clone();
        let cfg_ref = Rc::clone(&current_cfg);
        let commit = Rc::clone(&commit_config);
        Rc::new(move || {
            let term = entry.text().trim().to_owned();
            if term.is_empty() {
                return;
            }
            let mut next = cfg_ref.borrow().clone();
            if !next.glossary.terms.iter().any(|t| t == &term) {
                next.glossary.terms.push(term);
                entry.set_text("");
                commit(next);
            } else {
                entry.set_text("");
            }
        })
    };
    {
        let f = Rc::clone(&submit_term);
        add_term_btn.connect_clicked(move |_| f());
    }
    {
        let f = Rc::clone(&submit_term);
        term_entry.connect_activate(move |_| f());
    }

    let refresh: ConfigRefresh = {
        let cfg_ref = Rc::clone(&current_cfg);
        let commit = Rc::clone(&commit_config);
        Rc::new(move |cfg| {
            // Terms
            terms_count.set_text(&cfg.glossary.terms.len().to_string());
            while let Some(child) = term_flow.first_child() {
                term_flow.remove(&child);
            }
            let has_terms = !cfg.glossary.terms.is_empty();
            term_flow.set_visible(has_terms);
            terms_empty.set_visible(!has_terms);

            for term in &cfg.glossary.terms {
                let chip = GtkBox::new(Orientation::Horizontal, 2);
                chip.add_css_class("miao-chip");
                chip.set_halign(Align::Start);
                let lbl = Label::new(Some(term));
                lbl.add_css_class("miao-chip-label");
                let rm = Button::with_label("×");
                rm.add_css_class("miao-chip-remove");
                rm.set_tooltip_text(Some("删除术语"));
                let term_owned = term.clone();
                let cfg_c = Rc::clone(&cfg_ref);
                let commit_c = Rc::clone(&commit);
                rm.connect_clicked(move |_| {
                    let mut next = cfg_c.borrow().clone();
                    next.glossary.terms.retain(|t| t != &term_owned);
                    commit_c(next);
                });
                chip.append(&lbl);
                chip.append(&rm);
                term_flow.insert(&chip, -1);
                if let Some(fb_child) = chip.parent() {
                    fb_child.set_halign(Align::Start);
                    fb_child.set_valign(Align::Center);
                    fb_child.set_hexpand(false);
                }
            }

            // Aliases
            aliases_count.set_text(&cfg.glossary.aliases.len().to_string());
            while let Some(child) = alias_list.first_child() {
                alias_list.remove(&child);
            }
            let has_aliases = !cfg.glossary.aliases.is_empty();
            alias_list.set_visible(has_aliases);
            aliases_empty.set_visible(!has_aliases);

            for (idx, (from, to)) in cfg.glossary.aliases.iter().enumerate() {
                if idx > 0 {
                    alias_list.append(&row_divider());
                }
                let row = GtkBox::new(Orientation::Horizontal, 10);
                row.add_css_class("miao-alias-item");

                let from_lbl = Label::new(Some(from));
                from_lbl.add_css_class("miao-alias-from");
                from_lbl.set_halign(Align::Start);
                from_lbl.set_valign(Align::Center);

                let arrow_lbl = Label::new(Some("→"));
                arrow_lbl.add_css_class("miao-alias-arrow");
                arrow_lbl.set_valign(Align::Center);

                let to_lbl = Label::new(Some(to));
                to_lbl.add_css_class("miao-alias-to");
                to_lbl.set_hexpand(true);
                to_lbl.set_halign(Align::Start);
                to_lbl.set_valign(Align::Center);

                let rm = Button::with_label("×");
                rm.add_css_class("miao-chip-remove");
                rm.set_tooltip_text(Some("删除纠错"));
                rm.set_valign(Align::Center);
                let from_owned = from.clone();
                let cfg_c = Rc::clone(&cfg_ref);
                let commit_c = Rc::clone(&commit);
                rm.connect_clicked(move |_| {
                    let mut next = cfg_c.borrow().clone();
                    next.glossary.aliases.remove(&from_owned);
                    commit_c(next);
                });

                row.append(&from_lbl);
                row.append(&arrow_lbl);
                row.append(&to_lbl);
                row.append(&rm);
                alias_list.append(&row);
            }
        })
    };

    (page, refresh)
}

fn build_models_page(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
    error_label: Label,
) -> (GtkBox, ConfigRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("本地模型"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Top card: local engines
    let engine_card = GtkBox::new(Orientation::Vertical, 10);
    engine_card.add_css_class("miao-card");
    let engine_title = Label::new(Some("本地引擎"));
    engine_title.add_css_class("miao-card-title");
    engine_title.set_halign(Align::Start);
    engine_card.append(&engine_title);

    let asr_row = GtkBox::new(Orientation::Horizontal, 10);
    let asr_dot = GtkBox::new(Orientation::Horizontal, 0);
    asr_dot.add_css_class("miao-dot-warn");
    asr_dot.set_valign(Align::Center);
    let asr_lbl = Label::new(Some("语音识别"));
    asr_lbl.add_css_class("miao-card-title");
    let asr_info = Label::new(Some("未配置"));
    asr_info.add_css_class("miao-muted");
    asr_info.set_hexpand(true);
    asr_info.set_halign(Align::End);
    asr_info.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    asr_row.append(&asr_dot);
    asr_row.append(&asr_lbl);
    asr_row.append(&asr_info);
    engine_card.append(&asr_row);
    engine_card.append(&row_divider());

    let polish_row = GtkBox::new(Orientation::Horizontal, 10);
    let polish_dot = GtkBox::new(Orientation::Horizontal, 0);
    polish_dot.add_css_class("miao-dot-warn");
    polish_dot.set_valign(Align::Center);
    let polish_lbl = Label::new(Some("轻度整理"));
    polish_lbl.add_css_class("miao-card-title");
    let polish_info = Label::new(Some("未配置"));
    polish_info.add_css_class("miao-muted");
    polish_info.set_hexpand(true);
    polish_info.set_halign(Align::End);
    polish_info.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    let polish_switch = Switch::new();
    polish_switch.add_css_class("miao-switch");
    polish_switch.set_valign(Align::Center);
    polish_row.append(&polish_dot);
    polish_row.append(&polish_lbl);
    polish_row.append(&polish_info);
    polish_row.append(&polish_switch);
    engine_card.append(&polish_row);
    page.append(&engine_card);

    // Built-in model catalog (on-demand resumable downloader)
    let catalog_card = GtkBox::new(Orientation::Vertical, 10);
    catalog_card.add_css_class("miao-card");
    let catalog_head = GtkBox::new(Orientation::Horizontal, 8);
    let catalog_title = Label::new(Some("内置模型库（按需下载）"));
    catalog_title.add_css_class("miao-card-title");
    catalog_title.set_hexpand(true);
    catalog_title.set_halign(Align::Start);
    let mirror_check = CheckButton::with_label("优先镜像");
    mirror_check.add_css_class("miao-muted");
    mirror_check.set_valign(Align::Center);
    catalog_head.append(&catalog_title);
    catalog_head.append(&mirror_check);
    catalog_card.append(&catalog_head);

    enum ModelDownloadMsg {
        Progress(DownloadProgress),
        Done(Result<PathBuf, String>),
    }

    struct CatalogRowWidgets {
        spec: &'static miaotype_core::ModelSpec,
        installed_badge: Label,
        download_btn: Button,
        progress_bar: ProgressBar,
        status_label: Label,
        downloading: Rc<Cell<bool>>,
    }

    let catalog_rows: Rc<Vec<CatalogRowWidgets>> = Rc::new(
        builtin_model_catalog()
            .iter()
            .map(|spec| {
                let row_box = GtkBox::new(Orientation::Vertical, 6);
                row_box.add_css_class("miao-model-row");

                let top = GtkBox::new(Orientation::Horizontal, 10);
                let info_col = GtkBox::new(Orientation::Vertical, 2);
                info_col.set_hexpand(true);
                let title_line = GtkBox::new(Orientation::Horizontal, 6);
                let name_lbl = Label::new(Some(spec.display_name));
                name_lbl.add_css_class("miao-card-title");
                name_lbl.set_halign(Align::Start);
                let size_badge = Label::new(Some(&format_bytes_human(spec.size_bytes)));
                size_badge.add_css_class("miao-badge-muted");
                size_badge.set_valign(Align::Center);
                title_line.append(&name_lbl);
                title_line.append(&size_badge);
                let desc_lbl = Label::new(Some(spec.description));
                desc_lbl.add_css_class("miao-subtle");
                desc_lbl.set_halign(Align::Start);
                desc_lbl.set_wrap(true);
                info_col.append(&title_line);
                info_col.append(&desc_lbl);

                let installed_badge = Label::new(Some("✓ 已安装"));
                installed_badge.add_css_class("miao-badge-green");
                installed_badge.set_valign(Align::Center);
                installed_badge.set_visible(false);

                let download_btn = Button::with_label("下载");
                download_btn.add_css_class("miao-btn-accent");
                download_btn.add_css_class("miao-btn-download");
                download_btn.set_valign(Align::Center);

                top.append(&info_col);
                top.append(&installed_badge);
                top.append(&download_btn);
                row_box.append(&top);

                let progress_bar = ProgressBar::new();
                progress_bar.add_css_class("miao-model-progress");
                progress_bar.set_visible(false);
                row_box.append(&progress_bar);

                let status_label = Label::new(None);
                status_label.add_css_class("miao-subtle");
                status_label.set_halign(Align::Start);
                status_label.set_wrap(true);
                status_label.set_visible(false);
                row_box.append(&status_label);

                let downloading = Rc::new(Cell::new(false));
                {
                    let dl_flag = Rc::clone(&downloading);
                    let btn = download_btn.clone();
                    let badge = installed_badge.clone();
                    let bar = progress_bar.clone();
                    let status = status_label.clone();
                    let mirror = mirror_check.clone();
                    let cfg_ref = Rc::clone(&current_cfg);
                    let commit = Rc::clone(&commit_config);
                    btn.clone().connect_clicked(move |clicked_btn| {
                        if dl_flag.get() {
                            return;
                        }
                        let Some(models_dir) = default_models_dir() else {
                            status.set_text("无法解析默认模型目录（HOME/XDG_DATA_HOME 未设置）");
                            status.add_css_class("miao-error-text");
                            status.set_visible(true);
                            return;
                        };
                        dl_flag.set(true);
                        clicked_btn.set_sensitive(false);
                        bar.set_fraction(0.0);
                        bar.set_visible(true);
                        status.remove_css_class("miao-error-text");
                        status.set_text("准备下载…");
                        status.set_visible(true);

                        let (tx, rx) = mpsc::channel::<ModelDownloadMsg>();
                        let mirror_first = mirror.is_active();
                        thread::spawn(move || {
                            let tx_prog = tx.clone();
                            let res = download_model(spec, &models_dir, mirror_first, move |p| {
                                let _ = tx_prog.send(ModelDownloadMsg::Progress(p));
                            });
                            let _ = tx.send(ModelDownloadMsg::Done(res));
                        });

                        let dl_flag_poll = Rc::clone(&dl_flag);
                        let btn_poll = btn.clone();
                        let badge_poll = badge.clone();
                        let bar_poll = bar.clone();
                        let status_poll = status.clone();
                        let cfg_poll = Rc::clone(&cfg_ref);
                        let commit_poll = Rc::clone(&commit);
                        glib::timeout_add_local(Duration::from_millis(100), move || {
                            while let Ok(msg) = rx.try_recv() {
                                match msg {
                                    ModelDownloadMsg::Progress(p) => {
                                        let frac = if p.total_bytes > 0 {
                                            (p.downloaded_bytes as f64 / p.total_bytes as f64)
                                                .clamp(0.0, 1.0)
                                        } else {
                                            0.0
                                        };
                                        bar_poll.set_fraction(frac);
                                        status_poll.set_text(&format!(
                                            "{} · {:.0}% ({}/{})",
                                            p.stage,
                                            frac * 100.0,
                                            format_bytes_human(p.downloaded_bytes),
                                            format_bytes_human(p.total_bytes)
                                        ));
                                    }
                                    ModelDownloadMsg::Done(Ok(path)) => {
                                        dl_flag_poll.set(false);
                                        bar_poll.set_visible(false);
                                        status_poll.set_visible(false);
                                        btn_poll.set_visible(false);
                                        btn_poll.set_sensitive(true);
                                        badge_poll.set_visible(true);
                                        if spec.kind == ModelKind::AsrArchive
                                            && cfg_poll.borrow().model_dir.is_none()
                                        {
                                            let mut next = cfg_poll.borrow().clone();
                                            next.model_dir = Some(path);
                                            commit_poll(next);
                                        }
                                        return glib::ControlFlow::Break;
                                    }
                                    ModelDownloadMsg::Done(Err(err)) => {
                                        dl_flag_poll.set(false);
                                        bar_poll.set_visible(false);
                                        btn_poll.set_sensitive(true);
                                        status_poll.add_css_class("miao-error-text");
                                        status_poll.set_text(&format!("下载失败：{err}"));
                                        status_poll.set_visible(true);
                                        return glib::ControlFlow::Break;
                                    }
                                }
                            }
                            glib::ControlFlow::Continue
                        });
                    });
                }

                catalog_card.append(&row_box);
                CatalogRowWidgets {
                    spec,
                    installed_badge,
                    download_btn,
                    progress_bar,
                    status_label,
                    downloading,
                }
            })
            .collect(),
    );
    page.append(&catalog_card);

    // Inline read-only diagnostics panel (hidden until clicked)
    let diag_panel = GtkBox::new(Orientation::Vertical, 4);
    diag_panel.add_css_class("miao-diag-panel");
    diag_panel.set_visible(false);
    page.append(&diag_panel);

    page.append(&error_label);

    // Footer
    let footer = GtkBox::new(Orientation::Horizontal, 10);
    let hint = Label::new(Some("改完自动保存并即时热生效"));
    hint.add_css_class("miao-subtle");
    hint.set_hexpand(true);
    hint.set_halign(Align::Start);
    hint.set_valign(Align::Center);
    let diag_btn = Button::with_label("诊断自检");
    diag_btn.add_css_class("miao-btn-secondary");
    footer.append(&hint);
    footer.append(&diag_btn);
    page.append(&footer);

    // Polish switch
    {
        let cfg_ref = Rc::clone(&current_cfg);
        let syncing = Rc::clone(&syncing);
        let commit = Rc::clone(&commit_config);
        polish_switch.connect_state_set(move |_, active| {
            if syncing.get() {
                return glib::Propagation::Proceed;
            }
            let mut next = cfg_ref.borrow().clone();
            if let Some(polish) = &mut next.polish
                && polish.enabled != active
            {
                polish.enabled = active;
                commit(next);
            }
            glib::Propagation::Proceed
        });
    }

    // Inline read-only diagnostics button (no mic, no network)
    {
        let cfg_ref = Rc::clone(&current_cfg);
        let panel = diag_panel.clone();
        diag_btn.connect_clicked(move |_| {
            if panel.is_visible() {
                panel.set_visible(false);
                return;
            }
            while let Some(child) = panel.first_child() {
                panel.remove(&child);
            }
            let cfg = cfg_ref.borrow().clone();
            for (name, ok, detail) in run_inline_diagnostics(&cfg) {
                let row = GtkBox::new(Orientation::Horizontal, 8);
                let dot = GtkBox::new(Orientation::Horizontal, 0);
                dot.add_css_class(if ok { "miao-dot-ok" } else { "miao-dot-warn" });
                dot.set_valign(Align::Center);
                let lbl = Label::new(Some(&format!("{name}：{detail}")));
                lbl.add_css_class("miao-muted");
                lbl.set_halign(Align::Start);
                lbl.set_wrap(true);
                row.append(&dot);
                row.append(&lbl);
                panel.append(&row);
            }
            panel.set_visible(true);
        });
    }

    let refresh: ConfigRefresh = Rc::new(move |cfg| {
        // ASR status
        match cfg.model_dir.as_deref() {
            Some(dir) => {
                let valid = inspect_qwen3_asr_model_dir(dir).valid;
                let name = dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("local-model");
                asr_info.set_text(&format!("{name} · {} 线程", cfg.asr_num_threads));
                set_dot_state(&asr_dot, valid);
            }
            None => {
                asr_info.set_text("未配置");
                set_dot_state(&asr_dot, false);
            }
        }

        // Polish status
        match &cfg.polish {
            Some(pc) => {
                polish_info.set_text(&format!("{} · {}", pc.model, pc.endpoint));
                polish_switch.set_sensitive(true);
                polish_switch.set_active(pc.enabled);
                set_dot_state(&polish_dot, pc.enabled);
            }
            None => {
                polish_info.set_text("未配置（纯离线规则模式）");
                polish_switch.set_sensitive(false);
                polish_switch.set_active(false);
                set_dot_state(&polish_dot, false);
            }
        }

        // Built-in model catalog installed status
        let models_dir = default_models_dir();
        let custom_asr_ready = cfg
            .model_dir
            .as_deref()
            .is_some_and(|d| inspect_qwen3_asr_model_dir(d).valid);
        for row in catalog_rows.iter() {
            if row.downloading.get() {
                continue;
            }
            let installed = models_dir
                .as_deref()
                .is_some_and(|d| is_model_installed(d, row.spec))
                || (row.spec.kind == ModelKind::AsrArchive && custom_asr_ready);
            row.installed_badge.set_visible(installed);
            row.download_btn.set_visible(!installed);
            if installed {
                row.progress_bar.set_visible(false);
                row.status_label.set_visible(false);
            }
        }
    });

    (page, refresh)
}

fn set_dot_state(dot: &GtkBox, ok: bool) {
    if ok {
        dot.add_css_class("miao-dot-ok");
        dot.remove_css_class("miao-dot-warn");
    } else {
        dot.add_css_class("miao-dot-warn");
        dot.remove_css_class("miao-dot-ok");
    }
}

fn load_settings_css() {
    let provider = CssProvider::new();
    provider.load_from_string(SETTINGS_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn load_symbolic_icon(size: i32) -> Option<Image> {
    let tinted = SYMBOLIC_ICON_SVG.replace("currentColor", "#C4B5FD");
    let bytes = glib::Bytes::from_owned(tinted.into_bytes());
    let texture = Texture::from_bytes(&bytes).ok()?;
    let img = Image::from_paintable(Some(&texture));
    img.set_pixel_size(size);
    img.set_valign(Align::Center);
    Some(img)
}

/// Run a non-intrusive read-only diagnostic check (no microphone, no network).
pub fn run_inline_diagnostics(config: &Config) -> Vec<(&'static str, bool, String)> {
    let mut rows = Vec::new();

    match config.model_dir.as_deref() {
        Some(dir) => {
            let report = inspect_qwen3_asr_model_dir(dir);
            if report.valid {
                rows.push(("ASR 模型", true, "目录完整（只读校验通过）".to_owned()));
            } else {
                rows.push((
                    "ASR 模型",
                    false,
                    format!("缺失文件：{}", report.missing.join(", ")),
                ));
            }
        }
        None => rows.push(("ASR 模型", false, "未配置 model_dir".to_owned())),
    }

    let rt_probe = probe_sherpa_runtime(config.asr_runtime_lib.as_deref());
    rows.push(("ASR 运行库", rt_probe.available, rt_probe.detail));

    let audio_probe = probe_audio_capability();
    rows.push((
        "音频工具",
        audio_probe.backend.is_some(),
        format!(
            "pw-record={}, parecord={}（未开麦实测）",
            audio_probe.pw_record_available, audio_probe.parecord_available
        ),
    ));

    let caps = WaylandDeliveryBackend::new().probe_capabilities();
    rows.push((
        "剪贴板",
        caps.wl_copy_available && caps.wl_paste_available,
        format!(
            "wl-copy={}, wl-paste={}, hyprctl={}",
            caps.wl_copy_available, caps.wl_paste_available, caps.hyprctl_available
        ),
    ));

    match &config.polish {
        Some(pc) if pc.enabled => rows.push((
            "整理端点",
            !pc.is_remote(),
            format!("已配置 {}（未联网探测）", pc.model),
        )),
        Some(_) => rows.push(("整理端点", true, "已暂停（当前走纯离线规则）".to_owned())),
        None => rows.push(("整理端点", true, "未启用（纯离线规则模式）".to_owned())),
    }

    rows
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

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_core::PolishConfig;

    #[test]
    fn slider_and_style_enum_mappings_roundtrip() {
        for c in [
            Conciseness::Verbatim,
            Conciseness::Light,
            Conciseness::Concise,
        ] {
            assert_eq!(scale_to_conciseness(conciseness_to_scale(c)), c);
        }
        assert_eq!(scale_to_conciseness(-1.0), Conciseness::Verbatim);
        assert_eq!(scale_to_conciseness(1.4), Conciseness::Light);
        assert_eq!(scale_to_conciseness(9.0), Conciseness::Concise);

        for t in [Tone::Casual, Tone::Balanced, Tone::Formal] {
            assert_eq!(scale_to_tone(tone_to_scale(t)), t);
        }
        assert_eq!(scale_to_tone(-2.0), Tone::Casual);
        assert_eq!(scale_to_tone(0.6), Tone::Balanced);
        assert_eq!(scale_to_tone(5.0), Tone::Formal);
    }

    #[test]
    fn normalize_bar_heights_handles_zero_and_clamps_to_8_92() {
        assert_eq!(normalize_bar_heights(&[0, 0, 0]), vec![8, 8, 8]);
        let h = normalize_bar_heights(&[0, 50, 100]);
        assert_eq!(h[0], 8);
        assert_eq!(h[1], 50);
        assert_eq!(h[2], 92);
        assert!(h.iter().all(|&v| (8..=92).contains(&v)));
    }

    #[test]
    fn saved_duration_short_date_and_offline_status_format_cleanly() {
        assert_eq!(format_saved_duration(0), "0 秒");
        assert_eq!(format_saved_duration(59), "59 秒");
        assert_eq!(format_saved_duration(60), "1 分钟");
        assert_eq!(format_saved_duration(185), "3 分钟");
        assert_eq!(short_date_label("2026-12-31"), "12/31");

        let mut cfg = Config::default();
        assert!(is_fully_offline(&cfg));
        cfg.polish = Some(PolishConfig {
            enabled: true,
            endpoint: "https://api.example.com/v1".to_owned(),
            model: "remote".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: true,
        });
        assert!(!is_fully_offline(&cfg));
        cfg.polish.as_mut().unwrap().enabled = false;
        assert!(is_fully_offline(&cfg));
    }
}
