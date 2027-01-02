//! Expanded draft bar widgets, in-place state refresh, layout transitions, and risk drawer.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, EventControllerFocus, Label, MenuButton, Orientation, PolicyType,
    Popover, ScrolledWindow, TextView, WrapMode,
};

use crate::runtime::{DraftCapabilities, UiCommand};

use super::UiCommandHandler;
use super::css::load_symbolic_icon;

/// Clamp saved cursor (`insert`) and selection (`bound`) offsets cleanly into a
/// rebuilt text buffer of length `char_len` (in Unicode scalar characters).
pub fn clamp_cursor_selection_offsets(insert: i32, bound: i32, char_len: i32) -> (i32, i32) {
    let max_off = char_len.max(0);
    (insert.clamp(0, max_off), bound.clamp(0, max_off))
}

/// Format the risk drawer's primary reason line (at most two items inline, summary count beyond).
pub fn format_risk_drawer_reasons(risk_summaries: &[String]) -> String {
    if risk_summaries.len() <= 2 {
        risk_summaries.join("；")
    } else {
        format!(
            "{} 等 {} 项风险",
            risk_summaries[..2].join("；"),
            risk_summaries.len()
        )
    }
}

/// Decide whether the expanded draft bar uses the stacked full-width card layout.
///
/// Budget for the compact text column, counting wide characters as two cells.
pub fn is_stacked_draft_layout(text: &str, risk_summaries: &[String]) -> bool {
    !risk_summaries.is_empty()
        || text.contains('\n')
        || text
            .chars()
            .take(39)
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum::<usize>()
            > 38
}

/// Format the clickable Tab-toggle hint in the top risk strip.
pub fn format_risk_tab_hint(showing_original: bool) -> &'static str {
    if showing_original {
        "返回整理 ⇥"
    } else {
        "对照原文 ⇥"
    }
}

