# 配置与快捷键

MiaoType 的配置文件位于 `$XDG_CONFIG_HOME/miaotype/config.toml`（默认 `~/.config/miaotype/config.toml`），完整注释模板见 [config.example.toml](../config.example.toml)。

- **严格校验**：所有表均启用 `deny_unknown_fields`，字段拼写错误会直接报告具体行号与字段名，不会静默回退。
- **文件权限**：通过设置窗口或词表命令保存配置时，会在同目录原子写入并将文件权限设为 `0600`（仅当前用户可读写），防止 API 密钥或个人词表被同机其他用户读取。

---

## 1. `config.toml` 全字段参考

### 顶层字段

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `recording_max_secs` | 非负整数 | `0` | 单次录音最长秒数，0 表示不限时；到达上限自动停录并落入待取草稿，禁止自动快投 |
| `draft_ttl_secs` | 整数（> 0） | `60` | 待取草稿在内存中的存活秒数；聚焦编辑期间暂停计时，剩余 ≤ 15 秒时显示倒计时 |
| `quick_paste_enabled` | 布尔 | `false` | 是否在安全条件下（已确认解锁、普通窗口、未切窗，排除已识别的浏览器、多编辑区 IDE 及终端、纯文本且未变更的剪贴板、无风险提示）自动单次粘贴；含 `text/html` 等多格式富文本剪贴板默认受保护不自动覆盖 |
| `window_level_paste` | 布尔 | `false` | 同时启用快速粘贴后，允许在已识别的浏览器、T3 Code 和多编辑区 IDE 按窗口及非空标题匹配投递。无法感知同窗同标题下换框，听写期间请保持焦点。 |
| `auto_expand_draft` | 布尔 | `true` | 落入待取草稿时是否直接展开底部草稿条（设为 `false` 则保留隐藏正文的折叠胶囊；切窗或目标不确定时无论该值如何均强制保持隐藏） |
| `audio_input_device` | 字符串（可选） | `None` | 指定麦克风输入源 ID（留空 = 系统默认麦克风，非空校验） |
| `audio_fallback_to_default` | 布尔 | `true` | 指定麦克风不可用/拔出时是否自动回退系统默认麦克风（`false` 时直接报错拒绝） |
| `model_dir` | 路径（可选） | `None` | 本地 `Qwen3-ASR 0.6B INT8` 模型目录（只读使用，建议使用绝对路径） |
| `asr_runtime_lib` | 路径（可选） | `None` | `libsherpa-onnx-c-api.so` 动态库路径（需 **2.x ABI**；留空时按系统库名查找） |
| `asr_num_threads` | 整数（1..=64） | `6` | 本地 ASR 推理 CPU 线程数 |

### `[polish]` — 可选文字整理端点

不配置 `[polish]` 或将 `enabled = false` 时，MiaoType 运行在纯离线规则模式（仍具备个人词表、显式别名替换、纯叹词清理与成对列举排版）。

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `enabled` | 布尔 | `true` | 开关整理功能；设为 `false` 时保留 `endpoint` / `model` 方便随时恢复 |
| `endpoint` | 字符串 | — | OpenAI 兼容服务地址（如 `http://127.0.0.1:18080/v1`，必须以 `http://` 或 `https://` 开头） |
| `model` | 字符串 | — | 请求的模型名（如 `Qwen3-4B-Instruct-2507`） |
| `timeout_ms` | 整数（> 0） | `8000` | 单次请求超时毫秒数；超时自动保留基础整理原文 |
| `allow_remote` | 布尔 | `false` | 非回环（远端）地址必须显式设为 `true` 才会放行；远端模式仍拒绝划词指令与离线快问，且不发送未命中的词表条目 |
| `api_key_env` | 字符串（可选） | `None` | 推荐：从指定环境变量读取 API Key（如 `"MIAOTYPE_POLISH_API_KEY"`） |
| `api_key` | 字符串（可选） | `None` | 直接填写的密钥（日志、`Debug` 与错误消息中均会脱敏为 `<redacted>`） |

