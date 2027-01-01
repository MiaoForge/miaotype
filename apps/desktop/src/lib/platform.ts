import type { PortalStatusDto } from "../types/settings";

export type ClientPlatform = "linux" | "macos" | "windows" | "other";

/**
 * Normalize backend `capabilities.platform` into a UI platform tag.
 * Falls back to `navigator.userAgent` only when backend reports preview/empty.
 */
export function resolveClientPlatform(backendPlatform?: string | null): ClientPlatform {
  const norm = (backendPlatform ?? "").trim().toLowerCase();
  if (norm === "linux") return "linux";
  if (norm === "macos" || norm === "darwin") return "macos";
  if (norm === "windows" || norm === "win32") return "windows";
  if (norm === "preview" || norm === "") {
    if (typeof navigator !== "undefined") {
      const ua = navigator.userAgent.toLowerCase();
      if (ua.includes("mac")) return "macos";
      if (ua.includes("win")) return "windows";
      if (ua.includes("linux")) return "linux";
    }
  }
  return "other";
}

export function platformShortcutLabels(platform: ClientPlatform): {
  copy: string;
  voiceEdit: string;
  undoVoiceEdit: string;
  confirm: string;
} {
  if (platform === "macos") {
    return {
      copy: "⌘C",
      voiceEdit: "⌥R",
      undoVoiceEdit: "⌥Z",
      confirm: "Return",
    };
  }
  return {
    copy: "Ctrl+C",
    voiceEdit: "Alt+R",
    undoVoiceEdit: "Alt+Z",
    confirm: "Enter",
  };
}

export function windowLevelPasteCopy(): {
  title: string;
  description: string;
} {
  return {
    title: "浏览器与编辑器窗口直贴",
    description: "仅核对窗口与标题，无法识别同窗换框",
  };
}

export function globalShortcutsSectionMeta(
  platform: ClientPlatform,
  enabled: boolean,
  portal: PortalStatusDto,
): {
  showToggle: boolean;
  title: string;
  tooltip: string;
  statusLine: string;
} {
  if (platform === "linux") {
    const statusLine =
      portal.state === "disabled" && enabled
        ? "已配置开启，重启后台服务后生效"
        : portal.state === "available" && !enabled
          ? "当前已连接，重启后台服务后关闭"
          : portal.label;
    return {
      showToggle: true,
      title: "Portal 全局快捷键",
      tooltip: "通过 XDG GlobalShortcuts Portal 绑定切换快捷键（修改后重启生效）",
      statusLine,
    };
  }
  return {
    showToggle: false,
    title: "系统全局快捷键",
    tooltip: "当前平台原生快捷键注册尚未接入，可继续通过托盘或手动触发",
    statusLine: portal.label,
  };
}

export function shortModelTag(id: string, fallback: string): string {
  switch (id) {
    case "sherpa-onnx-runtime-linux-x64":
      return "语音识别引擎 · 必需";
    case "llama-cpp-vulkan-linux-x64":
      return "本地整理后端 · Vulkan 推荐";
    case "llama-cpp-cpu-linux-x64":
      return "本地整理后端 · 纯 CPU";
    case "qwen3-asr-0.6b-int8":
      return "语音识别";
    case "qwen3-4b-instruct-2507-q4_k_m":
      return "本地整理 · 推荐";
    case "qwen3-1.7b-q4_k_m":
      return "本地整理 · 轻量";
    default:
      return fallback;
  }
}

/** Hide user-specific home directory segments when displaying config directory paths. */
export function displaySafePath(rawPath: string): string {
  if (!rawPath) return "";
  const unixMatch = rawPath.match(/^\/(?:home|Users)\/[^/]+(\/.*)?$/);
  if (unixMatch) {
    return `~${unixMatch[1] ?? ""}`;
  }
  const winMatch = rawPath.match(/^[A-Za-z]:\\Users\\[^\\]+(\\.*)?$/);
  if (winMatch) {
    return `%USERPROFILE%${winMatch[1] ?? ""}`;
  }
  return rawPath;
}
