# GTK 基准记录（阶段 A）

[任务与验收](desktop-goals-zh.md) · [设计与平台边界](desktop-design-zh.md) · [功能需求](desktop-features-zh.md)

本文件固定当前 GTK 客户端的外观、布局边界和可复现实验入口，作为后续迁移到共享 Rust 运行时与跨平台 UI 的对照基准。

## 基准修订与本机环境

- 视觉与交互基准修订：`c3e8a89`（`fix(audio): drain final PCM buffers when stopping dictation`）
- 本轮切入工作区修订：`4c2b1b3`（`chore: merge desktop documentation into local development`）
- 采集环境（只读命令实测）：
  - 系统与内核：`Linux 7.4.0-6-cachyos x86_64 GNU/Linux`
  - Rust 工具链：`rustc 1.100.1 (2026-11-25)` / `cargo 1.100.1 (2026-11-05)`
  - GTK 版本：`gtk4 4.24.2`（`gtk4-layer-shell-0` 未安装，默认走普通浮窗分支）
  - 本机已检测到命令：`pw-record`、`parecord`、`pactl`、`wl-copy`、`wl-paste`、`hyprctl`、`grim`

## 固定设计值与关键布局规则

基准值直接来自现有 GTK 源码，未在本轮修改外观：

- **录音胶囊**（[`crates/app/src/ui/css.rs`](../crates/app/src/ui/css.rs) / [`capsule.rs`](../crates/app/src/ui/capsule.rs)）：
  - 底色 `#181a24`，边框 `#393c4b`，圆角 `999px`，内边距 `6px 7px 6px 15px`。
  - 红点 `#F43F5E`、声波柱 `#FB7185`（宽 `3px`）、等宽计时 `#e1e3ef`、取消按钮透明底、结束按钮 `#bab2ff`（至少 `30 × 30`）。
- **普通/待取/已发出胶囊**：
  - 底色 `#181B26`，圆角 `23px`；已发出绿底 `#13221D`；风险边框 `rgba(245, 158, 11, 0.45)`。
- **短稿与长稿切换**（[`crates/app/src/ui/draft_bar.rs`](../crates/app/src/ui/draft_bar.rs) / [`ui/mod.rs`](../crates/app/src/ui/mod.rs)）：
  - 纯文本宽度预算：ASCII 计 `1`，其他字符计 `2`，合计 `<= 38` 且无换行、无风险提示时走横向短稿布局。
  - **重要基准行为**：存在 `pending_hint` 时，**即使是短稿也强制走堆叠（stacked）布局**（`pending_hint.is_some() || is_stacked_draft_layout(&text, &risk_summaries)`），以确保提示文本与操作区不挤占编辑框宽度。
- **设置窗口**（[`crates/app/src/settings_ui/css.rs`](../crates/app/src/settings_ui/css.rs)）：
  - 窗口底色 `#12141E`，侧栏底色 `#151824`（最小宽度 `178px`），正文 `#F8FAFC`，激活导航左竖条 `#A78BFA`。

## 合成状态演示入口与覆盖矩阵

复现脚本：[`scripts/capture-gtk-baseline.sh`](../scripts/capture-gtk-baseline.sh)（仅调用 `miaotyped --demo-ui <mode>`，不开启麦克风、不读写剪贴板、不安装任何文件；支持 `--list`、`--dry-run`）。脚本始终创建临时隔离的 `config.toml` 与 `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` / `XDG_CACHE_HOME`（不读用户真实配置），不改写 `XDG_RUNTIME_DIR`；在启动前将相对 `WAYLAND_DISPLAY` 解析为绝对 socket 路径并校验存在，确保 `miaotyped` 与 `grim` 连接到同一显示。因 `grim` 截取整个 Wayland 输出，默认拒绝在未确认的桌面显示上运行（需在隔离虚拟显示中显式传 `--confirm-isolated-display`），并在截图前检查演示进程是否存活、退出或收到信号时清理子进程与临时目录。

| 类别 | `--demo-ui` 模式 | 状态说明 | 基准覆盖 |
| --- | --- | --- | --- |
| 设置页 | `settings` | 总览 | 已支持 |
| 设置页 | `settings-style` | 表达风格 | 已支持 |
| 设置页 | `settings-shortcuts` | 快捷键与指令 | 已支持 |
| 设置页 | `settings-glossary` | 个人词表 | 已支持 |
| 设置页 | `settings-models` | 本地模型 | 已支持 |
| 设置页 | `settings-general` | 通用 | 已支持 |
| 悬浮胶囊 | `recording` | 录音中（模拟能量） | 已支持 |
| 悬浮胶囊 | `recording-voice-edit` | 追说修改录音胶囊 | 已支持 |
| 悬浮胶囊 | `processing` | 处理中 | 已支持 |
| 悬浮胶囊 | `dispatched` | 已发出粘贴 | 已支持 |
| 悬浮胶囊 | `pending` | 待取草稿（隐藏正文） | 已支持 |
| 悬浮胶囊 | `learn-suggestion` | 记词建议胶囊 | 已支持 |
| 悬浮胶囊 | `notice-error` | 错误/拦截提示胶囊 | 已支持 |
| 草稿条 | `draft-normal` | 短稿横排 | 已支持 |
| 草稿条 | `draft-pending-hint` | 短稿 + `pending_hint` 强制堆叠 | 已支持 |
| 草稿条 | `draft-multiline` | 多行长稿堆叠 | 已支持 |
| 草稿条 | `draft-risk` | 短风险稿堆叠 | 已支持 |
| 草稿条 | `draft-risk-long` | 长风险稿堆叠 | 已支持 |

