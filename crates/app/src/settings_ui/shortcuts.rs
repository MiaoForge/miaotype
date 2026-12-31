//! Settings page 3: Shortcuts, voice commands, delivery toggles, and Portal live status.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Label, Orientation, Switch};
use miaotype_core::Config;

use crate::portal::PortalShortcutsStatus;

use super::ConfigRefresh;
use super::widgets::{bind_bool_switch, row_divider, switch_row};

pub(super) fn build_shortcuts_page(
    current_cfg: Rc<RefCell<Config>>,
    syncing: Rc<Cell<bool>>,
    commit_config: Rc<dyn Fn(Config)>,
    portal_status_fn: Rc<dyn Fn() -> PortalShortcutsStatus>,
) -> (GtkBox, ConfigRefresh) {
    let page = GtkBox::new(Orientation::Vertical, 14);
    page.add_css_class("miao-page");

    let header = Label::new(Some("快捷键与指令"));
    header.add_css_class("miao-page-title");
    header.set_halign(Align::Start);
    page.append(&header);

    // Top two mode cards — clearly distinguish recommended WM bindings from live Portal state.
    let modes = GtkBox::new(Orientation::Horizontal, 12);
    modes.set_homogeneous(true);

    let dict_card = GtkBox::new(Orientation::Vertical, 8);
    dict_card.add_css_class("miao-card");
    dict_card.add_css_class("miao-card-dictation");
    dict_card.set_tooltip_text(Some(
        "此键位为推荐绑定，由桌面/窗口管理器外部绑定 miaotype toggle，或启用下方 XDG Portal 接管",
    ));
    let dict_top = GtkBox::new(Orientation::Horizontal, 8);
    let dict_title = Label::new(Some("纯听写模式"));
    dict_title.add_css_class("miao-card-title");
    dict_title.set_hexpand(true);
    dict_title.set_halign(Align::Start);
    let dict_badge = Label::new(Some("推荐 · WM 外部管理"));
    dict_badge.add_css_class("miao-badge-muted");
    dict_top.append(&dict_title);
    dict_top.append(&dict_badge);
    let dict_key = Label::new(Some("右 Alt"));
    dict_key.add_css_class("miao-keycap");
    dict_key.set_halign(Align::Start);
    let dict_cmd = Label::new(Some("命令：miaotype toggle（单击开始 / 再次停止）"));
    dict_cmd.add_css_class("miao-subtle");
    dict_cmd.set_halign(Align::Start);
    dict_card.append(&dict_top);
    dict_card.append(&dict_key);
    dict_card.append(&dict_cmd);

    let cmd_card = GtkBox::new(Orientation::Vertical, 8);
    cmd_card.add_css_class("miao-card");
    cmd_card.add_css_class("miao-card-command");
    cmd_card.set_tooltip_text(Some(
        "划选文字后执行 miaotype command，仅本地模型处理“翻译 / 改写 / 解释”",
    ));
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
    let cmd_sub = Label::new(Some("推荐键位 · WM 绑定 miaotype command"));
    cmd_sub.add_css_class("miao-subtle");
    cmd_sub.set_halign(Align::Start);
    cmd_card.append(&cmd_top);
    cmd_card.append(&cmd_key_row);
    cmd_card.append(&cmd_sub);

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

    let (qp_row, qp_switch) = switch_row(
        "自动粘贴到输入框",
        Some("遇到语义风险、图片剪贴板或锁屏状态不明时保留草稿"),
    );
    qp_row.set_tooltip_text(Some(
        "开启后仅在窗口未切换、非终端且剪贴板纯文本未变时自动触发一次 Ctrl+V，绝不自动按 Enter",
    ));
    let (expand_row, expand_switch) = switch_row("待取时自动展开草稿条", None);
    expand_row.set_tooltip_text(Some(
        "草稿待取时自动展开便于即时编辑；若中途切窗或目标不确定，将保持待取胶囊隐藏正文以防旁观泄密",
    ));
    let (clip_row, clip_switch) = switch_row("复制改词提示记词", None);
    clip_row.set_tooltip_text(Some(
        "直出后 10 秒内不监控键盘，仅在检测到主动复制纯文本修正句时提示记入本地词表（取消或锁屏立即终止）",
    ));
    deliv_card.append(&qp_row);
    deliv_card.append(&row_divider());
    let (t3_row, t3_switch) = switch_row(
        "浏览器与编辑器窗口直贴",
        Some("含 T3 Code。仅核对窗口与标题，无法识别同窗换框"),
    );
    deliv_card.append(&t3_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&expand_row);
    deliv_card.append(&row_divider());
    deliv_card.append(&clip_row);
    page.append(&deliv_card);

    // Bottom offline quick-ask & Portal global shortcuts card
    let extra_card = GtkBox::new(Orientation::Vertical, 12);
    extra_card.add_css_class("miao-card");
    let (ask_row, ask_switch) = switch_row("本地离线快问", None);
    ask_row.set_tooltip_text(Some("仅在启用本地整理模型时生效，远端整理模式下自动禁用"));
    let (portal_row, portal_switch) = switch_row("Portal 全局快捷键", None);
    portal_row.set_tooltip_text(Some(
        "通过 XDG GlobalShortcuts Portal 绑定切换快捷键（修改后重启生效）；未启用时由 WM 外部快捷键控制",
    ));
    let portal_status_lbl = Label::new(Some("状态：未启用（使用 WM 外部快捷键）"));
    portal_status_lbl.add_css_class("miao-subtle");
    portal_status_lbl.set_halign(Align::Start);
    portal_status_lbl.set_wrap(true);
    extra_card.append(&ask_row);
    extra_card.append(&row_divider());
    extra_card.append(&portal_row);
    extra_card.append(&portal_status_lbl);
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
        &t3_switch,
        Rc::clone(&current_cfg),
        Rc::clone(&syncing),
        Rc::clone(&commit_config),
        |c| c.window_level_paste,
        |c, v| c.window_level_paste = v,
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
        t3_switch.set_sensitive(cfg.quick_paste_enabled);
        t3_switch.set_active(cfg.window_level_paste);
        expand_switch.set_active(cfg.auto_expand_draft);
        clip_switch.set_active(cfg.features.clipboard_learn_enabled);
        ask_switch.set_active(cfg.features.offline_quick_ask_enabled);
        portal_switch.set_active(cfg.features.global_shortcuts_portal_enabled);
        let live_portal = portal_status_fn();
        let status_text = match (&live_portal, cfg.features.global_shortcuts_portal_enabled) {
            (PortalShortcutsStatus::Disabled, true) => {
                "Portal 状态：已配置开启，重启 miaotyped 后生效".to_owned()
            }
            (PortalShortcutsStatus::Bound, false) => {
                "Portal 状态：当前已绑定，重启 miaotyped 后关闭".to_owned()
            }
            _ => format!("Portal 状态：{}", live_portal.short_label()),
        };
        portal_status_lbl.set_text(&status_text);
        dict_badge.set_text(match live_portal {
            PortalShortcutsStatus::Bound => "Portal 已接管",
            _ => "推荐 · WM 外部管理",
        });
    });

    (page, refresh)
}
