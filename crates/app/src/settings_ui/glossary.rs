//! Settings page 4: Unified searchable personal glossary (aliases + canonical terms).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Entry, Label, Orientation, PolicyType, ScrolledWindow,
    SearchEntry,
};
use miaotype_core::Config;

use super::ConfigRefresh;
use super::widgets::row_divider;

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

pub(super) fn build_glossary_page(
    current_cfg: Rc<RefCell<Config>>,
    commit_config: Rc<dyn Fn(Config)>,
    error_label: Label,
) -> (GtkBox, ConfigRefresh) {
    const COL_TRIGGER_WIDTH: i32 = 180;
    const COL_TYPE_WIDTH: i32 = 58;
    const COL_ACTION_WIDTH: i32 = 36;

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
