import { describe, expect, it } from "vitest";
import { resolveSidebarStatus } from "../components/Sidebar";
import {
  displaySafePath,
  globalShortcutsSectionMeta,
  platformShortcutLabels,
  resolveClientPlatform,
  shortModelTag,
  windowLevelPasteCopy,
} from "../lib/platform";

describe("platform-driven UI metadata", () => {
  it("normalizes backend platforms cleanly", () => {
    expect(resolveClientPlatform("linux")).toBe("linux");
    expect(resolveClientPlatform("macos")).toBe("macos");
    expect(resolveClientPlatform("darwin")).toBe("macos");
    expect(resolveClientPlatform("windows")).toBe("windows");
    expect(resolveClientPlatform("win32")).toBe("windows");
  });

  it("maps shortcut modifier labels for macOS vs Windows/Linux", () => {
    expect(platformShortcutLabels("macos").copy).toBe("⌘C");
    expect(platformShortcutLabels("macos").voiceEdit).toBe("⌥R");
    expect(platformShortcutLabels("windows").copy).toBe("Ctrl+C");
    expect(platformShortcutLabels("linux").copy).toBe("Ctrl+C");
  });

  it("avoids leaking Linux-only WM, Portal, or miaotyped strings on macOS and Windows", () => {
    for (const p of ["macos", "windows"] as const) {
      const global = globalShortcutsSectionMeta(p, false, {
        state: "disabled",
        label: "由系统快捷键托管",
        version: null,
      });

      expect(global.showToggle).toBe(false);
      expect(global.title).not.toContain("Portal");
      expect(global.statusLine).not.toContain("miaotyped");
    }

    const linuxGlobal = globalShortcutsSectionMeta("linux", true, {
      state: "disabled",
      label: "未启用",
      version: null,
    });
    expect(linuxGlobal.showToggle).toBe(true);
    expect(linuxGlobal.title).toContain("Portal");
    expect(windowLevelPasteCopy().description).not.toContain("T3 Code");
  });

  it("redacts user-specific home segments from displayed paths", () => {
    expect(displaySafePath("/home/alice/.config/miaotype")).toBe("~/.config/miaotype");
    expect(displaySafePath("/Users/alice/Library/Application Support/miaotype")).toBe(
      "~/Library/Application Support/miaotype",
    );
    expect(displaySafePath("C:\\Users\\alice\\AppData\\Roaming\\miaotype")).toBe(
      "%USERPROFILE%\\AppData\\Roaming\\miaotype",
    );
    expect(displaySafePath("<preview>")).toBe("<preview>");
  });

  it("reflects both offline config and ASR readiness in sidebar status pill", () => {
    expect(resolveSidebarStatus(true, "ready")).toEqual({
      tone: "ok",
      label: "本地离线就绪",
    });
    expect(resolveSidebarStatus(true, "unconfigured").tone).toBe("warn");
    expect(resolveSidebarStatus(true, "files_present").tone).toBe("warn");
    expect(resolveSidebarStatus(true, "missing_files").tone).toBe("warn");
    expect(resolveSidebarStatus(false, "ready")).toEqual({
      tone: "warn",
      label: "已启用远端整理",
    });
  });

  it("returns concise model role tags matching GTK reference", () => {
    expect(shortModelTag("qwen3-asr-0.6b-int8", "fallback")).toBe("语音识别");
    expect(shortModelTag("qwen3-4b-instruct-2507-q4_k_m", "fallback")).toBe("本地整理 · 推荐");
    expect(shortModelTag("unknown-id", "自定义模型")).toBe("自定义模型");
  });
});
