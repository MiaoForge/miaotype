# 常见问题与排障

本文整理了 MiaoType 使用与部署中最常见的诊断状态、桌面边界和解决方法。

---

## 1. `miaotype doctor` 各状态含义

运行 `miaotype doctor`（或 `miaotype doctor --json`）不会打开麦克风，也不会发起任何网络请求。每项检查的状态严格区分如下：

| 状态 | 含义 | 处理建议 |
| --- | --- | --- |
| `READY` | 本地检测已就绪 | 无需处理 |
| `UNCONFIGURED` | 对应项未在 `config.toml` 中配置（如未设置 `model_dir`、未启用 `[polish]` 或 `quick_paste_enabled = false`） | 按需补充配置；未启用整理时属于正常纯离线模式 |
| `UNAVAILABLE` | 依赖缺失、路径无效、版本不兼容或守护进程未启动 | 按 `DETAIL` 列提示修复（如安装 `wl-clipboard`、确认 `libsherpa-onnx-c-api.so` 为 **2.x ABI**、启动 `miaotyped`） |
| `UNTESTED` | 工具/配置已存在，但因 `doctor` 不开麦、不联网、不发模拟按键，实际通路尚未验证 | 正常现象，在真实会话中试说一句验证 |

---

## 2. USB 麦克风音量偏小或提示「未检测到人声」

- MiaoType 已对低灵敏度 USB 麦克风调整了静音判定与对数声波映射（`-56 dB` 至 `-18 dB`），句中 1.5 秒停顿不会强行断句。
- 若仍频繁提示未检测到人声：
  1. 用 `pw-record` 或系统音量面板确认当前**默认输入设备**正确且未静音，适当拉高输入增益；
  2. 排查 `miaotype doctor` 中的 `audio_tools` 是否为 `READY`（确保已安装 `pw-record` 或 `parecord`）；
  3. 说完后稍停半拍再按结束键，避免尾音被切掉。

---

## 3. 为什么在 Kitty 等终端里不会自动粘贴，而是转成待取草稿？

这是**刻意的安全设计**。终端窗口（包括 `kitty`、`alacritty`、`foot`、`footclient`、`wezterm`、`org.wezfurlong.wezterm`、`ghostty`、`com.mitchellh.ghostty`）里的多行文本或命令一旦误粘贴，风险远高于普通聊天框。

- 默认自动粘贴遇到终端窗口会**保守落入待取草稿**；
- 你可以在草稿条里确认无误后按 `Enter` 主动粘贴，或按 `Ctrl+C` 复制后手动粘贴。

---

## 4. 剪贴板里有图片 / HTML 时会发生什么？

- **包含图片、音视频或文件列表**（`image/*`、`audio/*`、`video/*`、`text/uri-list`、`x-special/gnome-copied-files`）：自动快投会**保护原剪贴板不覆盖**，改为落入待取草稿；但如果你在草稿条里**主动点击 `粘贴 ↵` 或按 `Enter`**，MiaoType 会尊重你的明确操作执行粘贴（且不会用纯文本去误恢复原来的图片）。
- **Chrome / VS Code / Electron 复制的富文本**：只要同时包含 `text/plain*`（即使附带 `text/html` 等 MIME），会被视为可安全处理的纯文本剪贴板，不会误拦自动粘贴；若原剪贴板包含多 MIME 或粘贴期间检测到内容/MIME 变化，MiaoType 会放弃用纯文本覆盖恢复，避免破坏你刚复制的新内容。

---

## 5. `llama-server` 启动失败、端口冲突或显存不足

1. **端口冲突**：默认模板使用 `127.0.0.1:18080`。如果端口被占用，可在 `miaotype-llm.service` 中改用其他端口，并同步修改 `config.toml` 的 `[polish].endpoint`。
2. **显存不足 / 卡顿**：
   - 将 `Qwen3-4B-Instruct-2507` 换为轻量档 `qwen3-1.7b-q4_k_m`（约 1.03 GiB），或在 `llama-server` 中调小 `--n-gpu-layers`；
   - 也可以直接使用 **纯离线规则模式**：在 `miaotype settings` → **本地模型** 关闭文字整理开关（保留配置不丢失），或将 `[polish].enabled = false`。此时仍支持本地 ASR、个人词表、别名纠错、纯叹词清理与成对列举排版。
3. **响应超时**：如果模型在纯 CPU 上推理较慢，可适当提高 `[polish].timeout_ms`（默认 `8000`）。超时不会丢稿，会自动降级保留基础整理原文。
4. **查看服务日志**：
   ```bash
   systemctl --user status miaotype-llm.service miaotyped.service
   journalctl --user -u miaotype-llm.service -n 50 --no-pager
   ```

---

## 6. 划词语音指令提示「仅支持本地回环模型」

出于隐私安全考虑，`miaotype command`（划词语音指令与本地离线快问）**仅允许发往本地回环地址**（如 `127.0.0.1`、`localhost`、`::1`）。如果你的 `[polish].endpoint` 指向远端 API（`allow_remote = true`），普通听写仍可按你授权运行，但划词指令和快问会被明确阻断，防止选中文本意外离开本机。

---

## 7. 草稿条快捷键没反应或胶囊抢焦点

检查桌面窗口规则是否按 [配置与快捷键](configuration.md) 正确匹配了独立窗口标题：
- `MiaoType Capsule` 应为浮窗且 **不抢焦点**（`no_initial_focus`）；
- `MiaoType Draft` 应为浮窗且**允许获焦**，以便窗口级捕获 `Enter / Shift+Enter / Tab / Ctrl+C / Esc`。

---

## 8. 锁屏、取消与异常退出边界

- **取消录音或整理**：点胶囊 `×` 或执行 `miaotype cancel` 会立即终止采音流并作废本次会话，后台迟到的识别/整理结果一律丢弃，绝不补写剪贴板或误粘贴。
- **退出进程**：向 `miaotyped` 发送 `SIGINT` / `SIGTERM` 会立即清理采音流、内存草稿与 socket 文件。
- **桌面自动锁屏监听**：状态机的锁屏清空接口（`SensitiveOrLock`）已通过离线测试，但真实桌面的 `systemd-logind` / Wayland 锁屏事件监听仍待后续版本接入。离开工位前建议手动处理或按 `Esc` 丢弃未完成的敏感草稿。
