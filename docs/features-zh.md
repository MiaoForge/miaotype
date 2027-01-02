# MiaoType 功能支持清单

**MiaoForge · 独立版 · 2026-12-31**  
本文档按用户动作与能力域明确 MiaoType 的功能支持范围、启用条件、失败降级与验收依据。产品目标与规则编号见 [产品需求文档](prd-zh.md)（R01–R09 及应用矩阵），底层实现细节见 [技术架构设计](design-zh.md)。

> **当前交付状态声明**
> - **方案与视觉**：产品/架构草案及图标、胶囊/草稿条 SVG 已定稿（见 [设计总览](assets/miaotype-design-spec.svg)），面向用户的文档入口见 [文档总索引](README.md)。
> - **代码与离线自动化验证**：工作区已通过 **`cargo test --workspace`（默认跳过需本地模型与 WAV 的实机测试）、`clippy -D warnings`、`fmt --check`**，覆盖首次引导端到端、多格式剪贴板保护、处理中复制、内嵌终端、锁屏未知态 fail-closed、追说修改与撤销、音频热插拔恢复、50 次连续会话长时压测及 `GenerationGate` 超时/过期结果丢弃。
> - **评测语料实测**：`miaotype-eval` 在内置 15 条 `sample_cases.jsonl` 与 10 条 `zh_en_mixed_v02.jsonl` 中英混说语料上，对抗候选集风险识别达 **`FP=0, FN=0`**；接入本机实跑 `Qwen3-4B-Instruct-2507`（`127.0.0.1:18080`）后，平均编辑距离分别由 `4.40 → 0.93`、`5.40 → 1.30`，`degraded=0, FP=0`。
> - **实机已验证范围**：**CachyOS + Hyprland 0.57.2 + PipeWire + `Qwen3-ASR 0.6B INT8` + `Qwen3-4B-Instruct-2507` (Vulkan `llama-server`)**——已打通真机录音、动态声波、Hyprland 原生 `send_shortcut` 单次 `Ctrl+v` 快投、双窗焦点隔离、草稿条键盘操作、6 页设置窗截图验收、一键记词与热加载、SNI 托盘注册、Waybar JSON 输出及 Portal 只读探测。
> - **尚未实机验证范围**：**GNOME / Sway / Niri / KDE 等其他桌面环境**、Portal `GlobalShortcuts` 绑定弹窗触发、`systemd-logind` 真实锁屏/休眠与真实 MPRIS 播放器联动、真实物理 USB 麦热插拔切换、本机可选 `gtk4-layer-shell` feature（已由 GitHub Actions CI 编译校验）、真实联网模型下载链路及会议模式等远期项。

---

## 状态标签

| 标签 | 含义 |
| --- | --- |
| **已实测** | 已在 CachyOS + Hyprland 0.57.2 + PipeWire 实机链路验证（其他桌面未验证） |
| **已实现** | 代码与离线测试已通过，待更多实机或特定桌面环境验证 |
| **v0.2+** | 候选增强项 |
| **暂缓** | 存在明确工程复杂度或收益待验证，现阶段不做 |
| **红线（不做）** | 违背产品定位、安全原则或极简架构边界，明确排除 |

---

## 1. 触发、录音与会话控制

