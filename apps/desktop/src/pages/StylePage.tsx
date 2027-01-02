import { useEffect, useRef, useState, type CSSProperties } from "react";
import { Divider, PageCard, SegGroup, SwitchRow } from "../components/Controls";
import { TryRecorder } from "../components/TryRecorder";
import { CloseIcon } from "../components/Icons";
import { settingsApi } from "../lib/api";
import {
  comparisonInput,
  filterObservedFillers,
  formatFillerObservationLabel,
  needsRemotePreviewConfirm,
  runGuardedTryDictateStart,
  shouldPollTryDictate,
  stylePreviewSample,
} from "../lib/stylePreview";
import type {
  Conciseness,
  LearningSummaryDto,
  SettingsDto,
  StylePreviewResponse,
  Tone,
  TryDictateSnapshot,
} from "../types/settings";

const CONCISENESS_ORDER: Conciseness[] = ["verbatim", "light", "natural", "concise", "structured"];
const CONCISENESS_LABELS = ["原声保留", "轻度清理", "自然顺句", "精简表达", "深度整理"];
const TONE_ORDER: Tone[] = ["casual", "balanced", "formal"];
const TONE_LABELS = ["活泼口语", "平和适中", "正式严谨"];

interface StylePageProps {
  settings: SettingsDto;
  learning: LearningSummaryDto;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

const TIER_LABEL_MAP: Record<Conciseness, string> = {
  verbatim: "原声保留",
  light: "轻度清理",
  natural: "自然顺句",
  concise: "精简表达",
  structured: "深度整理",
};

const POLISH_STATUS_MAP: Record<string, string> = {
  polished: "已整理",
  unchanged: "运行未变",
  disabled: "未启用模型",
  timeout: "超时回退",
  unavailable: "服务不可用",
  invalid_output: "输出无效",
  rejected_drift: "偏离原意",
};

const DEFAULT_SAMPLE_INPUT =
  "呃，然后就是我觉得先分析一下，暂时不要改代码，看看 staging 和 prod 的超时配置有什么区别。";

export function StylePage({ settings, learning, onUpdate }: StylePageProps) {
  const cIdx = Math.max(0, CONCISENESS_ORDER.indexOf(settings.style.conciseness));
  const tIdx = Math.max(0, TONE_ORDER.indexOf(settings.style.tone));
  const preview = stylePreviewSample(settings.style);
  const [manualInput, setManualInput] = useState(DEFAULT_SAMPLE_INPUT);
  const [previewRunning, setPreviewRunning] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewResult, setPreviewResult] = useState<StylePreviewResponse | null>(null);
  const [confirmRemoteSend, setConfirmRemoteSend] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const previewRunSeqRef = useRef(0);

  const [trySnap, setTrySnap] = useState<TryDictateSnapshot | null>(null);
  const [tryError, setTryError] = useState<string | null>(null);
  const [tryStarting, setTryStarting] = useState(false);
  const trySeqRef = useRef(0);
  const mountedRef = useRef(true);
  const [editedTake, setEditedTake] = useState<string | null>(null);
  const [useManual, setUseManual] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [stopping, setStopping] = useState(false);
  const {
    hasTake,
    usingTake,
    text: previewInput,
  } = comparisonInput(manualInput, trySnap, editedTake, useManual);
  const resetComparison = () => {
    previewRunSeqRef.current += 1;
    if (previewRunning) void settingsApi.cancelStylePreview();
    setConfirmRemoteSend(false);
    setPreviewRunning(false);
    setPreviewResult(null);
    setPreviewError(null);
  };
  const resetTake = () => {
    setTrySnap(null);
    setEditedTake(null);
    setUseManual(false);
    setTryError(null);
    setStopping(false);
    setTryStarting(false);
    resetComparison();
  };

  const isTryActive = Boolean(trySnap && shouldPollTryDictate(trySnap.phase));
  const remoteConfirmRequired = needsRemotePreviewConfirm(settings.polish);

  // Release microphone immediately, discard late results, and clear any copied
  // try-dictate text when leaving the page, hiding the tab/window, or closing.
  useEffect(() => {
    mountedRef.current = true;
    const clearOnLeave = () => {
      trySeqRef.current += 1;
      void settingsApi.clearTryDictate();
      void settingsApi.cancelStylePreview();
      if (mountedRef.current) resetTake();
    };
    const handleVisibility = () => {
      if (document.hidden) clearOnLeave();
    };
    document.addEventListener("visibilitychange", handleVisibility);
    window.addEventListener("pagehide", clearOnLeave);
    return () => {
      mountedRef.current = false;
      document.removeEventListener("visibilitychange", handleVisibility);
      window.removeEventListener("pagehide", clearOnLeave);
      clearOnLeave();
    };
  }, []);