### `[style]` — 表达风格

| 字段 | 类型 | 默认值 | 可选值与说明 |
| --- | --- | --- | --- |
| `conciseness` | 枚举 | `"light"` | `"verbatim"`（原声保留） \| `"light"`（轻度清理，旧默认） \| `"natural"`（自然顺句） \| `"concise"`（精简表达） \| `"structured"`（深度整理） |
| `tone` | 枚举 | `"balanced"` | `"casual"`（活泼口语） \| `"balanced"`（平和适中） \| `"formal"`（正式严谨） |
| `semantic_formatting` | 布尔 | `true` | 是否允许按整段语义自然分段、显式列举排列表及为未加引号的直接引述加中文引号（已有引号内文字始终逐字保留） |
| `preset` | 枚举 | `"default"` | `"default"`（常规听写） \| `"ai_prompt"`（AI 输入预设：重点保留`先分析、暂时不要改`等临时限制与中英文技术词） |
| `clean_fillers` / `dedupe_repetition` / `allow_reorder` / `merge_self_corrections` / `auto_lists` / `auto_paragraphs` | 布尔 | `true` | 表达风格高级控制开关，默认全开兼容旧配置 |

### `[features]` — 扩展功能开关

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `selection_command_enabled` | 布尔 | `true` | 是否启用 `miaotype command` 划词语音指令（仅限本地回环模型） |
| `clipboard_learn_enabled` | 布尔 | `true` | 是否在自动粘贴后 10 秒内检测主动复制改词并轻提示记词 |
| `offline_quick_ask_enabled` | 布尔 | `false` | 无选区时按 `miaotype command` 是否启用本地离线快问（仅限本地回环模型） |
| `mpris_pause_enabled` | 布尔 | `false` | 录音期间是否自动暂停播放中的 MPRIS 媒体（仅恢复由本工具暂停且仍处于 `Paused` 的同实例播放器；锁屏时不恢复） |
| `global_shortcuts_portal_enabled` | 布尔 | `false` | 是否启用 XDG `GlobalShortcuts` Portal 绑定切换快捷键（重启生效；不支持时静默降级） |

### `[glossary]` — 个人词典

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `terms` | 字符串数组 | `[]` | 规范术语表（用于大小写规范与热词提示，如 `["SystemVerilog", "Vivado"]`） |
| `aliases` | 映射表 | `{}` | 显式错词替换规则（`听错词 = "正确词"`），最长匹配优先、单次扫描防级联，且自动保护 URL、路径、代码标识符、版本号与内置多词规范术语（如 `T3 Code`） |
| `scene` | 字符串 | `"general"` | 听写场景：`general` / `ai_coding` / `linux` / `hardware`。非通用场景最多向本地 ASR 自动补入 3 个保守内置热词，避免小模型回显长热词表 |
| `auto_scene_enabled` | 布尔 | `false` | 可选按粗窗口类别（仅终端等分类，不读窗口标题或正文）辅助切换场景；仅在 `scene = "general"` 时生效 |
| `hotword_budget` | 整数 | `48` | 传递给本地 ASR 的热词预算上限（`1..=256`），优先保留场景与通用词，避免高频词挤占其他合法词 |

---

## 2. Hyprland 快捷键与窗口规则

MiaoType 用三个窗口名区分焦点规则。
- `MiaoType Capsule`：状态胶囊，必须设为 **不抢焦点**（`no_initial_focus`）；
- `MiaoType Draft`：底部草稿条，展开时自动接管键盘焦点以响应 `Enter / Tab / Ctrl+C / Esc`；
- `MiaoType Settings`：设置窗口，普通浮窗即可。

### 在喵言中改键

使用共享设置客户端时，打开「快捷键与指令」，点击语音听写、划词语音指令、取消听写或展开草稿右侧的按键。按下新组合，或用鼠标选择修饰键和主键。已绑定的组合可能被桌面截获并触发原操作，建议用鼠标选取。可单独使用右 Alt 或 F1–F24。按 Esc 取消，点击「应用」才会改动配置。清除和恢复默认也需要点击「应用」。

