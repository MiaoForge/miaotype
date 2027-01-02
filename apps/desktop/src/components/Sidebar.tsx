import type { SettingsPageId } from "../types/settings";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isTauriRuntime } from "../lib/api";
import { BrandMark, CloseIcon, NavIcon } from "./Icons";

interface SidebarProps {
  activePage: SettingsPageId;
  onSelect: (page: SettingsPageId) => void;
  version: string;
  isFullyOffline: boolean;
  asrState: string;
  daemonOnline: boolean;
  hasUpdate?: boolean;
}

const NAV_ITEMS: { id: SettingsPageId; label: string }[] = [
  { id: "overview", label: "总览" },
  { id: "style", label: "表达风格" },
  { id: "shortcuts", label: "快捷键与指令" },
  { id: "glossary", label: "个人词表" },
  { id: "learning", label: "学习中心" },
  { id: "models", label: "本地模型" },
  { id: "general", label: "通用" },
];

export function resolveSidebarStatus(
  isFullyOffline: boolean,
  asrState: string,
): { tone: "ok" | "warn"; label: string } {
  if (!isFullyOffline) {
    return { tone: "warn", label: "已启用远端整理" };
  }
  if (asrState === "ready") {
    return { tone: "ok", label: "本地离线就绪" };
  }
  if (asrState === "files_present") {
    return { tone: "warn", label: "模型未确认加载" };
  }
  if (asrState === "missing_files") {
    return { tone: "warn", label: "模型文件缺失" };
  }
  return { tone: "warn", label: "未配置语音模型" };
}

export function Sidebar({
  activePage,
  onSelect,
  version,
  isFullyOffline,
  asrState,
  daemonOnline,
  hasUpdate = false,
}: SidebarProps) {
  const pill = resolveSidebarStatus(isFullyOffline, asrState);
  return (
    <aside className="sidebar" data-tauri-drag-region>
      <div className="brand" data-tauri-drag-region>
        <BrandMark size={26} />
        <div className="brand-copy">
          <div className="brand-title">MiaoType 喵言</div>
          <div className="brand-sub">v{version}</div>
        </div>
        <SettingsClose />
      </div>

      <nav className="nav-list" aria-label="设置导航">
        {NAV_ITEMS.map((item) => (
          <button
            key={item.id}
            type="button"
            className={`nav-btn ${activePage === item.id ? "active" : ""}`}
            aria-current={activePage === item.id ? "page" : undefined}
            onClick={() => onSelect(item.id)}
          >
            <span className="nav-icon" aria-hidden="true">
              <NavIcon id={item.id} size={17} />
            </span>
            <span>{item.label}</span>
            {item.id === "general" && hasUpdate ? (
              <span
                className="badge badge-muted"
                style={{
                  marginLeft: "auto",
                  background: "var(--accent-soft)",
                  color: "var(--accent-text)",
                  borderColor: "rgba(167, 139, 250, 0.4)",
                  fontSize: 11,
                  padding: "1px 6px",
                }}
              >
                新版本
              </span>
            ) : null}
          </button>
        ))}
      </nav>

      <div className="sidebar-footer">
        <div
          className={`status-pill ${pill.tone === "warn" ? "warn" : ""}`}
          title={daemonOnline ? "本地守护进程在线" : "本地守护进程未连接"}
        >
          <span className={`dot ${pill.tone === "ok" ? "dot-ok" : "dot-warn"}`} />
          <span className="ellipsis">{pill.label}</span>
        </div>
      </div>
    </aside>
  );
}

export function SettingsClose() {
  if (!isTauriRuntime()) return null;
  return (
    <button type="button" className="settings-close" title="关闭设置" aria-label="关闭设置"
      onClick={() => void getCurrentWindow().close()}>
      <CloseIcon size={16} />
    </button>
  );
}