#[allow(clippy::too_many_arguments)]
fn append_draft_action_controls(
    container: &GtkBox,
    showing_original: bool,
    suggested_alias: Option<&(String, String)>,
    repolish_busy: bool,
    can_undo_repolish: bool,
    repolish_remote_warning: bool,
    remaining_ttl_secs: u64,
    capabilities: &DraftCapabilities,
    on_cmd: &UiCommandHandler,
    active_suggested_alias: &Rc<RefCell<Option<(String, String)>>>,
    active_draft_revision: &Rc<Cell<u64>>,
) {
    let learn_btn = Button::with_label("");
    learn_btn.set_widget_name("miao-learn-btn");
    learn_btn.add_css_class("miao-btn-learn");
    learn_btn.set_tooltip_text(Some("记住该词修正并立即生效"));
    learn_btn.set_valign(Align::Center);
    if let Some((from, to)) = suggested_alias {
        learn_btn.set_label(&format!("+ 记词 {from}→{to}"));
        learn_btn.set_visible(true);
    } else {
        learn_btn.set_visible(false);
    }
    {
        let cb_learn = Rc::clone(on_cmd);
        let alias_ref = Rc::clone(active_suggested_alias);
        learn_btn.connect_clicked(move |_| {
            if let Some((from, to)) = alias_ref.borrow().clone() {
                cb_learn(UiCommand::LearnAlias { from, to });
            }
        });
    }
    container.append(&learn_btn);

    let undo_btn = Button::with_label("撤销追说");
    undo_btn.set_widget_name("miao-undo-voice-edit-btn");
    undo_btn.add_css_class("miao-btn-ghost");
    undo_btn.set_tooltip_text(Some("撤销最近一次追说修改 (Alt+Z)"));
    undo_btn.set_valign(Align::Center);
    undo_btn.set_visible(capabilities.can_undo_voice_edit);
    let cb_undo = Rc::clone(on_cmd);
    undo_btn.connect_clicked(move |_| cb_undo(UiCommand::UndoDraftVoiceEdit));
    container.append(&undo_btn);

    let voice_edit_btn = Button::with_label("追说");
    voice_edit_btn.set_widget_name("miao-voice-edit-btn");
    voice_edit_btn.add_css_class("miao-btn-ghost");
    apply_voice_edit_button_state(&voice_edit_btn, capabilities);
    voice_edit_btn.set_valign(Align::Center);
    let cb_voice_edit = Rc::clone(on_cmd);
    voice_edit_btn.connect_clicked(move |_| cb_voice_edit(UiCommand::ToggleDraftVoiceEdit));
    container.append(&voice_edit_btn);

    // Compact repolish popover menu so short drafts stay single-line without overflowing buttons.
    let repolish_menu_btn = MenuButton::builder().label("重整").build();
    repolish_menu_btn.set_widget_name("miao-repolish-menu-btn");
    repolish_menu_btn.add_css_class("miao-btn-ghost");
    repolish_menu_btn.set_valign(Align::Center);
    repolish_menu_btn.set_tooltip_text(Some(if repolish_remote_warning {
        "重新整理当前草稿（将发往已授权远端，不含个人记录）"
    } else {
        "重新整理当前草稿（不写入学习记录，不自动粘贴）"
    }));
    let pop_box = GtkBox::new(Orientation::Vertical, 4);
    pop_box.set_margin_top(6);
    pop_box.set_margin_bottom(6);
    pop_box.set_margin_start(6);
    pop_box.set_margin_end(6);
    let popover = Popover::builder().child(&pop_box).build();
    if repolish_remote_warning {
        let remote_lbl = Label::new(Some("远端整理（不含个人记录）"));
        remote_lbl.add_css_class("miao-hint-muted");
        remote_lbl.set_halign(Align::Start);
        pop_box.append(&remote_lbl);
    }
    for mode in [
        miaotype_core::DraftRepolishMode::Tighter,
        miaotype_core::DraftRepolishMode::Natural,
        miaotype_core::DraftRepolishMode::Verbatim,
        miaotype_core::DraftRepolishMode::List,
        miaotype_core::DraftRepolishMode::FixOnly,
        miaotype_core::DraftRepolishMode::RestoreOriginal,
    ] {
        let item_btn = Button::with_label(mode.label());
        item_btn.set_widget_name(&format!("miao-repolish-btn-{}", mode.as_str()));
        item_btn.add_css_class("miao-btn-ghost");
        item_btn.set_halign(Align::Fill);
        item_btn.set_sensitive(
            !repolish_busy || mode == miaotype_core::DraftRepolishMode::RestoreOriginal,
        );
        let cb = Rc::clone(on_cmd);
        let rev_ref = Rc::clone(active_draft_revision);
        let pop_ref = popover.clone();
        item_btn.connect_clicked(move |_| {
            pop_ref.popdown();
            cb(UiCommand::RepolishDraft {
                draft_revision: rev_ref.get(),
                mode,
            });
        });
        pop_box.append(&item_btn);
    }
    if can_undo_repolish {
        let undo_repolish_btn = Button::with_label("撤销整理");
        undo_repolish_btn.set_widget_name("miao-undo-repolish-btn");
        undo_repolish_btn.add_css_class("miao-btn-ghost");
        undo_repolish_btn.set_halign(Align::Fill);
        let cb = Rc::clone(on_cmd);
        let rev_ref = Rc::clone(active_draft_revision);
        let pop_ref = popover.clone();
        undo_repolish_btn.connect_clicked(move |_| {
            pop_ref.popdown();
            cb(UiCommand::UndoRepolish {
                draft_revision: rev_ref.get(),
            });
        });
        pop_box.append(&undo_repolish_btn);
    }
    repolish_menu_btn.set_popover(Some(&popover));
    container.append(&repolish_menu_btn);

    if repolish_busy {
        let cancel_btn = Button::with_label("取消整理");
        cancel_btn.set_widget_name("miao-cancel-repolish-btn");
        cancel_btn.add_css_class("miao-btn-ghost");
        cancel_btn.set_valign(Align::Center);
        let cb = Rc::clone(on_cmd);
        let rev_ref = Rc::clone(active_draft_revision);
        cancel_btn.connect_clicked(move |_| {
            cb(UiCommand::CancelRepolish {
                draft_revision: rev_ref.get(),
            });
        });
        container.append(&cancel_btn);
    }

    let toggle_btn = Button::with_label(if showing_original { "整理" } else { "原文" });
    toggle_btn.set_widget_name("miao-toggle-btn");
    toggle_btn.add_css_class("miao-btn-ghost");
    toggle_btn.set_tooltip_text(Some("切换原文 / 整理版 (Tab)"));
    toggle_btn.set_valign(Align::Center);
    let cb_tab = Rc::clone(on_cmd);
    toggle_btn.connect_clicked(move |_| cb_tab(UiCommand::ToggleView));
    container.append(&toggle_btn);

    let copy_btn = Button::with_label("");
    copy_btn.set_widget_name("miao-copy-btn");
    copy_btn.set_valign(Align::Center);
    let cb_copy = Rc::clone(on_cmd);
    copy_btn.connect_clicked(move |_| cb_copy(UiCommand::CopyFull));
    container.append(&copy_btn);

    let paste_btn = Button::with_label("粘贴 ↵");
    paste_btn.set_widget_name("miao-paste-btn");
    paste_btn.add_css_class("miao-btn-primary");
    paste_btn.set_tooltip_text(Some("粘贴到目标窗口 (Enter)"));
    paste_btn.set_valign(Align::Center);
    let cb_paste = Rc::clone(on_cmd);
    paste_btn.connect_clicked(move |_| cb_paste(UiCommand::RequestDelayedPaste));
    container.append(&paste_btn);
    apply_paste_copy_button_state(&copy_btn, &paste_btn, capabilities);

    let ttl_label = Label::new(Some(&format!("{remaining_ttl_secs}s")));
    ttl_label.set_widget_name("miao-ttl-label");
    ttl_label.add_css_class("miao-label-mono");
    ttl_label.set_valign(Align::Center);
    ttl_label.set_visible(remaining_ttl_secs <= 15);
    container.append(&ttl_label);

    let close_btn = Button::with_label("×");
    close_btn.add_css_class("miao-btn-icon");
    close_btn.set_tooltip_text(Some("丢弃草稿 (Esc)"));
    close_btn.set_valign(Align::Center);
    let cb_close = Rc::clone(on_cmd);
    close_btn.connect_clicked(move |_| cb_close(UiCommand::Discard));
    container.append(&close_btn);
}

