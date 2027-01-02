import { invoke } from "@tauri-apps/api/core";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react";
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
} from "./lib/overlay";
import { CheckIcon, CloseIcon } from "./components/Icons";
import { platformShortcutLabels, resolveClientPlatform } from "./lib/platform";
import type {
  OverlayCommand,
  OverlayFrame,
  OverlaySnapshot,
  OverlaySurfaceMode,
} from "./types/overlay";
import "./overlay.css";

interface OverlayProps {
  mode: OverlaySurfaceMode;
}

const POLL_INTERVAL_MS = 50;

export interface DraftShortcutDecision {
  kind:
    | "none"
    | "copy_selection_native"
    | "copy_selection_explicit"
    | "copy_full"
    | "submit"
    | "toggle_view"
    | "discard"
    | "voice_edit"
    | "undo_voice_edit";
  preventDefault: boolean;
}

/**
 * Resolve window-level keyboard shortcuts for the expanded draft window
 * (mirrors GTK `PropagationPhase::Capture` so shortcuts work even when focus
 * moves onto a button). Never intercepts keys during IME composition.
 */
export function resolveDraftShortcut(params: {
  key: string;
  keyCode?: number;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  isComposing: boolean;
  hasTextareaSelection: boolean;
  targetIsTextarea: boolean;
  canVoiceEdit: boolean;
  canUndoVoiceEdit: boolean;
}): DraftShortcutDecision {
  if (params.isComposing || params.keyCode === 229) {
    return { kind: "none", preventDefault: false };
  }

  const isCtrlOrMeta = params.ctrlKey || params.metaKey;
  if (isCtrlOrMeta && (params.key === "c" || params.key === "C")) {
    if (params.hasTextareaSelection) {
      return params.targetIsTextarea
        ? { kind: "copy_selection_native", preventDefault: false }
        : { kind: "copy_selection_explicit", preventDefault: true };
    }
    return { kind: "copy_full", preventDefault: true };
  }

  if (params.key === "Enter" && !params.shiftKey) {
    return { kind: "submit", preventDefault: true };
  }

  if (params.key === "Tab") {
    return { kind: "toggle_view", preventDefault: true };
  }

  if (params.key === "Escape") {
    return { kind: "discard", preventDefault: true };
  }

  if (params.altKey && (params.key === "r" || params.key === "R")) {
    return params.canVoiceEdit
      ? { kind: "voice_edit", preventDefault: true }
      : { kind: "none", preventDefault: false };
  }

  if (params.altKey && (params.key === "z" || params.key === "Z")) {
    return params.canUndoVoiceEdit
      ? { kind: "undo_voice_edit", preventDefault: true }
      : { kind: "none", preventDefault: false };
  }

  return { kind: "none", preventDefault: false };
}

