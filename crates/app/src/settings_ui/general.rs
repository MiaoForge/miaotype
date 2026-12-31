//! Settings page 6: System autostart, microphone selection, durations, updates, and diagnostics.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, DropDown, Label, Orientation, ProgressBar, StringList};
use miaotype_audio::list_input_devices;
use miaotype_core::{
    Config, DEFAULT_RELEASES_API_URL, GITHUB_REPO_URL, ReleaseInfo, UpdateCheckResult,
    UpdateProgress, check_latest_release, default_install_dir, default_update_staging_root,
    download_and_install_update,
};

use crate::autostart::{
    is_autostart_available, is_autostart_enabled, restart_daemon_if_systemd, set_autostart_enabled,
};

use super::ConfigRefresh;
use super::async_jobs::{AsyncJobOutcome, GenerationGate, run_bg_with_timeout};
use super::doctor::run_inline_diagnostics;
use super::widgets::{
    bind_bool_switch, build_duration_seg_row, default_config_dir, open_external_target,
    row_divider, switch_row, sync_duration_seg,
};

enum UpdateCheckMsg {
    Done(Result<UpdateCheckResult, String>),
}

enum UpdateInstallMsg {
    Progress(UpdateProgress),
    Done(Result<(String, bool), String>),
}

pub(super) fn build_general_page(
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

    let mic_gate = GenerationGate::new();
    let autostart_gate = GenerationGate::new();
    let diag_gate = GenerationGate::new();

    // Enumerate audio input devices off the GTK main thread with bounded timeout & staleness guard.
    if !is_demo {
        let ids_poll = Rc::clone(&device_ids);
        let model_poll = model.clone();
        let dd_poll = mic_dropdown.clone();
        let cfg_poll = Rc::clone(&current_cfg);
        let syncing_poll = Rc::clone(&syncing);
        run_bg_with_timeout(
            &mic_gate,
            Duration::from_secs(5),
            list_input_devices,
            move |outcome| {
                if let AsyncJobOutcome::Completed(devices) = outcome {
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
                }
                dd_poll.set_sensitive(true);
            },
        );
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
        &[0, 30, 60, 120],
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

    // Autostart async toggle (off GTK main thread with timeout + generation staleness guard).
    {
        let syncing = Rc::clone(&syncing);
        let err_lbl = autostart_err.clone();
        let gate = autostart_gate.clone();
        autostart_switch.connect_state_set(move |sw, active| {
            if syncing.get() || is_demo {
                return glib::Propagation::Proceed;
            }
            sw.set_sensitive(false);
            err_lbl.set_visible(false);
            err_lbl.set_text("");

            let sw_poll = sw.clone();
            let syncing_poll = Rc::clone(&syncing);
            let err_poll = err_lbl.clone();
            run_bg_with_timeout(
                &gate,
                Duration::from_secs(6),
                move || set_autostart_enabled(active),
                move |outcome| match outcome {
                    AsyncJobOutcome::Completed(Ok(())) => {
                        sw_poll.set_sensitive(true);
                    }
                    AsyncJobOutcome::Completed(Err(msg)) => {
                        syncing_poll.set(true);
                        sw_poll.set_active(!active);
                        syncing_poll.set(false);
                        sw_poll.set_sensitive(true);
                        err_poll.set_text(&format!("设置开机自启失败：{msg}"));
                        err_poll.set_visible(true);
                    }
                    AsyncJobOutcome::TimedOut => {
                        syncing_poll.set(true);
                        sw_poll.set_active(!active);
                        syncing_poll.set(false);
                        sw_poll.set_sensitive(true);
                        err_poll.set_text("设置开机自启超时，请检查 systemd 用户会话");
                        err_poll.set_visible(true);
                    }
                    AsyncJobOutcome::Disconnected => {
                        syncing_poll.set(true);
                        sw_poll.set_active(!active);
                        syncing_poll.set(false);
                        sw_poll.set_sensitive(true);
                        err_poll.set_text("设置开机自启失败：后台任务异常中断");
                        err_poll.set_visible(true);
                    }
                },
            );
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

    // Inline read-only diagnostics button (runs strictly off the GTK main thread with timeout + staleness guard).
    {
        let cfg_ref = Rc::clone(&current_cfg);
        let panel = diag_panel.clone();
        let gate = diag_gate.clone();
        diag_btn.connect_clicked(move |btn| {
            if panel.is_visible() {
                gate.invalidate();
                panel.set_visible(false);
                return;
            }
            while let Some(child) = panel.first_child() {
                panel.remove(&child);
            }
            let loading = Label::new(Some("正在执行只读自检（不开麦、不联网）…"));
            loading.add_css_class("miao-muted");
            loading.set_halign(Align::Start);
            panel.append(&loading);
            panel.set_visible(true);
            btn.set_sensitive(false);

            let cfg = cfg_ref.borrow().clone();
            let panel_done = panel.clone();
            let btn_done = btn.clone();
            run_bg_with_timeout(
                &gate,
                Duration::from_secs(5),
                move || run_inline_diagnostics(&cfg),
                move |outcome| {
                    btn_done.set_sensitive(true);
                    while let Some(child) = panel_done.first_child() {
                        panel_done.remove(&child);
                    }
                    match outcome {
                        AsyncJobOutcome::Completed(rows) => {
                            for (name, ok, detail) in rows {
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
                                panel_done.append(&row);
                            }
                        }
                        AsyncJobOutcome::TimedOut => {
                            let lbl = Label::new(Some("诊断探测超时（部分桌面工具未响应）"));
                            lbl.add_css_class("miao-error-text");
                            lbl.set_halign(Align::Start);
                            panel_done.append(&lbl);
                        }
                        AsyncJobOutcome::Disconnected => {
                            let lbl = Label::new(Some("诊断任务异常中断"));
                            lbl.add_css_class("miao-error-text");
                            lbl.set_halign(Align::Start);
                            panel_done.append(&lbl);
                        }
                    }
                },
            );
        });
    }

    let refresh: ConfigRefresh = {
        let syncing = Rc::clone(&syncing);
        let gate = autostart_gate;
        Rc::new(move |cfg| {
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
                // Query systemctl off the GTK main thread with timeout + staleness guard.
                let sw_poll = autostart_switch.clone();
                let syncing_poll = Rc::clone(&syncing);
                run_bg_with_timeout(
                    &gate,
                    Duration::from_secs(4),
                    || {
                        let available = is_autostart_available();
                        let enabled = available && is_autostart_enabled();
                        (available, enabled)
                    },
                    move |outcome| {
                        if let AsyncJobOutcome::Completed((available, enabled)) = outcome {
                            syncing_poll.set(true);
                            sw_poll.set_sensitive(available);
                            sw_poll.set_active(enabled);
                            syncing_poll.set(false);
                        } else {
                            sw_poll.set_sensitive(false);
                        }
                    },
                );
            }
        })
    };

    (page, refresh)
}
