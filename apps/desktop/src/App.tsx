import { useCallback, useEffect, useRef, useState } from "react";
import { Sidebar, SettingsClose } from "./components/Sidebar";
import { settingsApi } from "./lib/api";
import { toSettingsPatch } from "./lib/format";
import {
  createLearningSeqGate,
  runSequencedLearningAction,
  runSequencedLearningRefresh,
} from "./lib/learning";
import { resolveClientPlatform } from "./lib/platform";
import { createSerialSaveQueue, type SerialSaveQueue } from "./lib/saveQueue";
import { GeneralPage } from "./pages/GeneralPage";
import { GlossaryPage } from "./pages/GlossaryPage";
import { LearningPage } from "./pages/LearningPage";
import { ModelsPage } from "./pages/ModelsPage";
import { OverviewPage } from "./pages/OverviewPage";
import { ShortcutsPage } from "./pages/ShortcutsPage";
import { StylePage } from "./pages/StylePage";
import type {
  LearningActionResultDto,
  LearningCenterDto,
  ModelDownloadProgressPayload,
  ReloadStatus,
  SettingsDto,
  SettingsOverviewDto,
  SettingsPageId,
  UpdateCheckDto,
  UpdateProgressPayload,
  UsageStatsDto,
} from "./types/settings";

interface ToastState {
  tone: "ok" | "warn" | "err";
  text: string;
}

function initialPageFromQuery(): SettingsPageId {
  if (typeof window === "undefined") return "overview";
  const p = new URLSearchParams(window.location.search).get("page");
  if (
    p === "overview" ||
    p === "style" ||
    p === "shortcuts" ||
    p === "glossary" ||
    p === "learning" ||
    p === "models" ||
    p === "general"
  ) {
    return p;
  }
  return "overview";
}

