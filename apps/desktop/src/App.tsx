import { useCallback, useEffect, useRef, useState } from "react";
import { Sidebar, SettingsClose } from "./components/Sidebar";
import { settingsApi } from "./lib/api";
import { toSettingsPatch } from "./lib/format";
import { resolveClientPlatform } from "./lib/platform";
import { createSerialSaveQueue, type SerialSaveQueue } from "./lib/saveQueue";
import { GeneralPage } from "./pages/GeneralPage";
import { GlossaryPage } from "./pages/GlossaryPage";
import { ModelsPage } from "./pages/ModelsPage";
import { OverviewPage } from "./pages/OverviewPage";
import { ShortcutsPage } from "./pages/ShortcutsPage";
import { StylePage } from "./pages/StylePage";
import type {
  ReloadStatus,
  SettingsDto,
  SettingsOverviewDto,
  SettingsPageId,
  UsageStatsDto,
} from "./types/settings";

interface ToastState {
  tone: "ok" | "warn" | "err";
  text: string;
}

export function App() {
  const [activePage, setActivePage] = useState<SettingsPageId>("overview");
  const [settings, setSettings] = useState<SettingsDto | null>(null);
  const [stats, setStats] = useState<UsageStatsDto | null>(null);
  const [overview, setOverview] = useState<SettingsOverviewDto | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [toast, setToast] = useState<ToastState | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const saveQueueRef = useRef<SerialSaveQueue | null>(null);
  const mainScrollRef = useRef<HTMLDivElement | null>(null);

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
      const next = await settingsApi.getOverview();
      setOverview(next);
    } catch (err) {
      showToast("err", err instanceof Error ? err.message : String(err));
    }
  }, [showToast]);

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
            <StylePage settings={settings} onUpdate={(m) => commitSettings(m, false)} />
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
              onUpdateGlossary={(m) => commitSettings(m, true)}
            />
          ) : null}
          {activePage === "models" ? (
            <ModelsPage
              settings={settings}
              overview={overview}
              onUpdate={(m) => commitSettings(m, false)}
              onRefreshOverview={refreshOverview}
            />
          ) : null}
          {activePage === "general" ? (
            <GeneralPage
              settings={settings}
              overview={overview}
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
