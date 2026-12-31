import { describe, expect, it } from "vitest";
import {
  acceptOverlayFrame,
  computeScreenBounds,
  computeWaveBarHeights,
  createSerialActionQueue,
  formatRiskDrawerReasons,
  formatRiskTabHint,
  formatTimerMmSs,
  isStackedDraftLayout,
  resolveCopyButtonAction,
  rmsToNormalizedLevel,
  shouldApplyIncomingDraftText,
  shouldSendOverlaySize,
} from "../lib/overlay";
import { resolveDraftShortcut } from "../Overlay";
import type { OverlayCommand } from "../types/overlay";

describe("overlay helpers", () => {
  it("matches GTK stacked layout width budget and pending_hint rule", () => {
    const ascii38 = "a".repeat(38);
    const ascii39 = "a".repeat(39);
    const cjk19 = "汉".repeat(19);
    const cjk20 = "汉".repeat(20);

    expect(isStackedDraftLayout(ascii38, [], null)).toBe(false);
    expect(isStackedDraftLayout(ascii39, [], null)).toBe(true);
    expect(isStackedDraftLayout(cjk19, [], null)).toBe(false);
    expect(isStackedDraftLayout(cjk20, [], null)).toBe(true);
    expect(isStackedDraftLayout("第一行\n第二行", [], null)).toBe(true);
    expect(isStackedDraftLayout("短句", ["疑似删除数值"], null)).toBe(true);
    expect(isStackedDraftLayout("短句", [], "锁屏监听不可用 · 请手动复制")).toBe(true);
  });

  it("formats risk summaries, tab hints, and timers", () => {
    expect(formatRiskDrawerReasons(["a"])).toBe("a");
    expect(formatRiskDrawerReasons(["a", "b"])).toBe("a；b");
    expect(formatRiskDrawerReasons(["a", "b", "c"])).toBe("a；b 等 3 项风险");
    expect(formatRiskTabHint(false)).toBe("对照原文 ⇥");
    expect(formatRiskTabHint(true)).toBe("返回整理 ⇥");
    expect(formatTimerMmSs(65)).toBe("01:05");
  });

  it("computes bounded perceptual dB waveform heights", () => {
    expect(rmsToNormalizedLevel(0)).toBe(0);
    expect(rmsToNormalizedLevel(Number.NaN)).toBe(0);
    expect(rmsToNormalizedLevel(0.01)).toBeGreaterThan(0.3);
    const h = computeWaveBarHeights([0.1, 0.4, 0.8, 0.4, 0.1], 0.5);
    expect(h).toHaveLength(5);
    for (const v of h) {
      expect(v).toBeGreaterThanOrEqual(4);
      expect(v).toBeLessThanOrEqual(20);
    }
  });

  it("discards stale or duplicate overlay sequence frames", () => {
    expect(acceptOverlayFrame(5, null)).toEqual({
      accepted: false,
      nextSeq: 5,
      snapshot: null,
    });
    expect(
      acceptOverlayFrame(5, { seq: 5, snapshot: { kind: "CapsuleProcessing" } }),
    ).toEqual({
      accepted: false,
      nextSeq: 5,
      snapshot: null,
    });
    expect(
      acceptOverlayFrame(5, { seq: 4, snapshot: { kind: "Hidden" } }),
    ).toEqual({
      accepted: false,
      nextSeq: 5,
      snapshot: null,
    });
    const newer = acceptOverlayFrame(5, { seq: 6, snapshot: { kind: "Hidden" } });
    expect(newer.accepted).toBe(true);
    expect(newer.nextSeq).toBe(6);
    expect(newer.snapshot).toEqual({ kind: "Hidden" });
  });

  it("sends overlay commands strictly serially in FIFO order", async () => {
    const order: string[] = [];
    let inFlight = 0;
    let maxInFlight = 0;
    const queue = createSerialActionQueue(async (seq, cmd: OverlayCommand) => {
      inFlight += 1;
      maxInFlight = Math.max(maxInFlight, inFlight);
      const tag = typeof cmd === "string" ? cmd : Object.keys(cmd)[0];
      order.push(`start:${seq}:${tag}`);
      await new Promise((r) => setTimeout(r, 12));
      inFlight -= 1;
      order.push(`end:${seq}:${tag}`);
    });

    const p1 = queue.push(1, { UpdateText: "hello" });
    const p2 = queue.push(1, "RequestDelayedPaste");
    await Promise.all([p1, p2]);

    expect(maxInFlight).toBe(1);
    expect(order).toEqual([
      "start:1:UpdateText",
      "end:1:UpdateText",
      "start:1:RequestDelayedPaste",
      "end:1:RequestDelayedPaste",
    ]);
  });

  it("never degrades selection copy failure into CopyFull", () => {
    expect(resolveCopyButtonAction(false, false)).toBe("copy_full");
    expect(resolveCopyButtonAction(false, true)).toBe("copy_full");
    expect(resolveCopyButtonAction(true, false)).toBe("selection_unavailable");
    expect(resolveCopyButtonAction(true, true)).toBe("copy_selection_async");
  });

  it("protects typing and IME composition from stale incoming draft snapshots", () => {
    // While UpdateText is in flight, stale server text MUST NOT overwrite newer local text.
    expect(
      shouldApplyIncomingDraftText({
        isComposing: false,
        inFlightUpdateCount: 1,
        incomingSeq: 12,
        lastLocalEditAtSeq: 10,
        showingOriginalChanged: false,
        incomingText: "ab",
        currentLocalText: "abc",
        lastServerText: "a",
      }),
    ).toBe("ignore_stale");

    // Snapshot with seq <= lastLocalEditAtSeq MUST be ignored even after in-flight drains.
    expect(
      shouldApplyIncomingDraftText({
        isComposing: false,
        inFlightUpdateCount: 0,
        incomingSeq: 10,
        lastLocalEditAtSeq: 10,
        showingOriginalChanged: false,
        incomingText: "ab",
        currentLocalText: "abc",
        lastServerText: "ab",
      }),
    ).toBe("ignore_stale");

    // Explicit Tab view toggle always applies even when local text differs.
    expect(
      shouldApplyIncomingDraftText({
        isComposing: false,
        inFlightUpdateCount: 1,
        incomingSeq: 13,
        lastLocalEditAtSeq: 10,
        showingOriginalChanged: true,
        incomingText: "original text",
        currentLocalText: "edited text",
        lastServerText: "edited text",
      }),
    ).toBe("apply");

    // During IME composition, defer applying remote text.
    expect(
      shouldApplyIncomingDraftText({
        isComposing: true,
        inFlightUpdateCount: 0,
        incomingSeq: 15,
        lastLocalEditAtSeq: 10,
        showingOriginalChanged: false,
        incomingText: "server revision",
        currentLocalText: "pin",
        lastServerText: "old",
      }),
    ).toBe("defer_composing");

    // Genuine newer server revision after updates drained applies cleanly.
    expect(
      shouldApplyIncomingDraftText({
        isComposing: false,
        inFlightUpdateCount: 0,
        incomingSeq: 16,
        lastLocalEditAtSeq: 10,
        showingOriginalChanged: false,
        incomingText: "voice revised text",
        currentLocalText: "abc",
        lastServerText: "abc",
      }),
    ).toBe("apply");
  });

  it("keeps typing when the pipe accepted an edit but the daemon echoes a partial prefix", () => {
    expect(shouldApplyIncomingDraftText({
      awaitingTextEcho: true, inFlightUpdateCount: 0, isComposing: false,
      incomingSeq: 44, lastLocalEditAtSeq: 41, showingOriginalChanged: false,
      incomingText: "abc", currentLocalText: "abcdef", lastServerText: "ab",
    })).toBe("ignore_stale");
  });

  it("computes screen bounds from avail metrics and retries size reports after invalidation", () => {
    expect(computeScreenBounds(1920, 1080)).toEqual({
      screenWidth: 1920,
      screenHeight: 1080,
      textareaMaxHeight: 420,
    });
    expect(computeScreenBounds(0, 0)).toEqual({
      screenWidth: 1280,
      screenHeight: 800,
      textareaMaxHeight: 360,
    });
    expect(shouldSendOverlaySize(null, 3, 600, 120)).toBe(true);
    expect(shouldSendOverlaySize({ seq: 3, w: 600, h: 120 }, 4, 600, 120)).toBe(false);
    expect(shouldSendOverlaySize({ seq: 3, w: 600, h: 120 }, 4, 600, 180)).toBe(true);
    expect(shouldSendOverlaySize(null, 5, 0, 120)).toBe(false);
  });

  it("handles window-level draft shortcuts across buttons while protecting IME and selection", () => {
    const base = {
      keyCode: 0,
      ctrlKey: false,
      metaKey: false,
      shiftKey: false,
      altKey: false,
      isComposing: false,
      hasTextareaSelection: false,
      targetIsTextarea: false,
      canVoiceEdit: true,
      canUndoVoiceEdit: true,
    };

    // Shortcuts work when focus is on a button (targetIsTextarea = false).
    expect(resolveDraftShortcut({ ...base, key: "Enter" })).toEqual({
      kind: "submit",
      preventDefault: true,
    });
    expect(resolveDraftShortcut({ ...base, key: "Enter", shiftKey: true })).toEqual({
      kind: "none",
      preventDefault: false,
    });
    expect(resolveDraftShortcut({ ...base, key: "Tab" })).toEqual({
      kind: "toggle_view",
      preventDefault: true,
    });
    expect(resolveDraftShortcut({ ...base, key: "Escape" })).toEqual({
      kind: "discard",
      preventDefault: true,
    });
    expect(resolveDraftShortcut({ ...base, key: "r", altKey: true })).toEqual({
      kind: "voice_edit",
      preventDefault: true,
    });
    expect(resolveDraftShortcut({ ...base, key: "z", altKey: true })).toEqual({
      kind: "undo_voice_edit",
      preventDefault: true,
    });

    // Disabled voice edit / undo do not intercept Alt+R / Alt+Z.
    expect(
      resolveDraftShortcut({ ...base, key: "r", altKey: true, canVoiceEdit: false }),
    ).toEqual({ kind: "none", preventDefault: false });
    expect(
      resolveDraftShortcut({ ...base, key: "z", altKey: true, canUndoVoiceEdit: false }),
    ).toEqual({ kind: "none", preventDefault: false });

    // Ctrl+C preserves selection both in textarea (native copy) and from a button (explicit copy).
    expect(
      resolveDraftShortcut({
        ...base,
        key: "c",
        ctrlKey: true,
        hasTextareaSelection: true,
        targetIsTextarea: true,
      }),
    ).toEqual({ kind: "copy_selection_native", preventDefault: false });
    expect(
      resolveDraftShortcut({
        ...base,
        key: "c",
        ctrlKey: true,
        hasTextareaSelection: true,
        targetIsTextarea: false,
      }),
    ).toEqual({ kind: "copy_selection_explicit", preventDefault: true });
    expect(
      resolveDraftShortcut({ ...base, key: "c", ctrlKey: true, hasTextareaSelection: false }),
    ).toEqual({ kind: "copy_full", preventDefault: true });

    // IME composition strictly blocks all shortcut interception.
    expect(resolveDraftShortcut({ ...base, key: "Enter", isComposing: true })).toEqual({
      kind: "none",
      preventDefault: false,
    });
    expect(resolveDraftShortcut({ ...base, key: "Escape", keyCode: 229 })).toEqual({
      kind: "none",
      preventDefault: false,
    });
    expect(
      resolveDraftShortcut({ ...base, key: "c", ctrlKey: true, isComposing: true }),
    ).toEqual({ kind: "none", preventDefault: false });
  });
});
