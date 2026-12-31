import { Divider, PageCard, SwitchRow, ToggleSwitch } from "../components/Controls";
import type { SettingsDto, SettingsOverviewDto } from "../types/settings";

interface ShortcutsPageProps {
  settings: SettingsDto;
  overview: SettingsOverviewDto;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

export function ShortcutsPage({ settings, overview, onUpdate }: ShortcutsPageProps) {
  const portalHint =
    overview.portal.state === "disabled" && settings.features.global_shortcuts_portal_enabled
      ? "Portal 状态：已配置开启，重启 miaotyped 后生效"
      : overview.portal.state === "available" && !settings.features.global_shortcuts_portal_enabled
        ? "Portal 状态：当前已连接，重启 miaotyped 后关闭"
        : `Portal 状态：${overview.portal.label}`;

  return (
    <div className="page">
      <h1 className="page-title">快捷键与指令</h1>

      <div className="grid-2">
        <PageCard className="card-dictation">
          <div className="card-head">
            <span className="card-title">纯听写模式</span>
            <span className="badge badge-muted">推荐 · WM 外部管理</span>
          </div>
          <div>
            <span className="keycap">右 Alt</span>
          </div>
          <span className="subtle">命令：miaotype toggle（单击开始 / 再次停止）</span>
        </PageCard>

        <PageCard className="card-command">
          <div className="card-head">
            <span className="card-title">划词语音指令</span>
            <ToggleSwitch
              label="划词语音指令"
              checked={settings.features.selection_command_enabled}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  features: { ...prev.features, selection_command_enabled: checked },
                }))
              }
            />
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <span className="keycap">右 Alt</span>
            <span className="muted">+</span>
            <span className="keycap">Space</span>
          </div>
          <span className="subtle">推荐键位 · WM 绑定 miaotype command</span>
        </PageCard>
      </div>

      <PageCard>
        <span className="card-title">投递行为</span>
        <SwitchRow
          title="自动粘贴到输入框"
          description="遇到语义风险、图片剪贴板或锁屏状态不明时保留草稿"
          checked={settings.quick_paste_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({ ...prev, quick_paste_enabled: checked }))
          }
        />
        <Divider />
        <SwitchRow
          title="浏览器与编辑器窗口直贴"
          description="含 T3 Code。仅核对窗口与标题，无法识别同窗换框"
          checked={settings.window_level_paste}
          disabled={!settings.quick_paste_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({ ...prev, window_level_paste: checked }))
          }
        />
        <Divider />
        <SwitchRow
          title="待取时自动展开草稿条"
          description="若中途切窗、目标不确定或锁屏状态异常，将保持待取胶囊隐藏正文"
          checked={settings.auto_expand_draft}
          onChange={(checked) =>
            onUpdate((prev) => ({ ...prev, auto_expand_draft: checked }))
          }
        />
        <Divider />
        <SwitchRow
          title="复制改词提示记词"
          tooltip="直出后 10 秒内仅在检测到主动复制纯文本修正句时提示记入本地词表"
          checked={settings.features.clipboard_learn_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              features: { ...prev.features, clipboard_learn_enabled: checked },
            }))
          }
        />
      </PageCard>

      <PageCard>
        <SwitchRow
          title="本地离线快问"
          tooltip="仅在启用本地回环整理模型且确认选区为空时生效"
          checked={settings.features.offline_quick_ask_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              features: { ...prev.features, offline_quick_ask_enabled: checked },
            }))
          }
        />
        <Divider />
        <SwitchRow
          title="Portal 全局快捷键"
          tooltip="通过 XDG GlobalShortcuts Portal 绑定切换快捷键（修改后重启生效）"
          checked={settings.features.global_shortcuts_portal_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              features: { ...prev.features, global_shortcuts_portal_enabled: checked },
            }))
          }
        />
        <span className="subtle">{portalHint}</span>
      </PageCard>
    </div>
  );
}