fn apply_voice_edit_button_state(btn: &Button, capabilities: &DraftCapabilities) {
    if capabilities.can_voice_edit {
        btn.set_opacity(1.0);
        btn.set_tooltip_text(Some("追说一句修改草稿 (Alt+R)"));
    } else {
        btn.set_opacity(0.55);
        let tip = capabilities
            .voice_edit_blocked_reason
            .as_deref()
            .unwrap_or("追说修改不可用");
        btn.set_tooltip_text(Some(tip));
    }
}

fn apply_paste_copy_button_state(
    copy_btn: &Button,
    paste_btn: &Button,
    capabilities: &DraftCapabilities,
) {
    paste_btn.set_visible(capabilities.can_paste);
    copy_btn.set_label(if capabilities.can_paste {
        "复制"
    } else {
        "复制 ↵"
    });
    if capabilities.can_paste {
        copy_btn.remove_css_class("miao-btn-primary");
        copy_btn.add_css_class("miao-btn-ghost");
        copy_btn.set_tooltip_text(Some("复制全文或选区 (Ctrl+C)"));
    } else {
        copy_btn.remove_css_class("miao-btn-ghost");
        copy_btn.add_css_class("miao-btn-primary");
        let tip = match capabilities.paste_blocked_reason.as_deref() {
            Some(reason) => format!("复制全文或选区 (Enter / Ctrl+C · {reason})"),
            None => "复制全文或选区 (Enter / Ctrl+C)".to_owned(),
        };
        copy_btn.set_tooltip_text(Some(&tip));
    }
}

