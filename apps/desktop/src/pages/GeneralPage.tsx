import { useEffect, useState } from "react";
import { Divider, PageCard, SegGroup, StatusDot, SwitchRow, ToggleSwitch } from "../components/Controls";
import { settingsApi } from "../lib/api";
import { capabilityStatusLabel, formatBytesHuman } from "../lib/format";
import { displaySafePath } from "../lib/platform";
import type {
  AudioDeviceDto,
  PlatformCapabilityReportDto,
  SettingsDto,
  SettingsOverviewDto,
  UpdateCheckDto,
  UpdateProgressPayload,
} from "../types/settings";

interface GeneralPageProps {
  settings: SettingsDto;
  overview: SettingsOverviewDto;
  updateInfo: UpdateCheckDto | null;
  updateChecking: boolean;
  updateInstalling: boolean;
  updateProgress: UpdateProgressPayload | null;
  updateResultMsg: string | null;
  updateError: string | null;
  onCheckUpdates: () => Promise<void>;
  onInstallUpdate: () => Promise<void>;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
  onRefreshOverview: () => Promise<void>;
}

export function GeneralPage({
  settings,
  overview,
  updateInfo,
  updateChecking,
  updateInstalling,
  updateProgress,
  updateResultMsg,
  updateError,
  onCheckUpdates,
  onInstallUpdate,
  onUpdate,
  onRefreshOverview,
}: GeneralPageProps) {
  const [devices, setDevices] = useState<AudioDeviceDto[]>([]);
  const [devicesError, setDevicesError] = useState<string | null>(null);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const [autostartError, setAutostartError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [diagOpen, setDiagOpen] = useState(false);
  const [diagBusy, setDiagBusy] = useState(false);
  const [diagReport, setDiagReport] = useState<PlatformCapabilityReportDto | null>(null);

  useEffect(() => {
    let active = true;
    void settingsApi.listAudioDevices().then((res) => {
      if (!active) return;
      setDevices(res.devices);
      setDevicesError(res.error);
    });
    return () => {
      active = false;
    };
  }, []);

  const configuredDeviceOffline =
    Boolean(settings.audio_input_device) &&
    !devices.some((d) => d.id === settings.audio_input_device);

  const handleAutostart = async (next: boolean) => {
    setAutostartBusy(true);
    setAutostartError(null);
    try {
      await settingsApi.setAutostart(next);
      await onRefreshOverview();
    } catch (err) {
      setAutostartError(err instanceof Error ? err.message : String(err));
    } finally {
      setAutostartBusy(false);
    }
  };

  const handleOpenConfigDir = async () => {
    setActionError(null);
    try {
      await settingsApi.openConfigDir();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleOpenUrl = async (url: string) => {
    setActionError(null);
    try {
      await settingsApi.openExternalUrl(url);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDiagnostics = async () => {
    if (diagOpen) {
      setDiagOpen(false);
      return;
    }
    setDiagOpen(true);
    setDiagBusy(true);
    try {
      const report = await settingsApi.runDiagnostics();
      setDiagReport(report);
    } finally {
      setDiagBusy(false);
    }
  };

  const safeConfigDir = displaySafePath(settings.config_dir);

  return (
    <div className="page general-page">
      <h1 className="page-title" data-tauri-drag-region>通用</h1>

      <PageCard>
        <span className="section-label">系统</span>

        <div className="card-row" title="登录桌面后自动常驻">
          <div className="stack-xs">
            <span className="card-title">开机自动启动</span>
            <span className="subtle">{overview.autostart.detail}</span>
          </div>
          <ToggleSwitch
            label="开机自动启动"
            disabled={!overview.autostart.available || autostartBusy}
            checked={overview.autostart.enabled}
            onChange={(next) => void handleAutostart(next)}
          />
        </div>
        {autostartError ? <span className="error-text">{autostartError}</span> : null}

        <Divider />

        <div className="card-row">
          <label className="card-title" htmlFor="mic-device-select">
            输入麦克风
          </label>
          <select
            id="mic-device-select"
            className="select"
            value={settings.audio_input_device ?? ""}
            onChange={(e) => {
              const val = e.target.value.trim();
              onUpdate((prev) => ({
                ...prev,
                audio_input_device: val ? val : null,
              }));
            }}
          >
            <option value="">系统默认</option>
            {configuredDeviceOffline && settings.audio_input_device ? (
              <option value={settings.audio_input_device}>
                {settings.audio_input_device}（离线 / 未连接）
              </option>
            ) : null}
            {devices.map((dev) => (
              <option key={dev.id} value={dev.id}>
                {dev.description}
              </option>
            ))}
          </select>
        </div>
        {configuredDeviceOffline ? (
          <span className="subtle" style={{ color: "var(--amber)" }}>
            当前选择的设备离线或未连接；录音时将按下方回退策略处理。
          </span>
        ) : null}
        {devicesError ? <span className="error-text">{devicesError}</span> : null}

        <Divider />

        <SwitchRow
          title="指定设备不可用时回退默认"
          checked={settings.audio_fallback_to_default}
          onChange={(checked) =>
            onUpdate((prev) => ({ ...prev, audio_fallback_to_default: checked }))
          }
        />

        <Divider />

        <SwitchRow
          title="录音时暂停媒体"
          tooltip="录音期间暂停播放中的媒体，结束后自动恢复"
          checked={settings.features.mpris_pause_enabled}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              features: { ...prev.features, mpris_pause_enabled: checked },
            }))
          }
        />

        <Divider />

        <div className="card-row">
          <span className="card-title">录音时长上限</span>
          <SegGroup<number>
            ariaLabel="录音时长上限"
            value={settings.recording_max_secs}
            onChange={(val) =>
              onUpdate((prev) => ({ ...prev, recording_max_secs: val }))
            }
            options={[
              { value: 0, label: "不限时" },
              { value: 30, label: "30s" },
              { value: 60, label: "60s" },
              { value: 120, label: "120s" },
            ]}
          />
        </div>

        <Divider />

        <div className="card-row">
          <span className="card-title">草稿保留时长</span>
          <SegGroup<number>
            ariaLabel="草稿保留时长"
            value={settings.draft_ttl_secs}
            onChange={(val) =>
              onUpdate((prev) => ({ ...prev, draft_ttl_secs: val }))
            }
            options={[
              { value: 30, label: "30s" },
              { value: 60, label: "60s" },
              { value: 120, label: "120s" },
            ]}
          />
        </div>

        <Divider />

        <div className="card-row">
          <span className="card-title" title={safeConfigDir}>配置目录</span>
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => void handleOpenConfigDir()}
          >
            打开目录
          </button>
        </div>
        {settings.unknown_keys_preserved ? (
          <span className="subtle">
            已检测到未知或扩展字段，保存时会原样保留。
          </span>
        ) : null}
      </PageCard>

      <PageCard>
        <span className="section-label">版本与更新</span>
        <div className="card-row">
          <div className="card-row-left">
            <span className="card-title">当前版本</span>
            <span className="badge badge-muted">v{overview.version}</span>
            {updateInfo ? <span className="subtle">{updateInfo.message}</span> : null}
          </div>
          <div className="card-row-right">
            {updateInfo?.status === "update_available" && updateInfo.can_self_update ? (
              <button
                type="button"
                className="btn btn-accent"
                disabled={updateInstalling}
                onClick={() => void onInstallUpdate()}
              >
                {updateInstalling ? "更新中…" : "立即下载并更新"}
              </button>
            ) : null}
            {updateInfo?.release_url ? (
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => void handleOpenUrl(updateInfo.release_url!)}
              >
                发布页
              </button>
            ) : null}
            <button
              type="button"
              className="btn btn-secondary"
              disabled={updateChecking || updateInstalling}
              onClick={() => void onCheckUpdates()}
            >
              {updateChecking ? "检查中…" : "检查更新"}
            </button>
          </div>
        </div>
        {updateInstalling && updateProgress ? (
          <>
            <div className="progress">
              <div
                className="progress-fill"
                style={{
                  width: `${
                    updateProgress.total_bytes > 0
                      ? Math.min(
                          100,
                          Math.round(
                            (updateProgress.downloaded_bytes / updateProgress.total_bytes) * 100,
                          ),
                        )
                      : 15
                  }%`,
                }}
              />
            </div>
            <span className="subtle">
              {updateProgress.stage}
              {updateProgress.total_bytes > 0
                ? ` · ${Math.min(100, Math.round((updateProgress.downloaded_bytes / updateProgress.total_bytes) * 100))}% (${formatBytesHuman(updateProgress.downloaded_bytes)} / ${formatBytesHuman(updateProgress.total_bytes)})`
                : ""}
            </span>
          </>
        ) : null}
        {updateResultMsg ? <span className="muted">{updateResultMsg}</span> : null}
        {updateError ? <span className="error-text">更新失败：{updateError}</span> : null}
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="card-title">诊断与关于</span>
          <div className="card-row-right">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void handleOpenUrl(overview.repo_url)}
            >
              GitHub
            </button>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void handleDiagnostics()}
            >
              {diagOpen ? "收起自检" : "诊断自检"}
            </button>
          </div>
        </div>

        {actionError ? <span className="error-text">{actionError}</span> : null}

        {diagOpen ? (
          diagBusy || !diagReport ? (
            <span className="muted">正在执行只读自检…</span>
          ) : (
            <div className="cap-list">
              {diagReport.capabilities.map((cap) => {
                const dotState =
                  cap.status === "available"
                    ? "ok"
                    : cap.status === "unauthorized"
                      ? "err"
                      : cap.status === "unsupported"
                        ? "muted"
                        : "warn";
                const badgeClass =
                  cap.status === "available"
                    ? "badge-green"
                    : cap.status === "unauthorized"
                      ? "badge-rose"
                      : cap.status === "unsupported"
                        ? "badge-muted"
                        : "badge-amber";
                return (
                  <div key={cap.id} className="cap-row">
                    <div className="cap-top">
                      <StatusDot state={dotState} />
                      <span className="card-title">{cap.label}</span>
                      <span className={`badge ${badgeClass}`}>
                        {capabilityStatusLabel(cap.status)}
                      </span>
                      <span className="badge badge-muted">
                        {cap.verified ? "已验证" : "未实测"}
                      </span>
                    </div>
                    <span className="subtle">{cap.reason}</span>
                    {cap.recovery_hint ? (
                      <span className="subtle">恢复：{cap.recovery_hint}</span>
                    ) : null}
                  </div>
                );
              })}
              <span className="subtle">
                平台：{diagReport.platform} · auto_paste_safe=
                {String(diagReport.auto_paste_safe)} · mic_opened=
                {String(diagReport.mic_opened)} · clipboard_touched=
                {String(diagReport.clipboard_touched)}
              </span>
            </div>
          )
        ) : null}
      </PageCard>
    </div>
  );
}
