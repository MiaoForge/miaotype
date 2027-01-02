# MiaoType 文档索引

欢迎来到 **MiaoType 喵言** 文档中心。

无论你是想快速把 MiaoType 装到桌面上日常使用，还是想深入了解它的状态机、文字处理与安全边界，都可以从这里开始。

---

## 用户指南

面向日常使用与桌面集成，步骤可直接复制执行。

| 文档 | 适合什么时候看 |
| --- | --- |
| [安装与快速上手](getting-started.md) | 第一次安装：准备系统依赖、构建二进制、按需下载模型、运行 `doctor`、配置 `.desktop` 与 `systemd --user` 自启 |
| [日常使用手册](usage.md) | 了解听写胶囊与草稿条快捷键、表达风格双滑块、划词语音指令、可搜索词表与一键记词（附实机界面截图） |
| [配置与快捷键](configuration.md) | 查阅 `~/.config/miaotype/config.toml` 全字段说明、Hyprland Lua 与经典 `.conf` 快捷键/窗口规则、Vulkan/CPU 服务配置 |
| [常见问题与排障](troubleshooting.md) | 排查 `miaotype doctor` 输出、USB 麦音量偏小、终端/剪贴板拦截、本地模型端口/显存问题与回退方案 |

---

## 设计与规划文档

面向贡献者、评审者与想了解产品原则的用户。

| 文档 | 说明 |
| --- | --- |
| [产品需求文档（PRD）](prd-zh.md) | 产品定位、用户预期、核心规则（R01–R09）与目标应用矩阵 |
| [技术架构设计](design-zh.md) | 守护进程编排、三层文字管线、诚实投递状态机与隐私保护设计 |
| [桌面功能需求](desktop-features-zh.md) · [桌面架构设计](desktop-design-zh.md) · [任务与验收](desktop-goals-zh.md) | 专注 Linux 打磨的共享桌面需求、平台适配边界与验收标准（保留通用架构，Windows/macOS 不主动官方维护）。另见 [Linux 共享客户端试用与验收](desktop-linux-zh.md) |
| [功能支持清单](features-zh.md) | 逐项功能实现状态、启用条件、降级行为与实测范围说明 |
| [听写质量与可信学习开发计划](quality-plan-zh.md) | 分批交付、五档整理、术语消歧、学习保护与回归基线 |
| [自适应学习与 Hyprland 优化规划](adaptive-learning-zh.md) | 免 `Ctrl+C` 原处改词学习（AT-SPI2）、含糊多变体纠错、个人风格 Few-Shot 与多 MIME 无损剪贴板规划 |
| [视觉规范总览](assets/miaotype-design-spec.svg) | 图标、悬浮胶囊与草稿条矢量设计稿（预览图：[miaotype-design-spec-preview.png](assets/miaotype-design-spec-preview.png)） |
| [示例配置](../config.example.toml) | 无私有路径的 `config.toml` 模板，受仓内测试持续校验 |
