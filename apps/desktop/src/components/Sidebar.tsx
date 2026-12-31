import type { SettingsPageId } from "../types/settings";

interface SidebarProps {
  activePage: SettingsPageId;
  onSelect: (page: SettingsPageId) => void;
  version: string;
  isFullyOffline: boolean;
  daemonOnline: boolean;
}

const NAV_ITEMS: { id: SettingsPageId; icon: string; label: string }[] = [
  { id: "overview", icon: "◈", label: "总览" },
  { id: "style", icon: "✦", label: "表达风格" },
  { id: "shortcuts", icon: "⌘", label: "快捷键与指令" },
  { id: "glossary", icon: "◫", label: "个人词表" },
  { id: "models", icon: "◎", label: "本地模型" },
  { id: "general", icon: "⚙", label: "通用" },
];

export function Sidebar({
  activePage,
  onSelect,
  version,
  isFullyOffline,
  daemonOnline,
}: SidebarProps) {
  return (
    <aside className="sidebar">
      <div className="brand">
        <svg
          className="brand-mark"
          viewBox="0 0 24 24"
          fill="none"
          aria-hidden="true"
        >
          <path
            d="M4 18V7.5L8.2 10.5H15.8L20 7.5V18a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2Z"
            stroke="currentColor"
            strokeWidth="1.75"
            strokeLinejoin="round"
          />
          <path
            d="M9 13.5v3M12 11.5v5M15 13.5v3"
            stroke="currentColor"
            strokeWidth="1.75"
            strokeLinecap="round"
          />
        </svg>
        <div>
          <div className="brand-title">MiaoType 喵言</div>
          <div className="brand-sub">v{version}</div>
        </div>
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
              {item.icon}
            </span>
            <span>{item.label}</span>
          </button>
        ))}
      </nav>

      <div className="sidebar-footer">
        <div
          className={`status-pill ${isFullyOffline ? "" : "warn"}`}
          title={daemonOnline ? "本地守护进程在线" : "本地守护进程未连接"}
        >
          <span className={`dot ${isFullyOffline ? "dot-ok" : "dot-warn"}`} />
          <span>{isFullyOffline ? "本地离线配置" : "已启用远端整理"}</span>
        </div>
      </div>
    </aside>
  );
}