当前支持 Hyprland 已加载的 `$XDG_CONFIG_HOME/hypr/miaotype.lua`（通常位于 `~/.config/hypr/`）内喵言管理的区段，以及旧的右 Alt 和 Alt + 空格双键模板。开启 Portal 时使用系统管理。下方手写示例、其他桌面和无法识别的文件继续由系统管理。

保存时检查喵言内部重复项和 Hyprland 已列出的同名按键及修饰键。该检查无法覆盖按键码绑定和应用内部快捷键。应用会重载 Hyprland 并核对注册结果。失败时尝试还原旧绑定，遇到其他程序修改则停止覆盖。外部修改后可点「刷新」。

### 方式 A：Hyprland 0.57+ Lua 配置示例

```lua
-- 窗口规则：胶囊永不抢焦点，草稿条与设置窗浮动显示
hl.window_rule({
    name = "miaotype-capsule-no-focus",
    match = { initial_title = "^MiaoType Capsule$" },
    float = true,
    no_initial_focus = true,
})
hl.window_rule({
    name = "miaotype-draft-float",
    match = { initial_title = "^MiaoType (Draft|Settings)$" },
    float = true,
})

-- 快捷键：使用状态标记避免按 Alt_R + Space 松开右 Alt 时连带误触发普通听写
local suppress_next_alt_release = false

hl.bind("Alt_R", function()
    if suppress_next_alt_release then
        suppress_next_alt_release = false
        return
    end
    hl.exec("miaotype toggle")
end, { release = true })

hl.bind("ALT + Space", function()
    suppress_next_alt_release = true
    hl.exec("miaotype command")
end)

hl.bind("SUPER + F8", hl.exec_cmd("miaotype settings"))
```

> 若你的 Hyprland 版本 Lua API 命名略有差异，请以 `hyprctl` 版本文档为准；如环境对单键 `Alt_R` 松手区分不稳定，可将纯听写改为独立组合键（例如 `SUPER + Alt_R` 或 `F8`）。

### 方式 B：Hyprland 经典 `.conf` 配置示例

```ini
# 窗口规则
windowrule = float on, match:initial_title ^(MiaoType (Capsule|Draft|Settings))$
windowrule = no_initial_focus on, match:initial_title ^(MiaoType Capsule)$

# 极简双键：
# 特别说明：单键 Alt_R 使用 bindr（松手触发），避免同时按 Alt_R + Space 时抢先触发普通听写
bindr = , Alt_R, exec, miaotype toggle
bind  = ALT, Space, exec, miaotype command

# 可选：打开设置窗口 / 手动展开最近草稿 / 强制取消
bind  = SUPER, F8, exec, miaotype settings
bind  = SUPER SHIFT, F8, exec, miaotype show
bind  = SUPER CTRL, F8, exec, miaotype cancel
```

> 较旧版本的 Hyprland（< 0.45）窗口规则语法为 `windowrulev2 = float, initialTitle:^(MiaoType ...)$` 与 `windowrulev2 = noinitialfocus, initialTitle:^(MiaoType Capsule)$`。

---

## 3. 其他 Wayland 桌面兼容性与通用绑定方式

| Wayland 桌面 | 快捷键绑定 | 焦点探测与终端识别 | 快速粘贴执行路径 | 当前验证状态 |
| --- | --- | --- | --- | --- |
| **Hyprland** | WM 绑定薄 CLI 或 Portal（可选） | `hyprctl activewindow -j`（含 IDE 内嵌终端标题瞬时检测，不落盘） | 优先 `hyprctl eval` 原生 `send_shortcut`，不发回车 | **已实机验证**（CachyOS + Hyprland 0.57.2） |
| **Sway / Niri / River** | WM 绑定薄 CLI 或 Portal（可选） | 无 `hyprctl` 时视为目标不确定，默认降级待取草稿 | 显式主动粘贴回退 `wtype`（缺工具则仅复制） | 待实机验证 |
| **KDE Plasma / GNOME** | 系统快捷键绑定薄 CLI 或开启 XDG `GlobalShortcuts` Portal | 无 `hyprctl` 时默认降级待取草稿保护焦点与剪贴板 | 依赖 `wl-copy`/`wl-paste` 手动复制或 `wtype`（若合成器支持） | 待实机验证 |

