//! Six-page GTK4 "喵言设置" window (`MiaoType Settings`).
//!
//! Decoupled from [`crate::runtime::DaemonRuntime`] via [`SettingsBackend`] so the
//! same UI can run live against `miaotyped` or read-only via `--demo-ui settings`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::autostart::{
    is_autostart_available, is_autostart_enabled, restart_daemon_if_systemd, set_autostart_enabled,
};
use gtk4::gdk::Texture;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, CssProvider,
    DropDown, Entry, HeaderBar, Image, Label, Orientation, PolicyType, PositionType, ProgressBar,
    Scale, ScrolledWindow, SearchEntry, Stack, StackTransitionType, StringList, Switch,
};
use miaotype_asr::{inspect_qwen3_asr_model_dir, probe_sherpa_runtime};
use miaotype_audio::{AudioInputDevice, list_input_devices, probe_audio_capability};
use miaotype_core::{
    Conciseness, Config, DEFAULT_RELEASES_API_URL, DownloadProgress, GITHUB_REPO_URL, ModelKind,
    ReleaseInfo, Tone, UpdateCheckResult, UpdateProgress, UsageStats, builtin_model_catalog,
    check_latest_release, default_install_dir, default_models_dir, default_update_staging_root,
    download_and_install_update, download_model, format_bytes_human, is_model_installed,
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

button.miao-chip-remove {
    background-image: none;
    background-color: transparent;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #64748B;
    font-size: 13px;
    padding: 0 4px;
    min-width: 24px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-chip-remove:hover {
    background-color: rgba(248, 113, 113, 0.12);
    color: #FCA5A5;
}

.miao-seg-group {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 9px;
    padding: 3px;
}

button.miao-seg-btn {
    background-image: none;
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #94A3B8;
    font-size: 12px;
    font-weight: 500;
    padding: 3px 12px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-seg-btn:hover {
    color: #E2E8F0;
    background-color: rgba(255, 255, 255, 0.04);
}

button.miao-seg-active {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.22);
    border-color: rgba(167, 139, 250, 0.42);
    color: #EDE9FE;
    font-weight: 600;
}

.miao-dict-toolbar {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    padding: 11px 13px;
}

entry.miao-search-entry {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.11);
    border-radius: 8px;
    box-shadow: none;
    outline: none;
    color: #F8FAFC;
    padding: 2px 8px;
    min-height: 32px;
    font-size: 12.5px;
    transition: all 140ms ease;
}

entry.miao-search-entry:focus-within {
    border-color: rgba(167, 139, 250, 0.55);
}

entry.miao-search-entry image {
    color: #64748B;
}

.miao-table-card {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    padding: 0;
}

.miao-table-header {
    padding: 8px 14px;
    background-color: rgba(255, 255, 255, 0.02);
    border-top-left-radius: 11px;
    border-top-right-radius: 11px;
}

.miao-table-col-label {
    color: #64748B;
    font-size: 11.5px;
    font-weight: 600;
}

.miao-dict-row {
    padding: 4px 14px;
    min-height: 32px;
    transition: background-color 120ms ease;
}

.miao-dict-row:hover {
    background-color: rgba(255, 255, 255, 0.03);
}

.miao-dict-target {
    color: #F8FAFC;
    font-size: 13px;
    font-weight: 600;
}

.miao-dict-trigger {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.04);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 6px;
    color: #CBD5E1;
    font-size: 12px;
    padding: 2px 8px;
}

.miao-dict-dash {
    color: #475569;
    font-size: 12.5px;
}

.miao-badge-alias {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.16);
    border: 1px solid rgba(167, 139, 250, 0.34);
    border-radius: 999px;
    color: #C4B5FD;
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
}

