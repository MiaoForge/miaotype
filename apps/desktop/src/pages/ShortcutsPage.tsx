import { ShortcutEditor } from "../components/ShortcutEditor";
import { isTauriRuntime } from "../lib/api";
import { Divider, PageCard, SwitchRow } from "../components/Controls";
import {
  globalShortcutsSectionMeta,
  windowLevelPasteCopy,
  type ClientPlatform,
} from "../lib/platform";
import type { SettingsDto, SettingsOverviewDto } from "../types/settings";

interface ShortcutsPageProps {
  settings: SettingsDto;
  overview: SettingsOverviewDto;
  platform: ClientPlatform;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

export function ShortcutsPage({
  settings,
  overview,
  platform,
  onUpdate,
}: ShortcutsPageProps) {
  const windowPaste = windowLevelPasteCopy();
  const globalMeta = globalShortcutsSectionMeta(
    platform,
    settings.features.global_shortcuts_portal_enabled,
    overview.portal,
  );

  return (
    <div className="page">
      <h1 className="page-title" data-tauri-drag-region>快捷键与指令</h1>

      {platform === "linux" && isTauriRuntime() && !settings.features.global_shortcuts_portal_enabled ? (
        <ShortcutEditor enabled={settings.features.selection_command_enabled} />
      ) : (
        <PageCard>
          <span className="card-title">全局快捷键</span>
          <span className="muted">{globalMeta.statusLine}</span>
        </PageCard>
      )}

      <PageCard>
        <SwitchRow
          title="划词语音指令"
          description="选中文字后，用语音指令修改选区"
          checked={settings.features.selection_command_enabled}
          onChange={checked => onUpdate(prev => ({
            ...prev, features: { ...prev.features, selection_command_enabled: checked },
          }))}
        />
        <Divider />
        <SwitchRow
          title="本地离线快问"
          description="无选区时按指令键，由本机整理模型直接简短回答"
          tooltip="仅在启用本地回环整理模型且确认选区为空时生效"
          checked={settings.features.offline_quick_ask_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              features: { ...prev.features, offline_quick_ask_enabled: checked },
            }))
          }
        />
      </PageCard>

      <PageCard>
        <span className="section-label">投递行为</span>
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
          title={windowPaste.title}
          description={windowPaste.description}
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
      </PageCard>

      <PageCard>
        <span className="section-label">自动学习</span>
        <SwitchRow
          title="原处改词自动学习"
          description="粘贴后 30 秒内直接在目标输入框改错词即可学习，无需按 Ctrl+C（自动跳过密码框与终端）"
          tooltip="基于 Linux AT-SPI2 无障碍总线；GTK / Qt / Firefox 原生支持，Chrome / Electron 需开启无障碍树"
          checked={settings.features.atspi_inplace_learn_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              features: { ...prev.features, atspi_inplace_learn_enabled: checked },
            }))
          }
        />
        <Divider />
        <SwitchRow
          title="复制改词自动学习"
          description="粘贴后 30 秒内复制修改后的句子或片段时，自动提取多处错词并高频写入本地词表"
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
        {globalMeta.showToggle ? (
          <SwitchRow
            title={globalMeta.title}
            tooltip={globalMeta.tooltip}
            checked={settings.features.global_shortcuts_portal_enabled}
            onChange={(checked) =>
              onUpdate((prev) => ({
                ...prev,
                features: { ...prev.features, global_shortcuts_portal_enabled: checked },
              }))
            }
          />
        ) : (
          <div className="card-row" title={globalMeta.tooltip}>
            <span className="card-title">{globalMeta.title}</span>
            <span className="badge badge-muted">系统托管</span>
          </div>
        )}
        <span className="subtle">{globalMeta.statusLine}</span>
      </PageCard>
    </div>
  );
}
