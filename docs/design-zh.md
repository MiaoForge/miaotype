# MiaoType 技术架构设计

**MiaoForge · 独立版架构草案 · 2026-12-31**  
产品目标与验收口径见 [产品需求文档](prd-zh.md)。本设计彻底放弃 Fcitx5 / IBus / Rime 输入法插件路线，面向独立桌面应用进行极简、解耦、诚实的工程落地。

---

## 1. 架构原则

1. **零 IME 耦合**：不编写 C++ 输入法模块，不读取或修改 Fcitx5 / Rime 配置，不引入插件 SDK。
2. **核心价值在管线，不在胶水**：把主要工程精力集中在「中文开发口述 → 个人词表 → 保守意图整理 → 有序片段风险提示」这条文字质量管线，以及诚实可控的「直投 + 瞬态草稿卡」体验上。
3. **不把剪贴板当作黑盒魔法**：承认 Wayland / 桌面环境在焦点、剪贴板和虚拟按键上的真实协议限制，把投递建模为带能力检测和明确结果状态的显式流程，而非简单的 `send(text)`。
4. **单语言、单进程起步**：避免 Rust + C++ + QML + Lua 四语言拼接。首版采用 **Rust 单常驻进程（直接内嵌 GTK4）+ 薄 CLI（本地 IPC）**，暂不拆分成独立的 Daemon 与 UI 两个常驻服务。

---

## 2. 总体架构

```text
          WM 快捷键（后续可选 XDG GlobalShortcuts Portal）
                             │
                             ▼
                  薄 CLI (`miaotype`)
        start / stop / toggle / cancel / status / show / paste / discard
                             │
                      本地 Unix Socket IPC
                             ▼
     ┌───────────────────────────────────────────────┐
     │        单常驻进程 (`miaotyped` + 内嵌 GTK4)      │
     │                                               │
     │  [统一会话状态机]                                │
     │    Idle → Preparing → Recording → Processing  │
     │      → Delivering / PendingDraft → Idle       │
     │                                               │
     │  1. Audio Capture (PipeWire / pipewire-pulse) │
     │     └─ 16kHz 单声道 + 轻度首尾静音判定（不断句）  │
     │  2. ASR Worker (sherpa-onnx / Qwen3-ASR)      │
     │     └─ 独立工作线程或本地服务，只读共享模型       │
     │  3. Text Pipeline (核心护城河)                 │
     │     ├─ Layer 1: 个人术语与别名表                │
     │     ├─ Layer 2: 保守意图整理 (本地/授权接口)    │
     │     └─ Layer 3: 有序片段风险提示器              │
     │  4. Delivery Engine (能力探测 + 单次提交)       │
     │     ├─ 默认基线: 内存暂存 + 显式复制            │
     │     └─ 可选快投: 剪贴板保护 + 单次粘贴 / 虚拟键盘 │
     │  5. Embedded GTK4 UI                          │
     │     ├─ 无焦点胶囊 (gtk4-layer-shell / 降级浮窗) │
     │     └─ 瞬态草稿卡 (按需展开：原文/整理对照/复制) │
     └───────────────────────────────────────────────┘
```

### 技术栈选型

| 模块 | 首版选型 | 理由与降级策略 |
| --- | --- | --- |
| 核心进程与状态机 | Rust（单常驻进程） | 低内存、单二进制、强类型状态机、易于绑定 C/HTTP/IPC |
| CLI 控制端 | Rust 薄二进制 (`miaotype`) | 毫秒级启动，经本地 Unix Socket 向常驻进程发指令，供 WM 绑定或脚本调用 |
| 桌面 UI | 共享桌面客户端（React + Tauri）优先，内置 GTK4 (`gtk4-rs`) 回退 | 共享设置与草稿编辑器提供统一交互，真实听写胶囊默认保留 GTK4 路径以保护焦点 |
| 无焦点胶囊 | 可选 `gtk4-layer-shell` | 在 Hyprland/Sway 等 wlroots 合成器上实现不抢焦点悬浮胶囊；在 GNOME Wayland 等不支持 `wlr-layer-shell` 的环境自动降级为桌面通知或普通结果窗 |
| 音频采集 | PipeWire / `pipewire-pulse` | 跟随系统默认麦克风，转为 16 kHz 单声道 PCM；仅在录音状态打开流 |
| 本地 ASR | `sherpa-onnx` C API + Qwen3-ASR 0.6B INT8（CPU） | 只读复用已有本地权重目录；独立工作线程运行，不阻塞 GTK 主循环与状态机 |
| 整理推理接口 | 本地服务（如 `llama.cpp`）或用户显式授权的 OpenAI 兼容 HTTP API | 首版仅对接一种标准协议，默认仅连本机不出机；未配置时可纯规则运行 |
| 配置与词典 | TOML 文件（`~/.config/miaotype/`） | 纯文本易版本管理，并由 6 页图形设置界面读写与原子保存 |

