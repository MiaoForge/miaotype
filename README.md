<p align="center">
  <img src="assets/icons/miaotype.svg" width="84" alt="MiaoType icon" />
</p>

<h1 align="center">MiaoType 喵言</h1>

<p align="center">
  独立于输入法框架的中文开发者 AI 语音草稿工具：<strong>少改字、不改意图、诚实可控地投递</strong>。
</p>

<p align="center">
  <img src="docs/assets/miaotype-design-spec-preview.png" alt="MiaoType visual design specification" />
</p>

---

## 核心功能概览

- **零 IME 耦合，全本地离线听写**：不编写 Fcitx5 / IBus / Rime 插件，不干扰系统原有输入法；基于 `sherpa-onnx 2.x` 动态运行库与 `Qwen3-ASR 0.6B INT8` 本地离线识别中英混排语音，编译零外部库强依赖。
- **可选本地小模型保守整理**：支持对接单个本地（推荐 `Qwen3-4B-Instruct-2507` / `Qwen3-1.7B` via `llama-server`）或显式授权远端的 OpenAI 兼容 `/v1/chat/completions` 接口；默认纯离线不出机，关闭整理时保留原端点配置，超时/异常/空输出自动保留 Layer 1 原文。
- **表达风格双维度 + 自然语义排版**：
  - `语言精炼度`（`原汁原味` / `轻度顺句` / `干练精简`）× `语气严谨度`（`活泼口语` / `平和适中` / `正式严谨`），9 档组合均内置安全红线与 0ms 离线预览；
  - `semantic_formatting` 开启时按整段语义自然分段、对直接引述/报错补中文引号，Layer 1 支持显式成对列举排版（`第一/第二`、`首先/其次`）与纯犹豫叹词保守清理；
  - **有序片段风险提示器（Layer 3）**：比对数值与单位绑定（含 `3.5 秒` ↔ `3.5 毫秒`）、重复次数、否定/约束/未决词、路径/版本及实体-数值顺序（可捕获 `staging 15 秒，prod 50 秒` 互换）；命中风险禁止自动快投，落入待取并展示原文对照。
- **极简动态胶囊 + Scheme B 自适应草稿条 + 主动记词**：
  - 无焦点悬浮胶囊：精简录音态（呼吸红点 + 20 FPS 对数声波条 + 计时 + `×`）、`整理中` Spinner、已发出粘贴绿胶囊（4s 自动收起，60s 内仍可找回原文）、待取胶囊（按配置折叠隐藏正文或 `auto_expand_draft` 直接展开）；
  - Scheme B 自适应底部草稿条：短句紧凑单行，多行向上自适应增高并在约 5 行后内部滚动；窗口级键盘优先操作（`Enter` 隐藏后延时单次粘贴、`Shift+Enter` 换行、`Tab` 切原文/整理版、`Ctrl+C` 有选区仅复制选区不清草稿、`Esc` 丢弃）；风险态上方滑出琥珀色原文对照抽屉；
  - **草稿条改词一键记词（`+ 记词`）**与**直出后 10 秒主动复制改词提示**：自动扩展 ASCII 词边界（如 `Typelise → Typeless`），原子写入 `config.toml` 并零重启热生效。
- **4 页原生 GTK4「喵言设置」窗口（`miaotype settings`）**：
  - **总览**：今日听写、累计节省时间（45 字/分估算）、本地离线比例、最近 7 天柱状图与快捷跳转（仅存聚合数字，绝不保存原文）；
  - **表达风格**：双维度滑块 + 0ms 实时效果预览 + 自然分段/引述开关 + 只读安全风险守护徽章；
  - **快捷键与指令**：`纯听写模式` / `划词语音指令` 双模式卡、自动粘贴、待取自动展开、10 秒复制改词学习、本地离线快问与 **开机自动启动**（`systemd --user`）开关；
  - **模型与词表**：本地引擎状态与整理开关、**内置模型库（按需断点续传下载 + 优先镜像 + SHA-256 校验）**、速添错词修正、术语胶囊增删与只读诊断自检。
- **独立快捷键模式（`miaotype command`）**：
  - **划词语音指令**（如 `右 Alt + Space`）：只读 `PRIMARY` 选区（绝不写入 `PRIMARY`），结果一律以草稿条展开呈现、绝不盲目覆盖原选区；
  - **本地离线快问**（可选开关）：无选区时直接口述提问，回答主打复制避免误粘。
- **隐私与剪贴板诚实边界**：
  - 默认零落盘保存录音、转写正文或窗口标题，日志/`Debug`/IPC 响应均脱敏；状态机 `SensitiveOrLock` 清空逻辑与 `SIGINT`/`SIGTERM` 退出清零已实现（**桌面锁屏事件监听如 `systemd-logind` / Wayland 锁屏协议待 v0.2 接入**）；
  - 绝不污染 `PRIMARY`，绝不自动发送回车，绝不在 `Dispatched`/`Unknown` 状态下重试或静默切换注入后端；
  - 仅把真正的图片/音视频/文件剪贴板视为非纯文本，兼容 Chrome / VS Code / Electron 附带 `text/html` 的纯文本剪贴板，并通过内容与 MIME 比对尽力避免覆盖新复制内容（Wayland 下无所有权回执）；
  - 终端窗口（如 Kitty）、切窗或风险提示一律保守落入待取草稿。

---

## 当前状态与验证范围