| 功能 | 当前状态 | 启用条件 | 失败或降级 | 验收依据 |
| --- | --- | --- | --- | --- |
| WM 快捷键薄 CLI（`start` / `stop` / `toggle` / `cancel`） | 已实测 | 配置 WM 快捷键调用薄 CLI；`start` / `stop` 幂等 | IPC 未就绪或常驻进程未运行返回明确非零退出码（`3`）；处理中重复触发不排队；收起态待取草稿按 `toggle` 直接展开不覆盖 | 对应 PRD R02；退出码可脚本化判断 |
| 可脚本化状态查询（`status [--json]`，不含正文） | 已实测 | 常驻进程运行中 | 进程未运行返回 `EXIT_DAEMON_OFFLINE (3)` | 输出仅含阶段与计数信息，绝不含转写正文或窗口标题 |
| 独立取消快捷键与胶囊取消按钮 | 已实测 | 听写或整理阶段可用 | 立即中止采集、作废当前会话，迟到结果一律丢弃；不吞全局 `Esc` | 对应 PRD R02，取消后 0 次迟到输出或误写剪贴板 |
| 系统默认麦克风采集（`pw-record --raw` / `parecord`） | 已实测 | PipeWire / `pipewire-pulse` 可用 | 设备不可用、断开或权限异常时明确提示并释放流，绝不投递错误信息 | 对应 PRD R03，空闲/处理/待取/退出均无常驻采音流 |
| 静音与空录识别（不断句） | 已实测 | 自动生效（低灵敏度 USB 麦适配阈值） | 纯静音明确提示「未检测到人声」，不写入剪贴板、不弹出空草稿 | 对应 PRD R03，1.5s 句中停顿不断句 |
| 可选录音上限 | 已实现 | 默认不限时，可选 30、60、120 秒 | 到达上限自动关麦提示（含 `Status`/`Show` 统一走 `tick()` 副作用与 `Preparing` 5s 超时保护），结果统一落入待取草稿，绝不盲目快投 | 对应 PRD R04（离线回归单测已覆盖） |
| 待取草稿期间阻止覆盖新录音 | 已实现 | 当前内存中已有未处理待取草稿 | 再次触发录音返回 `EXIT_BLOCKED (4)` 并提示先处理/丢弃；`toggle` 收起态自动展开草稿条 | 对应 PRD §4 待取生命周期 |
| 锁屏 / 注销 / 明确敏感场景强制清空 | 已实现 | 自动接入 `systemd-logind`（纯 Rust `zbus`，先订后查监听 `Lock`/`Unlock`/`LockedHint`/`PrepareForSleep`）；启动时无法连接或定位会话则降级 `Unavailable`，仅允许手动取稿并定期重试 | 触发信号立即关麦、清空草稿与 clipboard watcher、不自动恢复 MPRIS；初查失败、监听退出或重连中进入 fail-closed `Unknown` 态拒绝录音，避免漏防 | 对应 PRD R01（含 `Unknown` 态与迟到记词阻断回归测试；真实桌面锁屏/休眠待实测） |
| `systemd --user` 开机自动启动与 `.desktop` 启动器 | 已实现 | 设置页开关或手动安装 `packaging/systemd/*.example`、`packaging/desktop/miaotype.desktop` | 无 `systemctl` 时开关置灰禁用；关闭自启仅 `disable`，不杀掉当前会话 | 单元模板单测通过；待注销重登实机验证 |
| XDG `GlobalShortcuts` Portal | 已实测（只读探测）；绑定弹窗待验 | 显式开启 `global_shortcuts_portal_enabled` 且桌面支持 v1+ | 仅走切换模式（toggle，不依赖不可靠释放事件），不支持或拒绝时静默降级；`doctor` 只读探测 `version` | CachyOS + Hyprland 只读探测已验证；绑定弹窗待实测 |
| 指定麦克风设备选择与热插拔恢复 | 已实现 | 配置 `audio_input_device` / `audio_fallback_to_default`（设置页异步枚举，过滤 `.monitor`，`LC_ALL=C`） | 缺失时按开关自动回退默认麦并轻提示，或严格报错 `DeviceUnavailable` | 解析与回退/报错单测及集成测试全绿；真实 USB 热插拔待实测 |
| 录音时自动暂停媒体（MPRIS） | 已实现 | 显式开启 `mpris_pause_enabled` 且存在 `Playing` 播放器 | 无 D-Bus/播放器时静默跳过；停录后异步复核 unique owner 与 `Paused` 才恢复；锁屏不恢复 | 离线集成测试覆盖开关/停录/取消/锁屏；真实播放器待实测 |

---

## 2. 语音识别、风格引擎与文字质量管线