/// Short badge text shown on the draft bar to distinguish original transcript,
/// polished text, unchanged output, disabled rules mode, or degradation reason.
pub fn polish_mode_badge_label(
    showing_original: bool,
    polish_status: Option<miaotype_core::PolishStatus>,
) -> &'static str {
    if showing_original {
        return "说话原文";
    }
    match polish_status {
        Some(status) => status.short_label(),
        None => "整理版",
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_expanded_draft_bar(
    text: &str,
    showing_original: bool,
    risk_summaries: &[String],
    pending_hint: Option<&str>,
    polish_status: Option<miaotype_core::PolishStatus>,
    suggested_alias: Option<&(String, String)>,
    disambiguations: &[miaotype_core::DisambiguationOption],
    repolish_busy: bool,
    can_undo_repolish: bool,
    repolish_remote_warning: bool,
    remaining_ttl_secs: u64,
    capabilities: &DraftCapabilities,
    on_cmd: &UiCommandHandler,
    updating_buffer: &Rc<Cell<bool>>,
    active_suggested_alias: &Rc<RefCell<Option<(String, String)>>>,
    active_draft_revision: &Rc<Cell<u64>>,
) -> (GtkBox, TextView) {
    let stacked = pending_hint.is_some()
        || !disambiguations.is_empty()
        || is_stacked_draft_layout(text, risk_summaries);
    let card = GtkBox::new(Orientation::Vertical, 0);
    card.add_css_class("miao-draft-card");
    if stacked {
        card.add_css_class("miao-draft-card-stacked");
    }
    if !risk_summaries.is_empty() {
        card.add_css_class("miao-draft-card-risk");
    }

    // Editable plain-text TextView shared by both layouts.
    let text_view = TextView::new();
    text_view.set_widget_name("miao-draft-textview");
    text_view.add_css_class("miao-draft-textview");
    text_view.set_wrap_mode(WrapMode::WordChar);
    text_view.set_accepts_tab(false);
    text_view.set_hexpand(true);
    text_view.set_valign(if stacked { Align::Fill } else { Align::Center });
    text_view.set_top_margin(2);
    text_view.set_bottom_margin(2);
    if stacked {
        text_view.set_pixels_above_lines(3);
        text_view.set_pixels_below_lines(6);
        text_view.set_pixels_inside_wrap(7);
    }
    let buffer = text_view.buffer();
    updating_buffer.set(true);
    buffer.set_text(text);
    updating_buffer.set(false);

    // Sync inline edits without overwriting `original_text`.
    {
        let cb = Rc::clone(on_cmd);
        let guard = Rc::clone(updating_buffer);
        buffer.connect_changed(move |buf| {
            if guard.get() {
                return;
            }
            let start = buf.start_iter();
            let end = buf.end_iter();
            cb(UiCommand::UpdateText(
                buf.text(&start, &end, false).to_string(),
            ));
        });
    }

    // Pause/resume 60s TTL while user is actively editing.
    let focus_ctrl = EventControllerFocus::new();
    {
        let cb = Rc::clone(on_cmd);
        focus_ctrl.connect_enter(move |_| cb(UiCommand::SetEditing(true)));
    }
    {
        let cb = Rc::clone(on_cmd);
        focus_ctrl.connect_leave(move |_| cb(UiCommand::SetEditing(false)));
    }
    text_view.add_controller(focus_ctrl);

    if stacked {
        // Slim top risk strip (replaces heavy brown block + redundant truncated original line).
        if !risk_summaries.is_empty() {
            let strip = GtkBox::new(Orientation::Horizontal, 10);
            strip.add_css_class("miao-risk-strip");
            strip.set_halign(Align::Fill);
            strip.set_valign(Align::Center);

            let accent = GtkBox::new(Orientation::Vertical, 0);
            accent.add_css_class("miao-risk-accent");
            accent.set_valign(Align::Center);
            strip.append(&accent);

            let title = Label::new(Some("⚠ 核对"));
            title.add_css_class("miao-risk-title");
            title.set_valign(Align::Center);
            strip.append(&title);

            let full_reasons = risk_summaries.join("；");
            let reason_text = format_risk_drawer_reasons(risk_summaries);
            let risk_label = Label::new(Some(&reason_text));
            risk_label.add_css_class("miao-risk-text");
            risk_label.set_hexpand(true);
            risk_label.set_halign(Align::Fill);
            risk_label.set_valign(Align::Center);
            risk_label.set_xalign(0.0);
            risk_label.set_wrap(true);
            risk_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            risk_label.set_max_width_chars(50);
            risk_label.set_lines(2);
            risk_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            risk_label.set_tooltip_text(Some(&full_reasons));
            strip.append(&risk_label);

            let risk_tab_btn = Button::with_label(format_risk_tab_hint(showing_original));
            risk_tab_btn.set_widget_name("miao-risk-tab-btn");
            risk_tab_btn.add_css_class("miao-risk-tab-btn");
            risk_tab_btn.set_valign(Align::Center);
            risk_tab_btn.set_tooltip_text(Some("切换对照原文与整理版 (Tab)"));
            let cb_risk_tab = Rc::clone(on_cmd);
            risk_tab_btn.connect_clicked(move |_| cb_risk_tab(UiCommand::ToggleView));
            strip.append(&risk_tab_btn);

            card.append(&strip);
        }

        // Full-width editable body spanning the entire card.
        // Keep the controls outside the scrolling text and leave desktop margins.
        let (width, height) = gtk4::gdk::Display::default()
            .and_then(|display| display.monitors().item(0))
            .and_then(|m| m.downcast::<gtk4::gdk::Monitor>().ok())
            .map(|m| (m.geometry().width(), m.geometry().height()))
            .unwrap_or((1280, 800));
        let body = GtkBox::new(Orientation::Vertical, 0);
        body.add_css_class("miao-draft-body");
        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .propagate_natural_width(false)
            .propagate_natural_height(true)
            .min_content_height(30)
            .max_content_height((height * 45 / 100).clamp(160, 420))
            .hexpand(true)
            .child(&text_view)
            .build();
        scroller.set_width_request((width - 112).clamp(240, 776));
        // The compositor chooses the actual output on mapping. Recompute there,
        // including when moving between outputs with different scale factors.
        let handler = Rc::new(RefCell::new(None));
        let current = handler.clone();
        scroller.connect_map(move |scroll| {
            if let Some(surface) = scroll.native().and_then(|native| native.surface()) {
                let weak = scroll.downgrade();
                let resize = move |monitor: &gtk4::gdk::Monitor| {
                    if let Some(scroll) = weak.upgrade() {
                        let area = monitor.geometry();
                        scroll.set_width_request((area.width() - 112).clamp(240, 776));
                        scroll.set_max_content_height((area.height() * 45 / 100).clamp(90, 420));
                    }
                };
                if let Some(output) = surface.display().monitor_at_surface(&surface) {
                    resize(&output);
                }
                let id = surface.connect_enter_monitor(move |_, output| resize(output));
                *current.borrow_mut() = Some((surface.downgrade(), id));
            }
        });
        scroller.connect_unmap(move |_| {
            if let Some((weak, id)) = handler.borrow_mut().take()
                && let Some(surface) = weak.upgrade()
            {
                surface.disconnect(id);
            }
        });
        body.append(&scroller);
        card.append(&body);

        // Refined bottom action footer.
        let footer = GtkBox::new(Orientation::Horizontal, 8);
        footer.add_css_class("miao-draft-footer");
        footer.set_valign(Align::Center);

        let info_group = GtkBox::new(Orientation::Horizontal, 8);
        info_group.set_hexpand(true);
        info_group.set_halign(Align::Start);
        info_group.set_valign(Align::Center);

        if let Some(icon) = load_symbolic_icon() {
            icon.set_pixel_size(18);
            info_group.append(&icon);
        } else {
            let fallback = Label::new(Some("◈"));
            fallback.add_css_class("miao-shield-pending");
            fallback.set_valign(Align::Center);
            info_group.append(&fallback);
        }

        let mode_badge = Label::new(Some(polish_mode_badge_label(
            showing_original,
            polish_status,
        )));
        mode_badge.set_widget_name("miao-view-mode-label");
        mode_badge.add_css_class("miao-mode-badge");
        mode_badge.set_valign(Align::Center);
        info_group.append(&mode_badge);

        let hint_label = Label::new(pending_hint);
        hint_label.set_widget_name("miao-pending-hint-label");
        hint_label.add_css_class("miao-hint-muted");
        hint_label.set_valign(Align::Center);
        hint_label.set_visible(pending_hint.is_some());
        hint_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        hint_label.set_xalign(0.0);
        hint_label.set_hexpand(true);
        info_group.append(&hint_label);

        let actions = GtkBox::new(Orientation::Horizontal, 7);
        actions.set_halign(Align::End);
        actions.set_valign(Align::Center);
        append_draft_action_controls(
            &actions,
            showing_original,
            suggested_alias,
            repolish_busy,
            can_undo_repolish,
            repolish_remote_warning,
            remaining_ttl_secs,
            capabilities,
            on_cmd,
            active_suggested_alias,
            active_draft_revision,
        );

        footer.append(&info_group);
        footer.append(&actions);
        if !disambiguations.is_empty() && !showing_original {
            let disambig_row = GtkBox::new(Orientation::Horizontal, 6);
            disambig_row.set_widget_name("miao-disambig-row");
            disambig_row.set_halign(Align::Start);
            disambig_row.set_valign(Align::Center);
            for (idx, opt) in disambiguations.iter().enumerate() {
                for cand in &opt.candidates {
                    let btn =
                        Button::with_label(&format!("#{} · {} → {}", idx + 1, opt.original, cand));
                    btn.add_css_class("miao-btn-learn");
                    btn.set_tooltip_text(Some(&format!("{} · {}", opt.context, opt.reason)));
                    btn.set_valign(Align::Center);
                    let cb = Rc::clone(on_cmd);
                    let rev_ref = Rc::clone(active_draft_revision);
                    let byte_start = opt.byte_start;
                    let byte_end = opt.byte_end;
                    let original = opt.original.clone();
                    let replacement = cand.clone();
                    btn.connect_clicked(move |_| {
                        cb(UiCommand::ApplyDisambiguation {
                            draft_revision: rev_ref.get(),
                            byte_start,
                            byte_end,
                            original: original.clone(),
                            replacement: replacement.clone(),
                        });
                    });
                    disambig_row.append(&btn);
                }
                let reason_lbl = Label::new(Some(&format!("#{} {}", idx + 1, opt.reason)));
                reason_lbl.add_css_class("miao-draft-hint");
                reason_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                reason_lbl.set_max_width_chars(24);
                reason_lbl.set_tooltip_text(Some(&opt.reason));
                reason_lbl.set_valign(Align::Center);
                disambig_row.append(&reason_lbl);
            }
            card.append(&disambig_row);
        }
        let _ = repolish_busy;
        card.append(&footer);
    } else {
        // Compact single-line Spotlight bar for clean short sentences.
        let row = GtkBox::new(Orientation::Horizontal, 10);
        row.add_css_class("miao-draft-row");
        row.set_valign(Align::Center);

        if let Some(icon) = load_symbolic_icon() {
            row.append(&icon);
        } else {
            let fallback = Label::new(Some("◈"));
            fallback.add_css_class("miao-shield-pending");
            fallback.set_valign(Align::Center);
            row.append(&fallback);
        }

        let divider = GtkBox::new(Orientation::Vertical, 0);
        divider.add_css_class("miao-divider");
        divider.set_valign(Align::Center);
        row.append(&divider);

        let mode_badge = Label::new(Some(polish_mode_badge_label(
            showing_original,
            polish_status,
        )));
        mode_badge.set_widget_name("miao-view-mode-label");
        mode_badge.add_css_class("miao-mode-badge");
        mode_badge.set_valign(Align::Center);
        row.append(&mode_badge);

        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .propagate_natural_width(false)
            .propagate_natural_height(true)
            .min_content_width(320)
            .min_content_height(26)
            .max_content_height(144)
            .hexpand(true)
            .valign(Align::Center)
            .child(&text_view)
            .build();
        row.append(&scroller);

        append_draft_action_controls(
            &row,
            showing_original,
            suggested_alias,
            repolish_busy,
            can_undo_repolish,
            repolish_remote_warning,
            remaining_ttl_secs,
            capabilities,
            on_cmd,
            active_suggested_alias,
            active_draft_revision,
        );

        card.append(&row);
    }

    (card, text_view)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn update_expanded_draft_bar(
    root: &GtkBox,
    text: &str,
    showing_original: bool,
    pending_hint: Option<&str>,
    polish_status: Option<miaotype_core::PolishStatus>,
    suggested_alias: Option<&(String, String)>,
    remaining_ttl_secs: u64,
    capabilities: &DraftCapabilities,
    updating_buffer: &Rc<Cell<bool>>,
) {
    if let Some(tab_btn) = find_widget_by_name(root.upcast_ref(), "miao-risk-tab-btn")
        && let Ok(button) = tab_btn.downcast::<Button>()
    {
        button.set_label(format_risk_tab_hint(showing_original));
    }
    if let Some(mode) = find_widget_by_name(root.upcast_ref(), "miao-view-mode-label")
        && let Ok(label) = mode.downcast::<Label>()
    {
        label.set_text(polish_mode_badge_label(showing_original, polish_status));
    }
    if let Some(hint) = find_widget_by_name(root.upcast_ref(), "miao-pending-hint-label")
        && let Ok(label) = hint.downcast::<Label>()
    {
        if let Some(msg) = pending_hint {
            label.set_text(msg);
            label.set_visible(true);
        } else {
            label.set_text("");
            label.set_visible(false);
        }
    }
    if let Some(undo_w) = find_widget_by_name(root.upcast_ref(), "miao-undo-voice-edit-btn")
        && let Ok(btn) = undo_w.downcast::<Button>()
    {
        btn.set_visible(capabilities.can_undo_voice_edit);
    }
    if let Some(ve_w) = find_widget_by_name(root.upcast_ref(), "miao-voice-edit-btn")
        && let Ok(btn) = ve_w.downcast::<Button>()
    {
        apply_voice_edit_button_state(&btn, capabilities);
    }
    if let (Some(copy_w), Some(paste_w)) = (
        find_widget_by_name(root.upcast_ref(), "miao-copy-btn"),
        find_widget_by_name(root.upcast_ref(), "miao-paste-btn"),
    ) && let (Ok(copy_btn), Ok(paste_btn)) =
        (copy_w.downcast::<Button>(), paste_w.downcast::<Button>())
    {
        apply_paste_copy_button_state(&copy_btn, &paste_btn, capabilities);
    }
    if let Some(ttl) = find_widget_by_name(root.upcast_ref(), "miao-ttl-label")
        && let Ok(label) = ttl.downcast::<Label>()
    {
        label.set_text(&format!("{remaining_ttl_secs}s"));
        label.set_visible(remaining_ttl_secs <= 15);
    }
    if let Some(learn) = find_widget_by_name(root.upcast_ref(), "miao-learn-btn")
        && let Ok(button) = learn.downcast::<Button>()
    {
        if let Some((from, to)) = suggested_alias {
            button.set_label(&format!("+ 记词 {from}→{to}"));
            button.set_visible(true);
        } else {
            button.set_visible(false);
        }
    }
    if let Some(btn) = find_widget_by_name(root.upcast_ref(), "miao-toggle-btn")
        && let Ok(button) = btn.downcast::<Button>()
    {
        button.set_label(if showing_original { "整理" } else { "原文" });
    }
    if let Some(tv) = find_widget_by_name(root.upcast_ref(), "miao-draft-textview")
        && let Ok(view) = tv.downcast::<TextView>()
    {
        let buf = view.buffer();
        let current = buf
            .text(&buf.start_iter(), &buf.end_iter(), false)
            .to_string();
        if current != text {
            updating_buffer.set(true);
            buf.set_text(text);
            updating_buffer.set(false);
        }
    }
}

fn find_widget_by_name(widget: &gtk4::Widget, target: &str) -> Option<gtk4::Widget> {
    if widget.widget_name() == target {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(found) = find_widget_by_name(&c, target) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}