.miao-badge-term {
    background-image: none;
    background-color: rgba(148, 163, 184, 0.10);
    border: 1px solid rgba(148, 163, 184, 0.22);
    border-radius: 999px;
    color: #94A3B8;
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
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
    padding: 18px 12px;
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
        let sub = Label::new(Some(&format!("v{}", env!("CARGO_PKG_VERSION"))));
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
            ("general", "⚙  通用"),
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

        let general_error_label = Label::new(None);
        general_error_label.add_css_class("miao-error-text");
        general_error_label.set_halign(Align::Start);
        general_error_label.set_wrap(true);
        general_error_label.set_visible(false);

        let error_labels = [
            glossary_error_label.clone(),
            models_error_label.clone(),
            general_error_label.clone(),
        ];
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
        );
        stack.add_named(&wrap_page_scroll(&shortcuts_page), Some("shortcuts"));

        // --- Page 4: 个人词表 (unified pinned header/toolbar + single inner scroll) ---
        let (glossary_page, refresh_glossary) = build_glossary_page(
            Rc::clone(&current_cfg),
            Rc::clone(&commit_config),
            glossary_error_label,
        );
        stack.add_named(&glossary_page, Some("glossary"));

        // --- Page 5: 本地模型 ---
        let (models_page, refresh_models) = build_models_page(
            Rc::clone(&current_cfg),
            Rc::clone(&syncing),
            Rc::clone(&commit_config),
            models_error_label,
        );
        stack.add_named(&wrap_page_scroll(&models_page), Some("models"));

        // --- Page 6: 通用 ---
        let (general_page, refresh_general) = build_general_page(
            Rc::clone(&current_cfg),
            Rc::clone(&syncing),
            Rc::clone(&commit_config),
            general_error_label,
            backend.is_demo,
        );
        stack.add_named(&wrap_page_scroll(&general_page), Some("general"));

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
                refresh_general(&cfg);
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
    dict_card.append(&dict_top);
    dict_card.append(&dict_key);

    let cmd_card = GtkBox::new(Orientation::Vertical, 8);
    cmd_card.add_css_class("miao-card");
    cmd_card.add_css_class("miao-card-command");
    cmd_card.set_tooltip_text(Some("划选后说“翻译 / 改写 / 解释”"));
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
    cmd_card.append(&cmd_top);
    cmd_card.append(&cmd_key_row);

    modes.append(&dict_card);
    modes.append(&cmd_card);
    page.append(&modes);

    // Middle delivery card
    let deliv_card = GtkBox::new(Orientation::Vertical, 12);
    deliv_card.add_css_class("miao-card");
    let deliv_title = Label::new(Some("投递行为"));
    deliv_title.add_css_class("miao-card-title");
    deliv_title.set_halign(Align::Start);
    deliv_card.append(&deliv_title);

    let (qp_row, qp_switch) = switch_row("自动粘贴到输入框", None);
    let (expand_row, expand_switch) = switch_row("待取时自动展开草稿条", None);
    let (clip_row, clip_switch) = switch_row("复制改词提示记词", None);
    clip_row.set_tooltip_text(Some("直出后 10 秒内，不监控键盘，仅比对主动复制的修正句"));
    deliv_card.append(&qp_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&expand_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&clip_row);
    page.append(&deliv_card);

    // Bottom offline quick-ask & Portal global shortcuts card
    let extra_card = GtkBox::new(Orientation::Vertical, 12);
    extra_card.add_css_class("miao-card");
    let (ask_row, ask_switch) = switch_row("本地离线快问", None);
    let (portal_row, portal_switch) = switch_row("Portal 全局快捷键", None);
    portal_row.set_tooltip_text(Some(
        "通过 XDG GlobalShortcuts Portal 绑定切换快捷键（重启生效）",
    ));
    extra_card.append(&ask_row);
    extra_card.append(&row_divider());
    extra_card.append(&portal_row);
    page.append(&extra_card);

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
    bind_bool_switch(
        &portal_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.features.global_shortcuts_portal_enabled,
        |c, v| c.features.global_shortcuts_portal_enabled = v,
    );

    let refresh: ConfigRefresh = Rc::new(move |cfg| {
        cmd_switch.set_active(cfg.features.selection_command_enabled);
        qp_switch.set_active(cfg.quick_paste_enabled);
        expand_switch.set_active(cfg.auto_expand_draft);
        clip_switch.set_active(cfg.features.clipboard_learn_enabled);
        ask_switch.set_active(cfg.features.offline_quick_ask_enabled);
        portal_switch.set_active(cfg.features.global_shortcuts_portal_enabled);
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

/// Active filter tab for the unified searchable glossary dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlossaryFilter {
    All,
    Aliases,
    Terms,
}

/// Unified row displayed in the glossary dictionary list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlossaryRow {
    Alias { from: String, to: String },
    Term { term: String },
}

/// Merge, filter, and stably sort glossary aliases and canonical terms for display.
///
/// - In [`GlossaryFilter::All`], every alias is emitted as its own row, and terms that
///   are already targeted by at least one alias are omitted to avoid duplicate spam.
/// - In [`GlossaryFilter::Aliases`], only alias rules are emitted.
/// - In [`GlossaryFilter::Terms`], every canonical term in `cfg.glossary.terms` is
///   emitted so users can manage and delete terms independently.
/// - Search (`query`) is case-insensitive and matches `from`, `to`, or `term`.
///   Non-empty queries prioritize exact matches, then prefix matches, then substrings,
///   with stable lexicographical tie-breaking.
pub fn build_glossary_rows(cfg: &Config, filter: GlossaryFilter, query: &str) -> Vec<GlossaryRow> {
    let q = query.trim().to_lowercase();
    let mut rows = Vec::new();

    if matches!(filter, GlossaryFilter::All | GlossaryFilter::Aliases) {
        for (from, to) in &cfg.glossary.aliases {
            if q.is_empty() || from.to_lowercase().contains(&q) || to.to_lowercase().contains(&q) {
                rows.push(GlossaryRow::Alias {
                    from: from.clone(),
                    to: to.clone(),
                });
            }
        }
    }

    if matches!(filter, GlossaryFilter::All | GlossaryFilter::Terms) {
        let alias_targets: HashSet<&str> = if filter == GlossaryFilter::All {
            cfg.glossary.aliases.values().map(String::as_str).collect()
        } else {
            HashSet::new()
        };
        for term in &cfg.glossary.terms {
            if alias_targets.contains(term.as_str()) {
                continue;
            }
            if q.is_empty() || term.to_lowercase().contains(&q) {
                rows.push(GlossaryRow::Term { term: term.clone() });
            }
        }
    }

    rows.sort_by(|a, b| {
        let rank_a = glossary_match_rank(a, &q);
        let rank_b = glossary_match_rank(b, &q);
        rank_a.cmp(&rank_b).then_with(|| {
            let (pa, ka, fa) = glossary_sort_key(a);
            let (pb, kb, fb) = glossary_sort_key(b);
            ka.cmp(&kb)
                .then_with(|| pa.to_lowercase().cmp(&pb.to_lowercase()))
                .then_with(|| pa.cmp(pb))
                .then_with(|| fa.to_lowercase().cmp(&fb.to_lowercase()))
                .then_with(|| fa.cmp(fb))
        })
    });

    rows
}

fn glossary_match_rank(row: &GlossaryRow, q_lower: &str) -> u8 {
    if q_lower.is_empty() {
        return 0;
    }
    match row {
        GlossaryRow::Alias { from, to } => {
            let fl = from.to_lowercase();
            let tl = to.to_lowercase();
            if tl == q_lower || fl == q_lower {
                0
            } else if tl.starts_with(q_lower) || fl.starts_with(q_lower) {
                1
            } else {
                2
            }
        }
        GlossaryRow::Term { term } => {
            let tl = term.to_lowercase();
            if tl == q_lower {
                0
            } else if tl.starts_with(q_lower) {
                1
            } else {
                2
            }
        }
    }
}

fn glossary_sort_key(row: &GlossaryRow) -> (&str, u8, &str) {
    match row {
        GlossaryRow::Alias { from, to } => (to.as_str(), 0, from.as_str()),
        GlossaryRow::Term { term } => (term.as_str(), 1, ""),
    }
}