export function Overlay({ mode }: OverlayProps) {
  const [snapshot, setSnapshot] = useState<OverlaySnapshot | null>(null);
  const [activeSeq, setActiveSeq] = useState(0);
  const [localText, setLocalText] = useState("");
  const [copyFeedback, setCopyFeedback] = useState<string | null>(null);
  const [waveHeights, setWaveHeights] = useState<[number, number, number, number, number]>([
    4, 4, 4, 4, 4,
  ]);
  const [dotOpacity, setDotOpacity] = useState(1);

  const lastSeqRef = useRef(0);
  const surfaceRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const lastSizeRef = useRef<{ seq: number; w: number; h: number } | null>(null);
  const sizeSendingRef = useRef(false);
  const retrySizeSeqRef = useRef<number | null>(null);
  const wasDraftVisibleRef = useRef(false);

  const composingRef = useRef(false);
  const localTextRef = useRef("");
  const lastServerTextRef = useRef<string | null>(null);
  const lastShowingOriginalRef = useRef<boolean | null>(null);
  const pendingSnapshotTextRef = useRef<string | null>(null);
  const inFlightUpdateCountRef = useRef(0);
  // Completion of invoke() only acknowledges the pipe write. The daemon
  // still needs to process the edit and publish its corresponding snapshot.
  const awaitingEcho = useRef(false);
  const lastLocalEditAtSeqRef = useRef(0);

  const liveRmsRef = useRef(0);
  const waveStateRef = useRef<{
    history: [number, number, number, number, number];
    smoothed: number;
    phase: number;
  }>({
    history: [0, 0, 0, 0, 0],
    smoothed: 0,
    phase: 0,
  });

  const actionQueueRef = useRef(
    createSerialActionQueue(async (seq, command) => {
      const isTextUpdate = typeof command === "object" && "UpdateText" in command;
      try {
        await invoke("overlay_action", { seq, command });
      } finally {
        if (isTextUpdate) {
          inFlightUpdateCountRef.current = Math.max(0, inFlightUpdateCountRef.current - 1);
        }
      }
    }),
  );

  const sendCommand = useCallback((command: OverlayCommand) => {
    const seq = lastSeqRef.current;
    if (typeof command === "object" && "UpdateText" in command) {
      awaitingEcho.current = true;
      inFlightUpdateCountRef.current += 1;
      lastLocalEditAtSeqRef.current = seq;
    }
    if (awaitingEcho.current && typeof command === "string" &&
        command !== "CopySelection" && command !== "Discard") {
      setCopyFeedback("正在同步编辑，请稍后重试");
      return;
    }
    void actionQueueRef.current.push(seq, command);
  }, []);

  const reportOverlaySize = useCallback((force = false) => {
    const el = surfaceRef.current;
    const seq = lastSeqRef.current;
    if (!el || seq <= 0) return;
    const rect = el.getBoundingClientRect();
    const width = Math.ceil(rect.width + 4);
    const height = Math.ceil(rect.height + 4);
    if (!force && !shouldSendOverlaySize(lastSizeRef.current, seq, width, height)) {
      return;
    }
    if (width <= 0 || height <= 0) return;
    if (sizeSendingRef.current) {
      retrySizeSeqRef.current = seq;
      return;
    }
    sizeSendingRef.current = true;
    const attempted = { seq, w: width, h: height };
    lastSizeRef.current = attempted;
    void invoke("overlay_size", { seq, width, height })
      .catch(() => {
        // A rapid newer frame may reject an older seq; clear cached size so the latest seq retries.
        if (
          lastSizeRef.current &&
          lastSizeRef.current.seq === attempted.seq &&
          lastSizeRef.current.w === attempted.w &&
          lastSizeRef.current.h === attempted.h
        ) {
          lastSizeRef.current = null;
        }
        if (lastSeqRef.current > seq) {
          retrySizeSeqRef.current = lastSeqRef.current;
        }
      })
      .finally(() => {
        sizeSendingRef.current = false;
        const retrySeq = retrySizeSeqRef.current;
        retrySizeSeqRef.current = null;
        if (retrySeq !== null && surfaceRef.current && lastSeqRef.current > 0) {
          const latestRect = surfaceRef.current.getBoundingClientRect();
          const rw = Math.ceil(latestRect.width + 4);
          const rh = Math.ceil(latestRect.height + 4);
          if (
            rw > 0 &&
            rh > 0 &&
            shouldSendOverlaySize(lastSizeRef.current, lastSeqRef.current, rw, rh)
          ) {
            lastSizeRef.current = { seq: lastSeqRef.current, w: rw, h: rh };
            void invoke("overlay_size", {
              seq: lastSeqRef.current,
              width: rw,
              height: rh,
            }).catch(() => {
              lastSizeRef.current = null;
            });
          }
        }
      });
  }, []);

  // Mark document transparent for overlay windows only.
  useEffect(() => {
    document.documentElement.classList.add("overlay-mode");
    return () => {
      document.documentElement.classList.remove("overlay-mode");
    };
  }, []);

  // Strict serial 50ms polling of `overlay_frame`; discards stale sequences.
  useEffect(() => {
    let cancelled = false;
    let timerId: number | null = null;

    const poll = async () => {
      if (cancelled) return;
      try {
        const frame = await invoke<OverlayFrame | null>("overlay_frame", {
          after: lastSeqRef.current,
        });
        if (cancelled) return;
        const result = acceptOverlayFrame(lastSeqRef.current, frame);
        if (result.accepted && result.snapshot) {
          lastSeqRef.current = result.nextSeq;
          if (result.snapshot.kind === "Hidden") {
            // Hidden MUST immediately clear DOM and local editing/IME state.
            composingRef.current = false;
            pendingSnapshotTextRef.current = null;
            localTextRef.current = "";
            lastServerTextRef.current = null;
            lastShowingOriginalRef.current = null;
            inFlightUpdateCountRef.current = 0;
            lastLocalEditAtSeqRef.current = 0;
            awaitingEcho.current = false;
            lastSizeRef.current = null;
            retrySizeSeqRef.current = null;
            wasDraftVisibleRef.current = false;
            setCopyFeedback(null);
            setLocalText("");
            setSnapshot(null);
            setActiveSeq(result.nextSeq);
          } else {
            if (result.snapshot.kind === "ExpandedDraftBar") {
              const showingOriginalChanged =
                lastShowingOriginalRef.current !== null &&
                lastShowingOriginalRef.current !== result.snapshot.showing_original;
              if (showingOriginalChanged ||
                  (result.snapshot.text === localTextRef.current && inFlightUpdateCountRef.current === 0)) {
                awaitingEcho.current = false;
                setCopyFeedback((msg) => msg === "正在同步编辑，请稍后重试" ? null : msg);
              }
              const decision = shouldApplyIncomingDraftText({
                awaitingTextEcho: awaitingEcho.current,
                isComposing: composingRef.current,
                inFlightUpdateCount: inFlightUpdateCountRef.current,
                incomingSeq: result.nextSeq,
                lastLocalEditAtSeq: lastLocalEditAtSeqRef.current,
                showingOriginalChanged,
                incomingText: result.snapshot.text,
                currentLocalText: localTextRef.current,
                lastServerText: lastServerTextRef.current,
              });
              lastShowingOriginalRef.current = result.snapshot.showing_original;
              lastServerTextRef.current = result.snapshot.text;
              if (decision === "defer_composing") {
                pendingSnapshotTextRef.current = result.snapshot.text;
              } else if (decision === "apply") {
                pendingSnapshotTextRef.current = null;
                localTextRef.current = result.snapshot.text;
                setLocalText(result.snapshot.text);
              }
            } else {
              pendingSnapshotTextRef.current = null;
              lastServerTextRef.current = null;
              lastShowingOriginalRef.current = null;
            }
            setSnapshot(result.snapshot);
            setActiveSeq(result.nextSeq);
          }
        } else if (lastSizeRef.current === null && surfaceRef.current && lastSeqRef.current > 0) {
          // Retry reporting size after a transient stale-seq rejection.
          reportOverlaySize(true);
        }
      } catch {
        // Ignore transient host shutdown errors during close.
      } finally {
        if (!cancelled) {
          timerId = window.setTimeout(() => void poll(), POLL_INTERVAL_MS);
        }
      }
    };

    void poll();
    return () => {
      cancelled = true;
      if (timerId !== null) {
        window.clearTimeout(timerId);
      }
    };
  }, [reportOverlaySize]);

  // Keep live RMS updated in a ref so timer ticks do not reset the 20 FPS waveform loop.
  const isRecording = snapshot?.kind === "CapsuleRecording";
  liveRmsRef.current = isRecording ? snapshot.rms : 0;

  // 20 FPS waveform animation while CapsuleRecording is visible.
  useEffect(() => {
    if (!isRecording) {
      waveStateRef.current = { history: [0, 0, 0, 0, 0], smoothed: 0, phase: 0 };
      setWaveHeights([4, 4, 4, 4, 4]);
      setDotOpacity(1);
      return;
    }
    const id = window.setInterval(() => {
      const st = waveStateRef.current;
      const target = rmsToNormalizedLevel(liveRmsRef.current);
      const alpha = target > st.smoothed ? 0.55 : 0.25;
      st.smoothed += (target - st.smoothed) * alpha;
      st.history = [st.history[1], st.history[2], st.history[3], st.history[4], st.smoothed];
      st.phase = (st.phase + 0.34) % (Math.PI * 2);
      setWaveHeights(computeWaveBarHeights(st.history, st.phase));
      setDotOpacity(0.55 + 0.45 * (0.5 + 0.5 * Math.sin(st.phase * 1.4)));
    }, 50);
    return () => window.clearInterval(id);
  }, [isRecording]);

  const bounds = computeScreenBounds(window.screen.availWidth, window.screen.availHeight);
  const rootStyle = {
    "--screen-width": `${bounds.screenWidth}px`,
    "--screen-height": `${bounds.screenHeight}px`,
    "--textarea-max-height": `${bounds.textareaMaxHeight}px`,
  } as CSSProperties;

  // Auto-size textarea cleanly using screen.availHeight (never child window height).
  useLayoutEffect(() => {
    if (snapshot?.kind === "ExpandedDraftBar" && textareaRef.current) {
      const el = textareaRef.current;
      el.style.height = "auto";
      el.style.height = `${Math.min(el.scrollHeight, bounds.textareaMaxHeight)}px`;
    }
  }, [localText, snapshot, bounds.textareaMaxHeight]);

  // Focus textarea only on transition into ExpandedDraftBar (never steal/reset during layout toggle).
  useEffect(() => {
    const visible = mode === "draft" && snapshot?.kind === "ExpandedDraftBar";
    if (visible && !wasDraftVisibleRef.current) {
      textareaRef.current?.focus();
    }
    wasDraftVisibleRef.current = visible;
  }, [mode, snapshot?.kind]);

  // Background WebKit windows do not run animation frames until shown: measure directly in useLayoutEffect.
  useLayoutEffect(() => {
    if (!snapshot || !surfaceRef.current) return;
    reportOverlaySize(false);
  }, [snapshot, localText, activeSeq, copyFeedback, reportOverlaySize]);

  // Re-measure on first visibility, focus, and element resize (handles hidden 800x600 initial size).
  useEffect(() => {
    if (!snapshot) return;
    const onShowOrResize = () => reportOverlaySize(true);
    document.addEventListener("visibilitychange", onShowOrResize);
    window.addEventListener("focus", onShowOrResize);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined" && surfaceRef.current) {
      observer = new ResizeObserver(() => reportOverlaySize(false));
      observer.observe(surfaceRef.current);
    }
    return () => {
      document.removeEventListener("visibilitychange", onShowOrResize);
      window.removeEventListener("focus", onShowOrResize);
      observer?.disconnect();
    };
  }, [snapshot, reportOverlaySize]);

  const platform = resolveClientPlatform();
  const keys = platformShortcutLabels(platform);

  const copySelectedSlice = useCallback((el: HTMLTextAreaElement) => {
    const decision = resolveCopyButtonAction(
      true,
      typeof navigator !== "undefined" && typeof navigator.clipboard?.writeText === "function",
    );
    if (decision === "selection_unavailable") {
      // Never fall back to CopyFull when the user has an active selection.
      setCopyFeedback(`请聚焦文本框后按 ${keys.copy} 复制选区 · 草稿已保留`);
      return;
    }
    const selected = el.value.slice(el.selectionStart, el.selectionEnd);
    void navigator.clipboard.writeText(selected).then(
      () => {
        setCopyFeedback("已复制选区 · 草稿保留");
        sendCommand("CopySelection");
      },
      () => {
        // Preserve draft on selection-copy failure.
        setCopyFeedback("选区复制失败 · 草稿已保留");
      },
    );
  }, [keys.copy, sendCommand]);

  // Window-level capture key listener so shortcuts work across the entire draft window,
  // including when focus moves to any button (matches GTK PropagationPhase::Capture).
  useEffect(() => {
    if (mode !== "draft" || snapshot?.kind !== "ExpandedDraftBar") {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      const el = textareaRef.current;
      const hasSelection = el !== null && el.selectionStart !== el.selectionEnd;
      const decision = resolveDraftShortcut({
        key: e.key,
        keyCode: e.keyCode,
        ctrlKey: e.ctrlKey,
        metaKey: e.metaKey,
        shiftKey: e.shiftKey,
        altKey: e.altKey,
        isComposing: composingRef.current || e.isComposing,
        hasTextareaSelection: hasSelection,
        targetIsTextarea: el !== null && e.target === el,
        canVoiceEdit: snapshot.capabilities.can_voice_edit,
        canUndoVoiceEdit: snapshot.capabilities.can_undo_voice_edit,
      });

      if (decision.preventDefault) {
        e.preventDefault();
      }
      switch (decision.kind) {
        case "none":
          break;
        case "copy_selection_native":
          setCopyFeedback("已复制选区 · 草稿保留");
          sendCommand("CopySelection");
          break;
        case "copy_selection_explicit":
          if (el) {
            copySelectedSlice(el);
          }
          break;
        case "copy_full":
          sendCommand("CopyFull");
          break;
        case "submit":
          sendCommand(snapshot.capabilities.can_paste ? "RequestDelayedPaste" : "CopyFull");
          break;
        case "toggle_view":
          sendCommand("ToggleView");
          break;
        case "discard":
          sendCommand("Discard");
          break;
        case "voice_edit":
          sendCommand("ToggleDraftVoiceEdit");
          break;
        case "undo_voice_edit":
          sendCommand("UndoDraftVoiceEdit");
          break;
      }
    };

    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [mode, snapshot, sendCommand, copySelectedSlice]);

  if (!snapshot) {
    return null;
  }

  return (
    <div className="overlay-root" data-overlay-mode={mode} style={rootStyle}>
      <div className="overlay-surface" ref={surfaceRef}>
        {snapshot.kind === "CapsuleRecording" ? (
          <div className="ov-capsule ov-capsule-recording">
            <span className="ov-dot-recording" style={{ opacity: dotOpacity }} />
            {snapshot.mode_label ? <span>{snapshot.mode_label}</span> : null}
            <div className="ov-wave" aria-hidden="true">
              {waveHeights.map((h, i) => (
                <span key={i} className="ov-wave-bar" style={{ height: h }} />
              ))}
            </div>
            <span className="ov-timer">{formatTimerMmSs(snapshot.elapsed_secs)}</span>
            <div className="ov-rec-actions">
              <button
                type="button"
                className="ov-rec-btn ov-rec-cancel"
                aria-label="取消并丢弃录音"
                title="取消并丢弃录音"
                onClick={() => sendCommand("Cancel")}
              >
                <CloseIcon size={14} />
              </button>
              <button
                type="button"
                className="ov-rec-btn ov-rec-finish"
                aria-label="结束录音并开始处理"
                title="结束录音并开始处理"
                onClick={() => sendCommand("StopRecording")}
              >
                <CheckIcon size={14} />
              </button>
            </div>
          </div>
        ) : null}

        {snapshot.kind === "CapsuleProcessing" ? (
          <div className="ov-capsule">
            <span className="ov-spinner" aria-hidden="true" />
            <span>整理中</span>
            <button
              type="button"
              className="ov-icon-btn"
              aria-label="取消"
              title="取消"
              onClick={() => sendCommand("Cancel")}
            >
              ×
            </button>
          </div>
        ) : null}

        {snapshot.kind === "CapsuleDispatched" ? (
          <div className="ov-capsule ov-capsule-dispatched">
            <span className="ov-check" aria-hidden="true">
              ✓
            </span>
            <span>已发出粘贴</span>
            <button type="button" className="ov-link-btn" onClick={() => sendCommand("Show")}>
              查看草稿
            </button>
          </div>
        ) : null}

        {snapshot.kind === "CapsulePending" ? (
          <div
            className={`ov-capsule ov-capsule-pending ${snapshot.risk_flagged ? "ov-capsule-risk" : ""}`}
          >
            <span aria-hidden="true">{snapshot.risk_flagged ? "⚠" : "▤"}</span>
            <span>{snapshot.risk_flagged ? "草稿待核对" : "草稿待取"}</span>
            <span className="ov-ttl">{snapshot.remaining_ttl_secs}s</span>
            <button
              type="button"
              className="ov-link-btn ov-link-pending"
              onClick={() => sendCommand("Show")}
            >
              展开
            </button>
          </div>
        ) : null}

        {snapshot.kind === "CapsuleLearnSuggestion" ? (
          <div className="ov-capsule ov-capsule-pending">
            <span>
              记住 {snapshot.from} → {snapshot.to}？
            </span>
            <button
              type="button"
              className="ov-btn-learn"
              onClick={() =>
                sendCommand({ LearnAlias: { from: snapshot.from, to: snapshot.to } })
              }
            >
              + 记词
            </button>
            <button
              type="button"
              className="ov-icon-btn"
              aria-label="忽略记词建议"
              onClick={() => sendCommand("DismissLearnSuggestion")}
            >
              ×
            </button>
          </div>
        ) : null}

        {snapshot.kind === "CapsuleNotice" ? (
          <div className="ov-capsule">
            <span>{snapshot.text}</span>
          </div>
        ) : null}

        {snapshot.kind === "ExpandedDraftBar" ? (
          <DraftBarView
            snapshot={snapshot}
            localText={localText}
            copyFeedback={copyFeedback}
            textareaRef={textareaRef}
            onChange={(value) => {
              localTextRef.current = value;
              setLocalText(value);
              if (!composingRef.current) {
                sendCommand({ UpdateText: value });
              }
            }}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={(value) => {
              composingRef.current = false;
              localTextRef.current = value;
              pendingSnapshotTextRef.current = null;
              setLocalText(value);
              sendCommand({ UpdateText: value });
            }}
            onFocus={() => sendCommand({ SetEditing: true })}
            onBlur={() => sendCommand({ SetEditing: false })}
            onCopyFeedback={setCopyFeedback}
            sendCommand={sendCommand}
          />
        ) : null}
      </div>
    </div>
  );
}