  // Poll fast (80ms) while recording/transcribing, and lightly (1000ms) while a
  // finished `done` result is displayed so a screen lock clears displayed & copied text.
  useEffect(() => {
    if (!trySnap || stopping) return;
    const isActive = shouldPollTryDictate(trySnap.phase);
    const isDone = trySnap.phase === "done";
    if (!isActive && !isDone) {
      return;
    }
    const pollSeq = trySeqRef.current;
    let active = true;
    const intervalMs = isActive ? 80 : 1000;
    let pending = false;
    const timer = window.setInterval(() => {
      if (pending) return;
      pending = true;
      void settingsApi
        .getTryDictateStatus()
        .then((next) => {
          if (!active || !mountedRef.current || trySeqRef.current !== pollSeq) return;
          setTrySnap(next);
          if (next.phase === "cancelled" || next.phase === "idle") {
            resetTake();
            setTrySnap(next.phase === "idle" ? null : next);
          }
          if (next.phase === "error" && next.error_message) {
            setTryError(next.error_message);
          }
        })
        .catch(() => {
          // A transient IPC error should not end an active recording.
        })
        .finally(() => {
          pending = false;
        });
    }, intervalMs);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [trySnap?.phase, stopping]);

  const handleStartTryDictate = async () => {
    if (tryStarting || isTryActive || clearing) return;
    resetTake();
    const seq = trySeqRef.current + 1;
    trySeqRef.current = seq;
    setTryStarting(true);
    setTryError(null);
    await runGuardedTryDictateStart({
      start: () => settingsApi.startTryDictate(),
      cancelGeneration: (generation) => settingsApi.cancelTryDictate(generation),
      isCurrent: () => mountedRef.current && trySeqRef.current === seq,
      onSuccess: (snap) => setTrySnap(snap),
      onError: (err) => setTryError(err instanceof Error ? err.message : String(err)),
      onSettled: () => setTryStarting(false),
    });
  };

  const handleStopTryDictate = async () => {
    if (stopping) return;
    const seq = ++trySeqRef.current;
    setStopping(true);
    setTryError(null);
    try {
      // The 15-second timer can finish first. Read the resulting state instead of
      // leaving a stale recording screen with polling disabled.
      const snap = await settingsApi.stopTryDictate().catch(async (err) => {
        const current = await settingsApi.getTryDictateStatus();
        if (current.phase === "recording") throw err;
        return current;
      });
      if (!mountedRef.current || seq !== trySeqRef.current) return;
      setTrySnap(snap);
      setTryError(snap.phase === "error" ? snap.error_message : null);
    } catch (err) {
      if (mountedRef.current && seq === trySeqRef.current) {
        setTryError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (mountedRef.current && seq === trySeqRef.current) setStopping(false);
    }
  };

  const handleClearTryDictate = async () => {
    const seq = ++trySeqRef.current;
    resetTake();
    setClearing(true);
    try {
      await settingsApi.clearTryDictate();
    } catch (err) {
      if (mountedRef.current && seq === trySeqRef.current) {
        setTryError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (mountedRef.current) setClearing(false);
    }
  };

  const handleRunPreview = async () => {
    const text = previewInput.trim();
    if (!text) {
      setPreviewError("请输入要试跑的样本文字");
      return;
    }
    if (remoteConfirmRequired && !confirmRemoteSend) {
      setConfirmRemoteSend(true);
      return;
    }
    setConfirmRemoteSend(false);
    const seq = previewRunSeqRef.current + 1;
    previewRunSeqRef.current = seq;
    setPreviewRunning(true);
    setPreviewResult(null);
    setPreviewError(null);
    try {
      const resp = await settingsApi.previewStyleTiers(
        text,
        settings.style,
        Boolean(settings.polish.enabled && settings.polish.is_remote),
      );
      if (previewRunSeqRef.current === seq) {
        setPreviewResult(resp);
      }
    } catch (err) {
      if (previewRunSeqRef.current === seq) {
        setPreviewError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (previewRunSeqRef.current === seq) {
        setPreviewRunning(false);
      }
    }
  };

  const handleCancelPreview = () => {
    previewRunSeqRef.current += 1;
    setPreviewRunning(false);
    void settingsApi.cancelStylePreview();
  };

  const styleSignature = JSON.stringify([
    settings.polish.enabled,
    settings.polish.is_remote,
    settings.polish.allow_remote,
    settings.style.conciseness,
    settings.style.tone,
    settings.style.semantic_formatting,
    settings.style.preset,
    settings.style.clean_fillers,
    settings.style.dedupe_repetition,
    settings.style.allow_reorder,
    settings.style.merge_self_corrections,
    settings.style.auto_lists,
    settings.style.auto_paragraphs,
  ]);
  const lastStyleSigRef = useRef(styleSignature);
  if (lastStyleSigRef.current !== styleSignature) {
    lastStyleSigRef.current = styleSignature;
    if (previewRunning || previewResult) {
      previewRunSeqRef.current += 1;
      void settingsApi.cancelStylePreview();
      setPreviewRunning(false);
      setPreviewResult(null);
    }
    if (confirmRemoteSend) {
      setConfirmRemoteSend(false);
    }
  }

  const observingFillers = filterObservedFillers(
    learning.filler_observations,
    settings.style.remove_fillers,
  );
  const hasManualStyle =
    settings.style.remove_fillers.length > 0 ||
    settings.style.keep_words.length > 0 ||
    settings.style.examples.length > 0 ||
    Boolean(settings.style.custom_prompt);
  const hasAnySection = hasManualStyle || observingFillers.length > 0;

  return (
    <div className="page style-page">
      <h1 className="page-title" data-tauri-drag-region>
        表达风格
      </h1>

      <PageCard className="card-spacious">
        <div className="slider-group">
          <label className="card-title" htmlFor="conciseness-slider">
            语言精炼度
          </label>
          <input
            id="conciseness-slider"
            className="slider"
            style={{ "--slider-pct": `${cIdx * 25}%` } as CSSProperties}
            type="range"
            min={0}
            max={4}
            step={1}
            value={cIdx}
            onChange={(e) => {
              const next = CONCISENESS_ORDER[Number(e.target.value)] ?? "light";
              onUpdate((prev) => ({
                ...prev,
                style: { ...prev.style, conciseness: next },
              }));
            }}
          />
          <div className="tick-marks" aria-hidden="true">
            <span />
            <span />
            <span />
            <span />
            <span />
          </div>
          <div className="ticks-row">
            {CONCISENESS_LABELS.map((lbl, idx) => (
              <span key={lbl} className={idx === cIdx ? "active" : ""}>
                {lbl}
              </span>
            ))}
          </div>
        </div>

        <div className="slider-group">
          <label className="card-title" htmlFor="tone-slider">
            语气严谨度
          </label>
          <input
            id="tone-slider"
            className="slider"
            style={{ "--slider-pct": `${tIdx * 50}%` } as CSSProperties}
            type="range"
            min={0}
            max={2}
            step={1}
            value={tIdx}
            onChange={(e) => {
              const next = TONE_ORDER[Number(e.target.value)] ?? "balanced";
              onUpdate((prev) => ({
                ...prev,
                style: { ...prev.style, tone: next },
              }));
            }}
          />
          <div className="tick-marks" aria-hidden="true">
            <span />
            <span />
            <span />
          </div>
          <div className="ticks-row">
            {TONE_LABELS.map((lbl, idx) => (
              <span key={lbl} className={idx === tIdx ? "active" : ""}>
                {lbl}
              </span>
            ))}
          </div>
        </div>

        <div className="preview-well">
          <div className="preview-raw">口述：{preview.raw}</div>
          <div className="preview-out">整理：{preview.output}</div>
          <span className="subtle">静态示例 · 实际效果取决于当前规则和整理模型</span>
        </div>
      </PageCard>

      <PageCard className="try-card">
        <TryRecorder
          snapshot={trySnap}
          starting={tryStarting}
          stopping={stopping}
          clearing={clearing}
          error={tryError}
          onStart={handleStartTryDictate}
          onStop={handleStopTryDictate}
          onClear={handleClearTryDictate}
        />
      </PageCard>
      {!tryStarting && !isTryActive && (
        <PageCard className="style-test">
          <div className="card-head">
            {hasTake ? (
              <SegGroup
                ariaLabel="对比文本来源"
                value={usingTake ? "take" : "manual"}
                onChange={(source) => {
                  resetComparison();
                  setUseManual(source === "manual");
                }}
                options={[
                  { value: "take", label: "本次试说" },
                  { value: "manual", label: "手动输入" },
                ]}
              />
            ) : (
              <span className="card-title">对比整理效果</span>
            )}
            <div className="settings-actions">
              {usingTake ? (
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={previewRunning}
                  onClick={() => {
                    resetComparison();
                    setEditedTake(editedTake === null ? (trySnap?.original_text ?? "") : null);
                  }}
                >
                  {editedTake === null ? "编辑原文" : "还原原文"}
                </button>
              ) : (
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={previewRunning}
                  onClick={() => {
                    resetComparison();
                    setManualInput(preview.raw);
                  }}
                >
                  填入示例
                </button>
              )}
              {previewRunning ? (
                <button type="button" className="btn btn-secondary" onClick={handleCancelPreview}>
                  取消
                </button>
              ) : confirmRemoteSend ? (
                <>
                  <button
                    type="button"
                    className="btn btn-accent"
                    onClick={() => void handleRunPreview()}
                  >
                    确认发送到远端
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setConfirmRemoteSend(false)}
                  >
                    取消发送
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  className="btn btn-accent"
                  disabled={!previewInput.trim()}
                  onClick={() => void handleRunPreview()}
                >
                  开始对比
                </button>
              )}
            </div>
          </div>
          {(!usingTake || editedTake !== null) && (
            <textarea
              className="input"
              rows={2}
              aria-label={usingTake ? "编辑本次试说" : "对比样本"}
              placeholder="输入一段口述，对比当前精炼度和相邻档位的效果…"
              value={previewInput}
              onChange={(e) => {
                resetComparison();
                if (usingTake) setEditedTake(e.target.value);
                else setManualInput(e.target.value);
              }}
            />
          )}
          <span className="subtle">
            {usingTake ? (editedTake === null ? "将用识别原文" : "将用编辑后的文本") : "使用上方文本"}
            对比「{TIER_LABEL_MAP[settings.style.conciseness]}」与相邻档。
            {settings.polish.enabled && settings.polish.is_remote
              ? settings.polish.allow_remote
                ? " 当前将发送到已授权远端（不含个人示例、提示词或未命中词表）。"
                : " 未授权远端整理，无法对比。"
              : " 仅在本机运行。"}
          </span>
          {previewError ? <span className="error-text">{previewError}</span> : null}
          {previewResult ? (
            <div className="stack-xs">
              {previewResult.remote_notice ? (
                <span className="subtle">{previewResult.remote_notice}</span>
              ) : null}
              {previewResult.items.length > 1 &&
                previewResult.items.every((item) => item.text === previewResult.items[0].text) && (
                  <span className="muted">
                    {previewResult.items.every((item) => item.polish_status === "disabled")
                      ? "未启用整理模型，这段话在各档的基础清理结果相同。"
                      : "这段话在各档的输出相同。"}
                  </span>
                )}
              {[...previewResult.items]
                .sort((a, b) => Number(b.is_current) - Number(a.is_current))
                .map((item) => (
                  <div
                    key={item.conciseness}
                    className={item.is_current ? "preview-well" : "preview-well adjacent-tier"}
                  >
                    <div className="card-head">
                      <span className="card-title">
                        {TIER_LABEL_MAP[item.conciseness]}
                        {item.is_current ? "（当前）" : ""}
                      </span>
                      <span className="subtle">
                        {POLISH_STATUS_MAP[item.polish_status] ?? item.polish_status} ·{" "}
                        {item.diff_summary} · {item.elapsed_ms}ms
                        {item.risk_flagged ? " · ⚠ 需核对" : ""}
                      </span>
                    </div>
                    <div className="preview-out">{item.text}</div>
                  </div>
                ))}
            </div>
          ) : null}
        </PageCard>
      )}

      <PageCard>
        <SwitchRow
          title="AI 输入预设"
          tooltip="适合给编码助手发指令：保留“先分析、暂时不要改”等临时限制与中英文技术词"
          checked={settings.style.preset === "ai_prompt"}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              style: { ...prev.style, preset: checked ? "ai_prompt" : "default" },
            }))
          }
        />
        <Divider />
        <SwitchRow
          title="按语义自然分段与引述"
          tooltip="长口述自动换段，直接引述与报错自动补中文引号"
          checked={settings.style.semantic_formatting}
          onChange={(checked) =>
            onUpdate((prev) => ({
              ...prev,
              style: { ...prev.style, semantic_formatting: checked },
            }))
          }
        />
        <Divider />
        <div className="card-head">
          <span className="card-title">高级整理选项</span>
          <button type="button" className="btn btn-secondary" onClick={() => setShowAdvanced((v) => !v)}>
            {showAdvanced ? "收起" : "展开"}
          </button>
        </div>
        {showAdvanced ? (
          <div className="stack-xs">
            <SwitchRow
              title="清理纯口癖"
              checked={settings.style.clean_fillers}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, clean_fillers: checked },
                }))
              }
            />
            <SwitchRow
              title="合并卡顿重复"
              checked={settings.style.dedupe_repetition}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, dedupe_repetition: checked },
                }))
              }
            />
            <SwitchRow
              title="允许高档微调语序"
              checked={settings.style.allow_reorder}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, allow_reorder: checked },
                }))
              }
            />
            <SwitchRow
              title="合并明确口语改口"
              checked={settings.style.merge_self_corrections}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, merge_self_corrections: checked },
                }))
              }
            />
            <SwitchRow
              title="自动整理明确列举为列表"
              checked={settings.style.auto_lists}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, auto_lists: checked },
                }))
              }
            />
            <SwitchRow
              title="长口述自动换行分段"
              checked={settings.style.auto_paragraphs}
              onChange={(checked) =>
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, auto_paragraphs: checked },
                }))
              }
            />
          </div>
        ) : null}
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="card-title">个人风格</span>
          {hasManualStyle ? (
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() =>
                onUpdate((prev) => ({
                  ...prev,
                  style: {
                    ...prev.style,
                    custom_prompt: null,
                    remove_fillers: [],
                    keep_words: [],
                    examples: [],
                  },
                }))
              }
            >
              清空手动风格配置
            </button>
          ) : null}
        </div>

        {!hasAnySection ? (
          <span className="subtle">在学习中心采纳口癖建议，或添加自己的风格示例。</span>
        ) : (
          <>
            {observingFillers.length > 0 ? (
              <div className="stack-xs">
                <span className="subtle">口癖删除统计（仅统计次数，不会自动加入移除列表）</span>
                <div className="chip-wrap">
                  {observingFillers.map((obs) => (
                    <span key={obs.word} className="learned-chip">
                      <span>{formatFillerObservationLabel(obs)}</span>
                    </span>
                  ))}
                </div>
              </div>
            ) : null}

            {settings.style.remove_fillers.length > 0 ? (
              <>
                {observingFillers.length > 0 ? <Divider /> : null}
                <div className="stack-xs">
                  <span className="subtle">手动配置的口癖移除词（受保护，不被自动学习修改）</span>
                  <div className="chip-wrap">
                    {settings.style.remove_fillers.map((word) => (
                      <span key={word} className="learned-chip">
                        <span>{word}</span>
                        <button
                          type="button"
                          className="chip-remove"
                          aria-label={`移除 ${word}`}
                          onClick={() =>
                            onUpdate((prev) => ({
                              ...prev,
                              style: {
                                ...prev.style,
                                remove_fillers: prev.style.remove_fillers.filter((w) => w !== word),
                              },
                            }))
                          }
                        >
                          <CloseIcon size={12} />
                        </button>
                      </span>
                    ))}
                  </div>
                </div>
              </>
            ) : null}

            {settings.style.examples.length > 0 ? (
              <>
                {settings.style.remove_fillers.length > 0 || observingFillers.length > 0 ? (
                  <Divider />
                ) : null}
                <div className="stack-xs">
                  <span className="subtle">
                    手动保存的表达范例（{settings.style.examples.length} 条，不会自动保存整句）
                  </span>
                  <div className="style-example-list">
                    {settings.style.examples.map((ex, idx) => (
                      <div key={`${idx}-${ex.spoken}`} className="style-example-card">
                        <div className="model-info">
                          <div className="preview-raw">
                            原话：{ex.spoken}{" "}
                            {ex.enabled ? null : <span className="badge badge-muted">已停用</span>}
                          </div>
                          <div className="preview-out">你的改稿：{ex.polished}</div>
                        </div>
                        <button
                          type="button"
                          className="icon-remove-btn"
                          aria-label="删除范例"
                          title="删除范例"
                          onClick={() =>
                            onUpdate((prev) => ({
                              ...prev,
                              style: {
                                ...prev.style,
                                examples: prev.style.examples.filter((_, i) => i !== idx),
                              },
                            }))
                          }
                        >
                          <CloseIcon size={14} />
                        </button>
                      </div>
                    ))}
                  </div>
                </div>
              </>
            ) : null}
          </>
        )}
      </PageCard>
    </div>
  );
}