| 功能 | 当前状态 | 启用条件 | 失败或降级 | 验收依据 |
| --- | --- | --- | --- | --- |
| 本地离线 ASR（`Qwen3-ASR 0.6B INT8`，动态加载 `sherpa-onnx 2.x`） | 已实测 | 只读指向已有本地模型目录与 2.x 动态库（含 ABI 版本护栏）；首次下载后自动写回 `model_dir` 并后台热加载 | 未配置/加载中/缺文件/加载失败均在录音前阻断（不开麦）并按真实引擎状态提示；首次下载完成后无需重启即可听写 | 对应 PRD R03 & §6；已实测真机麦克风并新增首次下载热加载端到端回归测试 |
| Layer 1 个人术语表、显式别名与保守清理 | 已实测 | 本地 TOML 词表（无 LLM 亦可用） | 最长匹配优先、单次扫描防级联；保护 URL/路径/标识符/版本号；保守清理独立 `呃`/`嗯`/`额` 与显式成对列举（`第一/第二`、`首先/其次`） | 含回归单测；`Layer 3` 无误报 |
| 可选 Layer 2 保守意图整理（`Qwen3-4B-Instruct-2507` / `Qwen3-1.7B`） | 已实测 | 配置本地 `llama-server` 或显式 `allow_remote = true` 远端接口；`polish.enabled` 开关可暂停而不丢端点 | 默认离线不出机；远端端点仅发送当前句命中的术语而不泄露完整词表；剥离 `<think>...</think>`（未闭合降级回 Layer 1）、意外围栏与整句外引号；超时/断网/空输出回退 Layer 1 | 已在本地 `Qwen3-4B-Instruct-2507` 实测，远端脱敏有单测覆盖 |
| 表达风格五档精简 × 三种语气与自然语义排版 | 已实现 | 设置页滑块或 TOML `[style]` 配置（`verbatim` / `light`（旧默认）/ `natural` / `concise` / `structured` × `casual` / `balanced` / `formal`） | `semantic_formatting = true` 按整段语义自然分段与为未加引号的直接引述加引号；`false` 仅做基础标点/空格/错词修正（`structured` 亦遵守）；已有引号内文字（如 `他说：“嗯，先别动。”`）、强调词、不确定词与未决选择始终保留，禁止全局机械删除口癖；草稿条实时区分「已整理 / 整理未变 / 基础词表 / 超时 / 不可用 / 输出无效 / 偏离原意」与原文，且风险/投递提示与锁屏隐藏优先 | 15 档 Prompt/预览与 P0.2 全状态回归单测通过；真实 Qwen3-4B 五档盲评待测 |
| 有序片段风险提示器（Layer 3） | 已实现 | 整理时自动运行 | 捕获数值与单位绑定（含 `3.5 秒` ↔ `3.5 毫秒`）、重复次数、否定/约束/未决词（豁免`不过`）、路径/版本与实体-数值互换；命中禁止快投 | `miaotype-eval` 合成样本集 `TP=8 TN=7 FP=0 FN=0` |
| 随时找回本次原文 | 已实测 | 每次产生结果后 60s 内 | 整理版与原文并存，`Tab` 一键切换，`Dispatched` 后可通过 `miaotype show` 找回 | 离线与实机验证通过 |
| 改词记忆与可信自动学习（草稿条编辑 / `+ 记词` / `miaotype glossary` / `miaotype learning`） | 已实现 | 自动学习独立写入 `learning.json`（与手动 `config.toml` 严格分离）；管理入口见 `miaotype learning list/pause/resume/revoke/ignore/clear` | 草稿编辑与直贴观察统一采用阈值 2（同一次编辑内相同规范化词对只计 1 次），自动规则记录来源（`draft_edit`/`clipboard_watch`/`atspi_watch`/`legacy_unknown`）、状态（`candidate`/`active`/`conflict`/`ignored`）、计数与 Unix 最近时间（旧记录显示“未知”）；冲突自动冻结且手动配置永远优先；支持暂停/恢复（暂停即停止新观察并清理现有 watch，手动记词仍可用）、单条撤销、永久忽略与清空自动数据（均不触碰手动词条与手动口癖）；通过 `learning_gen` 与 IO 锁防旧快照覆盖新修改，写盘失败不误报；保留 P0.1 保守白名单与禁自动存整句示例 | 单测、runtime 回归与 CLI 隔离集成测试通过；待实机桌面复核 |
| 直出后 30 秒改词观察（剪贴板与可选 AT-SPI2） | 已实现 | 开启 `clipboard_learn_enabled` 或显式开启 `atspi_inplace_learn_enabled` | 仅在 `Idle` 且 30s 窗口内只读检测（AT-SPI2 跳过密码框与终端，到期/锁屏/新录音立即停止）；与草稿编辑共用同一套防冲突与术语保护规则，累计 2 次无歧义修正自动晋升。**禁止自动保存整句风格示例**（`style.examples` 仅保留手动收藏），仅保留预设口癖计数与安全数值统计 | 离线回归测试覆盖共存、冲突、落盘与重启；待更多应用实测 |

---

## 3. 悬浮胶囊、草稿条、设置窗口与划词指令

