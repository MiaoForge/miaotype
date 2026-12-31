//! Six-page GTK4 "喵言设置" window (`MiaoType Settings`).
//!
//! Decoupled from [`crate::runtime::DaemonRuntime`] via [`SettingsBackend`] so the
//! same UI can run live against `miaotyped` or read-only via `--demo-ui settings`.

pub mod async_jobs;
mod css;
mod doctor;
mod general;
mod glossary;
mod models;
mod overview;
mod shortcuts;
mod style;
mod widgets;

pub use doctor::run_inline_diagnostics;
pub use glossary::{GlossaryFilter, GlossaryRow, build_glossary_rows};
pub use overview::{
    OverviewReadinessSummary, format_chart_scale_ticks, format_saved_duration, is_fully_offline,
    normalize_bar_heights, short_date_label, summarize_overview_readiness,
};
pub use style::{
    conciseness_label, conciseness_to_scale, scale_to_conciseness, scale_to_tone, tone_label,
    tone_to_scale,
};

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, Label, Orientation, Stack,
    StackTransitionType,
};
use miaotype_core::{Config, UsageStats};

use crate::portal::PortalShortcutsStatus;
use crate::runtime::AsrEngineStatus;

use css::{load_settings_css, load_symbolic_icon};
use general::build_general_page;
use glossary::build_glossary_page;
use models::build_models_page;
use overview::build_overview_page;
use shortcuts::build_shortcuts_page;
use style::build_style_page;
use widgets::wrap_page_scroll;

/// Backend callbacks backing the settings window (live daemon or read-only demo).
pub struct SettingsBackend {
    pub load_config: Rc<dyn Fn() -> Config>,
    pub save_config: Rc<dyn Fn(Config) -> Result<(), String>>,
    pub load_stats: Rc<dyn Fn() -> UsageStats>,
    pub asr_status: Rc<dyn Fn() -> AsrEngineStatus>,
    pub portal_status: Rc<dyn Fn() -> PortalShortcutsStatus>,
    pub is_demo: bool,
}

type RefreshFn = Rc<dyn Fn()>;
pub(super) type ConfigRefresh = Rc<dyn Fn(&Config)>;
pub(super) type OverviewRefresh = Rc<dyn Fn(&Config, &UsageStats)>;

/// Handle to the lazily shown `MiaoType Settings` window.
pub struct SettingsWindow {
    window: ApplicationWindow,
    refresh: RefreshFn,
    switch_page: Rc<dyn Fn(&str)>,
}

