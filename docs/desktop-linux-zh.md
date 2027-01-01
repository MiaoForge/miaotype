# Linux 共享桌面客户端试用与验收

[设计](desktop-design-zh.md) · [任务](desktop-goals-zh.md) · [GTK 基准](desktop-baseline-zh.md)

Linux 安装包优先使用共享设置和草稿编辑器。守护进程分别查找 `miaotype-desktop` 和 `miaotype-overlay`，先检查自身所在目录，再检查 `/usr/bin` 和 `/usr/local/bin`，不搜索 `PATH`。找不到时对应界面回退到 GTK。录音、模型、草稿生存期、锁屏清理和投递决策都在同一个 `miaotyped` 进程中。共享界面使用 React 和 Tauri，Linux 上的 WebKitGTK 依赖 GTK 3，现有守护进程使用 GTK 4，两个工具包通过独立进程隔离。

## 构建和回退

在仓库根目录操作。先满足[原有 Linux 构建依赖](getting-started.md)，另需 Node.js、npm、GTK 3 和 WebKitGTK 4.1 开发包。Ubuntu 的具体包名见[桌面 CI](../.github/workflows/desktop.yml)。前端资源随客户端打包，正常使用无需开发服务器。

```sh
cargo build --workspace --locked
(
  cd apps/desktop
  npm ci
  npm test
  npm run build
  cd src-tauri
  cargo test --locked
  cargo clippy --all-targets --locked -- -D warnings
  cargo fmt --check
  cargo build --bins --locked
)
```

先用合成稿预览，不需要启用麦克风。设置和编辑器的环境变量只接受可信程序的绝对路径。编辑器程序可以读到完整草稿。

```sh
client="$PWD/apps/desktop/src-tauri/target/debug"
MIAOTYPE_OVERLAY_BIN="$client/miaotype-overlay" target/debug/miaotyped --demo-ui draft-normal
```

试用真实会话时，确保没有另一个守护进程占用同一套接字。用以下命令启动单个实例，另开终端运行 `target/debug/miaotype settings`。省略变量时自动查找。显式路径优先，若指向不存在的文件（如 `/nonexistent/miaotype-desktop`），对应界面直接回退到 GTK。已保存的配置和词表继续生效。

```sh
MIAOTYPE_DESKTOP_BIN="$client/miaotype-desktop" \
MIAOTYPE_OVERLAY_BIN="$client/miaotype-overlay" \
target/debug/miaotyped
```

- 设置客户端沿用启动实例的配置和套接字，关闭后可重开。保存时按字段合并磁盘更新，同一字段发生冲突时提示用户。接口隐藏密钥、密钥环境变量名和服务地址。异常退出后回到 GTK 设置。
- 草稿通过每个编辑器独有的继承管道传递。只有展开时才启动外部编辑器。启动失败、四秒内未就绪或异常退出时恢复 GTK 可用的最近快照。进程被终止前尚未送达的输入无法恢复。
- 连续更新只保留最新待显示画面。文本改变后丢弃旧稿的投递操作，切换原文后同时拒绝旧视图的输入。若最后一笔修改尚未得到守护进程确认，界面提示稍后重试，避免复制或粘贴旧稿。确认可粘贴后才收起窗口，仍需复查目标。
- 真实会话保留 GTK 胶囊。共享胶囊仅供合成演示。Sway 的普通窗口会抢焦，可用支持 layer-shell 的 GTK 构建，或在 Sway 中配置 `no_focus [title="^MiaoType Capsule$"]`。勿把编辑器加入该规则。未自动改写用户的桌面配置。

使用 `scripts/stage-linux-release.sh --build` 构建 Linux 包目录和归档。四个程序放在同一目录。使用新的输出路径，脚本拒绝覆盖已有的暂存目录、AppDir 和归档。

## 可复测结果

在 Linux x86_64 的隔离 Sway 和 Xvfb、独立 D-Bus 会话、临时配置下测试。共享客户端基准为 `7c176b3`。截图只含合成内容。

| 检查 | 实际结果 |
| --- | --- |
| 共享设置 | 六页均可打开。连续保存三次后重开，最终选择和外部新增的词条均保留，守护进程未重启。测试禁用麦克风 |
| 录音到编辑 | 模拟采集进程送入合成音频，本地模型识别，打开外部编辑器。连续输入 480 个 ASCII 字符，逐字比对最后一次编辑命令完全一致。Esc 后回到空闲 |
| 窗口外观 | [录音胶囊](assets/shared-capsule.png)与[短稿](assets/shared-draft.png)在隔离 Sway 下显示，[长稿](assets/shared-long-draft.png)在 Xvfb 中分行显示，操作区独立。隐藏后窗口不可见 |
| Sway 窗口焦点 | 普通浮窗存在抢焦。GTK layer-shell 和单独使用上述 Sway 规则的普通 GTK 构建分别保住了录音、处理、待取、已发出四种状态的合成编辑窗焦点。草稿可以获得焦点 |
| 加载时延 | 在同一台 Ryzen 9 9950X 上用调试构建的 `--demo-ui draft-normal` 各启动 20 次，Xvfb 下从启动到发现可见草稿窗，GTK 的 P50/P95 为 92/96 ms，共享客户端为 177/229 ms。每次查询窗口后间隔 4 ms，按最近秩取值。包含子进程启动，不测像素呈现或模型推理 |
| 配置和模型 | 离线回归覆盖字段冲突、内联表、未知键、敏感字段、断点续传和校验失败。未从界面下载完整模型 |

[冒烟脚本](../scripts/smoke-desktop.py)通过窗口 PID 核对显示、隐藏及管道关闭后的退出。加上 `--check-settings` 可验证设置窗口尺寸。需 Xvfb、xauth、xdotool、xprop 和 dbus-run-session。不要在日常桌面上直接运行。

```sh
WEBKIT_DISABLE_DMABUF_RENDERER=1 dbus-run-session -- xvfb-run -a -s "-screen 0 1280x900x24" \
  python3 scripts/smoke-desktop.py --confirm-isolated-display --check-settings
```

修改 Rust 数据结构或 GTK 样式后，在已有前端构建的基础上，从 `apps/desktop/src-tauri` 执行 `MIAOTYPE_GENERATE_BINDINGS=1 cargo test --locked desktop_` 更新[类型](../apps/desktop/src/types/generated.ts)和[样式变量](../apps/desktop/src/theme.css)。普通测试校验生成结果，随后重建前端和客户端。

尚需实机验收的项目包括真实麦克风与设备切换、系统锁屏、中文输入法、不同缩放与多屏、按应用核对焦点恢复及实际写入。模拟按键、进程成功退出和剪贴板读取均无法确认目标应用已写入。`miaotype-runtime` 的多平台契约测试已配置到 CI 以保持架构通用性；Windows 和 macOS 原生宿主不再作为官方主动开发目标，仅保留扩展边界供社区按需适配。