| 功能 | 当前状态 | 启用条件 | 失败或降级 | 验收依据 |
| --- | --- | --- | --- | --- |
| 无焦点状态胶囊（录音 / 整理中 / 已发出粘贴 / 待取 / 记词提示） | 已实测 | GTK4 双独立窗口（`MiaoType Capsule` 永不抢焦点）；可选 `layer-shell` feature | 本机无 `gtk4-layer-shell` 时自动降级为无边框浮窗；录音态 20 FPS 对数声波条与呼吸红点原地更新；`Dispatched` 4s 自动收起 | CachyOS + Hyprland 0.57.2 实机验收通过 |
| 方案 B 自适应底部停靠草稿条（`MiaoType Draft`） | 已实测 | `auto_expand_draft` 自动展开或 `miaotype show`（焦点切换或目标不确定时默认保持待取胶囊隐藏正文） | 短句紧凑单行，多行/风险态向上堆叠并原地刷新提示、错误与风险抽屉，布局切换保留光标与选区；显式 `DraftCapabilities` 区分可复制/粘贴/追说/撤销权限，`quick_paste_enabled = false` 时 `Enter` 转为安全复制且绝不先隐藏再拒绝 | 离线与实机验证通过（含焦点切换防泄密与光标夹紧单测） |
| 草稿条复制语义与 60s TTL 编辑暂停 | 已实测 | 草稿条聚焦 | 有选区 `Ctrl+C` 仅复制选区不清草稿；整条复制成功才清草稿、失败保留；编辑中暂停 TTL，锁屏仍立即清空 | 离线单测与实机验证通过 |
| 6 页原生 GTK4「喵言设置」窗口（`miaotype settings`） | 已实测（视觉与单测） | 常驻进程在线或 `miaotyped --demo-ui settings*` | 关闭只隐藏不退出守护进程；所有外部命令与探测移出 GTK 主线程并带超时与代际防过期；总览页优先展示真实模型/麦克风/快捷键状态、5 秒有界试音、错误恢复入口，明确标示「估算」节省时间与「配置」离线状态并补齐 7 天柱图纵轴刻度；快捷键页区分推荐键位（WM 外部管理）与 Portal 实态 | 纯逻辑、异步代际/超时单测全绿；6 页截图见 [日常使用手册](usage.md) |
| 草稿条追说修改与撤销（`Alt+R` / `Alt+Z`） | 已实现 | 存在待取草稿、未锁屏且**本地回环**整理模型就绪 | 不可用时按钮置灰并提示原因；点击录音胶囊的 ✓ 结束录音；修订后重新运行 Layer 3 语义风险评估并保留 `original_text`，支持 `Alt+Z` 一键撤销最近一次追说；取消无损还原，锁屏严格清零 | Prompt 单测与追说/风险重评/撤销/取消/锁屏集成测试全绿；待真机本地模型实测 |
| 独立快捷键划词语音指令（`miaotype command`） | 已实现 | 开启 `selection_command_enabled` 且**本地回环**整理模型就绪（远端端点双重校验阻断） | 只读 `PRIMARY` 选区（绝不写 `PRIMARY`），结果一律以草稿条展开（`Tab` 对照原选区，`Enter` 单次延时替换），绝不盲目覆盖 | 离线集成测试通过（含远端阻断与会话校验）；待各应用选区实测 |
| 可选本地离线快问（`offline_quick_ask_enabled`） | 已实现 | 无选区时按 `miaotype command` 且**本地回环**整理模型就绪 | 回答默认主打 `^C` 复制（避免误粘长回答），遇实时联网问题明确说明当前为离线模式 | 离线集成测试通过 |
| 原生 SNI 系统托盘与 Waybar JSON 状态流 | 已实测（CachyOS + Hyprland） | 托盘仅在正常守护进程模式注册；Waybar 调用 `miaotype status --waybar --watch` | 内置 32×32 ARGB32 兜底图标；无托盘环境静默降级；管道关闭（`BrokenPipe`）优雅退出；零正文/标题泄漏 | 托盘图标/文案与 Waybar 全状态映射单测全绿，实机注册与 JSON 输出已验证 |

---

## 4. 投递、剪贴板保护与隐私边界