fn build_glossary_page(
    current_cfg: Rc<RefCell<Config>>,
    commit_config: Rc<dyn Fn(Config)>,
    error_label: Label,
) -> (GtkBox, ConfigRefresh) {
    const COL_TRIGGER_WIDTH: i32 = 180;
    const COL_TYPE_WIDTH: i32 = 58;
    const COL_ACTION_WIDTH: i32 = 28;

    let page = GtkBox::new(Orientation::Vertical, 12);
    page.add_css_class("miao-page");
    page.set_vexpand(true);

    // Top header row: title + count subtitle (left) and segmented filter bar (right).
    let header_row = GtkBox::new(Orientation::Horizontal, 12);
    let title_col = GtkBox::new(Orientation::Vertical, 2);
    title_col.set_hexpand(true);
    let header = Label::new(Some("个人词表"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    let count_sub = Label::new(Some("0 术语 · 0 纠错"));
    count_sub.add_css_class("miao-subtle");
    count_sub.set_halign(Align::Start);
    title_col.append(&header);
    title_col.append(&count_sub);
    header_row.append(&title_col);

    let seg_group = GtkBox::new(Orientation::Horizontal, 2);
    seg_group.add_css_class("miao-seg-group");
    seg_group.set_valign(Align::Center);
    let seg_specs = [
        (GlossaryFilter::All, "全部"),
        (GlossaryFilter::Aliases, "纠错"),
        (GlossaryFilter::Terms, "热词"),
    ];
    let seg_buttons: Rc<Vec<(GlossaryFilter, Button)>> = Rc::new(
        seg_specs
            .iter()
            .map(|&(f, text)| {
                let btn = Button::with_label(text);
                btn.add_css_class("miao-seg-btn");
                if f == GlossaryFilter::All {
                    btn.add_css_class("miao-seg-active");
                }
                seg_group.append(&btn);
                (f, btn)
            })
            .collect(),
    );
    header_row.append(&seg_group);
    page.append(&header_row);

    // Unified compact toolbar: Row 1 live search + Row 2 unified single-entry add bar.
    let toolbar = GtkBox::new(Orientation::Vertical, 9);
    toolbar.add_css_class("miao-dict-toolbar");

    let search_entry = SearchEntry::new();
    search_entry.add_css_class("miao-search-entry");
    search_entry.set_placeholder_text(Some("搜索术语或听错词…"));
    search_entry.set_hexpand(true);
    toolbar.append(&search_entry);

    let add_row = GtkBox::new(Orientation::Horizontal, 8);
    let to_entry = Entry::new();
    to_entry.add_css_class("miao-entry");
    to_entry.set_placeholder_text(Some("正确词"));
    to_entry.set_hexpand(true);

    let from_entry = Entry::new();
    from_entry.add_css_class("miao-entry");
    from_entry.set_placeholder_text(Some("听错词（可选）"));
    from_entry.set_hexpand(true);

    let add_btn = Button::with_label("+ 添加");
    add_btn.add_css_class("miao-btn-accent");
    add_btn.set_valign(Align::Center);

    add_row.append(&to_entry);
    add_row.append(&from_entry);
    add_row.append(&add_btn);
    toolbar.append(&add_row);
    page.append(&toolbar);

    page.append(&error_label);

    // Main body: single high-density dictionary card with pinned column header and single scroll.
    let table_card = GtkBox::new(Orientation::Vertical, 0);
    table_card.add_css_class("miao-table-card");
    table_card.set_vexpand(true);

    let table_header = GtkBox::new(Orientation::Horizontal, 10);
    table_header.add_css_class("miao-table-header");
    let col_target = Label::new(Some("目标词"));
    col_target.add_css_class("miao-table-col-label");
    col_target.set_hexpand(true);
    col_target.set_halign(Align::Start);

    let col_trigger = Label::new(Some("触发错词"));
    col_trigger.add_css_class("miao-table-col-label");
    col_trigger.set_size_request(COL_TRIGGER_WIDTH, -1);
    col_trigger.set_halign(Align::Start);
    col_trigger.set_xalign(0.0);

    let col_type = Label::new(Some("类型"));
    col_type.add_css_class("miao-table-col-label");
    col_type.set_size_request(COL_TYPE_WIDTH, -1);
    col_type.set_halign(Align::Center);

    let col_action = GtkBox::new(Orientation::Horizontal, 0);
    col_action.set_size_request(COL_ACTION_WIDTH, -1);

    table_header.append(&col_target);
    table_header.append(&col_trigger);
    table_header.append(&col_type);
    table_header.append(&col_action);
    table_card.append(&table_header);
    table_card.append(&row_divider());

    let list_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .propagate_natural_height(false)
        .min_content_height(180)
        .vexpand(true)
        .hexpand(true)
        .build();

    let list_body = GtkBox::new(Orientation::Vertical, 0);
    let rows_box = GtkBox::new(Orientation::Vertical, 0);
    let empty_label = Label::new(None);
    empty_label.add_css_class("miao-empty-hint");
    empty_label.set_halign(Align::Center);
    empty_label.set_valign(Align::Center);
    empty_label.set_vexpand(true);
    empty_label.set_wrap(true);
    list_body.append(&rows_box);
    list_body.append(&empty_label);
    list_scroll.set_child(Some(&list_body));
    table_card.append(&list_scroll);
    page.append(&table_card);

    // Footer: compact match ratio aligned right.
    let footer_row = GtkBox::new(Orientation::Horizontal, 0);
    let footer_count = Label::new(Some("0 / 0"));
    footer_count.add_css_class("miao-subtle");
    footer_count.set_hexpand(true);
    footer_count.set_halign(Align::End);
    footer_row.append(&footer_count);
    page.append(&footer_row);

    let active_filter = Rc::new(Cell::new(GlossaryFilter::All));

    let render_list: Rc<dyn Fn()> = {
        let cfg_ref = Rc::clone(&current_cfg);
        let commit = Rc::clone(&commit_config);
        let active_filter = Rc::clone(&active_filter);
        let search_entry = search_entry.clone();
        let rows_box = rows_box.clone();
        let empty_label = empty_label.clone();
        let footer_count = footer_count.clone();
        let count_sub = count_sub.clone();
        Rc::new(move || {
            let cfg = cfg_ref.borrow().clone();
            count_sub.set_text(&format!(
                "{} 术语 · {} 纠错",
                cfg.glossary.terms.len(),
                cfg.glossary.aliases.len()
            ));

            let filter = active_filter.get();
            let query = search_entry.text();
            let total = build_glossary_rows(&cfg, filter, "").len();
            let rows = build_glossary_rows(&cfg, filter, query.as_str());
            let shown = rows.len();

            footer_count.set_text(&format!("{shown} / {total}"));

            while let Some(child) = rows_box.first_child() {
                rows_box.remove(&child);
            }

            if rows.is_empty() {
                rows_box.set_visible(false);
                empty_label.set_visible(true);
                if total == 0 {
                    let msg = match filter {
                        GlossaryFilter::All => {
                            "词表为空 · 在上方填写正确词（可选填听错词）即可添加"
                        }
                        GlossaryFilter::Aliases => {
                            "还没有错词规则 · 在上方同时填写正确词与听错词即可添加"
                        }
                        GlossaryFilter::Terms => "还没有常用术语 · 在上方填写正确词即可添加",
                    };
                    empty_label.set_text(msg);
                } else {
                    empty_label.set_text("无匹配结果 · 试试其他关键词或清空搜索");
                }
                return;
            }

            rows_box.set_visible(true);
            empty_label.set_visible(false);

            for (idx, item) in rows.into_iter().enumerate() {
                if idx > 0 {
                    rows_box.append(&row_divider());
                }
                let row = GtkBox::new(Orientation::Horizontal, 10);
                row.add_css_class("miao-dict-row");

                match item {
                    GlossaryRow::Alias { from, to } => {
                        let target_lbl = Label::new(Some(&to));
                        target_lbl.add_css_class("miao-dict-target");
                        target_lbl.set_hexpand(true);
                        target_lbl.set_halign(Align::Start);
                        target_lbl.set_valign(Align::Center);
                        target_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                        target_lbl.set_tooltip_text(Some(&to));

                        let trigger_wrap = GtkBox::new(Orientation::Horizontal, 0);
                        trigger_wrap.set_size_request(COL_TRIGGER_WIDTH, -1);
                        trigger_wrap.set_valign(Align::Center);
                        let trigger_lbl = Label::new(Some(&format!("← {from}")));
                        trigger_lbl.add_css_class("miao-dict-trigger");
                        trigger_lbl.set_halign(Align::Start);
                        trigger_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                        trigger_lbl.set_tooltip_text(Some(&from));
                        trigger_wrap.append(&trigger_lbl);

                        let badge_wrap = GtkBox::new(Orientation::Horizontal, 0);
                        badge_wrap.set_size_request(COL_TYPE_WIDTH, -1);
                        badge_wrap.set_halign(Align::Center);
                        badge_wrap.set_valign(Align::Center);
                        let badge = Label::new(Some("纠错"));
                        badge.add_css_class("miao-badge-alias");
                        badge_wrap.append(&badge);

                        let action_wrap = GtkBox::new(Orientation::Horizontal, 0);
                        action_wrap.set_size_request(COL_ACTION_WIDTH, -1);
                        action_wrap.set_halign(Align::End);
                        action_wrap.set_valign(Align::Center);
                        let rm = Button::with_label("×");
                        rm.add_css_class("miao-chip-remove");
                        rm.set_tooltip_text(Some("删除此条纠错规则"));
                        let from_owned = from.clone();
                        let cfg_c = Rc::clone(&cfg_ref);
                        let commit_c = Rc::clone(&commit);
                        rm.connect_clicked(move |_| {
                            let mut next = cfg_c.borrow().clone();
                            next.glossary.aliases.remove(&from_owned);
                            commit_c(next);
                        });
                        action_wrap.append(&rm);

                        row.append(&target_lbl);
                        row.append(&trigger_wrap);
                        row.append(&badge_wrap);
                        row.append(&action_wrap);
                    }
                    GlossaryRow::Term { term } => {
                        let target_lbl = Label::new(Some(&term));
                        target_lbl.add_css_class("miao-dict-target");
                        target_lbl.set_hexpand(true);
                        target_lbl.set_halign(Align::Start);
                        target_lbl.set_valign(Align::Center);
                        target_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                        target_lbl.set_tooltip_text(Some(&term));

                        let trigger_wrap = GtkBox::new(Orientation::Horizontal, 0);
                        trigger_wrap.set_size_request(COL_TRIGGER_WIDTH, -1);
                        trigger_wrap.set_valign(Align::Center);
                        let dash = Label::new(Some("—"));
                        dash.add_css_class("miao-dict-dash");
                        dash.set_halign(Align::Start);
                        trigger_wrap.append(&dash);

                        let badge_wrap = GtkBox::new(Orientation::Horizontal, 0);
                        badge_wrap.set_size_request(COL_TYPE_WIDTH, -1);
                        badge_wrap.set_halign(Align::Center);
                        badge_wrap.set_valign(Align::Center);
                        let badge = Label::new(Some("热词"));
                        badge.add_css_class("miao-badge-term");
                        badge_wrap.append(&badge);

                        let action_wrap = GtkBox::new(Orientation::Horizontal, 0);
                        action_wrap.set_size_request(COL_ACTION_WIDTH, -1);
                        action_wrap.set_halign(Align::End);
                        action_wrap.set_valign(Align::Center);
                        let rm = Button::with_label("×");
                        rm.add_css_class("miao-chip-remove");
                        rm.set_tooltip_text(Some("删除此热词"));
                        let term_owned = term.clone();
                        let cfg_c = Rc::clone(&cfg_ref);
                        let commit_c = Rc::clone(&commit);
                        rm.connect_clicked(move |_| {
                            let mut next = cfg_c.borrow().clone();
                            next.glossary.terms.retain(|t| t != &term_owned);
                            commit_c(next);
                        });
                        action_wrap.append(&rm);

                        row.append(&target_lbl);
                        row.append(&trigger_wrap);
                        row.append(&badge_wrap);
                        row.append(&action_wrap);
                    }
                }

                rows_box.append(&row);
            }
        })
    };

    // Segmented filter switching.
    for (filter, btn) in seg_buttons.iter() {
        let target_filter = *filter;
        let active_filter = Rc::clone(&active_filter);
        let seg_buttons = Rc::clone(&seg_buttons);
        let render = Rc::clone(&render_list);
        btn.connect_clicked(move |_| {
            if active_filter.get() == target_filter {
                return;
            }
            active_filter.set(target_filter);
            for (f, b) in seg_buttons.iter() {
                if *f == target_filter {
                    b.add_css_class("miao-seg-active");
                } else {
                    b.remove_css_class("miao-seg-active");
                }
            }
            render();
        });
    }

    // Live search filtering.
    {
        let render = Rc::clone(&render_list);
        search_entry.connect_search_changed(move |_| render());
    }

    // Unified single-entry add handler: target required, alias trigger optional.
    let submit_entry: Rc<dyn Fn()> = {
        let to_entry = to_entry.clone();
        let from_entry = from_entry.clone();
        let cfg_ref = Rc::clone(&current_cfg);
        let commit = Rc::clone(&commit_config);
        let err_lbl = error_label;
        Rc::new(move || {
            let to = to_entry.text().trim().to_owned();
            let from = from_entry.text().trim().to_owned();
            if to.is_empty() {
                return;
            }
            if !from.is_empty() && from == to {
                err_lbl.set_text("听错词与正确词相同，请修改后重试");
                err_lbl.set_visible(true);
                return;
            }
            let mut next = cfg_ref.borrow().clone();
            let mut changed = false;
            if !from.is_empty() {
                next.glossary.aliases.insert(from, to.clone());
                changed = true;
            }
            if !next.glossary.terms.iter().any(|t| t == &to) {
                next.glossary.terms.push(to);
                changed = true;
            }
            to_entry.set_text("");
            from_entry.set_text("");
            err_lbl.set_visible(false);
            err_lbl.set_text("");
            if changed {
                commit(next);
            }
        })
    };
    {
        let f = Rc::clone(&submit_entry);
        add_btn.connect_clicked(move |_| f());
    }
    {
        let f = Rc::clone(&submit_entry);
        to_entry.connect_activate(move |_| f());
    }
    {
        let f = Rc::clone(&submit_entry);
        from_entry.connect_activate(move |_| f());
    }

    let refresh: ConfigRefresh = {
        let render = Rc::clone(&render_list);
        Rc::new(move |_cfg| {
            render();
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
    let catalog_title = Label::new(Some("模型库"));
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
                let short_desc = match spec.id {
                    "qwen3-asr-0.6b-int8" => "语音识别",
                    "qwen3-4b-instruct-2507-q4_k_m" => "本地整理 · 推荐",
                    "qwen3-1.7b-q4_k_m" => "本地整理 · 轻量",
                    _ => spec.description,
                };
                let desc_lbl = Label::new(Some(short_desc));
                desc_lbl.add_css_class("miao-subtle");
                desc_lbl.set_halign(Align::Start);
                desc_lbl.set_tooltip_text(Some(spec.description));
                row_box.set_tooltip_text(Some(spec.description));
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
    page.append(&error_label);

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

fn default_config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("miaotype");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(home).join(".config").join("miaotype");
    }
    PathBuf::from(".config").join("miaotype")
}

fn open_external_target(target: String) {
    thread::spawn(move || {
        let _ = std::process::Command::new("xdg-open")
            .arg(&target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    });
}

fn build_duration_seg_row(
    title: &str,
    options: &[u64; 3],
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
                let btn = Button::with_label(&format!("{secs}s"));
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

fn sync_duration_seg(buttons: &[(u64, Button)], active_secs: u64) {
    for (secs, btn) in buttons {
        if *secs == active_secs {
            btn.add_css_class("miao-seg-active");
        } else {
            btn.remove_css_class("miao-seg-active");
        }
    }
}

enum UpdateCheckMsg {
    Done(Result<UpdateCheckResult, String>),
}

enum UpdateInstallMsg {
    Progress(UpdateProgress),
    Done(Result<(String, bool), String>),
}

fn build_general_page(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
    error_label: Label,
    is_demo: bool,
) -> (GtkBox, ConfigRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("通用"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Card 1: 系统
    let sys_card = GtkBox::new(Orientation::Vertical, 12);
    sys_card.add_css_class("miao-card");
    let sys_title = Label::new(Some("系统"));
    sys_title.add_css_class("miao-card-title");
    sys_title.set_halign(Align::Start);
    sys_card.append(&sys_title);

    let (autostart_row, autostart_switch) = switch_row("开机自动启动", None);
    autostart_row.set_tooltip_text(Some("登录桌面后自动常驻，并同步启动本地整理模型"));
    let autostart_err = Label::new(None);
    autostart_err.add_css_class("miao-error-text");
    autostart_err.set_halign(Align::Start);
    autostart_err.set_wrap(true);
    autostart_err.set_visible(false);

    let (mpris_row, mpris_switch) = switch_row("录音时暂停媒体", None);
    mpris_row.set_tooltip_text(Some("录音期间暂停播放中的媒体，结束后自动恢复"));
    bind_bool_switch(
        &mpris_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.features.mpris_pause_enabled,
        |c, v| c.features.mpris_pause_enabled = v,
    );

    let device_ids: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(vec![None]));
    let model = StringList::new(&["系统默认"]);
    let mic_row = GtkBox::new(Orientation::Horizontal, 12);
    let mic_lbl = Label::new(Some("输入麦克风"));
    mic_lbl.add_css_class("miao-card-title");
    mic_lbl.set_hexpand(true);
    mic_lbl.set_halign(Align::Start);
    mic_lbl.set_valign(Align::Center);
    let mic_dropdown = DropDown::new(Some(model.clone()), Option::<gtk4::Expression>::None);
    mic_dropdown.set_valign(Align::Center);
    mic_dropdown.set_sensitive(false);
    mic_row.append(&mic_lbl);
    mic_row.append(&mic_dropdown);

    // Enumerate audio input devices off the GTK main thread to avoid UI freezes.
    if !is_demo {
        let (tx, rx) = mpsc::channel::<Vec<AudioInputDevice>>();
        thread::spawn(move || {
            let _ = tx.send(list_input_devices());
        });
        let ids_poll = Rc::clone(&device_ids);
        let model_poll = model.clone();
        let dd_poll = mic_dropdown.clone();
        let cfg_poll = Rc::clone(&current_cfg);
        let syncing_poll = Rc::clone(&syncing);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(devices) => {
                let mut ids = ids_poll.borrow_mut();
                for dev in devices {
                    ids.push(Some(dev.id));
                    model_poll.append(&dev.description);
                }
                let wanted = cfg_poll.borrow().audio_input_device.clone();
                let selected_idx = ids.iter().position(|id| *id == wanted).unwrap_or(0);
                drop(ids);
                syncing_poll.set(true);
                dd_poll.set_selected(selected_idx as u32);
                syncing_poll.set(false);
                dd_poll.set_sensitive(true);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                dd_poll.set_sensitive(true);
                glib::ControlFlow::Break
            }
        });
    }

    {
        let cfg_ref = Rc::clone(&current_cfg);
        let syncing = Rc::clone(&syncing);
        let commit = Rc::clone(&commit_config);
        let ids = Rc::clone(&device_ids);
        mic_dropdown.connect_selected_notify(move |dd| {
            if syncing.get() || is_demo {
                return;
            }
            let idx = dd.selected() as usize;
            let chosen = ids.borrow().get(idx).cloned().flatten();
            let mut next = cfg_ref.borrow().clone();
            if next.audio_input_device != chosen {
                next.audio_input_device = chosen;
                commit(next);
            }
        });
    }

    let (rec_row, rec_buttons) = build_duration_seg_row(
        "录音时长上限",
        &[30, 60, 120],
        Rc::clone(&current_cfg),
        Rc::clone(&commit_config),
        |c| c.recording_max_secs,
        |c, v| c.recording_max_secs = v,
    );
    let (ttl_row, ttl_buttons) = build_duration_seg_row(
        "草稿保留时长",
        &[30, 60, 120],
        Rc::clone(&current_cfg),
        Rc::clone(&commit_config),
        |c| c.draft_ttl_secs,
        |c, v| c.draft_ttl_secs = v,
    );

    let cfg_dir = default_config_dir();
    let cfg_dir_str = cfg_dir.to_string_lossy().to_string();
    let cfg_dir_row = GtkBox::new(Orientation::Horizontal, 12);
    let cfg_dir_lbl = Label::new(Some("配置目录"));
    cfg_dir_lbl.add_css_class("miao-card-title");
    cfg_dir_lbl.set_hexpand(true);
    cfg_dir_lbl.set_halign(Align::Start);
    cfg_dir_lbl.set_valign(Align::Center);
    let open_dir_btn = Button::with_label("打开目录");
    open_dir_btn.add_css_class("miao-btn-secondary");
    open_dir_btn.set_tooltip_text(Some(&cfg_dir_str));
    open_dir_btn.set_valign(Align::Center);
    {
        let target = cfg_dir_str.clone();
        open_dir_btn.connect_clicked(move |_| {
            let _ = std::fs::create_dir_all(&target);
            open_external_target(target.clone());
        });
    }
    cfg_dir_row.append(&cfg_dir_lbl);
    cfg_dir_row.append(&open_dir_btn);

    sys_card.append(&autostart_row);
    sys_card.append(&autostart_err);
    sys_card.append(&row_divider());
    sys_card.append(&mic_row);
    sys_card.append(&row_divider());
    sys_card.append(&mpris_row);
    sys_card.append(&row_divider());
    sys_card.append(&rec_row);
    sys_card.append(&row_divider());
    sys_card.append(&ttl_row);
    sys_card.append(&row_divider());
    sys_card.append(&cfg_dir_row);
    page.append(&sys_card);

    // Card 2: 版本与更新
    let update_card = GtkBox::new(Orientation::Vertical, 10);
    update_card.add_css_class("miao-card");
    let update_title = Label::new(Some("版本与更新"));
    update_title.add_css_class("miao-card-title");
    update_title.set_halign(Align::Start);
    update_card.append(&update_title);

    let update_row = GtkBox::new(Orientation::Horizontal, 10);
    let ver_left = GtkBox::new(Orientation::Horizontal, 8);
    ver_left.set_hexpand(true);
    ver_left.set_valign(Align::Center);
    let cur_lbl = Label::new(Some("当前版本"));
    cur_lbl.add_css_class("miao-card-title");
    let ver_badge = Label::new(Some(&format!("v{}", env!("CARGO_PKG_VERSION"))));
    ver_badge.add_css_class("miao-badge-muted");
    ver_badge.set_valign(Align::Center);
    let update_status = Label::new(None);
    update_status.add_css_class("miao-subtle");
    update_status.set_halign(Align::Start);
    update_status.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    update_status.set_visible(false);
    ver_left.append(&cur_lbl);
    ver_left.append(&ver_badge);
    ver_left.append(&update_status);

    let update_btns = GtkBox::new(Orientation::Horizontal, 7);
    update_btns.set_halign(Align::End);
    update_btns.set_valign(Align::Center);
    let check_btn = Button::with_label("检查更新");
    check_btn.add_css_class("miao-btn-secondary");
    check_btn.set_valign(Align::Center);
    let install_btn = Button::with_label("立即更新");
    install_btn.add_css_class("miao-btn-accent");
    install_btn.set_valign(Align::Center);
    install_btn.set_visible(false);
    let release_page_btn = Button::with_label("打开发布页");
    release_page_btn.add_css_class("miao-btn-secondary");
    release_page_btn.set_valign(Align::Center);
    release_page_btn.set_visible(false);
    update_btns.append(&check_btn);
    update_btns.append(&install_btn);
    update_btns.append(&release_page_btn);

    update_row.append(&ver_left);
    update_row.append(&update_btns);
    update_card.append(&update_row);

    let update_progress = ProgressBar::new();
    update_progress.add_css_class("miao-model-progress");
    update_progress.set_visible(false);
    update_card.append(&update_progress);
    page.append(&update_card);

    // Card 3: 诊断与关于
    let about_card = GtkBox::new(Orientation::Vertical, 10);
    about_card.add_css_class("miao-card");
    let about_row = GtkBox::new(Orientation::Horizontal, 8);
    let about_title = Label::new(Some("诊断与关于"));
    about_title.add_css_class("miao-card-title");
    about_title.set_hexpand(true);
    about_title.set_halign(Align::Start);
    about_title.set_valign(Align::Center);
    let github_btn = Button::with_label("GitHub");
    github_btn.add_css_class("miao-btn-secondary");
    github_btn.set_tooltip_text(Some(GITHUB_REPO_URL));
    github_btn.set_valign(Align::Center);
    github_btn.connect_clicked(|_| open_external_target(GITHUB_REPO_URL.to_owned()));
    let diag_btn = Button::with_label("诊断自检");
    diag_btn.add_css_class("miao-btn-secondary");
    diag_btn.set_valign(Align::Center);
    about_row.append(&about_title);
    about_row.append(&github_btn);
    about_row.append(&diag_btn);
    about_card.append(&about_row);

    let diag_panel = GtkBox::new(Orientation::Vertical, 4);
    diag_panel.add_css_class("miao-diag-panel");
    diag_panel.set_visible(false);
    about_card.append(&diag_panel);
    page.append(&about_card);

    page.append(&error_label);

    // Autostart async toggle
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

    // Update check / install state
    let pending_release: Rc<RefCell<Option<ReleaseInfo>>> = Rc::new(RefCell::new(None));
    let checking_flag = Rc::new(Cell::new(false));
    let installing_flag = Rc::new(Cell::new(false));

    {
        let checking = Rc::clone(&checking_flag);
        let installing = Rc::clone(&installing_flag);
        let pending = Rc::clone(&pending_release);
        let status_lbl = update_status.clone();
        let install_b = install_btn.clone();
        let release_b = release_page_btn.clone();
        check_btn.clone().connect_clicked(move |btn| {
            if checking.get() || installing.get() {
                return;
            }
            checking.set(true);
            btn.set_sensitive(false);
            install_b.set_visible(false);
            release_b.set_visible(false);
            *pending.borrow_mut() = None;
            status_lbl.remove_css_class("miao-error-text");
            status_lbl.set_text("检查中…");
            status_lbl.set_tooltip_text(None);
            status_lbl.set_visible(true);

            let (tx, rx) = mpsc::channel::<UpdateCheckMsg>();
            thread::spawn(move || {
                let res = check_latest_release(env!("CARGO_PKG_VERSION"), DEFAULT_RELEASES_API_URL);
                let _ = tx.send(UpdateCheckMsg::Done(res));
            });

            let checking_poll = Rc::clone(&checking);
            let btn_poll = btn.clone();
            let pending_poll = Rc::clone(&pending);
            let status_poll = status_lbl.clone();
            let install_poll = install_b.clone();
            let release_poll = release_b.clone();
            glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                Ok(UpdateCheckMsg::Done(Ok(UpdateCheckResult::UpToDate { .. }))) => {
                    checking_poll.set(false);
                    btn_poll.set_sensitive(true);
                    status_poll.set_text("已是最新");
                    glib::ControlFlow::Break
                }
                Ok(UpdateCheckMsg::Done(Ok(UpdateCheckResult::NoReleasePublished { .. }))) => {
                    checking_poll.set(false);
                    btn_poll.set_sensitive(true);
                    status_poll.set_text("暂无发布版");
                    glib::ControlFlow::Break
                }
                Ok(UpdateCheckMsg::Done(Ok(UpdateCheckResult::UpdateAvailable {
                    release,
                    ..
                }))) => {
                    checking_poll.set(false);
                    btn_poll.set_sensitive(true);
                    let has_verified_asset = release
                        .asset
                        .as_ref()
                        .is_some_and(|a| a.checksum_url.is_some());
                    status_poll.set_text(&format!("发现 v{}", release.version));
                    if has_verified_asset {
                        install_poll.set_visible(true);
                        release_poll.set_visible(false);
                    } else {
                        install_poll.set_visible(false);
                        release_poll.set_visible(true);
                    }
                    *pending_poll.borrow_mut() = Some(release);
                    glib::ControlFlow::Break
                }
                Ok(UpdateCheckMsg::Done(Err(err))) => {
                    checking_poll.set(false);
                    btn_poll.set_sensitive(true);
                    status_poll.add_css_class("miao-error-text");
                    status_poll.set_text("检查失败");
                    status_poll.set_tooltip_text(Some(&err));
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    checking_poll.set(false);
                    btn_poll.set_sensitive(true);
                    status_poll.add_css_class("miao-error-text");
                    status_poll.set_text("检查失败");
                    glib::ControlFlow::Break
                }
            });
        });
    }

    {
        let pending = Rc::clone(&pending_release);
        release_page_btn.connect_clicked(move |_| {
            let url = pending
                .borrow()
                .as_ref()
                .map(|r| r.html_url.clone())
                .unwrap_or_else(|| format!("{GITHUB_REPO_URL}/releases"));
            open_external_target(url);
        });
    }

    {
        let installing = Rc::clone(&installing_flag);
        let pending = Rc::clone(&pending_release);
        let check_b = check_btn.clone();
        let status_lbl = update_status.clone();
        let bar = update_progress.clone();
        install_btn.clone().connect_clicked(move |btn| {
            if installing.get() {
                return;
            }
            if is_demo {
                status_lbl.remove_css_class("miao-error-text");
                status_lbl.set_text("演示模式不写盘");
                status_lbl.set_visible(true);
                return;
            }
            let Some(release) = pending.borrow().clone() else {
                return;
            };
            installing.set(true);
            btn.set_sensitive(false);
            check_b.set_sensitive(false);
            bar.set_fraction(0.0);
            bar.set_visible(true);
            status_lbl.remove_css_class("miao-error-text");
            status_lbl.set_text("准备更新…");
            status_lbl.set_tooltip_text(None);
            status_lbl.set_visible(true);

            let (tx, rx) = mpsc::channel::<UpdateInstallMsg>();
            let install_dir = default_install_dir();
            let staging_root = default_update_staging_root();
            thread::spawn(move || {
                let tx_prog = tx.clone();
                let res =
                    download_and_install_update(&release, &install_dir, &staging_root, move |p| {
                        let _ = tx_prog.send(UpdateInstallMsg::Progress(p));
                    })
                    .and_then(|applied| {
                        let restarted = restart_daemon_if_systemd()?;
                        Ok((applied.version, restarted))
                    });
                let _ = tx.send(UpdateInstallMsg::Done(res));
            });

            let installing_poll = Rc::clone(&installing);
            let btn_poll = btn.clone();
            let check_poll = check_b.clone();
            let status_poll = status_lbl.clone();
            let bar_poll = bar.clone();
            let badge_poll = ver_badge.clone();
            glib::timeout_add_local(Duration::from_millis(80), move || {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        UpdateInstallMsg::Progress(p) => {
                            if let Some(total) = p.total_bytes
                                && total > 0
                            {
                                let frac =
                                    (p.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0);
                                bar_poll.set_fraction(frac);
                                status_poll.set_text(&format!(
                                    "{} · {:.0}%",
                                    p.stage,
                                    frac * 100.0
                                ));
                            } else {
                                bar_poll.pulse();
                                status_poll.set_text(p.stage);
                            }
                        }
                        UpdateInstallMsg::Done(Ok((ver, restarted))) => {
                            installing_poll.set(false);
                            bar_poll.set_visible(false);
                            btn_poll.set_visible(false);
                            btn_poll.set_sensitive(true);
                            check_poll.set_sensitive(true);
                            badge_poll.set_text(&format!("v{ver}"));
                            if restarted {
                                status_poll.set_text(&format!("已更新至 v{ver}，正在重启…"));
                            } else {
                                status_poll.set_text(&format!("已更新至 v{ver}，请重启应用"));
                            }
                            return glib::ControlFlow::Break;
                        }
                        UpdateInstallMsg::Done(Err(err)) => {
                            installing_poll.set(false);
                            bar_poll.set_visible(false);
                            btn_poll.set_sensitive(true);
                            check_poll.set_sensitive(true);
                            status_poll.add_css_class("miao-error-text");
                            status_poll.set_text("更新失败");
                            status_poll.set_tooltip_text(Some(&err));
                            return glib::ControlFlow::Break;
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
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
        sync_duration_seg(&rec_buttons, cfg.recording_max_secs);
        sync_duration_seg(&ttl_buttons, cfg.draft_ttl_secs);
        mpris_switch.set_active(cfg.features.mpris_pause_enabled);
        let selected_idx = device_ids
            .borrow()
            .iter()
            .position(|id| *id == cfg.audio_input_device)
            .unwrap_or(0);
        mic_dropdown.set_selected(selected_idx as u32);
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

    #[test]
    fn build_glossary_rows_filters_deduplicates_and_sorts() {
        let mut cfg = Config::default();
        cfg.glossary.terms = vec![
            "Vivado".to_owned(),
            "Qwen3".to_owned(),
            "SystemVerilog".to_owned(),
        ];
        cfg.glossary
            .aliases
            .insert("维瓦多".to_owned(), "Vivado".to_owned());
        cfg.glossary
            .aliases
            .insert("昆山".to_owned(), "Qwen3".to_owned());
        cfg.glossary
            .aliases
            .insert("千问三".to_owned(), "Qwen3".to_owned());

        // `All` emits aliases first (sorted), then remaining canonical terms.
        let all = build_glossary_rows(&cfg, GlossaryFilter::All, "");
        assert_eq!(
            all,
            vec![
                GlossaryRow::Alias {
                    from: "千问三".to_owned(),
                    to: "Qwen3".to_owned(),
                },
                GlossaryRow::Alias {
                    from: "昆山".to_owned(),
                    to: "Qwen3".to_owned(),
                },
                GlossaryRow::Alias {
                    from: "维瓦多".to_owned(),
                    to: "Vivado".to_owned(),
                },
                GlossaryRow::Term {
                    term: "SystemVerilog".to_owned(),
                },
            ]
        );

        // `Aliases` shows only alias mappings.
        let aliases = build_glossary_rows(&cfg, GlossaryFilter::Aliases, "");
        assert_eq!(aliases.len(), 3);
        assert!(
            aliases
                .iter()
                .all(|r| matches!(r, GlossaryRow::Alias { .. }))
        );

        // `Terms` shows every canonical term including those targeted by aliases.
        let terms = build_glossary_rows(&cfg, GlossaryFilter::Terms, "");
        assert_eq!(
            terms,
            vec![
                GlossaryRow::Term {
                    term: "Qwen3".to_owned(),
                },
                GlossaryRow::Term {
                    term: "SystemVerilog".to_owned(),
                },
                GlossaryRow::Term {
                    term: "Vivado".to_owned(),
                },
            ]
        );

        // Case-insensitive search matches target, trigger alias, and terms.
        let by_target = build_glossary_rows(&cfg, GlossaryFilter::All, "qwen");
        assert_eq!(by_target.len(), 2);
        let by_trigger = build_glossary_rows(&cfg, GlossaryFilter::All, "维瓦");
        assert_eq!(
            by_trigger,
            vec![GlossaryRow::Alias {
                from: "维瓦多".to_owned(),
                to: "Vivado".to_owned(),
            }]
        );
        let by_term = build_glossary_rows(&cfg, GlossaryFilter::All, "VERILOG");
        assert_eq!(
            by_term,
            vec![GlossaryRow::Term {
                term: "SystemVerilog".to_owned(),
            }]
        );

        // Non-matching query returns empty vector.
        assert!(build_glossary_rows(&cfg, GlossaryFilter::All, "no-such-word").is_empty());
        assert!(build_glossary_rows(&Config::default(), GlossaryFilter::All, "").is_empty());
    }
}