在 Sway、Niri、KDE Plasma、GNOME 等桌面中，可将以下薄 CLI 命令绑定到任意全局快捷键：

| 命令 | 说明 |
| --- | --- |
| `miaotype toggle` | 开始 / 结束纯听写（收起态待取草稿存在时直接展开） |
| `miaotype start` / `miaotype stop` | 幂等开始 / 停止录音（适合按住说话或脚本编排） |
| `miaotype command` | 划词语音指令 / 本地离线快问 |
| `miaotype cancel` | 取消当前录音或整理并丢弃迟到结果 |
| `miaotype show` | 展开待取草稿或 60 秒内的上一条已投递草稿 |
| `miaotype paste` | 复检安全后对当前待取草稿执行单次粘贴 |
| `miaotype discard` | 丢弃当前待取草稿 |
| `miaotype settings` | 打开「喵言设置」窗口 |
| `miaotype status --json` | 查询不含正文的阶段状态（适合脚本） |
| `miaotype status --waybar --watch` | 持续输出 Waybar JSON 状态流（状态变化时刷新，管道关闭自动退出） |

### Waybar 自定义模块示例

在 `~/.config/waybar/config.jsonc` 中加入：

```jsonc
"custom/miaotype": {
    "exec": "miaotype status --waybar --watch",
    "return-type": "json",
    "on-click": "miaotype toggle",
    "on-click-right": "miaotype settings",
    "tooltip": true
}
```

可用 CSS 类名：`.miaotype-offline`、`.miaotype-idle`、`.miaotype-recording`、`.miaotype-processing`、`.miaotype-pending`、`.miaotype-risk`。

CLI 退出码：`0` 成功、`2` 参数错误、`3` 守护进程离线、`4` 当前状态阻断（忙碌/已有待取草稿/不满足粘贴条件）。

---

## 4. `systemd --user` 服务与模型调优

模板位于 `packaging/systemd/`：

- `miaotyped.service.example`：守护进程本体，依赖 `graphical-session.target`、`pipewire.service` 并 `Wants=miaotype-llm.service`。
- `miaotype-llm.service.example`：本地 `llama-server` 服务，默认监听 `127.0.0.1:18080`。

### Vulkan GPU 与纯 CPU 切换示例

编辑 `~/.config/systemd/user/miaotype-llm.service` 中的 `ExecStart`：

```ini
# 独显 / 支持 Vulkan 的核显（卸载全部层到 GPU，低延迟）
ExecStart=%h/.local/bin/llama-server \
  --model %h/.local/share/miaotype/models/Qwen3-4B-Instruct-2507-Q4_K_M.gguf \
  --host 127.0.0.1 --port 18080 --ctx-size 4096 --n-gpu-layers 99

# 纯 CPU 笔记本（建议搭配 Qwen3-1.7B 轻量档，按物理核心数调整 --threads）
ExecStart=%h/.local/bin/llama-server \
  --model %h/.local/share/miaotype/models/Qwen3-1.7B-Q4_K_M.gguf \
  --host 127.0.0.1 --port 18080 --ctx-size 4096 --n-gpu-layers 0 --threads 6
```

修改后重新加载并重启服务：

```bash
systemctl --user daemon-reload
systemctl --user restart miaotype-llm.service
```

注意保持 `config.toml` 中 `[polish].endpoint` 与 `--port` 一致（例如 `http://127.0.0.1:18080/v1`）。