export function App() {
  const [activePage, setActivePage] = useState<SettingsPageId>(initialPageFromQuery);
  const [settings, setSettings] = useState<SettingsDto | null>(null);
  const [stats, setStats] = useState<UsageStatsDto | null>(null);
  const [overview, setOverview] = useState<SettingsOverviewDto | null>(null);
  const [learningCenter, setLearningCenter] = useState<LearningCenterDto | null>(null);
  const [learningLoading, setLearningLoading] = useState(false);
  const [learningBusy, setLearningBusy] = useState(false);
  const [learningError, setLearningError] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [toast, setToast] = useState<ToastState | null>(null);
  const [mirrorFirst, setMirrorFirst] = useState(false);
  const [downloadingId, setDownloadingId] = useState<string | null>(null);
  const [downloadProgress, setDownloadProgress] = useState<
    Record<string, ModelDownloadProgressPayload>
  >({});
  const [downloadErrors, setDownloadErrors] = useState<Record<string, string>>({});
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckDto | null>(null);
  const [updateChecking, setUpdateChecking] = useState(false);
  const [updateInstalling, setUpdateInstalling] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<UpdateProgressPayload | null>(null);
  const [updateResultMsg, setUpdateResultMsg] = useState<string | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const saveQueueRef = useRef<SerialSaveQueue | null>(null);
  const learningSeqGateRef = useRef(createLearningSeqGate());
  const mainScrollRef = useRef<HTMLDivElement | null>(null);
  const overviewRef = useRef<SettingsOverviewDto | null>(null);
  overviewRef.current = overview;

  // Reset shared scroll container strictly when switching pages;
  // in-page updates preserve the user's current scroll position.
  useEffect(() => {
    if (mainScrollRef.current) {
      mainScrollRef.current.scrollTop = 0;
    }
  }, [activePage]);

  const showToast = useCallback((tone: ToastState["tone"], text: string) => {
    setToast({ tone, text });
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 2600);
  }, []);

  const refreshOverview = useCallback(async () => {
    try {
      const [cfg, next] = await Promise.all([
        settingsApi.getSettings(),
        settingsApi.getOverview(),
      ]);
      saveQueueRef.current = createSerialSaveQueue(cfg, (candidate, glossaryOnly, base) =>
        settingsApi.saveSettings(toSettingsPatch(candidate), glossaryOnly, toSettingsPatch(base)),
      );
      setSettings(cfg);
      setOverview(next);
    } catch (err) {
      showToast("err", err instanceof Error ? err.message : String(err));
    }
  }, [showToast]);

  // Keep model download & app update progress listeners mounted across page switches.
  useEffect(() => {
    let unlistenModel: (() => void) | undefined;
    let unlistenUpdate: (() => void) | undefined;
    let active = true;
    void settingsApi
      .listenDownloadProgress((payload) => {
        if (!active) return;
        setDownloadProgress((prev) => ({ ...prev, [payload.id]: payload }));
      })
      .then((fn) => {
        if (active) {
          unlistenModel = fn;
        } else {
          fn();
        }
      });
    void settingsApi
      .listenUpdateProgress((payload) => {
        if (!active) return;
        setUpdateProgress(payload);
      })
      .then((fn) => {
        if (active) {
          unlistenUpdate = fn;
        } else {
          fn();
        }
      });
    // Silently check for updates in the background on settings open (never shows error toast).
    void settingsApi
      .checkForUpdates()
      .then((info) => {
        if (active && info.status === "update_available") {
          setUpdateInfo(info);
        }
      })
      .catch(() => {});
    return () => {
      active = false;
      unlistenModel?.();
      unlistenUpdate?.();
    };
  }, []);

  useEffect(() => {
    let active = true;
    void Promise.all([
      settingsApi.getSettings(),
      settingsApi.getUsageStats(),
      settingsApi.getOverview(),
    ])
      .then(([cfg, st, ov]) => {
        if (!active) return;
        saveQueueRef.current = createSerialSaveQueue(cfg, (candidate, glossaryOnly, base) =>
          settingsApi.saveSettings(toSettingsPatch(candidate), glossaryOnly, toSettingsPatch(base)),
        );
        setSettings(cfg);
        setStats(st);
        setOverview(ov);
      })
      .catch((err) => {
        if (!active) return;
        setLoadError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      active = false;
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  const commitSettings = useCallback(
    (mutator: (prev: SettingsDto) => SettingsDto, glossaryOnly = false): Promise<void> => {
      const queue = saveQueueRef.current;
      if (!queue) return Promise.resolve();

      // Side effects stay strictly outside React state updaters (StrictMode-safe).
      return new Promise<void>((resolve) => {
        const optimistic = queue.enqueue(mutator, glossaryOnly, {
          onApplied: ({ result, pendingCount }) => {
            setSettings(pendingCount === 0 ? result.settings : queue.currentOptimistic());
            if (pendingCount === 0) {
              const tone: ToastState["tone"] =
                result.reload_status === "reloaded"
                  ? "ok"
                  : result.reload_status === "daemon_offline"
                    ? "warn"
                    : "err";
              const msgByStatus: Record<ReloadStatus, string> = {
                reloaded: "已保存并热加载",
                daemon_offline: result.reload_message ?? "已保存（守护进程离线）",
                reload_failed: result.reload_message ?? "已保存，但热加载失败",
              };
              showToast(tone, msgByStatus[result.reload_status]);
            }
            resolve();
          },
          onError: (err, rolledBack) => {
            setSettings(rolledBack);
            showToast("err", `保存失败：${err instanceof Error ? err.message : String(err)}`);
            resolve();
          },
        });
        setSettings(optimistic);
      });
    },
    [showToast],
  );

  const refreshLearningCenter = useCallback(async () => {
    if (learningSeqGateRef.current.hasPendingAction()) {
      return;
    }
    setLearningLoading(true);
    setLearningError(null);
    await runSequencedLearningRefresh(
      learningSeqGateRef.current,
      () => settingsApi.getLearningCenter(),
      {
        onSuccess: (next) => {
          setLearningCenter(next);
        },
        onError: (err) => {
          setLearningError(err instanceof Error ? err.message : String(err));
        },
        onSettled: () => {
          setLearningLoading(false);
        },
      },
    );
  }, []);

  useEffect(() => {
    if (activePage === "learning") {
      void refreshLearningCenter();
    }
  }, [activePage, refreshLearningCenter]);

  const runLearningAction = useCallback(
    async (action: () => Promise<LearningActionResultDto>) => {
      if (learningBusy) return;
      setLearningBusy(true);
      setLearningLoading(false);
      setLearningError(null);
      await runSequencedLearningAction(learningSeqGateRef.current, action, {
        onSuccess: (res) => {
          setLearningCenter(res.center);
          if (res.settings) {
            const queue = saveQueueRef.current;
            if (!queue || queue.pendingCount() === 0) {
              saveQueueRef.current = createSerialSaveQueue(
                res.settings,
                (candidate, glossaryOnly, base) =>
                  settingsApi.saveSettings(
                    toSettingsPatch(candidate),
                    glossaryOnly,
                    toSettingsPatch(base),
                  ),
              );
              setSettings(res.settings);
            } else {
              const freshGlossary = res.settings.glossary;
              setSettings((prev) =>
                prev ? { ...prev, glossary: freshGlossary } : res.settings,
              );
            }
          }
          const tone: ToastState["tone"] =
            res.reload_status === "reloaded"
              ? "ok"
              : res.reload_status === "daemon_offline"
                ? "warn"
                : "err";
          showToast(tone, res.message);
        },
        onError: (err) => {
          const msg = err instanceof Error ? err.message : String(err);
          setLearningError(msg);
          showToast("err", msg);
        },
        onSettled: () => {
          setLearningBusy(false);
        },
      });
    },
    [learningBusy, showToast],
  );

  const handleStartModelDownload = useCallback(
    async (id: string) => {
      if (downloadingId) return;
      setDownloadingId(id);
      setDownloadErrors((prev) => {
        const next = { ...prev };
        delete next[id];
        return next;
      });
      try {
        const res = await settingsApi.startModelDownload(id, mirrorFirst);
        const curAsrState = overviewRef.current?.asr.state;
        const needsAsrDir = curAsrState !== "ready" && curAsrState !== "files_present";
        if (res.auto_configured_asr && needsAsrDir) {
          await commitSettings((prev) => ({ ...prev, model_dir: res.installed_path }), false);
        }
        await refreshOverview();
        showToast("ok", "下载完成");
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setDownloadErrors((prev) => ({ ...prev, [id]: msg }));
        showToast("err", `下载失败：${msg}`);
      } finally {
        setDownloadingId(null);
      }
    },
    [downloadingId, mirrorFirst, commitSettings, refreshOverview, showToast],
  );

  const handleCheckUpdates = useCallback(async () => {
    if (updateChecking || updateInstalling) return;
    setUpdateChecking(true);
    setUpdateError(null);
    try {
      const info = await settingsApi.checkForUpdates();
      setUpdateInfo(info);
    } catch (err) {
      setUpdateError(err instanceof Error ? err.message : String(err));
    } finally {
      setUpdateChecking(false);
    }
  }, [updateChecking, updateInstalling]);

  const handleInstallUpdate = useCallback(async () => {
    if (updateInstalling) return;
    setUpdateInstalling(true);
    setUpdateError(null);
    setUpdateResultMsg(null);
    setUpdateProgress({ downloaded_bytes: 0, total_bytes: 0, stage: "准备下载更新…" });
    try {
      const res = await settingsApi.installUpdate();
      setUpdateResultMsg(res.message);
      setUpdateInfo((prev) =>
        prev ? { ...prev, status: "up_to_date", can_self_update: false, message: `已更新至 v${res.version}` } : prev,
      );
      showToast("ok", `已更新至 v${res.version}`);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setUpdateError(msg);
      showToast("err", `更新失败：${msg}`);
    } finally {
      setUpdateInstalling(false);
    }
  }, [updateInstalling, showToast]);

  if (loadError || !settings || !stats || !overview) {
    return (
      <div className="app-shell settings-startup" data-tauri-drag-region>
        <SettingsClose />
        {loadError ? (
          <div className="card" role="alert">
            <span className="card-title">无法加载设置</span>
            <span className="error-text">{loadError}</span>
          </div>
        ) : <span className="muted">正在加载设置…</span>}
      </div>
    );
  }

  const platform = resolveClientPlatform(overview.capabilities.platform);

  return (
    <div className="app-shell">
      <Sidebar
        activePage={activePage}
        onSelect={setActivePage}
        version={overview.version}
        isFullyOffline={settings.is_fully_offline}
        asrState={overview.asr.state}
        daemonOnline={overview.daemon.online}
        hasUpdate={updateInfo?.status === "update_available"}
      />

      <main className="main-area">
        <div
          ref={mainScrollRef}
          className={`main-scroll ${activePage === "glossary" ? "main-scroll-locked" : ""}`}
        >
          {activePage === "overview" ? (
            <OverviewPage
              settings={settings}
              stats={stats}
              overview={overview}
              onNavigate={setActivePage}
            />
          ) : null}
          {activePage === "style" ? (
            <StylePage
              settings={settings}
              learning={overview.learning}
              onUpdate={(m) => commitSettings(m, false)}
            />
          ) : null}
          {activePage === "shortcuts" ? (
            <ShortcutsPage
              settings={settings}
              overview={overview}
              platform={platform}
              onUpdate={(m) => commitSettings(m, false)}
            />
          ) : null}
          {activePage === "glossary" ? (
            <GlossaryPage
              settings={settings}
              learning={overview.learning}
              onUpdateGlossary={(m) => commitSettings(m, true)}
            />
          ) : null}
          {activePage === "learning" ? (
            <LearningPage
              settings={settings}
              center={learningCenter}
              loading={learningLoading}
              busy={learningBusy}
              error={learningError}
              onRefresh={() => void refreshLearningCenter()}
              onSetPaused={(paused) =>
                void runLearningAction(() => settingsApi.learningSetPaused(paused))
              }
              onRevoke={(from, to) =>
                void runLearningAction(() => settingsApi.learningRevokeRule(from, to))
              }
              onIgnore={(from, to) =>
                void runLearningAction(() => settingsApi.learningIgnoreRule(from, to))
              }
              onUnignore={(from, to) =>
                void runLearningAction(() => settingsApi.learningUnignoreRule(from, to))
              }
              onAsTerm={(from, to) =>
                void runLearningAction(() => settingsApi.learningAsTerm(from, to))
              }
              onAlwaysReplace={(from, to) =>
                void runLearningAction(() => settingsApi.learningAlwaysReplace(from, to))
              }
              onAdoptFiller={(word, level) =>
                void runLearningAction(() => settingsApi.learningAdoptFiller(word, level))
              }
              onRevokeFiller={(word) =>
                void runLearningAction(() => settingsApi.learningRevokeFiller(word))
              }
              onAdoptLayout={(key) =>
                void runLearningAction(() => settingsApi.learningAdoptLayout(key))
              }
              onRevokeLayout={(key) =>
                void runLearningAction(() => settingsApi.learningRevokeLayout(key))
              }
              onResetAdaptations={() =>
                void runLearningAction(() => settingsApi.learningResetAdaptations())
              }
              onClearAuto={() =>
                void runLearningAction(() => settingsApi.learningClearAuto())
              }
              onUpdateExamples={(m) => commitSettings(m, false)}
            />
          ) : null}
          {activePage === "models" ? (
            <ModelsPage
              settings={settings}
              overview={overview}
              mirrorFirst={mirrorFirst}
              onMirrorFirstChange={setMirrorFirst}
              downloadingId={downloadingId}
              progress={downloadProgress}
              errors={downloadErrors}
              onStartDownload={handleStartModelDownload}
              onUpdate={(m) => commitSettings(m, false)}
              onRefreshOverview={refreshOverview}
            />
          ) : null}
          {activePage === "general" ? (
            <GeneralPage
              settings={settings}
              overview={overview}
              updateInfo={updateInfo}
              updateChecking={updateChecking}
              updateInstalling={updateInstalling}
              updateProgress={updateProgress}
              updateResultMsg={updateResultMsg}
              updateError={updateError}
              onCheckUpdates={handleCheckUpdates}
              onInstallUpdate={handleInstallUpdate}
              onUpdate={(m) => commitSettings(m, false)}
              onRefreshOverview={refreshOverview}
            />
          ) : null}
        </div>
      </main>

      {toast ? (
        <div className={`save-toast ${toast.tone}`} role="status" aria-live="polite">
          {toast.text}
        </div>
      ) : null}
    </div>
  );
}
