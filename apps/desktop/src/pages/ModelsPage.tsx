import { useEffect, useState } from "react";
import { Divider, PageCard, StatusDot, ToggleSwitch } from "../components/Controls";
import { CheckIcon } from "../components/Icons";
import { settingsApi } from "../lib/api";
import { formatBytesHuman } from "../lib/format";
import { shortModelTag } from "../lib/platform";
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
  const [llmBusy, setLlmBusy] = useState(false);
  const [llmError, setLlmError] = useState<string | null>(null);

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

  const handleToggleLocalLlm = async () => {
    if (llmBusy) return;
    setLlmBusy(true);
    setLlmError(null);
    try {
      if (overview.local_llm.active) {
        await settingsApi.stopLocalLlmService();
      } else {
        await settingsApi.startLocalLlmService();
      }
      await onRefreshOverview();
    } catch (err) {
      setLlmError(err instanceof Error ? err.message : String(err));
    } finally {
      setLlmBusy(false);
    }
  };

  return (
    <div className="page">
      <h1 className="page-title" data-tauri-drag-region>本地模型</h1>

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

        <Divider />

        <div className="card-row">
          <div className="card-row-left">
            <StatusDot
              state={
                overview.local_llm.active
                  ? "ok"
                  : overview.local_llm.binary_ready && overview.local_llm.model_ready
                    ? "warn"
                    : "muted"
              }
            />
            <span className="card-title">本地整理服务</span>
          </div>
          <div className="card-row-right">
            <span className="muted ellipsis">{overview.local_llm.detail}</span>
            {overview.local_llm.available ? (
              <button
                type="button"
                className={overview.local_llm.active ? "btn" : "btn btn-accent"}
                disabled={
                  llmBusy ||
                  (!overview.local_llm.active &&
                    (!overview.local_llm.binary_ready || !overview.local_llm.model_ready))
                }
                onClick={() => void handleToggleLocalLlm()}
              >
                {llmBusy
                  ? "处理中…"
                  : overview.local_llm.active
                    ? "停止服务"
                    : "一键启动"}
              </button>
            ) : null}
          </div>
        </div>
        {llmError ? <span className="error-text">{llmError}</span> : null}
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="card-title">推理后端</span>
          <span className="subtle">一键下载运行引擎，无需手动编译或配置</span>
        </div>

        <div className="model-list">
          {overview.models
            .filter((model) => model.kind === "asr_runtime" || model.kind === "llm_runtime")
            .map((model) => {
              const p = progress[model.id];
              const pct =
                p && p.total_bytes > 0
                  ? Math.min(100, Math.round((p.downloaded_bytes / p.total_bytes) * 100))
                  : 0;
              const isBusy = downloadingId === model.id;
              const shortTag = shortModelTag(model.id, model.description);
              return (
                <div key={model.id} className="model-card-row" title={model.description}>
                  <div className="card-row">
                    <div className="model-info">
                      <div className="model-title-line">
                        <span className="card-title">{model.display_name}</span>
                        <span className="badge badge-muted">{model.size_human}</span>
                        {model.has_sha256 ? (
                          <span className="badge badge-muted">SHA-256</span>
                        ) : null}
                      </div>
                      <span className="subtle">{shortTag}</span>
                    </div>
                    {model.installed ? (
                      <span className="badge badge-green">
                        <CheckIcon size={12} />
                        已安装
                      </span>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-accent btn-download"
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
        </div>
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="card-title">模型权重</span>
          <label className="checkbox-row muted">
            <input
              type="checkbox"
              checked={mirrorFirst}
              onChange={(e) => setMirrorFirst(e.target.checked)}
            />
            <span>优先镜像</span>
          </label>
        </div>

        <div className="model-list">
          {overview.models
            .filter((model) => model.kind !== "asr_runtime" && model.kind !== "llm_runtime")
            .map((model) => {
            const p = progress[model.id];
            const pct =
              p && p.total_bytes > 0
                ? Math.min(100, Math.round((p.downloaded_bytes / p.total_bytes) * 100))
                : 0;
            const isBusy = downloadingId === model.id;
            const shortTag = shortModelTag(model.id, model.description);
            return (
              <div key={model.id} className="model-card-row" title={model.description}>
                <div className="card-row">
                  <div className="model-info">
                    <div className="model-title-line">
                      <span className="card-title">{model.display_name}</span>
                      <span className="badge badge-muted">{model.size_human}</span>
                      {model.has_sha256 ? (
                        <span className="badge badge-muted">SHA-256</span>
                      ) : null}
                    </div>
                    <span className="subtle">{shortTag}</span>
                  </div>
                  {model.installed ? (
                    <span className="badge badge-green">
                      <CheckIcon size={12} />
                      已安装
                    </span>
                  ) : (
                    <button
                      type="button"
                      className="btn btn-accent btn-download"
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
        </div>
      </PageCard>
    </div>
  );
}