| 功能 | 当前状态 | 启用条件 | 失败或降级 | 验收依据 |
| --- | --- | --- | --- | --- |
| 通用基线：内存暂存 + 显式复制 | 已实测 | 所有桌面环境默认可用 | 终端、切窗、风险态或未开快投时统一走此路径 | 对应 PRD R05–R07 |
| 投递前能力探测与明确状态回报（`Dispatched` / `Confirmed` / `NotSent` / `Unknown`） | 已实测 | 每次投递强制执行 | `Dispatched` 与 `Unknown` 均禁止自动重试或静默切换后端 | 对应 PRD R09 |
| 快速粘贴执行路径（Hyprland 原生 `send_shortcut` / `wtype`） | 已实测（仅 Hyprland 0.57.2） | 用户显式开启 `quick_paste_enabled = true` | 优先 `hyprctl eval 'hl.dispatch(hl.dsp.send_shortcut({ mods = "CTRL", key = "v" }))'`（小写 `"v"`），非 Hyprland 回退 `wtype`；绝不发回车；GNOME/Sway/KDE 尚未实机验证 | 实机已打通直出聊天框与草稿条 `粘贴 ↵`（隐藏后 90ms 复检） |
| 剪贴板 MIME 分类、处理中复制与纯文本恢复 | 已实现 | 开启快速粘贴时生效 | 严格遵守 PRD R07：图片/文件/音视频以及 `text/plain` + `text/html` / IDE / Chromium 自定义多格式富文本剪贴板均视为 `NonText`，自动快投绝不覆盖；同时通过隐私安全指纹（FNV-1a 哈希，不存正文）检测录音/处理期间的新复制或读取失败，发生变更即降级待取；仅原为纯文本且粘贴后未变更时尽力恢复（Wayland 下无所有权回执；用户显式主动粘贴仍可用但不做降级恢复） | 多格式保护、处理中复制、读取失败与显式粘贴回归单测全绿 |
| 终端与 IDE 内嵌终端默认手动降级 | 已实现 | 识别为终端窗口、IDE 内嵌终端标记或无法可靠区分时 | 仅瞬时检查窗口标题中的内嵌终端标记且绝不保存或打印标题；命中或目标不确定时统一落入待取胶囊（隐藏正文），0 次自动粘贴或回车 | 对应 PRD R06；含内嵌终端与未知类回归单测 |
| 隐私与零落盘边界 | 已实现 | 默认生效 | 默认不保存录音、正文与窗口标题；本地统计仅存 `YYYY-MM-DD` 聚合字数/次数/时长；`Debug`/日志/IPC 脱敏 | 单测校验无正文、无 API key、无窗口标题泄漏 |

---

## 5. 诊断、配置、模型管理与评测工具

| 功能 | 当前状态 | 启用条件 | 失败或降级 | 验收依据 |
| --- | --- | --- | --- | --- |
| TOML 配置与原子保存（`~/.config/miaotype/config.toml`） | 已实测 | `deny_unknown_fields` 严格校验 | 解析错误给出行列与字段定位并脱敏 `api_key`；`save_config_to_toml_file` 与 `upsert_glossary_in_toml_file` 二次校验后同目录临时文件原子写盘并设 `0600` 权限 | `config.example.toml` 防漂移与 `0600` 权限单测通过 |
| 环境自检（`miaotype doctor` & 设置页内联自检） | 已实测 | 用户主动运行 | 明确区分 `READY` / `UNCONFIGURED` / `UNAVAILABLE` / `UNTESTED`；默认**不开麦、不联网** | 已实机运行校验 |
| 内置模型库与断点续传下载器（`miaotype models` & 设置页卡片） | 已实现 | 网络可访问 GitHub / HuggingFace 或 `hf-mirror.com` | 支持 `.part` HTTP Range `206` 续传、主备自动回退、SHA-256 校验（篡改自动删除 `.part`）、GGUF 原子落盘与 ASR `.tar.bz2` 解压校验 | 本地 `TcpListener` 200/206/SHA-256 单测通过；真实外网下载待实测 |
| 仓内评测工具（`miaotype-eval`） | 已实现 | 仓内开发/验证期使用（非稳定公开 CLI） | 支持 `rules` / `candidate` / `openai` / `wav-pipeline` 四种模式，输出编辑距离、无需修改率、风险混淆矩阵与 P50/P95 延迟 | 单测与样本回归通过 |

---

## 6. 明确界定：「暂缓」与「红线（不做）」

### 6.1 暂缓项
- Meeting Mode（长录音/说话人分离/字幕导出）、Zero-Daemon oneshot 模式、任意外部 `stdin→stdout` 脚本管道、十余种 ASR 引擎大矩阵、显式开启的本地历史记录。

Windows 和 macOS 不再作为官方主动维护目标（在这两个平台上微信输入法等方案体验更好）；本项目专注于 Linux 的深度优化，同时保留通用运行时与平台适配边界，详见[桌面架构设计](desktop-design-zh.md)与[任务与验收](desktop-goals-zh.md)。

### 6.2 产品红线（明确不做）
- **语音自动发送回车 / 自动提交**（发送权永远归用户）。
- **普通听写模式下自动执行口述命令或自行回答口述问题**（划词指令与离线快问严格隔离在独立的 `miaotype command` 快捷键轨道，且结果默认不自动覆盖）。
- **Fcitx5 / IBus / Rime 输入法插件与插件 SDK**（保持彻底独立）。
- **跨应用模拟 `Ctrl+Z` 撤销**或**在投递状态未知时自动重试 / 静默切换后端**。
- **默认云端上传、默认遥测、默认持久化正文或录音、后台常驻监听**。