默认脚本共覆盖 **18 个合成模式**（默认 `BIN` 锚定仓库根目录 `target/debug/miaotyped`）。

## 平台能力报告与已知问题

- 只读能力报告入口：`miaotype capabilities [--config <path>] [--json]`（内部调用 [`miaotype_runtime::evaluate_platform_capabilities`](../crates/runtime/src/capabilities.rs)）。
- 能力按四态输出：`available`（可用）/ `unauthorized`（未授权）/ `unsupported`（不支持）/ `unknown`（未知），附 `verified`、`reason` 与 `recovery_hint`。
- 静态探测绝不将“工具存在”或“磁盘存在 `libgtk4-layer-shell`”等同于已验证或编译启用；`mic_opened` 与 `clipboard_touched` 固定为 `false`。
- **已知既有问题与独立隔离实验（Sway headless）**：
  - 默认 GTK 构建（未启用编译期 `layer-shell`）：先聚焦合成 GTK 编辑窗再分别启动 `recording` / `processing` / `pending` / `dispatched` 四种胶囊，焦点四次均转移至 `MiaoType Capsule`。因此默认普通浮窗**不能保证不抢焦**，能力报告中保持 `non_activating_overlay = unknown (verified = false)`。
  - 启用 `layer-shell` 构建的隔离 Sway 复测：上述 4/4 胶囊均可见且合成编辑窗保留焦点（仅覆盖窗口级，同窗控件级及其他合成器仍待独立验证）。

## 证据区分与待测项

- **审阅方独立验收**：
  - 旧版 14 个演示截图与 37 项会话测试已独立完成。
  - 新 `miaotype-runtime` 已通过 Windows x64 GNU 与 macOS ARM64 `cargo check`；本轮已按 `cfg` 修复 Windows 上报告的 `core/config.rs` `target_mode` 与 `audio/lib.rs` `drain` 两处 unused 警告。
- **本轮直接验证**：`miaotype-runtime` 独立依赖树、锁内分配的 `snapshot_seq` 与 GTK 端 `seq <= last_seq` 陈旧快照过滤、核心/运行时/交付/IPC/应用全工作区构建与离线测试（详见交付汇报）。
- **尚未测量 / 局限**：
  - 快照序号目前在 `RuntimeInner` 锁内分配并由 GTK `select_latest_sequenced` 丢弃陈旧快照；未来接入多订阅者 WebView/原生宿主时，每个订阅者需维持独立的 `last_seq` 过滤（或由广播层串行投递）。
  - 真实麦克风 + 真实本地模型的停录到出字 P50/P95
  - 100% / 150% / 200% 缩放与中文输入法组词实机核对
  - Windows / macOS 原生构建之外的音频采集、交付与平台能力实机验证

## Linux 隔离回放结果

使用[采样脚本](../scripts/measure-desktop.py)在 AMD Ryzen 9 9950X 上测试调试构建的无界面守护进程。本地 Qwen3-ASR 0.6B INT8 加载完成后，向模拟录音进程传入同一段约 6.61 秒合成语音，关闭润色与快投。首次进程启动至可查询空闲状态约 1425 ms，空闲 RSS 约 1182 MiB。单进程连续测试 20 次，按最近秩计算。

| 指标 | P50 | P95 |
| --- | --- | --- |
| 发出开始请求至观察到首帧后的录音状态 | 100 ms | 100 ms |
| 发出停止请求至待取草稿 | 502 ms | 602 ms |

复测命令为 `python3 scripts/measure-desktop.py --config "$CONFIG" --synthetic-pcm "$PCM"`。只从指定配置取本地模型和动态库路径。输入为单声道 16 kHz S16LE 合成语音，录音进程直接写入管道。数值包括本地 IPC 轮询开销（约 50 ms 粒度），不代表物理麦克风、界面首帧或实际写入输入框的延迟。

隔离 Sway 无头桌面使用同一脚本采集了 18 个演示状态。相对增加演示前的 14 个状态，13 个截图逐字节相同，处理动画仅 10 × 5 像素区域有差异。新增四个状态分别覆盖追说、记词、错误和带待取原因的短稿。
