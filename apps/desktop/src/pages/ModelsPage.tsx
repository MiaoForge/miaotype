import { useEffect, useState } from "react";
import { Divider, PageCard, StatusDot, ToggleSwitch } from "../components/Controls";
import { settingsApi } from "../lib/api";
import { formatBytesHuman } from "../lib/format";
import type {
  ModelDownloadProgressPayload,
  SettingsDto,
  SettingsOverviewDto,
} from "../types/settings";

interface ModelsPageProps {
  settings: SettingsDto;
  overview: SettingsOverviewDto;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => Promise<void> | void;
  onRefreshOverview: () => Promise<void>;
}

export function ModelsPage({
  settings,
  overview,
  onUpdate,
  onRefreshOverview,
}: ModelsPageProps) {
  const [mirrorFirst, setMirrorFirst] = useState(false);
  const [downloadingId, setDownloadingId] = useState<string | null>(null);
  const [progress, setProgress] = useState<Record<string, ModelDownloadProgressPayload>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void settingsApi.listenDownloadProgress((payload) => {
      setProgress((prev) => ({ ...prev, [payload.id]: payload }));
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, []);

  const handleDownload = async (id: string) => {
    if (downloadingId) return;
    setDownloadingId(id);
    setErrors((prev) => {
      const next = { ...prev };
      delete next[id];
      return next;
    });
    try {
      const res = await settingsApi.startModelDownload(id, mirrorFirst);
      const needsAsrDir =
        overview.asr.state !== "ready" && overview.asr.state !== "files_present";
      if (res.auto_configured_asr && needsAsrDir) {
        await onUpdate((prev) => ({ ...prev, model_dir: res.installed_path }));
      }
      await onRefreshOverview();
    } catch (err) {
      setErrors((prev) => ({
        ...prev,
        [id]: err instanceof Error ? err.message : String(err),
      }));
    } finally {
      setDownloadingId(null);
    }
  };

  return (
    <div className="page">
      <h1 className="page-title">本地模型</h1>

      <PageCard>
        <span className="card-title">本地引擎</span>

        <div className="card-row">
          <div className="card-row-left">
            <StatusDot state={overview.asr.state === "ready" ? "ok" : "warn"} />
            <span className="card-title">语音识别</span>
          </div>
          <span className="muted ellipsis">{overview.asr.detail}</span>
        </div>

        <Divider />

        <div className="card-row">
          <div className="card-row-left">
            <StatusDot
              state={settings.polish.configured && settings.polish.enabled ? "ok" : "muted"}
            />
            <span className="card-title">轻度整理</span>
          </div>
          <div className="card-row-right">
            <span className="muted ellipsis">
              {settings.polish.configured
                ? `${settings.polish.model} · ${settings.polish.is_remote ? "远程服务" : "本机服务"}`
                : "未配置（纯离线规则模式）"}
            </span>
            <ToggleSwitch
              label="轻度整理"
              disabled={!settings.polish.configured}
              checked={settings.polish.configured && settings.polish.enabled}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  polish: { ...prev.polish, enabled: checked },
                }))
              }
            />
          </div>
        </div>

        {settings.polish.configured && (settings.polish.has_api_key || settings.polish.has_api_key_env) ? (
          <span className="subtle">
            凭据仅保留在本地配置文件中，不会传入设置界面（已保护现有密钥字段）。
          </span>
        ) : null}
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="card-title">模型库</span>
          <label className="muted" style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <input
              type="checkbox"
              checked={mirrorFirst}
              onChange={(e) => setMirrorFirst(e.target.checked)}
            />
            <span>优先镜像</span>
          </label>
        </div>

        {overview.models.map((model, idx) => {
          const p = progress[model.id];
          const pct =
            p && p.total_bytes > 0
              ? Math.min(100, Math.round((p.downloaded_bytes / p.total_bytes) * 100))
              : 0;
          const isBusy = downloadingId === model.id;
          return (
            <div key={model.id} style={{ display: "flex", flexDirection: "column", gap: 6 }}>
              {idx > 0 ? <Divider /> : null}
              <div className="card-row">
                <div style={{ display: "flex", flexDirection: "column", gap: 2, minWidth: 0 }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                    <span className="card-title">{model.display_name}</span>
                    <span className="badge badge-muted">{model.size_human}</span>
                    {model.has_sha256 ? (
                      <span className="badge badge-muted">SHA-256</span>
                    ) : null}
                  </div>
                  <span className="subtle">{model.description}</span>
                </div>
                {model.installed ? (
                  <span className="badge badge-green">✓ 已安装</span>
                ) : (
                  <button
                    type="button"
                    className="btn btn-accent"
                    disabled={Boolean(downloadingId)}
                    onClick={() => void handleDownload(model.id)}
                  >
                    {isBusy ? "下载中…" : "下载"}
                  </button>
                )}
              </div>
              {isBusy && p ? (
                <>
                  <div className="progress">
                    <div className="progress-fill" style={{ width: `${pct}%` }} />
                  </div>
                  <span className="subtle">
                    {p.stage} · {pct}% ({formatBytesHuman(p.downloaded_bytes)} /{" "}
                    {formatBytesHuman(p.total_bytes)})
                  </span>
                </>
              ) : null}
              {errors[model.id] ? (
                <span className="error-text">下载失败：{errors[model.id]}</span>
              ) : null}
            </div>
          );
        })}
      </PageCard>
    </div>
  );
}
