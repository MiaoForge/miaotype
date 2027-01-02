//! Settings page: Learning Center (P1.3).
//!
//! Shares P0.4's cross-process file lock, fail-closed corrupt-file guard, and
//! manual-config precedence helpers directly from `miaotype_core::LearningStore`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Button, Entry, Label, Orientation, SearchEntry};
use miaotype_core::{
    Config, DEFAULT_AUTO_PROMOTE_THRESHOLD, FillerAdaptLevel, LearningRuleState, LearningStore,
    StyleExample, format_unix_ms_utc, is_adoptable_filler, unix_now_ms,
};

use super::ConfigRefresh;

fn card() -> GtkBox {
    let b = GtkBox::new(Orientation::Vertical, 10);
    b.add_css_class("miao-card");
    b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearningFilter {
    All,
    Active,
    Candidate,
    Conflict,
    Ignored,
}

impl LearningFilter {
    fn matches(self, state: LearningRuleState) -> bool {
        match self {
            Self::All => true,
            Self::Active => state == LearningRuleState::Active,
            Self::Candidate => state == LearningRuleState::Candidate,
            Self::Conflict => state == LearningRuleState::Conflict,
            Self::Ignored => state == LearningRuleState::Ignored,
        }
    }
}

/// Backend hooks required by the GTK4 Learning Center page.
#[derive(Clone)]
pub struct LearningBackend {
    pub learning_path: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub reload_learning: Rc<dyn Fn() -> Result<(), String>>,
    pub reload_config: Rc<dyn Fn() -> Result<(), String>>,
    pub is_demo: bool,
}

pub(super) fn build_learning_page(
    current_cfg: Rc<RefCell<Config>>,
    commit_config: Rc<dyn Fn(Config)>,
    backend: LearningBackend,
) -> (GtkBox, ConfigRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 12);
    page.add_css_class("miao-page");
    page.set_vexpand(true);

    // Header row
    let header_row = GtkBox::new(Orientation::Horizontal, 12);
    let title_col = GtkBox::new(Orientation::Vertical, 2);
    title_col.set_hexpand(true);
    let header = Label::new(Some("学习中心"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    let subtitle = Label::new(Some("加载中…"));
    subtitle.add_css_class("miao-subtle");
    subtitle.set_halign(Align::Start);
    subtitle.set_wrap(true);
    title_col.append(&header);
    title_col.append(&subtitle);
    header_row.append(&title_col);

    let action_row = GtkBox::new(Orientation::Horizontal, 6);
    action_row.set_valign(Align::Center);
    let refresh_btn = Button::with_label("刷新");
    refresh_btn.add_css_class("miao-btn-secondary");
    let pause_btn = Button::with_label("暂停学习");
    pause_btn.add_css_class("miao-btn-secondary");
    let clear_btn = Button::with_label("清空自动数据");
    clear_btn.add_css_class("miao-btn-secondary");
    let confirm_clear_btn = Button::with_label("确认清空");
    confirm_clear_btn.add_css_class("miao-btn-secondary");
    confirm_clear_btn.set_visible(false);
    let cancel_clear_btn = Button::with_label("取消");
    cancel_clear_btn.add_css_class("miao-btn-secondary");
    cancel_clear_btn.set_visible(false);

    action_row.append(&refresh_btn);
    action_row.append(&pause_btn);
    action_row.append(&clear_btn);
    action_row.append(&confirm_clear_btn);
    action_row.append(&cancel_clear_btn);
    header_row.append(&action_row);
    page.append(&header_row);

    let feedback_lbl = Label::new(None);
    feedback_lbl.add_css_class("miao-error-text");
    feedback_lbl.set_halign(Align::Start);
    feedback_lbl.set_wrap(true);
    feedback_lbl.set_visible(false);
    page.append(&feedback_lbl);

    // Filter + search card
    let rules_card = card();
    let filter_row = GtkBox::new(Orientation::Horizontal, 10);
    let seg_group = GtkBox::new(Orientation::Horizontal, 2);
    seg_group.add_css_class("miao-seg-group");
    let seg_specs = [
        (LearningFilter::All, "全部"),
        (LearningFilter::Active, "已启用"),
        (LearningFilter::Candidate, "待确认"),
        (LearningFilter::Conflict, "冲突"),
        (LearningFilter::Ignored, "忽略"),
    ];
    let seg_buttons: Rc<Vec<(LearningFilter, Button)>> = Rc::new(
        seg_specs
            .iter()
            .map(|&(f, text)| {
                let btn = Button::with_label(text);
                btn.add_css_class("miao-seg-btn");
                if f == LearningFilter::All {
                    btn.add_css_class("miao-seg-active");
                }
                seg_group.append(&btn);
                (f, btn)
            })
            .collect(),
    );
    let search_entry = SearchEntry::new();
    search_entry.add_css_class("miao-search-entry");
    search_entry.set_placeholder_text(Some("搜索词对、来源或理由…"));
    search_entry.set_hexpand(true);
    filter_row.append(&seg_group);
    filter_row.append(&search_entry);
    rules_card.append(&filter_row);

    let policy_note = Label::new(Some(
        "分类顺序：敏感内容与意义变化跳过 → 拼写/音译修正 → 歧义候选（绝不自动晋升；累计 ≥2 次后仅在本机作为逐处点选易混词建议，含歧义建议时暂停自动投递；语境排序线索仅保存在进程内存加盐哈希、不落盘、不发远端，重启后重置） → 口癖统计 → 排版偏好统计。手动 config.toml 始终优先。「清空自动数据」会清空规则、待确认、冲突、忽略、来源屏蔽与观察次数，保留暂停状态、已采纳偏好、手动 config.toml 与收藏示例。",
    ));
    policy_note.add_css_class("miao-subtle");
    policy_note.set_halign(Align::Start);
    policy_note.set_wrap(true);
    rules_card.append(&policy_note);

    let rules_box = GtkBox::new(Orientation::Vertical, 8);
    let rules_empty = Label::new(Some("暂无自动学习记录"));
    rules_empty.add_css_class("miao-empty-hint");
    rules_empty.set_halign(Align::Center);
    rules_empty.set_wrap(true);
    rules_card.append(&rules_box);
    rules_card.append(&rules_empty);
    page.append(&rules_card);

    // P2.2 Style Adaptation Suggestions card (explicit adopt/revoke + one-click reset)
    let stats_card = card();
    let stats_header = GtkBox::new(Orientation::Horizontal, 8);
    let stats_title_col = GtkBox::new(Orientation::Vertical, 2);
    stats_title_col.set_hexpand(true);
    let stats_title = Label::new(Some("风格适配建议（显式采纳才生效 · 已采纳 0 项）"));
    stats_title.add_css_class("miao-section-label");
    stats_title.set_halign(Align::Start);
    let stats_sub = Label::new(Some(
        "未采纳的统计绝不影响整理；已采纳偏好仅在本机生效且不改写手动 config.toml，显式开关/原声保留/只纠错始终优先。「恢复未适配」仅清空已采纳的口癖/排版偏好，保留学习规则、观察次数、忽略列表、手动配置与收藏示例。",
    ));
    stats_sub.add_css_class("miao-subtle");
    stats_sub.set_halign(Align::Start);
    stats_sub.set_wrap(true);
    stats_title_col.append(&stats_title);
    stats_title_col.append(&stats_sub);
    let reset_adapt_btn = Button::with_label("恢复未适配");
    reset_adapt_btn.add_css_class("miao-btn-secondary");
    reset_adapt_btn.set_valign(Align::Center);
    reset_adapt_btn.set_sensitive(false);
    stats_header.append(&stats_title_col);
    stats_header.append(&reset_adapt_btn);
    let suggestions_box = GtkBox::new(Orientation::Vertical, 8);
    let suggestions_empty = Label::new(Some(
        "暂无口癖或排版观察记录；编辑草稿或直贴观察到相关调整后会在这里生成可选建议。",
    ));
    suggestions_empty.add_css_class("miao-subtle");
    suggestions_empty.set_halign(Align::Start);
    suggestions_empty.set_wrap(true);
    stats_card.append(&stats_header);
    stats_card.append(&suggestions_box);
    stats_card.append(&suggestions_empty);
    page.append(&stats_card);

    // Curated manual examples card
    let ex_card = card();
    let ex_title = Label::new(Some("手动收藏的风格示例（0 / 8）"));
    ex_title.add_css_class("miao-section-label");
    ex_title.set_halign(Align::Start);
    let ex_note = Label::new(Some(
        "为保护隐私，喵言绝不会自动保存整句；仅显式收藏的示例会用于本机整理，远端请求绝不发送。",
    ));
    ex_note.add_css_class("miao-subtle");
    ex_note.set_halign(Align::Start);
    ex_note.set_wrap(true);
    let spoken_entry = Entry::new();
    spoken_entry.add_css_class("miao-entry");
    spoken_entry.set_placeholder_text(Some("口述原话（仅手动填写）"));
    let polished_entry = Entry::new();
    polished_entry.add_css_class("miao-entry");
    polished_entry.set_placeholder_text(Some("你的改稿（期望输出）"));
    let ex_action_row = GtkBox::new(Orientation::Horizontal, 8);
    let ex_err = Label::new(None);
    ex_err.add_css_class("miao-error-text");
    ex_err.set_hexpand(true);
    ex_err.set_halign(Align::Start);
    ex_err.set_wrap(true);
    ex_err.set_visible(false);
    let add_ex_btn = Button::with_label("收藏示例");
    add_ex_btn.add_css_class("miao-btn-accent");
    ex_action_row.append(&ex_err);
    ex_action_row.append(&add_ex_btn);
    let ex_list = GtkBox::new(Orientation::Vertical, 6);
    ex_card.append(&ex_title);
    ex_card.append(&ex_note);
    ex_card.append(&spoken_entry);
    ex_card.append(&polished_entry);
    ex_card.append(&ex_action_row);
    ex_card.append(&ex_list);
    page.append(&ex_card);

    let active_filter = Rc::new(Cell::new(LearningFilter::All));
    let paused_state = Rc::new(Cell::new(false));
    let corrupted_state = Rc::new(Cell::new(false));
    let show_error = {
        let lbl = feedback_lbl.clone();
        Rc::new(move |msg: Option<String>| match msg {
            Some(text) if !text.is_empty() => {
                lbl.set_text(&text);
                lbl.set_visible(true);
            }
            _ => {
                lbl.set_text("");
                lbl.set_visible(false);
            }
        })
    };

    type RenderCb = Rc<dyn Fn()>;
    let render_ref: Rc<RefCell<Option<RenderCb>>> = Rc::new(RefCell::new(None));

    let run_store_action: Rc<dyn Fn(Result<(), String>)> = {
        let render_ref = Rc::clone(&render_ref);
        let show_error = Rc::clone(&show_error);
        Rc::new(move |res: Result<(), String>| {
            match res {
                Ok(()) => show_error(None),
                Err(msg) => show_error(Some(msg)),
            }
            if let Some(r) = render_ref.borrow().as_ref() {
                r();
            }
        })
    };

    let render: Rc<dyn Fn()> = {
        let cfg_ref = Rc::clone(&current_cfg);
        let commit_config = Rc::clone(&commit_config);
        let backend = backend.clone();
        let active_filter = Rc::clone(&active_filter);
        let paused_state = Rc::clone(&paused_state);
        let corrupted_state = Rc::clone(&corrupted_state);
        let show_error = Rc::clone(&show_error);
        let run_store_action = Rc::clone(&run_store_action);
        let search_entry = search_entry.clone();
        let subtitle = subtitle.clone();
        let pause_btn = pause_btn.clone();
        let clear_btn = clear_btn.clone();
        let confirm_clear_btn = confirm_clear_btn.clone();
        let cancel_clear_btn = cancel_clear_btn.clone();
        let rules_box = rules_box.clone();
        let rules_empty = rules_empty.clone();
        let stats_title = stats_title.clone();
        let reset_adapt_btn = reset_adapt_btn.clone();
        let suggestions_box = suggestions_box.clone();
        let suggestions_empty = suggestions_empty.clone();
        let ex_title = ex_title.clone();
        let ex_list = ex_list.clone();
        Rc::new(move || {
            let cfg = cfg_ref.borrow().clone();

            // Render manual curated examples regardless of learning.json status.
            ex_title.set_text(&format!(
                "手动收藏的风格示例（{} / 8）",
                cfg.style.examples.len()
            ));
            while let Some(c) = ex_list.first_child() {
                ex_list.remove(&c);
            }
            for (idx, ex) in cfg.style.examples.iter().enumerate() {
                let row = GtkBox::new(Orientation::Horizontal, 8);
                row.add_css_class("miao-style-example-card");
                let text_col = GtkBox::new(Orientation::Vertical, 2);
                text_col.set_hexpand(true);
                let sp = Label::new(Some(&if ex.enabled {
                    format!("原话：{}", ex.spoken)
                } else {
                    format!("原话（已停用）：{}", ex.spoken)
                }));
                sp.add_css_class("miao-preview-raw");
                sp.set_halign(Align::Start);
                sp.set_wrap(true);
                let po = Label::new(Some(&format!("你的改稿：{}", ex.polished)));
                po.add_css_class("miao-preview-out");
                po.set_halign(Align::Start);
                po.set_wrap(true);
                text_col.append(&sp);
                text_col.append(&po);
                let toggle_btn = Button::with_label(if ex.enabled { "停用" } else { "启用" });
                toggle_btn.add_css_class("miao-btn-secondary");
                toggle_btn.set_valign(Align::Center);
                {
                    let cfg_c = Rc::clone(&cfg_ref);
                    let commit_c = Rc::clone(&commit_config);
                    toggle_btn.connect_clicked(move |_| {
                        let mut next = cfg_c.borrow().clone();
                        if let Some(item) = next.style.examples.get_mut(idx) {
                            item.enabled = !item.enabled;
                            commit_c(next);
                        }
                    });
                }
                let del_btn = Button::with_label("×");
                del_btn.add_css_class("miao-chip-remove");
                del_btn.set_tooltip_text(Some("删除范例"));
                let cfg_c = Rc::clone(&cfg_ref);
                let commit_c = Rc::clone(&commit_config);
                del_btn.connect_clicked(move |_| {
                    let mut next = cfg_c.borrow().clone();
                    if idx < next.style.examples.len() {
                        next.style.examples.remove(idx);
                        commit_c(next);
                    }
                });
                row.append(&text_col);
                row.append(&toggle_btn);
                row.append(&del_btn);
                ex_list.append(&row);
            }

            // Load learning store strictly (fail closed on corrupt files).
            let store_res = match backend.learning_path.as_deref() {
                Some(path) => LearningStore::load_or_error(path),
                None => Ok(LearningStore::default()),
            };
            let mut store = match store_res {
                Ok(s) => {
                    corrupted_state.set(false);
                    s
                }
                Err(err) => {
                    corrupted_state.set(true);
                    paused_state.set(true);
                    subtitle.set_text("学习文件损坏，自动写入已冻结（手动词表仍可用）");
                    pause_btn.set_sensitive(false);
                    clear_btn.set_sensitive(false);
                    confirm_clear_btn.set_visible(false);
                    cancel_clear_btn.set_visible(false);
                    show_error(Some(format!("学习文件损坏，已停止自动写入以防覆盖：{err}")));
                    while let Some(c) = rules_box.first_child() {
                        rules_box.remove(&c);
                    }
                    rules_box.set_visible(false);
                    rules_empty.set_text("学习文件已损坏；修复后点击“刷新”重新加载。");
                    rules_empty.set_visible(true);
                    reset_adapt_btn.set_sensitive(false);
                    while let Some(c) = suggestions_box.first_child() {
                        suggestions_box.remove(&c);
                    }
                    suggestions_box.set_visible(false);
                    suggestions_empty.set_text("学习文件损坏，风格适配建议暂不可读。");
                    suggestions_empty.set_visible(true);
                    return;
                }
            };
            let _ = store.reconcile_with_manual(&cfg.glossary, None);
            paused_state.set(store.paused);
            let can_write = backend.learning_path.is_some() && !backend.is_demo;
            pause_btn.set_sensitive(can_write);
            clear_btn.set_sensitive(can_write);
            pause_btn.set_label(if store.paused {
                "恢复学习"
            } else {
                "暂停学习"
            });

            let mut active_cnt = 0usize;
            let mut cand_cnt = 0usize;
            let mut conflict_cnt = 0usize;
            let mut ignored_cnt = 0usize;
            for r in store.rules.values() {
                match r.state {
                    LearningRuleState::Active => active_cnt += 1,
                    LearningRuleState::Candidate => cand_cnt += 1,
                    LearningRuleState::Conflict => conflict_cnt += 1,
                    LearningRuleState::Ignored => ignored_cnt += 1,
                }
            }
            let mode_text = if backend.is_demo {
                "演示模式（只读）"
            } else if store.paused {
                "自动学习已暂停（手动词表仍可用）"
            } else {
                "自动学习运行中（手动词表始终优先）"
            };
            subtitle.set_text(&format!(
                "{mode_text} · {active_cnt} 已启用 · {cand_cnt} 待确认 · {conflict_cnt} 冲突 · {ignored_cnt} 忽略"
            ));

            // Render P2.2 style adaptation suggestions (explicit adopt / revoke / reset)
            let adapted_total = store.adapted_fillers.len() + store.adapted_layouts.len();
            stats_title.set_text(&format!(
                "风格适配建议（显式采纳才生效 · 已采纳 {adapted_total} 项）"
            ));
            reset_adapt_btn.set_sensitive(can_write && adapted_total > 0);
            while let Some(c) = suggestions_box.first_child() {
                suggestions_box.remove(&c);
            }
            let suggestions = store.build_style_suggestions(&cfg.style);
            if suggestions.is_empty() {
                suggestions_box.set_visible(false);
                suggestions_empty.set_text(
                    "暂无口癖或排版观察记录；编辑草稿或直贴观察到相关调整后会在这里生成可选建议。",
                );
                suggestions_empty.set_visible(true);
            } else {
                suggestions_box.set_visible(true);
                suggestions_empty.set_visible(false);
                for sug in suggestions {
                    let s_item = GtkBox::new(Orientation::Vertical, 4);
                    s_item.add_css_class("miao-preview-well");

                    let s_top = GtkBox::new(Orientation::Horizontal, 8);
                    let s_name = Label::new(Some(&sug.label));
                    s_name.add_css_class("miao-card-title");
                    s_name.set_halign(Align::Start);
                    let s_kind = Label::new(Some(if sug.kind == "filler" {
                        "口癖"
                    } else {
                        "排版"
                    }));
                    s_kind.add_css_class("miao-badge-muted");
                    let s_state = Label::new(Some(&if sug.adopted {
                        if sug.kind == "filler" {
                            format!(
                                "已采纳 · {}",
                                sug.level.unwrap_or(FillerAdaptLevel::Light).label()
                            )
                        } else {
                            "已采纳".to_owned()
                        }
                    } else {
                        "仅观察".to_owned()
                    }));
                    s_state.add_css_class(if sug.adopted {
                        "miao-badge-term"
                    } else {
                        "miao-badge-alias"
                    });
                    let s_cnt = Label::new(Some(&format!("已观察 {} 次", sug.count)));
                    s_cnt.add_css_class("miao-subtle");
                    s_cnt.set_hexpand(true);
                    s_cnt.set_halign(Align::End);
                    s_top.append(&s_name);
                    s_top.append(&s_kind);
                    s_top.append(&s_state);
                    s_top.append(&s_cnt);
                    s_item.append(&s_top);

                    let s_reason =
                        Label::new(Some(&format!("{} · 范围：{}", sug.reason, sug.scope)));
                    s_reason.add_css_class("miao-subtle");
                    s_reason.set_halign(Align::Start);
                    s_reason.set_wrap(true);
                    s_item.append(&s_reason);

                    if sug.overridden_by_setting
                        && let Some(note) = &sug.override_note
                    {
                        let ov = Label::new(Some(&format!("当前被显式设置覆盖：{note}")));
                        ov.add_css_class("miao-subtle");
                        ov.set_halign(Align::Start);
                        ov.set_wrap(true);
                        s_item.append(&ov);
                    }

                    let s_btns = GtkBox::new(Orientation::Horizontal, 6);
                    let lp = backend.learning_path.clone();
                    let rl = Rc::clone(&backend.reload_learning);
                    if sug.kind == "filler" {
                        for (lbl, level) in [
                            ("采纳(保守)", FillerAdaptLevel::Light),
                            ("采纳(适中)", FillerAdaptLevel::Medium),
                            ("采纳(积极)", FillerAdaptLevel::Strong),
                        ] {
                            let active_lvl = sug.adopted && sug.level == Some(level);
                            let b = Button::with_label(lbl);
                            b.add_css_class(if active_lvl {
                                "miao-btn-accent"
                            } else {
                                "miao-btn-secondary"
                            });
                            b.set_sensitive(can_write);
                            let (k, lp_c, rl_c, run_c) = (
                                sug.key.clone(),
                                lp.clone(),
                                Rc::clone(&rl),
                                Rc::clone(&run_store_action),
                            );
                            b.connect_clicked(move |_| {
                                let res = match lp_c.as_deref() {
                                    Some(p) => {
                                        let mut rejected: Option<String> = None;
                                        let mres = LearningStore::mutate_with_lock(p, |s| {
                                            if !is_adoptable_filler(&k) {
                                                rejected =
                                                    Some(format!("「{k}」不在可采纳口癖白名单内"));
                                                return false;
                                            }
                                            if !s.filler_removals.contains_key(&k)
                                                && !s.adapted_fillers.contains_key(&k)
                                            {
                                                rejected = Some(format!(
                                                    "口癖建议「{k}」已不存在或已清空，请刷新"
                                                ));
                                                return false;
                                            }
                                            s.adopt_observed_filler(&k, level)
                                        });
                                        if let Some(err) = rejected {
                                            Err(err)
                                        } else {
                                            mres.and_then(|_| rl_c())
                                        }
                                    }
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run_c(res);
                            });
                            s_btns.append(&b);
                        }
                        if sug.adopted {
                            let b_rev = Button::with_label("撤销采纳");
                            b_rev.add_css_class("miao-btn-secondary");
                            b_rev.set_sensitive(can_write);
                            let (k, lp_c, rl_c, run_c) = (
                                sug.key.clone(),
                                lp.clone(),
                                Rc::clone(&rl),
                                Rc::clone(&run_store_action),
                            );
                            b_rev.connect_clicked(move |_| {
                                let res = match lp_c.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.revoke_filler_adaptation(&k)
                                    })
                                    .and_then(|_| rl_c()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run_c(res);
                            });
                            s_btns.append(&b_rev);
                        }
                    } else if sug.adopted {
                        let b_rev = Button::with_label("撤销采纳");
                        b_rev.add_css_class("miao-btn-secondary");
                        b_rev.set_sensitive(can_write);
                        let (k, lp_c, rl_c, run_c) = (
                            sug.key.clone(),
                            lp.clone(),
                            Rc::clone(&rl),
                            Rc::clone(&run_store_action),
                        );
                        b_rev.connect_clicked(move |_| {
                            let res = match lp_c.as_deref() {
                                Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                    s.revoke_layout_adaptation(&k)
                                })
                                .and_then(|_| rl_c()),
                                None => Err("未配置学习文件路径".to_owned()),
                            };
                            run_c(res);
                        });
                        s_btns.append(&b_rev);
                    } else {
                        let b_ad = Button::with_label("采纳");
                        b_ad.add_css_class("miao-btn-accent");
                        b_ad.set_sensitive(can_write);
                        let (k, lp_c, rl_c, run_c) = (
                            sug.key.clone(),
                            lp.clone(),
                            Rc::clone(&rl),
                            Rc::clone(&run_store_action),
                        );
                        b_ad.connect_clicked(move |_| {
                            let res = match lp_c.as_deref() {
                                Some(p) => {
                                    let mut rejected: Option<String> = None;
                                    let mut changed = false;
                                    let mres = LearningStore::mutate_with_lock(p, |s| {
                                        if !matches!(
                                            k.as_str(),
                                            "split_paragraph"
                                                | "merge_paragraph"
                                                | "format_list"
                                                | "add_quotes"
                                                | "remove_quotes"
                                        ) {
                                            rejected = Some(format!("「{k}」不是有效的排版偏好"));
                                            return false;
                                        }
                                        if !s.layout_preferences.contains_key(&k)
                                            && !s.adapted_layouts.iter().any(|x| x == &k)
                                        {
                                            rejected = Some(
                                                "该排版建议已不存在或已清空，请刷新".to_owned(),
                                            );
                                            return false;
                                        }
                                        changed = s.adopt_observed_layout(&k);
                                        changed
                                    });
                                    if let Some(err) = rejected {
                                        Err(err)
                                    } else {
                                        match mres {
                                            Ok(_) if changed => rl_c(),
                                            Ok(_) => Err("该排版偏好已处于采纳状态".to_owned()),
                                            Err(e) => Err(e),
                                        }
                                    }
                                }
                                None => Err("未配置学习文件路径".to_owned()),
                            };
                            run_c(res);
                        });
                        s_btns.append(&b_ad);
                    }
                    s_item.append(&s_btns);
                    suggestions_box.append(&s_item);
                }
            }

            // Filter & sort rules
            let filter = active_filter.get();
            let q = search_entry.text().to_string().trim().to_lowercase();
            let mut rules: Vec<_> = store
                .rules
                .values()
                .filter(|r| filter.matches(r.state))
                .filter(|r| {
                    q.is_empty()
                        || r.from.to_lowercase().contains(&q)
                        || r.to.to_lowercase().contains(&q)
                        || r.source.label().to_lowercase().contains(&q)
                        || r.effective_reason().to_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            rules.sort_by(|a, b| {
                let rank = |s: LearningRuleState| match s {
                    LearningRuleState::Conflict => 0,
                    LearningRuleState::Candidate => 1,
                    LearningRuleState::Active => 2,
                    LearningRuleState::Ignored => 3,
                };
                rank(a.state)
                    .cmp(&rank(b.state))
                    .then_with(|| {
                        b.last_seen_unix_ms
                            .unwrap_or(0)
                            .cmp(&a.last_seen_unix_ms.unwrap_or(0))
                    })
                    .then_with(|| a.from.cmp(&b.from))
            });

            while let Some(c) = rules_box.first_child() {
                rules_box.remove(&c);
            }
            if rules.is_empty() {
                rules_box.set_visible(false);
                rules_empty.set_text(if store.rules.is_empty() {
                    "暂无自动学习记录 · 编辑草稿或直贴观察到改词后会出现在这里"
                } else {
                    "当前筛选下无匹配记录"
                });
                rules_empty.set_visible(true);
                return;
            }
            rules_box.set_visible(true);
            rules_empty.set_visible(false);

            for rule in rules {
                let item = GtkBox::new(Orientation::Vertical, 4);
                item.add_css_class("miao-preview-well");

                let top = GtkBox::new(Orientation::Horizontal, 8);
                let pair_lbl = Label::new(Some(&format!("{} → {}", rule.from, rule.to)));
                pair_lbl.add_css_class("miao-card-title");
                pair_lbl.set_halign(Align::Start);
                let badge = Label::new(Some(rule.state.label()));
                badge.add_css_class(match rule.state {
                    LearningRuleState::Active => "miao-badge-term",
                    LearningRuleState::Candidate => "miao-badge-alias",
                    LearningRuleState::Conflict | LearningRuleState::Ignored => "miao-badge-muted",
                });
                top.append(&pair_lbl);
                top.append(&badge);
                if rule.state == LearningRuleState::Candidate && !rule.auto_promotable {
                    let amb = Label::new(Some("歧义候选 · 不自动晋升"));
                    amb.add_css_class("miao-badge-muted");
                    top.append(&amb);
                }
                let count_text =
                    if rule.state == LearningRuleState::Candidate && rule.auto_promotable {
                        format!("{}/{}", rule.count, DEFAULT_AUTO_PROMOTE_THRESHOLD)
                    } else {
                        format!("{} 次", rule.count)
                    };
                let meta = Label::new(Some(&format!(
                    "来源：{} · 次数：{count_text} · 最近：{}",
                    rule.source.label(),
                    format_unix_ms_utc(rule.last_seen_unix_ms)
                )));
                meta.add_css_class("miao-subtle");
                meta.set_hexpand(true);
                meta.set_halign(Align::End);
                meta.set_wrap(true);
                top.append(&meta);
                item.append(&top);

                let detail = Label::new(Some(&format!(
                    "理由：{} · 范围：{}",
                    rule.effective_reason(),
                    rule.effective_scope()
                )));
                detail.add_css_class("miao-subtle");
                detail.set_halign(Align::Start);
                detail.set_wrap(true);
                item.append(&detail);

                let btns = GtkBox::new(Orientation::Horizontal, 6);
                let mk_btn = |label: &str, accent: bool| {
                    let b = Button::with_label(label);
                    b.add_css_class(if accent {
                        "miao-btn-accent"
                    } else {
                        "miao-btn-secondary"
                    });
                    b.set_sensitive(can_write);
                    b
                };

                let lp = backend.learning_path.clone();
                let cp = backend.config_path.clone();
                let reload_l = Rc::clone(&backend.reload_learning);
                let reload_c = Rc::clone(&backend.reload_config);

                match rule.state {
                    LearningRuleState::Candidate => {
                        let b_once = mk_btn("仅本次", false);
                        {
                            let (f, t, lp, rl, run) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&run_store_action),
                            );
                            b_once.connect_clicked(move |_| {
                                let res = match lp.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.revoke_rule(&f, Some(&t))
                                    })
                                    .and_then(|_| rl()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_once);

                        let b_term = mk_btn("作为术语", false);
                        {
                            let (f, t, lp, cp, rl, rc, run, cfg_ref_c) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                cp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&reload_c),
                                Rc::clone(&run_store_action),
                                Rc::clone(&cfg_ref),
                            );
                            b_term.connect_clicked(move |_| {
                                let res = match (lp.as_deref(), cp.as_deref()) {
                                    (Some(lpath), Some(cpath)) => {
                                        let res = LearningStore::promote_rule_as_term(
                                            lpath, cpath, &f, &t,
                                        )
                                        .and_then(|()| rc().and_then(|()| rl()));
                                        if res.is_ok()
                                            && let Ok(updated) = Config::from_toml_file(cpath)
                                        {
                                            *cfg_ref_c.borrow_mut() = updated;
                                        }
                                        res
                                    }
                                    _ => Err("未配置学习文件或配置文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_term);

                        if rule.auto_promotable {
                            let b_always = mk_btn("总是替换", true);
                            let (f, t, lp, cp, rl, rc, run, cfg_ref_c) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                cp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&reload_c),
                                Rc::clone(&run_store_action),
                                Rc::clone(&cfg_ref),
                            );
                            b_always.connect_clicked(move |_| {
                                let res = match (lp.as_deref(), cp.as_deref()) {
                                    (Some(lpath), Some(cpath)) => {
                                        let res = LearningStore::promote_rule_always_replace(
                                            lpath, cpath, &f, &t,
                                        )
                                        .and_then(|()| rc().and_then(|()| rl()));
                                        if res.is_ok()
                                            && let Ok(updated) = Config::from_toml_file(cpath)
                                        {
                                            *cfg_ref_c.borrow_mut() = updated;
                                        }
                                        res
                                    }
                                    _ => Err("未配置学习文件或配置文件路径".to_owned()),
                                };
                                run(res);
                            });
                            btns.append(&b_always);
                        }

                        let b_ign = mk_btn("忽略", false);
                        {
                            let (f, t, lp, rl, run) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&run_store_action),
                            );
                            b_ign.connect_clicked(move |_| {
                                let res = match lp.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.ignore_rule(&f, &t, Some(unix_now_ms()))
                                    })
                                    .and_then(|_| rl()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_ign);
                    }
                    LearningRuleState::Active => {
                        let b_rev = mk_btn("撤销", false);
                        {
                            let (f, t, lp, rl, run) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&run_store_action),
                            );
                            b_rev.connect_clicked(move |_| {
                                let res = match lp.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.revoke_rule(&f, Some(&t))
                                    })
                                    .and_then(|_| rl()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_rev);

                        let b_ign = mk_btn("忽略", false);
                        {
                            let (f, t, lp, rl, run) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&run_store_action),
                            );
                            b_ign.connect_clicked(move |_| {
                                let res = match lp.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.ignore_rule(&f, &t, Some(unix_now_ms()))
                                    })
                                    .and_then(|_| rl()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_ign);
                    }
                    LearningRuleState::Conflict => {
                        let b_term = mk_btn("作为术语", false);
                        {
                            let (f, t, lp, cp, rl, rc, run, cfg_ref_c) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                cp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&reload_c),
                                Rc::clone(&run_store_action),
                                Rc::clone(&cfg_ref),
                            );
                            b_term.connect_clicked(move |_| {
                                let res = match (lp.as_deref(), cp.as_deref()) {
                                    (Some(lpath), Some(cpath)) => {
                                        let res = LearningStore::promote_rule_as_term(
                                            lpath, cpath, &f, &t,
                                        )
                                        .and_then(|()| rc().and_then(|()| rl()));
                                        if res.is_ok()
                                            && let Ok(updated) = Config::from_toml_file(cpath)
                                        {
                                            *cfg_ref_c.borrow_mut() = updated;
                                        }
                                        res
                                    }
                                    _ => Err("未配置学习文件或配置文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_term);

                        let b_rev = mk_btn("撤销", false);
                        {
                            let (f, t, lp, rl, run) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&run_store_action),
                            );
                            b_rev.connect_clicked(move |_| {
                                let res = match lp.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.revoke_rule(&f, Some(&t))
                                    })
                                    .and_then(|_| rl()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_rev);

                        let b_ign = mk_btn("忽略", false);
                        {
                            let (f, t, lp, rl, run) = (
                                rule.from.clone(),
                                rule.to.clone(),
                                lp.clone(),
                                Rc::clone(&reload_l),
                                Rc::clone(&run_store_action),
                            );
                            b_ign.connect_clicked(move |_| {
                                let res = match lp.as_deref() {
                                    Some(p) => LearningStore::mutate_with_lock(p, |s| {
                                        s.ignore_rule(&f, &t, Some(unix_now_ms()))
                                    })
                                    .and_then(|_| rl()),
                                    None => Err("未配置学习文件路径".to_owned()),
                                };
                                run(res);
                            });
                        }
                        btns.append(&b_ign);
                    }
                    LearningRuleState::Ignored => {
                        let b_unign = mk_btn("撤销忽略", false);
                        let (f, t, lp, rl, run) = (
                            rule.from.clone(),
                            rule.to.clone(),
                            lp.clone(),
                            Rc::clone(&reload_l),
                            Rc::clone(&run_store_action),
                        );
                        b_unign.connect_clicked(move |_| {
                            let res = match lp.as_deref() {
                                Some(p) => {
                                    LearningStore::mutate_with_lock(p, |s| s.unignore_rule(&f, &t))
                                        .and_then(|_| rl())
                                }
                                None => Err("未配置学习文件路径".to_owned()),
                            };
                            run(res);
                        });
                        btns.append(&b_unign);
                    }
                }
                item.append(&btns);
                rules_box.append(&item);
            }
        })
    };
    *render_ref.borrow_mut() = Some(Rc::clone(&render));

    // Wire filter tabs
    for (filter, btn) in seg_buttons.iter() {
        let target = *filter;
        let af = Rc::clone(&active_filter);
        let segs = Rc::clone(&seg_buttons);
        let r = Rc::clone(&render);
        btn.connect_clicked(move |_| {
            if af.get() == target {
                return;
            }
            af.set(target);
            for (f, b) in segs.iter() {
                if *f == target {
                    b.add_css_class("miao-seg-active");
                } else {
                    b.remove_css_class("miao-seg-active");
                }
            }
            r();
        });
    }

    // Wire search
    {
        let r = Rc::clone(&render);
        search_entry.connect_search_changed(move |_| r());
    }

    // Wire one-click reset to unadapted state
    {
        let lp = backend.learning_path.clone();
        let rl = Rc::clone(&backend.reload_learning);
        let run = Rc::clone(&run_store_action);
        reset_adapt_btn.connect_clicked(move |_| {
            let res = match lp.as_deref() {
                Some(p) => LearningStore::mutate_with_lock(p, |s| s.reset_style_adaptations())
                    .and_then(|_| rl()),
                None => Err("未配置学习文件路径".to_owned()),
            };
            run(res);
        });
    }

    // Wire header actions
    {
        let r = Rc::clone(&render);
        let show_error = Rc::clone(&show_error);
        refresh_btn.connect_clicked(move |_| {
            show_error(None);
            r();
        });
    }
    {
        let paused_state = Rc::clone(&paused_state);
        let lp = backend.learning_path.clone();
        let rl = Rc::clone(&backend.reload_learning);
        let run = Rc::clone(&run_store_action);
        pause_btn.connect_clicked(move |_| {
            let next_paused = !paused_state.get();
            let res = match lp.as_deref() {
                Some(p) => LearningStore::mutate_with_lock(p, |s| {
                    s.paused = next_paused;
                    true
                })
                .and_then(|_| rl()),
                None => Err("未配置学习文件路径".to_owned()),
            };
            run(res);
        });
    }
    {
        let cb = clear_btn.clone();
        let okb = confirm_clear_btn.clone();
        let cab = cancel_clear_btn.clone();
        clear_btn.connect_clicked(move |_| {
            cb.set_visible(false);
            okb.set_visible(true);
            cab.set_visible(true);
        });
    }
    {
        let cb = clear_btn.clone();
        let okb = confirm_clear_btn.clone();
        let cab = cancel_clear_btn.clone();
        cancel_clear_btn.connect_clicked(move |_| {
            cb.set_visible(true);
            okb.set_visible(false);
            cab.set_visible(false);
        });
    }
    {
        let cb = clear_btn.clone();
        let okb = confirm_clear_btn.clone();
        let cab = cancel_clear_btn.clone();
        let lp = backend.learning_path.clone();
        let rl = Rc::clone(&backend.reload_learning);
        let run = Rc::clone(&run_store_action);
        confirm_clear_btn.connect_clicked(move |_| {
            cb.set_visible(true);
            okb.set_visible(false);
            cab.set_visible(false);
            let res = match lp.as_deref() {
                Some(p) => LearningStore::mutate_with_lock(p, |s| {
                    s.clear_auto_data();
                    true
                })
                .and_then(|_| rl()),
                None => Err("未配置学习文件路径".to_owned()),
            };
            run(res);
        });
    }

    // Wire explicit manual style example creation
    {
        let cfg_ref = Rc::clone(&current_cfg);
        let commit_c = Rc::clone(&commit_config);
        let sp_e = spoken_entry.clone();
        let po_e = polished_entry.clone();
        let err_l = ex_err.clone();
        add_ex_btn.connect_clicked(move |_| {
            let s = sp_e.text().trim().to_owned();
            let p = po_e.text().trim().to_owned();
            if s.is_empty() || p.is_empty() {
                err_l.set_text("请同时填写原话与你的改稿");
                err_l.set_visible(true);
                return;
            }
            if s == p {
                err_l.set_text("原话与改稿相同，无需收藏");
                err_l.set_visible(true);
                return;
            }
            let mut next = cfg_ref.borrow().clone();
            if next.style.examples.len() >= 8 {
                err_l.set_text("手动收藏范例最多保留 8 条，请先删除旧范例");
                err_l.set_visible(true);
                return;
            }
            next.style.examples.push(StyleExample {
                spoken: s,
                polished: p,
                enabled: true,
            });
            sp_e.set_text("");
            po_e.set_text("");
            err_l.set_visible(false);
            err_l.set_text("");
            commit_c(next);
        });
    }

    let refresh: ConfigRefresh = {
        let r = Rc::clone(&render);
        Rc::new(move |_cfg| {
            r();
        })
    };

    (page, refresh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_core::{LearningSource, save_config_to_toml_file};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn find_buttons(root: &gtk4::Widget, label: &str, out: &mut Vec<Button>) {
        if let Ok(btn) = root.clone().downcast::<Button>()
            && btn.label().as_deref() == Some(label)
        {
            out.push(btn);
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            find_buttons(&c, label, out);
            child = c.next_sibling();
        }
    }

    fn find_label_contains(root: &gtk4::Widget, needle: &str) -> bool {
        if let Ok(lbl) = root.clone().downcast::<Label>()
            && lbl.text().as_str().contains(needle)
        {
            return true;
        }
        let mut child = root.first_child();
        while let Some(c) = child {
            if find_label_contains(&c, needle) {
                return true;
            }
            child = c.next_sibling();
        }
        false
    }

    #[test]
    #[ignore = "requires GTK display (e.g. isolated gtk4-broadwayd)"]
    fn learning_center_gtk_management_buttons_work_in_isolation() {
        gtk4::init().expect("init gtk4");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("miaotype-gtk-learn-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let learn_path = dir.join("learning.json");
        let cfg_path = dir.join("config.toml");

        let mut init_cfg = Config::default();
        init_cfg.style.examples.push(StyleExample {
            spoken: "旧示例原话".to_owned(),
            polished: "旧示例成稿。".to_owned(),
            enabled: true,
        });
        save_config_to_toml_file(&cfg_path, &init_cfg).unwrap();

        let mut store = LearningStore::default();
        store.record_auto_correction_with_meta(
            &init_cfg.glossary,
            "海普兰",
            "Hyprland",
            LearningSource::DraftEdit,
            1,
            1_700_000_000_001,
            2,
        );
        store.record_ambiguous_candidate(
            &init_cfg.glossary,
            "code",
            "tool call",
            LearningSource::ClipboardWatch,
            2,
            1_700_000_000_002,
        );
        store.observe_removed_filler("就是");
        store.observe_layout_preference("split_paragraph");
        store.save_atomic(&learn_path).unwrap();

        let current_cfg = Rc::new(RefCell::new(init_cfg.clone()));
        let reload_learning_hits = Rc::new(Cell::new(0u32));
        let reload_config_hits = Rc::new(Cell::new(0u32));
        let rl_hits = Rc::clone(&reload_learning_hits);
        let rc_hits = Rc::clone(&reload_config_hits);
        let cfg_save = Rc::clone(&current_cfg);
        let cfg_path_save = cfg_path.clone();

        let backend = LearningBackend {
            learning_path: Some(learn_path.clone()),
            config_path: Some(cfg_path.clone()),
            reload_learning: Rc::new(move || {
                rl_hits.set(rl_hits.get() + 1);
                Ok(())
            }),
            reload_config: Rc::new(move || {
                rc_hits.set(rc_hits.get() + 1);
                Ok(())
            }),
            is_demo: false,
        };
        let commit_config: Rc<dyn Fn(Config)> = Rc::new(move |next| {
            save_config_to_toml_file(&cfg_path_save, &next).unwrap();
            *cfg_save.borrow_mut() = next;
        });

        let (page, refresh) = build_learning_page(Rc::clone(&current_cfg), commit_config, backend);
        refresh(&current_cfg.borrow());
        let root: gtk4::Widget = page.upcast();

        // Ambiguous candidate shows non-auto-promote badge and NO extra `总是替换`.
        assert!(find_label_contains(&root, "歧义候选 · 不自动晋升"));
        let mut always_btns = Vec::new();
        find_buttons(&root, "总是替换", &mut always_btns);
        assert_eq!(always_btns.len(), 1, "only safe candidate gets 总是替换");

        // Click `作为术语` on the first candidate (`海普兰 -> Hyprland`).
        let mut as_term_btns = Vec::new();
        find_buttons(&root, "作为术语", &mut as_term_btns);
        assert!(!as_term_btns.is_empty());
        as_term_btns[0].emit_clicked();
        assert_eq!(reload_config_hits.get(), 1);
        assert_eq!(reload_learning_hits.get(), 1);
        let cfg_after_term = Config::from_toml_file(&cfg_path).unwrap();
        assert!(!cfg_after_term.glossary.terms.is_empty());
        assert!(cfg_after_term.glossary.aliases.is_empty());

        // Click `暂停学习` and verify disk state + button flip.
        let mut pause_btns = Vec::new();
        find_buttons(&root, "暂停学习", &mut pause_btns);
        assert_eq!(pause_btns.len(), 1);
        pause_btns[0].emit_clicked();
        assert!(LearningStore::load_or_error(&learn_path).unwrap().paused);
        let mut resume_btns = Vec::new();
        find_buttons(&root, "恢复学习", &mut resume_btns);
        assert_eq!(resume_btns.len(), 1);

        // Two-step clear confirmation preserves `paused` and manual `config.toml`.
        let mut clear_btns = Vec::new();
        find_buttons(&root, "清空自动数据", &mut clear_btns);
        clear_btns[0].emit_clicked();
        assert!(
            !LearningStore::load_or_error(&learn_path)
                .unwrap()
                .rules
                .is_empty(),
            "first click must only ask for confirmation"
        );
        let mut confirm_btns = Vec::new();
        find_buttons(&root, "确认清空", &mut confirm_btns);
        assert_eq!(confirm_btns.len(), 1);
        confirm_btns[0].emit_clicked();
        let after_clear = LearningStore::load_or_error(&learn_path).unwrap();
        assert!(after_clear.paused);
        assert!(after_clear.rules.is_empty());
        assert!(
            !Config::from_toml_file(&cfg_path)
                .unwrap()
                .glossary
                .terms
                .is_empty()
        );

        // Seed fresh observations and exercise P2.2 adopt filler / adopt layout / reset unadapted.
        let mut seeded = LearningStore::load_or_error(&learn_path).unwrap();
        seeded.observe_removed_filler("就是");
        seeded.observe_layout_preference("split_paragraph");
        seeded.save_atomic(&learn_path).unwrap();
        refresh(&current_cfg.borrow());

        let mut adopt_light = Vec::new();
        find_buttons(&root, "采纳(保守)", &mut adopt_light);
        assert_eq!(adopt_light.len(), 1);
        adopt_light[0].emit_clicked();
        let st_ad = LearningStore::load_or_error(&learn_path).unwrap();
        assert_eq!(
            st_ad.adapted_fillers.get("就是"),
            Some(&FillerAdaptLevel::Light)
        );

        let mut adopt_layout = Vec::new();
        find_buttons(&root, "采纳", &mut adopt_layout);
        assert_eq!(adopt_layout.len(), 1);
        adopt_layout[0].emit_clicked();
        let st_lay = LearningStore::load_or_error(&learn_path).unwrap();
        assert!(
            st_lay
                .adapted_layouts
                .contains(&"split_paragraph".to_owned())
        );

        let mut reset_btns = Vec::new();
        find_buttons(&root, "恢复未适配", &mut reset_btns);
        assert_eq!(reset_btns.len(), 1);
        reset_btns[0].emit_clicked();
        let st_reset = LearningStore::load_or_error(&learn_path).unwrap();
        assert!(st_reset.adapted_fillers.is_empty());
        assert!(st_reset.adapted_layouts.is_empty());
        // Counts and manual config MUST be preserved!
        assert_eq!(st_reset.filler_removals.get("就是"), Some(&1));
        assert_eq!(st_reset.layout_preferences.get("split_paragraph"), Some(&1));
        assert!(
            !Config::from_toml_file(&cfg_path)
                .unwrap()
                .glossary
                .terms
                .is_empty()
        );

        // Toggle curated example `停用` -> verify disk has `enabled = false`, then `启用` -> `true`.
        let mut disable_btns = Vec::new();
        find_buttons(&root, "停用", &mut disable_btns);
        assert_eq!(disable_btns.len(), 1);
        disable_btns[0].emit_clicked();
        refresh(&current_cfg.borrow());
        let after_disable = Config::from_toml_file(&cfg_path).unwrap();
        assert_eq!(after_disable.style.examples.len(), 1);
        assert!(!after_disable.style.examples[0].enabled);

        let mut enable_btns = Vec::new();
        find_buttons(&root, "启用", &mut enable_btns);
        assert_eq!(enable_btns.len(), 1);
        enable_btns[0].emit_clicked();
        let after_enable = Config::from_toml_file(&cfg_path).unwrap();
        assert!(after_enable.style.examples[0].enabled);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
