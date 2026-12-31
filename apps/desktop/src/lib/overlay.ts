import type { OverlayCommand, OverlayFrame, OverlaySnapshot } from "../types/overlay";

const WAVE_MIN_DB = -56;
const WAVE_MAX_DB = -18;
const WAVE_BAR_MIN_PX = 4;
const WAVE_BAR_MAX_PX = 20;
const WAVE_ENVELOPE = [0.62, 0.88, 1.0, 0.84, 0.58] as const;

/** Exact match to `crates/app/src/ui/capsule.rs::rms_to_normalized_level`. */
export function rmsToNormalizedLevel(rms: number): number {
  if (!Number.isFinite(rms) || rms <= 0) return 0;
  const db = 20 * Math.log10(rms);
  return Math.min(1, Math.max(0, (db - WAVE_MIN_DB) / (WAVE_MAX_DB - WAVE_MIN_DB)));
}

/** Exact match to `crates/app/src/ui/capsule.rs::compute_wave_bar_heights`. */
export function computeWaveBarHeights(
  history: readonly [number, number, number, number, number],
  phase: number,
): [number, number, number, number, number] {
  const out: number[] = [];
  for (let i = 0; i < 5; i += 1) {
    const raw = history[i];
    const level = Number.isFinite(raw) ? Math.min(1, Math.max(0, raw)) : 0;
    const env = WAVE_ENVELOPE[i];
    const waveAmp = 0.04 + level * 0.14;
    const ripple = (Math.sin(phase + i * 0.85) * 0.5 + 0.5) * waveAmp;
    const combined = Math.min(1, Math.max(0, level * env + ripple * env));
    const h = Math.round(WAVE_BAR_MIN_PX + combined * (WAVE_BAR_MAX_PX - WAVE_BAR_MIN_PX));
    out.push(Math.min(WAVE_BAR_MAX_PX, Math.max(WAVE_BAR_MIN_PX, h)));
  }
  return out as [number, number, number, number, number];
}

/** Exact match to `crates/app/src/ui/draft_bar.rs::is_stacked_draft_layout` + `pending_hint` rule. */
export function isStackedDraftLayout(
  text: string,
  riskSummaries: readonly string[],
  pendingHint: string | null,
): boolean {
  if (pendingHint !== null || riskSummaries.length > 0 || text.includes("\n")) {
    return true;
  }
  let width = 0;
  let count = 0;
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    width += cp <= 0x7f ? 1 : 2;
    count += 1;
    if (width > 38 || count >= 39) {
      return width > 38;
    }
  }
  return false;
}

export function formatRiskDrawerReasons(riskSummaries: readonly string[]): string {
  if (riskSummaries.length <= 2) {
    return riskSummaries.join("；");
  }
  return `${riskSummaries.slice(0, 2).join("；")} 等 ${riskSummaries.length} 项风险`;
}

export function formatRiskTabHint(showingOriginal: boolean): string {
  return showingOriginal ? "返回整理 ⇥" : "对照原文 ⇥";
}

export function formatTimerMmSs(elapsedSecs: number): string {
  const safe = Math.max(0, Math.floor(elapsedSecs));
  const m = Math.floor(safe / 60);
  const s = safe % 60;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

/** Accept strictly newer sequence numbers only; discard stale or duplicate frames. */
export function acceptOverlayFrame(
  lastSeq: number,
  frame: OverlayFrame | null,
): { accepted: boolean; nextSeq: number; snapshot: OverlaySnapshot | null } {
  if (!frame || frame.seq <= lastSeq) {
    return { accepted: false, nextSeq: lastSeq, snapshot: null };
  }
  return { accepted: true, nextSeq: frame.seq, snapshot: frame.snapshot };
}

/** Decide how the Copy button handles current selection state without ever degrading failed selection copy to CopyFull. */
export type CopyButtonDecision = "copy_selection_async" | "selection_unavailable" | "copy_full";

export function resolveCopyButtonAction(
  hasSelection: boolean,
  hasClipboardWriteApi: boolean,
): CopyButtonDecision {
  if (!hasSelection) return "copy_full";
  return hasClipboardWriteApi ? "copy_selection_async" : "selection_unavailable";
}

/** Compute bounded draft layout dimensions solely from screen avail metrics (never child window size). */
export function computeScreenBounds(availWidth: number, availHeight: number): {
  screenWidth: number;
  screenHeight: number;
  textareaMaxHeight: number;
} {
  const screenWidth = Number.isFinite(availWidth) && availWidth > 0 ? Math.floor(availWidth) : 1280;
  const screenHeight =
    Number.isFinite(availHeight) && availHeight > 0 ? Math.floor(availHeight) : 800;
  const textareaMaxHeight = Math.max(160, Math.min(420, Math.floor(screenHeight * 0.45)));
  return { screenWidth, screenHeight, textareaMaxHeight };
}

/**
 * Decide whether an incoming `ExpandedDraftBar` snapshot should overwrite the editor's
 * local text. Protects in-flight typing and IME composition from stale server echoes.
 */
export function shouldApplyIncomingDraftText(params: {
  awaitingTextEcho?: boolean;
  isComposing: boolean;
  inFlightUpdateCount: number;
  incomingSeq: number;
  lastLocalEditAtSeq: number;
  showingOriginalChanged: boolean;
  incomingText: string;
  currentLocalText: string;
  lastServerText: string | null;
}): "apply" | "defer_composing" | "ignore_stale" {
  if (params.showingOriginalChanged) {
    return "apply";
  }
  if (params.isComposing) {
    return "defer_composing";
  }
  if (params.incomingText === params.currentLocalText) {
    return "ignore_stale";
  }
  // Never let an echo from before or during pending local UpdateText commands clobber newer chars.
  if (params.awaitingTextEcho || params.inFlightUpdateCount > 0 || params.incomingSeq <= params.lastLocalEditAtSeq) {
    return "ignore_stale";
  }
  // Pure timer/TTL ticks repeat the last server text; avoid resetting cursor/undo stack.
  if (params.lastServerText !== null && params.incomingText === params.lastServerText) {
    return "ignore_stale";
  }
  return "apply";
}

/** Track whether `overlay_size` needs to be sent or retried (e.g. after stale seq rejection). */
export function shouldSendOverlaySize(
  lastSent: { seq: number; w: number; h: number } | null,
  seq: number,
  width: number,
  height: number,
): boolean {
  if (width <= 0 || height <= 0) return false;
  if (!lastSent) return true;
  if (lastSent.w !== width || lastSent.h !== height) return true;
  // Retry if we only previously attempted with an older seq and got invalidated.
  return lastSent.seq === 0 && seq > 0;
}

/** Strictly FIFO command queue so overlay actions never overtake each other. */
export function createSerialActionQueue(
  send: (seq: number, command: OverlayCommand) => Promise<void>,
) {
  let chain: Promise<void> = Promise.resolve();
  return {
    push(seq: number, command: OverlayCommand, onError?: (err: unknown) => void): Promise<void> {
      chain = chain.then(async () => {
        try {
          await send(seq, command);
        } catch (err) {
          onError?.(err);
        }
      });
      return chain;
    },
  };
}
