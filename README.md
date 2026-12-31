<p align="center">
  <img src="assets/icons/miaotype.svg" width="84" alt="MiaoType icon" />
</p>

<h1 align="center">MiaoType</h1>

<p align="center">
  独立于输入法框架的中文开发者 AI 语音草稿工具：<strong>少改字、不改意图、诚实可控地投递</strong>。
</p>

<p align="center">
  <img src="docs/assets/miaotype-design-spec-preview.png" alt="MiaoType visual design specification" />
</p>

---

## 核心定位

- **零 IME 耦合**：不编写 Fcitx5 / IBus / Rime 插件，不干扰系统原有输入法。
- **三层文字管线（核心价值）**：
  1. **Layer 1（个人词表与基础清理）**：最长匹配优先、单次扫描防级联的显式别名替换；保护 URL、文件路径、`snake_case`/`camelCase`/`PascalCase`、纯数字与版本号；不做正则语义改口。
  2. **Layer 2（保守意图整理，可选）**：通过单个本地或显式授权远端的 OpenAI 兼容接口去口癖、合并明确改口；默认纯离线不出机，绝不扩写、回答问题或替用户拍板未决分支；超时/异常自动保留 Layer 1 原文。
  3. **Layer 3（有序片段风险提示器）**：比对数值与单位绑定（含 `3.5 秒` ↔ `3.5 毫秒`）、重复次数、否定/约束/未决词、路径/版本及实体-数值顺序（可捕获 `staging 15 秒，prod 50 秒` 互换）；命中风险禁止自动快投，落入待取并展示原文对照。
- **双轨诚实交互**：
  - **无焦点悬浮胶囊**：`录音中` / `处理中 · 可取消` / `已发出粘贴 · 查看草稿` / `草稿就绪 · 展开 / 丢弃 (60s)`（待取胶囊严格隐藏正文）。
  - **方案 B 自适应底部停靠草稿条**：1–2 行紧凑横向条，多行向上自适应增高并在约 5 行后内部滚动；可光标编辑（编辑期间暂停 60s TTL，锁屏仍立即清空），风险态上方滑出琥珀色原文对照抽屉；`Ctrl+C` 有选区时仅复制选区不清草稿，`Tab` 随时切回原文，`Esc` 丢弃。
- **隐私与剪贴板边界**：
  - 默认零落盘保存录音、转写正文或窗口标题，日志/`Debug`/IPC 响应均脱敏。
  - 绝不碰 `PRIMARY` 选择区，绝不自动发送回车，绝不在 `Dispatched`/`Unknown` 状态下重试或静默切换注入后端。
  - 非纯文本剪贴板、终端窗口（如 Kitty）、切窗或风险提示一律保守落入待取草稿。

---

## 当前状态（诚实说明）

| 模块 | 当前状态 |
| --- | --- |
| `miaotype-core`（配置、三层管线、状态机） | 离线单测与回归测试已通过 |
| `miaotype-audio` / `miaotype-delivery` / `miaotype-ipc` / `miaotype-cli` | 离线测试与本机 `doctor` 探测已通过 |
| `miaotype-asr`（动态加载 `sherpa-onnx` 2.x + Qwen3-ASR 0.6B INT8） | 本机已通过真实测试 WAV 端到端推理验证（非硬编码路径，按需配置） |
| `miaotype-app`（`miaotyped` + 内嵌 GTK4 胶囊与草稿条） | 默认降级浮窗编译与 headless 集成测试已通过；可选 `layer-shell` feature 待安装 `gtk4-layer-shell` 的环境验证 |
| 真实麦克风录音与 Hyprland 跨应用投递矩阵 | **Stage 0 实机验收进行中**（尚不能宣称已完成系统级无感快投） |

---

## 快速上手

### 1. 构建

```bash
cargo build --workspace
```

> 若系统已安装 `gtk4-layer-shell`，可额外启用可选 feature：`cargo build -p miaotype-app --features layer-shell`。

### 2. 配置与环境自检

```bash
mkdir -p ~/.config/miaotype
cp config.example.toml ~/.config/miaotype/config.toml
# 编辑 config.toml，填入你的本地 Qwen3-ASR 模型目录与 libsherpa-onnx-c-api.so 路径
./target/debug/miaotype doctor
```

`miaotype doctor` **默认不开麦、不联网**，会明确区分 `READY` / `UNCONFIGURED` / `UNAVAILABLE` / `UNTESTED`。

### 3. 预览界面（无需模型与麦克风）

```bash
./target/debug/miaotyped --demo-ui draft-risk
# 可选模式：recording | processing | dispatched | pending | draft-normal | draft-multiline | draft-risk
```

### 4. 启动常驻进程与 Hyprland 快捷键示例

```bash
# 后台启动（支持 --headless 仅跑 IPC 服务）
./target/debug/miaotyped &
```

可在 Hyprland 配置中按需绑定薄 CLI（不会覆写你的现有配置）：

```ini
bind = SUPER, Space, exec, miaotype toggle
bind = SUPER SHIFT, Space, exec, miaotype cancel
bind = SUPER, D, exec, miaotype show
bind = SUPER SHIFT, V, exec, miaotype paste
bind = SUPER SHIFT, X, exec, miaotype discard
```

- 常用命令：`miaotype start` / `stop` / `toggle` / `cancel` / `status [--json]` / `show` / `paste` / `discard` / `doctor [--config <path>] [--json]`。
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

## 许可证

Dual-licensed under `MIT OR Apache-2.0`.