| 维度 | 当前状态 |
| --- | --- |
| 离线自动化测试 | **`cargo test --workspace` 全绿（118 tests：117 passed，1 `#[ignore]` 实机 WAV 测试），`clippy -D warnings` 零警告，`fmt --check` 通过** |
| 实机已验证环境 | **CachyOS + Hyprland 0.57.2 + PipeWire + `Qwen3-ASR 0.6B INT8` + `Qwen3-4B-Instruct-2507` (Vulkan `llama-server`)**：覆盖真实麦克风录音、Hyprland 原生 `send_shortcut` 单次 `Ctrl+v` 快投、双窗焦点隔离、动态波形、草稿条键盘操作与一键记词热加载 |
| 尚未实机验证范围 | **其他桌面环境（GNOME / Sway / KDE 等）**、XDG `GlobalShortcuts` Portal、可选 `gtk4-layer-shell` feature 编译与运行、跨应用远端联网模型下载链路 |

---

## 快速上手

### 1. 构建

```bash
cargo build --workspace --release
```

> 若系统已安装 `gtk4-layer-shell`，可额外启用可选 feature：`cargo build -p miaotype-app --features layer-shell`。

### 2. 配置、模型与环境自检

```bash
mkdir -p ~/.config/miaotype
cp config.example.toml ~/.config/miaotype/config.toml

# 查看内置模型清单（支持 --mirror 优先镜像与断点续传）
./target/release/miaotype models list
./target/release/miaotype models download qwen3-asr-0.6b-int8
./target/release/miaotype models download qwen3-4b-instruct-2507-q4_k_m --mirror
# 轻量笔记本可选：qwen3-1.7b-q4_k_m

# 只读环境自检（默认不开麦、不联网）
./target/release/miaotype doctor
```

`miaotype doctor` 明确区分 `READY` / `UNCONFIGURED` / `UNAVAILABLE` / `UNTESTED`。

### 3. 预览界面（无需模型与麦克风）

```bash
./target/release/miaotyped --demo-ui settings
# 其他模式：recording | processing | dispatched | pending | draft-normal | draft-multiline | draft-risk
```

### 4. `systemd --user` 自启与桌面入口安装

仓库提供了无私有路径的通用模板（使用 `%h` 占位符）：

```bash
# 安装桌面启动器（出现在应用菜单中，点击打开「喵言设置」）
mkdir -p ~/.local/share/applications
cp packaging/desktop/miaotype.desktop ~/.local/share/applications/

# 可选：安装 systemd --user 服务（按需编辑 ExecStart / 模型路径）
mkdir -p ~/.config/systemd/user
cp packaging/systemd/miaotyped.service.example ~/.config/systemd/user/miaotyped.service
cp packaging/systemd/miaotype-llm.service.example ~/.config/systemd/user/miaotype-llm.service
systemctl --user daemon-reload
systemctl --user enable --now miaotyped.service
```

也可直接在 `miaotype settings` → **快捷键与指令** 中切换「开机自动启动」。

### 5. Hyprland 双键绑定与窗口规则示例

可在 Hyprland 配置中按需添加（不会覆写你的现有配置）：

```ini
# 独立窗口焦点隔离：胶囊不抢焦点，草稿条自动接管键盘
windowrule = no_initial_focus on, match:initial_title ^(MiaoType Capsule)$
windowrule = float on, match:initial_title ^(MiaoType (Capsule|Draft|Settings))$

# 极简双键：右 Alt 普通听写，右 Alt + Space 划词指令 / 离线快问
bind = , Alt_R, exec, miaotype toggle
bind = ALT, Space, exec, miaotype command
bind = SUPER, F8, exec, miaotype settings
```

### 6. CLI 命令总览

- 控制命令：`start` / `stop` / `toggle` / `command [--socket <path>]` / `cancel` / `status [--json]` / `show` / `paste` / `discard`
- 设置与维护：`settings [--socket <path>]` / `glossary <add <term>|alias <from> <to>|list>` / `models <list|download <id> [--mirror]>` / `doctor [--config <path>] [--json]`
- 退出码：`0` 成功、`2` 参数错误、`3` daemon 离线、`4` 当前状态阻断（忙碌/待取已存在/未满足粘贴条件）。

---

## Stage 0 评测工具（`miaotype-eval`）

仅用于仓内量化验证文字质量与延迟，不作为稳定公开 CLI：

```bash
# 1. 纯规则模式（Layer 1）
cargo run -p miaotype-eval -- --mode rules

# 2. 预填候选对照模式（验证 Layer 3 风险提示命中与误拦）
cargo run -p miaotype-eval -- --mode candidate

# 3. 本地 WAV 端到端评测（需在 TOML 中配置 model_dir 与可选 [polish]）
cargo run -p miaotype-eval -- --mode wav-pipeline --config /path/to/config.toml --input /path/to/cases.jsonl
```

输出仅包含用例 ID、分类、字符级 Levenshtein 编辑距离、无需修改率、风险提示混淆矩阵与延迟统计（平均 ASR / 平均整理 / P50 / P95），绝不打印转写正文或密钥。

---

## 文档导航

- [产品需求文档（PRD）](docs/prd-zh.md)
- [技术架构设计](docs/design-zh.md)
- [功能支持清单](docs/features-zh.md)
- [开发与安全协作规范](AGENTS.md)
- [示例配置](config.example.toml)

## 许可证

Dual-licensed under `MIT OR Apache-2.0`.
