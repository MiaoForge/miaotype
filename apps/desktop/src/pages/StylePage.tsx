import { useEffect, useRef, useState, type CSSProperties } from "react";
import { Divider, PageCard, SwitchRow } from "../components/Controls";
import { CloseIcon } from "../components/Icons";
import { settingsApi } from "../lib/api";
import {
  filterObservedFillers,
  formatFillerObservationLabel,
  formatTryDictateScene,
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

const CONCISENESS_ORDER: Conciseness[] = [
  "verbatim",
  "light",
  "natural",
  "concise",
  "structured",
];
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
  const [previewInput, setPreviewInput] = useState(DEFAULT_SAMPLE_INPUT);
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
  const copiedFromTryRef = useRef(false);

  const isTryActive = Boolean(trySnap && shouldPollTryDictate(trySnap.phase));
  const remoteConfirmRequired = needsRemotePreviewConfirm(settings.polish);

  // Release microphone immediately, discard late results, and clear any copied
  // try-dictate text when leaving the page, hiding the tab/window, or closing.
  useEffect(() => {
    mountedRef.current = true;
    const clearOnLeave = () => {
      trySeqRef.current += 1;
      void settingsApi.clearTryDictate();
      if (copiedFromTryRef.current) {
        copiedFromTryRef.current = false;
        previewRunSeqRef.current += 1;
        void settingsApi.cancelStylePreview();
        if (mountedRef.current) {
          setPreviewInput("");
          setPreviewResult(null);
          setPreviewRunning(false);
          setConfirmRemoteSend(false);
        }
      }
    };
    const handleVisibility = () => {
      if (document.hidden) {
        clearOnLeave();
        if (mountedRef.current) {
          setTrySnap(null);
          setTryError(null);
          setTryStarting(false);
        }
      }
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
    if (!trySnap) return;
    const isActive = shouldPollTryDictate(trySnap.phase);
    const isDone = trySnap.phase === "done";
    if (!isActive && !isDone) {
      return;
    }
    const pollSeq = trySeqRef.current;
    let active = true;
    const intervalMs = isActive ? 80 : 1000;
    const timer = window.setInterval(() => {
      void settingsApi
        .getTryDictateStatus()
        .then((next) => {
          if (!active || !mountedRef.current || trySeqRef.current !== pollSeq) return;
          setTrySnap(next);
          if (next.phase === "cancelled" && next.error_message) {
            if (copiedFromTryRef.current) {
              copiedFromTryRef.current = false;
              setPreviewInput("");
            }
            previewRunSeqRef.current += 1;
            void settingsApi.cancelStylePreview();
            setPreviewResult(null);
            setPreviewRunning(false);
            setConfirmRemoteSend(false);
          }
          if (next.phase === "error" && next.error_message) {
            setTryError(next.error_message);
          }
        })
        .catch(() => {
          // Ignore transient poll errors; explicit action handlers report errors.
        });
    }, intervalMs);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [trySnap?.phase]);

  const handleStartTryDictate = async () => {
    if (tryStarting || isTryActive) return;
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
    const seq = trySeqRef.current + 1;
    trySeqRef.current = seq;
    setTryError(null);
    try {
      const snap = await settingsApi.stopTryDictate();
      if (mountedRef.current && trySeqRef.current === seq) {
        setTrySnap(snap);
      }
    } catch (err) {
      if (mountedRef.current && trySeqRef.current === seq) {
        setTryError(err instanceof Error ? err.message : String(err));
      }
    }
  };

  const handleCancelTryDictate = async () => {
    trySeqRef.current += 1;
    setTryStarting(false);
    setTryError(null);
    await settingsApi.cancelTryDictate();
    if (mountedRef.current) {
      setTrySnap((prev) =>
        prev ? { ...prev, phase: "cancelled", level_rms: 0, error_message: null } : null,
      );
    }
  };

  const handleClearTryDictate = async () => {
    trySeqRef.current += 1;
    setTryStarting(false);
    setTryError(null);
    const snap = await settingsApi.clearTryDictate();
    if (copiedFromTryRef.current) {
      copiedFromTryRef.current = false;
      previewRunSeqRef.current += 1;
      void settingsApi.cancelStylePreview();
      setPreviewInput("");
      setPreviewResult(null);
      setPreviewRunning(false);
      setConfirmRemoteSend(false);
    }
    if (mountedRef.current) {
      setTrySnap(snap.phase === "idle" ? null : snap);
    }
  };

  const handleFillPreviewFromTry = (text: string) => {
    setPreviewInput(text);
    copiedFromTryRef.current = true;
    setConfirmRemoteSend(false);
    if (previewRunning || previewResult) {
      previewRunSeqRef.current += 1;
      void settingsApi.cancelStylePreview();
      setPreviewRunning(false);
      setPreviewResult(null);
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
    <div className="page">
      <h1 className="page-title" data-tauri-drag-region>表达风格</h1>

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
          <div className="subtle" style={{ marginTop: 4 }}>
            以上为静态示例（非实时模型输出）；未启用整理模型时仅运行基础词表与安全规则，不会全局删除口癖。
          </div>
        </div>
      </PageCard>

      <PageCard>
        <div className="card-head" style={{ flexWrap: "wrap", gap: 8 }}>
          <span className="section-label">试说一次（本地听写验证）</span>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {trySnap?.phase === "recording" ? (
              <>
                <button
                  type="button"
                  className="btn btn-accent"
                  onClick={() => void handleStopTryDictate()}
                >
                  停止并识别
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void handleCancelTryDictate()}
                >
                  取消
                </button>
              </>
            ) : trySnap?.phase === "transcribing" ? (
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => void handleCancelTryDictate()}
              >
                取消识别
              </button>
            ) : (
              <>
                <button
                  type="button"
                  className="btn btn-accent"
                  disabled={tryStarting}
                  onClick={() => void handleStartTryDictate()}
                >
                  {tryStarting ? "正在打开麦克风…" : "试说一次"}
                </button>
                {trySnap || tryError ? (
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void handleClearTryDictate()}
                  >
                    清除结果
                  </button>
                ) : null}
              </>
            )}
          </div>
        </div>
        <span className="subtle">
          仅在你点击「试说一次」后开启麦克风（最长 15 秒自动停止）；仅运行本地语音识别与基础规则，绝不自动外发、投递、写入统计、触发学习或影响普通听写。切页、隐藏或关闭窗口将立即释放麦克风并丢弃迟到结果。
        </span>
        {trySnap?.phase === "recording" ? (
          <div className="preview-well" role="status">
            <div className="card-head">
              <span className="card-title" style={{ color: "var(--amber)" }}>
                ● 正在录音… {(trySnap.elapsed_ms / 1000).toFixed(1)}s /{" "}
                {(trySnap.max_duration_ms / 1000).toFixed(0)}s
              </span>
              <span className="subtle">
                场景：{formatTryDictateScene(trySnap.scene)} · 热词 {trySnap.hotword_count} 个
              </span>
            </div>
            <div
              style={{
                height: 6,
                borderRadius: 999,
                background: "var(--border)",
                overflow: "hidden",
                marginTop: 6,
              }}
              aria-label="麦克风音量电平"
            >
              <div
                style={{
                  width: `${Math.min(100, Math.round(trySnap.level_rms * 250))}%`,
                  height: "100%",
                  background: "var(--accent)",
                  transition: "width 80ms linear",
                }}
              />
            </div>
            {trySnap.fell_back_to_default_mic ? (
              <span className="subtle">指定麦克风不可用，已临时回退到系统默认输入。</span>
            ) : null}
          </div>
        ) : null}
        {trySnap?.phase === "transcribing" ? (
          <div className="preview-well" role="status">
            <span className="card-title">正在本地识别…（可随时取消）</span>
          </div>
        ) : null}
        {trySnap?.phase === "cancelled" ? (
          <span className="subtle">{trySnap.error_message ?? "已取消试说并释放麦克风。"}</span>
        ) : null}
        {tryError ? (
          <span className="error-text" role="alert">
            {tryError}
          </span>
        ) : null}
        {trySnap?.phase === "done" && trySnap.original_text ? (
          <div className="stack-xs">
            <div className="preview-well">
              <div className="card-head" style={{ flexWrap: "wrap", gap: 6 }}>
                <span className="card-title">1. 识别原文（固定基准）</span>
                <span className="subtle">
                  识别耗时：{trySnap.asr_elapsed_ms ?? 0}ms · 场景：
                  {formatTryDictateScene(trySnap.scene)} · 热词 {trySnap.hotword_count} 个
                </span>
              </div>
              <div className="preview-raw">{trySnap.original_text}</div>
              {trySnap.hotword_echo_warning ? (
                <div className="error-text" style={{ marginTop: 4 }}>
                  ⚠ 疑似热词表回显，请先核对识别原文后再决定是否用于下方预览。
                </div>
              ) : null}
            </div>
            <div className="preview-well">
              <div className="card-head" style={{ flexWrap: "wrap", gap: 6 }}>
                <span className="card-title">2. 基础规则结果（无整理模型）</span>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => handleFillPreviewFromTry(trySnap.original_text ?? "")}
                >
                  填入原文到下方预览
                </button>
              </div>
              <div className="preview-out">{trySnap.layer1_text ?? trySnap.original_text}</div>
            </div>
            <span className="subtle">
              可对照上方「识别原文」与「基础规则结果」，再点击「填入原文到下方预览」并手动运行「试跑对比」，定位问题出在识别、改词还是整理阶段。
            </span>
          </div>
        ) : null}
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="section-label">真实试跑预览（当前档与相邻档）</span>
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              className="btn btn-secondary"
              disabled={previewRunning}
              onClick={() => {
                copiedFromTryRef.current = false;
                setPreviewInput(preview.raw);
                setConfirmRemoteSend(false);
              }}
            >
              填入示例
            </button>
            {previewRunning ? (
              <button
                type="button"
                className="btn btn-secondary"
                onClick={handleCancelPreview}
              >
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
                onClick={() => void handleRunPreview()}
              >
                试跑对比
              </button>
            )}
          </div>
        </div>
        <textarea
          className="input"
          rows={2}
          aria-label="真实预览样本输入"
          placeholder="输入合成文本或粘贴一次转写，按需对比当前档与相邻档…"
          value={previewInput}
          onChange={(e) => {
            // Keep `copiedFromTryRef` true even after minor edits to copied try-dictate
            // text so page switch/hide/lock/clear still wipes it; reset only when emptied.
            if (e.target.value.trim() === "") {
              copiedFromTryRef.current = false;
            }
            setPreviewInput(e.target.value);
            if (previewRunning || previewResult) {
              previewRunSeqRef.current += 1;
              void settingsApi.cancelStylePreview();
              setPreviewRunning(false);
              setPreviewResult(null);
            }
          }}
        />
        <span className="subtle">
          仅按需运行当前档与相邻档，不会写入学习记录或统计。
          {settings.polish.is_remote
            ? settings.polish.allow_remote
              ? " 当前将发送到已授权远端（不含个人示例、提示词或未命中词表）。"
              : " 当前配置为远端地址且未开启 allow_remote，试跑将被拒绝。"
            : " 当前使用本机模型或未启用整理模型。"}
        </span>
        {previewError ? <span className="error-text">{previewError}</span> : null}
        {previewResult ? (
          <div className="stack-xs">
            {previewResult.remote_notice ? (
              <span className="subtle">{previewResult.remote_notice}</span>
            ) : null}
            {previewResult.items.map((item) => (
              <div key={item.conciseness} className="preview-well">
                <div className="card-head">
                  <span className="card-title">
                    {TIER_LABEL_MAP[item.conciseness]}
                    {item.is_current ? "（当前）" : ""}
                  </span>
                  <span className="subtle">
                    {POLISH_STATUS_MAP[item.polish_status] ?? item.polish_status} · {item.diff_summary} ·{" "}
                    {item.elapsed_ms}ms{item.risk_flagged ? " · ⚠ 需核对" : ""}
                  </span>
                </div>
                <div className="preview-out">{item.text}</div>
              </div>
            ))}
          </div>
        ) : null}
      </PageCard>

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
          <span className="section-label">高级整理选项</span>
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => setShowAdvanced((v) => !v)}
          >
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
          <span className="section-label">口癖统计与手动风格配置</span>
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
          <span className="subtle">
            删除常见口癖仅在本地统计次数，不会自动修改配置；为保护隐私，喵言不会自动保存整句表达范例，口癖移除列表与范例仅保留你的手动配置。
          </span>
        ) : (
          <>
            {observingFillers.length > 0 ? (
              <div className="stack-xs">
                <span className="subtle">
                  口癖删除统计（仅统计次数，不会自动加入移除列表）
                </span>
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
                  <span className="subtle">
                    手动配置的口癖移除词（受保护，不被自动学习修改）
                  </span>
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
                            {ex.enabled ? null : (
                              <span className="badge badge-muted">已停用</span>
                            )}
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