interface DraftBarViewProps {
  snapshot: Extract<OverlaySnapshot, { kind: "ExpandedDraftBar" }>;
  localText: string;
  copyFeedback: string | null;
  textareaRef: React.RefObject<HTMLTextAreaElement | null>;
  onChange: (value: string) => void;
  onCompositionStart: () => void;
  onCompositionEnd: (value: string) => void;
  onFocus: () => void;
  onBlur: () => void;
  onCopyFeedback: (msg: string | null) => void;
  sendCommand: (command: OverlayCommand) => void;
}

function formatPolishModeBadge(
  showingOriginal: boolean,
  polishStatus: Extract<OverlaySnapshot, { kind: "ExpandedDraftBar" }>["polish_status"],
): string {
  if (showingOriginal) return "原文";
  switch (polishStatus) {
    case "polished":
      return "已整理";
    case "unchanged":
      return "整理未变";
    case "disabled":
      return "基础词表";
    case "timeout":
      return "整理超时";
    case "unavailable":
      return "整理不可用";
    case "invalid_output":
      return "输出无效";
    case "rejected_drift":
      return "偏离原意";
    default:
      return "整理";
  }
}

function DraftBarView({
  snapshot,
  localText,
  copyFeedback,
  textareaRef,
  onChange,
  onCompositionStart,
  onCompositionEnd,
  onFocus,
  onBlur,
  onCopyFeedback,
  sendCommand,
}: DraftBarViewProps) {
  const hasRisk = snapshot.risk_summaries.length > 0;
  const effectiveHint = copyFeedback ?? snapshot.pending_hint;
  const stacked = isStackedDraftLayout(localText, snapshot.risk_summaries, effectiveHint);
  const showTtl = snapshot.remaining_ttl_secs <= 15;
  const canPaste = snapshot.capabilities.can_paste;
  const keys = platformShortcutLabels(resolveClientPlatform());

  const handleCopyClick = () => {
    const el = textareaRef.current;
    const hasSelection = el !== null && el.selectionStart !== el.selectionEnd;
    const decision = resolveCopyButtonAction(
      hasSelection,
      typeof navigator !== "undefined" && typeof navigator.clipboard?.writeText === "function",
    );
    if (decision === "copy_full") {
      sendCommand("CopyFull");
      return;
    }
    if (decision === "selection_unavailable") {
      // Never fall back to CopyFull when the user has an active selection.
      onCopyFeedback(`请按 ${keys.copy} 复制选区 · 草稿已保留`);
      return;
    }
    const selected = el!.value.slice(el!.selectionStart, el!.selectionEnd);
    void navigator.clipboard.writeText(selected).then(
      () => {
        onCopyFeedback("已复制选区 · 草稿保留");
        sendCommand("CopySelection");
      },
      () => {
        // Preserve draft on selection-copy failure.
        onCopyFeedback("选区复制失败 · 草稿已保留");
      },
    );
  };

  return (
    <div
      className={`ov-draft-card ${stacked ? "stacked" : ""} ${hasRisk ? "risk" : ""}`}
      role="dialog"
      aria-label="MiaoType 草稿编辑器"
    >
      {hasRisk ? (
        <div className="ov-risk-strip">
          <span className="ov-risk-accent" aria-hidden="true" />
          <span className="ov-risk-title">⚠ 核对建议</span>
          <span className="ov-risk-text" title={snapshot.risk_summaries.join("；")}>
            {formatRiskDrawerReasons(snapshot.risk_summaries)}
          </span>
          <button
            type="button"
            className="ov-risk-tab-btn"
            onClick={() => sendCommand("ToggleView")}
          >
            {formatRiskTabHint(snapshot.showing_original)}
          </button>
        </div>
      ) : null}

      {!snapshot.showing_original && (snapshot.disambiguations?.length ?? 0) > 0 ? (
        <div className="ov-draft-controls" style={{ justifyContent: "flex-start", flexWrap: "wrap", gap: 6, padding: "4px 10px 0" }}>
          {snapshot.disambiguations.map((opt, idx) => (
            <span
              key={`${snapshot.draft_revision}-${opt.byte_start}-${opt.byte_end}`}
              style={{ display: "inline-flex", alignItems: "center", gap: 4, flexWrap: "wrap" }}
            >
              {opt.candidates.map((cand) => (
                <button
                  key={`${cand}`}
                  type="button"
                  className="ov-btn-learn"
                  title={`${opt.context} · ${opt.reason}`}
                  onClick={() =>
                    sendCommand({
                      ApplyDisambiguation: {
                        draft_revision: snapshot.draft_revision,
                        byte_start: opt.byte_start,
                        byte_end: opt.byte_end,
                        original: opt.original,
                        replacement: cand,
                      },
                    })
                  }
                >
                  #{idx + 1} · {opt.original} → {cand}
                </button>
              ))}
              <span
                style={{ fontSize: 11, opacity: 0.72 }}
                title={opt.context}
              >
                {opt.reason}
              </span>
            </span>
          ))}
        </div>
      ) : null}

      <div className="ov-draft-controls" style={{ justifyContent: "flex-start", flexWrap: "wrap", gap: 6, padding: "4px 10px 0" }}>
        {([
          ["tighter", "再精简"],
          ["natural", "自然些"],
          ["verbatim", "保留原话"],
          ["list", "列清单"],
          ["fix_only", "只纠错"],
          ["restore_original", "恢复原文"],
        ] as const).map(([mode, label]) => (
          <button
            key={mode}
            type="button"
            className="ov-btn-ghost"
            disabled={snapshot.repolish_busy && mode !== "restore_original"}
            title={
              snapshot.repolish_remote_warning && mode !== "restore_original"
                ? "将发往已授权远端整理（不含个人记录与未命中词表）"
                : label
            }
            onClick={() =>
              sendCommand({
                RepolishDraft: { draft_revision: snapshot.draft_revision, mode },
              })
            }
          >
            {label}
          </button>
        ))}
        {snapshot.can_undo_repolish ? (
          <button
            type="button"
            className="ov-btn-ghost"
            onClick={() =>
              sendCommand({ UndoRepolish: { draft_revision: snapshot.draft_revision } })
            }
          >
            撤销整理
          </button>
        ) : null}
        {snapshot.repolish_busy ? (
          <button
            type="button"
            className="ov-btn-ghost"
            onClick={() =>
              sendCommand({ CancelRepolish: { draft_revision: snapshot.draft_revision } })
            }
          >
            取消整理
          </button>
        ) : null}
        {snapshot.repolish_remote_warning ? (
          <span className="ov-hint-muted" style={{ fontSize: 11 }}>
            远端整理（不含个人记录）
          </span>
        ) : null}
      </div>

      <div className="ov-draft-main">
        <div className="ov-draft-editor-wrap">
          <textarea
            ref={textareaRef}
            className="ov-draft-textarea"
            rows={1}
            value={localText}
            aria-label="草稿内容"
            onChange={(e) => onChange(e.target.value)}
            onCompositionStart={onCompositionStart}
            onCompositionEnd={(e) => onCompositionEnd(e.currentTarget.value)}
            onFocus={onFocus}
            onBlur={onBlur}
          />
        </div>

        <div className="ov-draft-controls">
          {stacked ? (
            <div className="ov-controls-left">
              <span className="ov-mode-badge">
                {formatPolishModeBadge(snapshot.showing_original, snapshot.polish_status)}
              </span>
              {effectiveHint ? (
                <span className="ov-hint" title={effectiveHint}>
                  {effectiveHint}
                </span>
              ) : null}
              {showTtl ? <span className="ov-ttl">{snapshot.remaining_ttl_secs}s</span> : null}
            </div>
          ) : (
            <div className="ov-controls-left">
              <span className="ov-mode-badge">
                {formatPolishModeBadge(snapshot.showing_original, snapshot.polish_status)}
              </span>
            </div>
          )}

          <div className="ov-controls-right">
            {!stacked && showTtl ? (
              <span className="ov-ttl">{snapshot.remaining_ttl_secs}s</span>
            ) : null}

            {snapshot.suggested_alias ? (
              <button
                type="button"
                className="ov-btn-learn"
                title="记住该词修正并立即生效"
                onClick={() => {
                  const [from, to] = snapshot.suggested_alias!;
                  sendCommand({ LearnAlias: { from, to } });
                }}
              >
                + 记词 {snapshot.suggested_alias[0]}→{snapshot.suggested_alias[1]}
              </button>
            ) : null}

            {snapshot.capabilities.can_undo_voice_edit ? (
              <button
                type="button"
                className="ov-btn-ghost"
                title={`撤销追说修改 (${keys.undoVoiceEdit})`}
                onClick={() => sendCommand("UndoDraftVoiceEdit")}
              >
                撤销
              </button>
            ) : null}

            <button
              type="button"
              className="ov-btn-ghost"
              disabled={!snapshot.capabilities.can_voice_edit}
              title={snapshot.capabilities.voice_edit_blocked_reason ?? `追说一句修改草稿 (${keys.voiceEdit})`}
              onClick={() => sendCommand("ToggleDraftVoiceEdit")}
            >
              追说
            </button>

            <button
              type="button"
              className="ov-btn-ghost"
              title="切换原文 / 整理版 (Tab)"
              onClick={() => sendCommand("ToggleView")}
            >
              {snapshot.showing_original ? "整理" : "原文"}
            </button>

            {canPaste ? (
              <button
                type="button"
                className="ov-btn-ghost"
                title={`复制全文或选区 (${keys.copy})`}
                onMouseDown={(e) => {
                  // Keep textarea selection intact when clicking the Copy button.
                  e.preventDefault();
                }}
                onClick={handleCopyClick}
              >
                复制
              </button>
            ) : null}

            <button
              type="button"
              className="ov-btn-primary"
              title={
                canPaste
                  ? `粘贴到目标窗口 (${keys.confirm})`
                  : (snapshot.capabilities.paste_blocked_reason ?? `复制全文或选区 (${keys.confirm})`)
              }
              onMouseDown={(e) => {
                if (!canPaste) {
                  e.preventDefault();
                }
              }}
              onClick={() =>
                canPaste ? sendCommand("RequestDelayedPaste") : handleCopyClick()
              }
            >
              {canPaste ? "粘贴 ↵" : "复制 ↵"}
            </button>

            <button
              type="button"
              className="ov-icon-btn"
              aria-label="丢弃草稿"
              title="丢弃草稿 (Esc)"
              onClick={() => sendCommand("Discard")}
            >
              ×
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
