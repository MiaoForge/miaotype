//! Settings page 5: Local ASR/polish engine status and resumable built-in model catalog.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, CheckButton, Label, Orientation, ProgressBar, Switch};
use miaotype_asr::inspect_qwen3_asr_model_dir;
use miaotype_core::{
    Config, DownloadProgress, ModelKind, builtin_model_catalog, default_models_dir, download_model,
    format_bytes_human, is_model_installed,
};

use crate::runtime::AsrEngineStatus;

use super::ConfigRefresh;
use super::widgets::{row_divider, set_dot_state};

pub(super) fn build_models_page(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
    asr_status_fn: Rc<dyn Fn() -> AsrEngineStatus>,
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
                                        let needs_asr_dir =
                                            cfg_poll.borrow().model_dir.as_deref().is_none_or(
                                                |p| !inspect_qwen3_asr_model_dir(p).valid,
                                            );
                                        if spec.kind == ModelKind::AsrArchive && needs_asr_dir {
                                            let mut next = cfg_poll.borrow().clone();
                                            next.model_dir = Some(path);
                                            commit_poll(next);
                                        } else if spec.kind == ModelKind::AsrRuntime
                                            && cfg_poll.borrow().asr_runtime_lib.is_none()
                                        {
                                            let mut next = cfg_poll.borrow().clone();
                                            next.asr_runtime_lib = Some(path);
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
        // Real live ASR engine status (never pretends ready when UnwiredAsrEngine is active).
        let live_asr = asr_status_fn();
        match live_asr {
            AsrEngineStatus::Ready { model_dir } => {
                let dir = model_dir.as_deref().or(cfg.model_dir.as_deref());
                let name = dir
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("local-model");
                asr_info.set_text(&format!("{name} · {} 线程", cfg.asr_num_threads));
                set_dot_state(&asr_dot, true);
            }
            AsrEngineStatus::Loading => {
                asr_info.set_text("正在加载语音引擎…");
                set_dot_state(&asr_dot, false);
            }
            AsrEngineStatus::Unconfigured => {
                asr_info.set_text("未配置（请在下方下载模型）");
                set_dot_state(&asr_dot, false);
            }
            AsrEngineStatus::MissingFiles(missing) => {
                asr_info.set_text(&format!("模型文件不完整：缺少 {}", missing.join(", ")));
                set_dot_state(&asr_dot, false);
            }
            AsrEngineStatus::LoadFailed(reason) => {
                asr_info.set_text(&format!("引擎未就绪：{reason}"));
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
        let custom_asr_runtime_ready = cfg.asr_runtime_lib.as_deref().is_some_and(|p| p.is_file());
        for row in catalog_rows.iter() {
            if row.downloading.get() {
                continue;
            }
            let installed = models_dir
                .as_deref()
                .is_some_and(|d| is_model_installed(d, row.spec))
                || (row.spec.kind == ModelKind::AsrArchive && custom_asr_ready)
                || (row.spec.kind == ModelKind::AsrRuntime && custom_asr_runtime_ready);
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