### 2.1 早期 UI 交互与视觉规格

共享桌面客户端与回退路径共用[同一套界面与交互](desktop-design-zh.md#共享界面与平台适配)，系统差异由平台适配层和窗口宿主处理。下列矢量稿保留作设计参考。

完整纯矢量设计总览见 [miaotype-design-spec.svg](assets/miaotype-design-spec.svg)，拆分后的独立矢量组件统一存放在 `assets/`：

- **产品图标资产**（猫头轮廓 + 声波柱 + 居中 I-Beam 光标）：
  - [miaotype.svg](../assets/icons/miaotype.svg)（暗色主图标）、[miaotype-light.svg](../assets/icons/miaotype-light.svg)（浅色变体）、[miaotype-symbolic.svg](../assets/icons/miaotype-symbolic.svg)（`currentColor` 单色托盘/顶栏图标）。
- **4 种无焦点悬浮胶囊**（固定于当前屏幕底部居中，不抢键盘焦点，透明底独立 SVG）：
  - [capsule-recording.svg](../assets/ui/capsule-recording.svg)（`录音中`）、[capsule-processing.svg](../assets/ui/capsule-processing.svg)（`处理中 · 可取消`）、[capsule-dispatched.svg](../assets/ui/capsule-dispatched.svg)（`已发出粘贴 · 查看草稿`）、[capsule-pending.svg](../assets/ui/capsule-pending.svg)（`草稿就绪 · 展开 / 丢弃 (60s)`，默认隐藏正文）。
- **展开态：自适应底部停靠草稿条**（贴底横向条，按行数从底部锚点向上自适应，透明底独立 SVG）：
  - **短句形态**（[draft-bar-normal.svg](../assets/ui/draft-bar-normal.svg)）：1–2 行草稿保持极窄贴底横向停靠条，尽量不遮挡背后的编辑器与聊天区；正文为可直接光标编辑的纯文本区（不使用只读装饰徽章）。
  - **长文自适应**（[draft-bar-multiline.svg](../assets/ui/draft-bar-multiline.svg)）：多行长需求按行数从底部锚点向上平滑增高，到达最大高度上限后转为内部滚动。
  - **风险对照抽屉**（[draft-bar-risk.svg](../assets/ui/draft-bar-risk.svg)）：仅在命中风险提示或主动查看对照时，在编辑条正上方无缝滑出轻量琥珀色原文对照条，高亮变更片段并支持一键切回原文。
  - **键盘优先操作**：卡片聚焦时支持 `Ctrl+C`（有选区时仅复制选区且不清整条草稿；整条复制成功后才清除，失败则保留）、`Tab` 切换「整理版 / 原文」、`Esc` 丢弃；需要粘贴时先收起草稿条切回目标输入框，再按独立 `miaotype paste` 快捷键重新检查并单次粘贴（无法验证目标时仅显式复制）。编辑草稿期间暂停 60 秒到期倒计时，但锁屏/注销仍立即清空。

---

## 3. 核心文字管线设计（三层架构）

这是 MiaoType 与通用语音输入工具拉开差距的核心模块，独立为纯 Rust crate（`miaotype-core`），不依赖 GTK 或桌面环境，可直接用于离线评测。

### Layer 1：个人术语与别名表（Glossary & Alias）

- **结构**：区分「规范术语表」（如 `SystemVerilog`、`Vivado`、`XDC`、`T3 Code`、`staging`、`prod`）与「显式纠错别名」（如常见同音误识 → 规范写法）。
- **无 LLM 路径**：提供基础中英混排空格、常见标点规整与显式别名替换。替换采用**最长匹配优先、单次扫描防级联**，并跳过 URL、文件路径、代码标识符与纯数字片段；**不尝试用正则强行解析语义改口**。
- **有 LLM 路径**：把命中候选和用户高频术语注入整理上下文，提升专有名词拼写与大小写一致性。

### Layer 2：保守意图整理（Intent-Preserving Polish）

- **输入严格最小化**：只发送本次 ASR 文本、精简术语表与固定系统指令，**不发送屏幕截图、剪贴板内容或编辑器全文**。
- **整理边界**：
  - 允许：去除口癖与犹豫词、合并明确自我纠正（如「改成十五秒，呃不，五十秒」→「改为 50 秒」）、规范中英空格与标点、统一术语大小写。
  - 禁止：扩写细节、擅自改成分点长 Prompt、回答口述中的问题、对未决分支替用户拍板（如「不是 15 秒就是 50 秒，我还没确定」必须保持未决语义）。
- **容错**：请求超时、网络/本地服务故障或返回空串时，自动降级保留 Layer 1 原文，绝不丢失用户口述。

### Layer 3：风险提示器（Ordered-Span Diff Risk Hint）

> **设计定位**：本层是**风险提示器**，不是「数学证明未改意图」。如果 ASR 自身漏听了否定词，Diff 检查无法发现，需依赖原文对照与用户确认。

- **比对方法**：对「ASR 原文」与「整理输出」做轻量规范化（如中文数字 `十五` ↔ `15`、常见单位归一化）后，提取并比对**有序关键片段（Ordered Spans）**，重点保留：
  1. **重复次数（Multiplicity）**；
  2. **数值与单位绑定**（如 `15 秒`、`50 秒`）；
  3. **局部实体关联与顺序**（例如 `staging 15 秒，prod 50 秒` 若被误交换为 `staging 50 秒，prod 15 秒`，简单集合比对会漏检，有序局部关联比对可捕获）；
  4. **否定词与约束词**（如「不要」「别」「不要改」「只改」「仅」「除了」）；
  5. **英文标识符、路径与版本号**（如 `v2.5.0`、`XDC`、`src/main.rs`）。
- **首版克制原则**：不编写复杂的自然语言改口解析器。只放过明确等价写法；当发生数字/否定词/关键标识符的增删或重排存在歧义时，直接标记为 `RiskFlagged`，交由瞬态草稿卡向用户展示对照。
- **量化监控**：除统计真实漏检外，必须同时记录**误拦率**和**实际落卡率**，避免把几乎所有结果都拦进草稿卡。

---

## 4. 投递架构与桌面协议边界

### 4.1 投递抽象（不是 `send(text)`）

投递层显式拆为三个阶段：

```rust
enum DeliveryCapability {
    ManualOnly,           // 仅内存保留 + 显式复制
    QuickPasteAvailable,  // 已验证环境 + 用户显式开启
}

enum DeliveryOutcome {
    Dispatched,           // 已发出粘贴/按键事件（不等于目标已接收）
    Confirmed,            // 仅当后端协议能真正确认时使用
    NotSent(Reason),      // 前置检查未通过，转入待取胶囊
    Unknown(Reason),      // 发出过程状态不明，禁止重试或切换后端
}
```

核心铁律：
- **单次提交**：每个会话生成唯一 `session_id`，提交前校验会话仍有效且未被取消，消费即失效。
- **未知绝不重试**：返回 `Unknown` 时绝不自动重试、绝不静默切换另一套注入后端，防止重复输入。
- **终端默认手动**：识别为终端窗口（如 Kitty）或目标无法判断时，默认返回 `NotSent(TerminalOrUncertain)`，落入隐藏正文的待取胶囊。

### 4.2 Wayland 剪贴板与注入的真实边界

在 Linux Wayland 环境下，必须正视以下协议事实并在实现中严格遵守：

1. **`ext-data-control-v1` 延迟传输与多格式限制**：
   - Wayland 剪贴板采用按 MIME 类型延迟传输机制，且 `ext-data-control-v1` 属于特权协议。
   - 当原剪贴板存放的是图片、文件列表、富文本 HTML 或多 MIME 源时，**无法通过读取纯文本并在之后写回的方式无损还原**。
   - 策略：**绝不污染 `PRIMARY` 选择区**；仅在原剪贴板确认为纯文本且粘贴期间所有权未变化时尽力恢复；若检测到非纯文本或无法安全判断，默认避免自动覆盖并降级待取。
2. **剪贴板管理器（如 `cliphist`）的持久化副作用**：
   - `cliphist` 等后台 watcher 会在剪贴板写入瞬间主动读取并持久化内容；后续「恢复原剪贴板」**不等于从历史库中抹除**。
   - 首次 MIME 读取事件和固定毫秒延时，**都不能作为目标应用已完成粘贴的确认依据**。
   - 因此，快速粘贴路径完成后只向用户展示 **「已发出粘贴 · 查看草稿」**，绝不宣称「已输入」，也不模拟跨应用 `Ctrl+Z` 撤销。
3. **同窗切框不可观测性**：
   - 脱离 IME 后，仅靠窗口管理器层面的活动窗口事件，无法证明 Chrome / Electron / T3 Code 同一窗口内的焦点没有从对话框切到内嵌终端或搜索框。
   - 快速粘贴须显式开启且锁屏状态确认为已解锁。已识别的浏览器、Electron 和多编辑区 IDE 默认仅手动复制。显式开启窗口直贴后，用进程内随机化的窗口地址、应用类名和非空标题组合指纹检测变化，无法检测同标题内换框。此分类依赖窗口类名，无法覆盖自定义类名或所有应用。启动时没有 logind 会话时仅保留手动取稿，后台重试；已连接后失联时立即清空并暂停录音。
4. **虚拟键盘与 `uinput`**：
   - Wayland `zwp_virtual_keyboard_v1` 与 `uinput` 本质都只发送按键事件，不绑定特定输入框。
   - 若合成器支持虚拟键盘，可按能力启用作为粘贴快捷键（如 `Ctrl+V`）触发器；**`uinput` 不作为默认强依赖**（避免要求 `input` 组或提权配置才能启动）。

---

## 5. 快捷键、取消与状态机

### 5.1 触发与取消机制

- **共享设置改键**。界面按操作展示绑定，录入和应用分开。Linux 的 [Hyprland 适配器](../apps/desktop/src-tauri/src/shortcuts.rs) 对照喵言专用 Lua 区段与桌面实际绑定，限制可写键名，保留其他窗口规则，重载后校验并在失败时尝试回退。其他桌面未接入时只显示系统管理状态。详见[改键说明](configuration.md#在喵言中改键)。

- **首版一等入口**：窗口管理器绑定调用薄 CLI（`miaotype start` / `stop` / `toggle` / `cancel`）。针对短按场景，需实测 CLI 进程调度的时序保序（必要时附带单调时间戳或校验当前状态）。
- **Portal 适配（后续）**：`org.freedesktop.portal.GlobalShortcuts` 提供 `Activated` 与 `Deactivated` 信号；仅在目标桌面实测释放信号可靠后才开放「按住说话」，仅支持单次触发的环境降级为「按一下开始、再按一下结束」的切换模式。
- **不独占键盘**：不使用 `evdev` 独占整块键盘，且被动监听 `evdev` 无法拦截 `Esc`（按键会透传给当前应用）。因此全局取消采用**独立取消快捷键**或**胶囊取消按钮**；仅当草稿卡自身聚焦或合成器可可靠临时拦截时才响应 `Esc`。

### 5.2 统一会话状态机

```text
Idle
 │ (start / toggle)
 ▼
Preparing ──(模型未就绪 / 麦克风不可用 / 锁屏或敏感)──► Idle（提示阻断原因）
 │ (拿到首帧音频)
 ▼
Recording ──(cancel / 锁屏)──► Idle（关麦，清空缓冲）
 │ (stop / 达到自选上限，默认不限时)
 ▼
Processing ──(cancel / 锁屏)──► Idle（作废 session_id，迟到结果丢弃）
 │ (ASR + Layer1/2/3 完成)
 ├──(快速粘贴开启 & 目标可信 & 无风险提示 & 剪贴板安全)──► Delivering
 │       └─ 单次发出粘贴 → 短暂胶囊「已发出粘贴 · 查看草稿」→ Idle（保留短暂原文回看）
 └──(其余任意情况：终端/切窗/风险提示/非纯文本/超时/仅手动)──► PendingDraft
         └─ 无焦点隐藏正文胶囊 (60s)
             ├─ 用户展开 → 瞬态草稿卡（复制 / 再粘贴 / 原文与整理对照 / 丢弃）
             └─ 复制完成 / 丢弃 / 到期 / 锁屏 → 清空内存 → Idle
```

- **音频与静音处理**：静音检测仅用于过滤纯静音空录和轻度首尾裁剪，**不强行在用户思考停顿处断句**，保持整段改口上下文完整。
- **严格单会话**：`Processing` 期间再次触发录音不排队，直接明确提示忙碌；`PendingDraft` 存在时再次触发先提示复制或丢弃，防止静默覆盖。

---

## 6. 目录结构规划

```text
~/workspace/opensource/miao-forge/miaotype/
├── Cargo.toml                  # Rust Workspace
├── crates/
│   ├── core/                   # 纯逻辑：词表、保守整理、有序片段风险提示、状态机（无 UI 依赖）
│   ├── audio/                  # PipeWire 采音、重采样、静音判定
│   ├── asr/                    # sherpa-onnx 适配（只读加载本地 Qwen3-ASR）
│   ├── delivery/               # 目标能力探测、多格式与处理中复制保护、单次粘贴/手动待取
│   ├── app/                    # 单常驻进程（IPC + 独立后台 ticker/UI 命令线程 + GTK4 浮窗与设置）
│   │   ├── runtime/            # 按职责拆分：types（集中状态所有权）/ session / delivery / snapshot
│   │   ├── ui/                 # 按职责拆分：css / capsule / draft_bar（原地刷新 + 保留光标选区）
│   │   └── settings_ui/        # 按页拆分 + async_jobs（超时与代际防过期，外部命令移出 GTK 主线程）
│   ├── cli/                    # 薄 CLI（start/stop/toggle/cancel/status/show/paste/discard/settings）
│   └── eval/                   # 仓内离线/本地模型评测工具（sample_cases + zh_en_mixed_v02）
├── eval/                       # Stage 0 评测脚本与指标汇总（不提交隐私录音）
└── docs/
    ├── prd-zh.md
    └── design-zh.md
```

共享模型权重仍保留在 `~/workspace/local-llm/vinput-qwen3-asr/models`（或通过配置指定路径），本仓库不提交模型权重、真实录音、转写文本或本机私有配置。

---

## 7. 分阶段验证与交付

### Stage 0：可行性抽样（不铺摊子，先拿实证数据）

1. **线 A（文字收益抽样）**：
   - 先固定同一份 Qwen3-ASR 输出，对比「裸 ASR vs 现成工具最佳配置 vs MiaoType 三层管线」，排除模型差异干扰，纯粹验证保守整理 + 风险提示的增益。
   - 再补充端到端实测，记录无需修改率、改完可发送总耗时（含人工修订和落卡开销）、关键错误率、误拦率与实际落卡率；保留若干条未调参盲测样本。
   - 开发期可借用已有工具的后处理 hook 作为临时实验载体，hook 仅用于验证文字收益，不作为正式架构依赖。
2. **线 B（桌面独立交互抽样）**：
   - 只先打通 **1 条 WM 快捷键路径 + 1 个主力编辑区**，内嵌 GTK4 实现无焦点胶囊与按需展开的草稿卡。
   - 必测边界：同窗切输入框、处理中手动复制、开启/关闭 `cliphist`、非纯文本剪贴板保护、Kitty 终端自动降级。
   - 若实测在目标环境下无法做到足够可靠的快速粘贴，则坦诚将该原型定义为「语音草稿原型」，不宣称已完成系统级无感输入。

### Stage 1：MiaoType v0.1 独立版

在 Stage 0 结论成立后，完成：
- `miaotyped`（单常驻进程内嵌 GTK4）+ `miaotype` 薄 CLI；
- 完整 TOML 配置与个人词典加载；
- 首次自检、60 秒到期清理、锁屏清理与异常恢复验证。

当前各功能实现状态与实测范围见[功能支持清单](features-zh.md)，Linux 共享客户端与后续验收计划见[桌面任务与验收](desktop-goals-zh.md)。