impl SettingsWindow {
    pub fn build(app: &Application, backend: SettingsBackend) -> Self {
        load_settings_css();

        let area = gtk4::gdk::Display::default()
            .and_then(|display| display.monitors().item(0))
            .and_then(|m| m.downcast::<gtk4::gdk::Monitor>().ok())
            .map(|m| (m.geometry().width(), m.geometry().height()));
        let size = miaotype_runtime::settings_window::SettingsWindow::fit(area);
        let window = ApplicationWindow::builder()
            .application(app)
            .title("MiaoType Settings")
            .default_width(size.initial.0)
            .default_height(size.initial.1)
            .width_request(size.minimum.0)
            .height_request(size.minimum.1)
            .resizable(true)
            .hide_on_close(!backend.is_demo)
            .build();
        window.add_css_class("miao-settings-window");
        // Keep client-side resize borders without a separate title row.
        let empty_bar = GtkBox::new(Orientation::Horizontal, 0);
        empty_bar.set_visible(false);
        window.set_titlebar(Some(&empty_bar));

        let root = GtkBox::new(Orientation::Horizontal, 0);
        root.add_css_class("miao-settings-root");
        window.set_child(Some(&root));

        let current_cfg = Rc::new(RefCell::new((backend.load_config)()));
        let syncing = Rc::new(Cell::new(false));
        let save_fn = Rc::clone(&backend.save_config);
        let load_cfg_fn = Rc::clone(&backend.load_config);
        let load_stats_fn = Rc::clone(&backend.load_stats);
        let asr_status_fn = Rc::clone(&backend.asr_status);
        let portal_status_fn = Rc::clone(&backend.portal_status);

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
        brand_text.set_hexpand(true);
        let close = Button::from_icon_name("window-close-symbolic");
        close.add_css_class("miao-settings-close");
        close.set_tooltip_text(Some("关闭设置"));
        close.set_valign(Align::Center);
        let weak_window = window.downgrade();
        close.connect_clicked(move |_| {
            if let Some(window) = weak_window.upgrade() {
                window.close();
            }
        });
        brand.append(&close);
        let handle = gtk4::WindowHandle::new();
        handle.set_child(Some(&brand));
        sidebar.append(&handle);

        let nav_specs = [
            ("overview", "◈", "总览"),
            ("style", "✦", "表达风格"),
            ("shortcuts", "⌘", "快捷键与指令"),
            ("glossary", "◫", "个人词表"),
            ("models", "◎", "本地模型"),
            ("general", "⚙", "通用"),
        ];
        let nav_buttons: Rc<Vec<(&'static str, Button)>> = Rc::new(
            nav_specs
                .iter()
                .map(|&(name, icon, label)| {
                    let btn = Button::new();
                    btn.add_css_class("miao-nav-btn");
                    btn.set_halign(Align::Fill);
                    let row = GtkBox::new(Orientation::Horizontal, 8);
                    row.set_halign(Align::Start);
                    let icon_lbl = Label::new(Some(icon));
                    icon_lbl.add_css_class("miao-nav-icon");
                    icon_lbl.set_halign(Align::Center);
                    let text_lbl = Label::new(Some(label));
                    text_lbl.set_halign(Align::Start);
                    row.append(&icon_lbl);
                    row.append(&text_lbl);
                    btn.set_child(Some(&row));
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
        let (overview_page, refresh_overview) = build_overview_page(
            Rc::clone(&switch_page),
            Rc::clone(&current_cfg),
            Rc::clone(&asr_status_fn),
            Rc::clone(&portal_status_fn),
            backend.is_demo,
        );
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
            Rc::clone(&portal_status_fn),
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
            Rc::clone(&asr_status_fn),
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
                let live_asr = asr_status_fn();
                match (&live_asr, offline) {
                    (AsrEngineStatus::Ready { .. }, true) => {
                        sidebar_status.set_text("● 本地离线就绪");
                        sidebar_status.remove_css_class("miao-status-pill-warn");
                    }
                    (AsrEngineStatus::Ready { .. }, false) => {
                        sidebar_status.set_text("● 已启用远端整理");
                        sidebar_status.add_css_class("miao-status-pill-warn");
                    }
                    (AsrEngineStatus::Loading, _) => {
                        sidebar_status.set_text("● 语音引擎加载中");
                        sidebar_status.add_css_class("miao-status-pill-warn");
                    }
                    (AsrEngineStatus::LoadFailed(_), _) => {
                        sidebar_status.set_text("● 语音引擎未就绪");
                        sidebar_status.add_css_class("miao-status-pill-warn");
                    }
                    (AsrEngineStatus::Unconfigured | AsrEngineStatus::MissingFiles(_), _) => {
                        sidebar_status.set_text("● 本地模型待配置");
                        sidebar_status.add_css_class("miao-status-pill-warn");
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_core::{Conciseness, PolishConfig, Tone};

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

    #[test]
    fn overview_chart_scale_ticks_and_readiness_summary_are_honest() {
        assert_eq!(
            format_chart_scale_ticks(&[0, 0, 0, 0, 0, 0, 0]),
            ("0 字".to_owned(), "".to_owned(), "0".to_owned())
        );
        assert_eq!(
            format_chart_scale_ticks(&[10, 80, 40, 120, 0, 50, 90]),
            ("120 字".to_owned(), "60".to_owned(), "0".to_owned())
        );

        let cfg = Config::default();
        let unready = summarize_overview_readiness(
            &cfg,
            &AsrEngineStatus::Unconfigured,
            &PortalShortcutsStatus::Disabled,
        );
        assert!(!unready.asr_ok);
        assert_eq!(unready.asr_detail, "未配置语音模型");
        assert!(unready.shortcut_ok);

        let ready = summarize_overview_readiness(
            &cfg,
            &AsrEngineStatus::Ready { model_dir: None },
            &PortalShortcutsStatus::Bound,
        );
        assert!(ready.asr_ok);
        assert!(ready.asr_detail.starts_with("已就绪"));
        assert!(ready.shortcut_ok);

        let portal_err = summarize_overview_readiness(
            &cfg,
            &AsrEngineStatus::Ready { model_dir: None },
            &PortalShortcutsStatus::Failed("denied".to_owned()),
        );
        assert!(!portal_err.shortcut_ok);
        assert!(portal_err.shortcut_detail.contains("denied"));
    }
}
