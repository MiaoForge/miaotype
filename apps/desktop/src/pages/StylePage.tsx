import type { CSSProperties } from "react";
import { Divider, PageCard, SwitchRow } from "../components/Controls";
import { CloseIcon } from "../components/Icons";
import { stylePreviewSample } from "../lib/stylePreview";
import type { Conciseness, LearningSummaryDto, SettingsDto, Tone } from "../types/settings";

const CONCISENESS_ORDER: Conciseness[] = ["verbatim", "light", "concise"];
const CONCISENESS_LABELS = ["原汁原味", "轻度顺句", "干练精简"];
const TONE_ORDER: Tone[] = ["casual", "balanced", "formal"];
const TONE_LABELS = ["活泼口语", "平和适中", "正式严谨"];

interface StylePageProps {
  settings: SettingsDto;
  learning: LearningSummaryDto;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

export function StylePage({ settings, learning, onUpdate }: StylePageProps) {
  const cIdx = Math.max(0, CONCISENESS_ORDER.indexOf(settings.style.conciseness));
  const tIdx = Math.max(0, TONE_ORDER.indexOf(settings.style.tone));
  const preview = stylePreviewSample(settings.style);
  const observingFillers = learning.filler_observations.filter(
    (obs) => !settings.style.remove_fillers.includes(obs.word),
  );
  const hasLearned =
    settings.style.remove_fillers.length > 0 ||
    settings.style.keep_words.length > 0 ||
    settings.style.examples.length > 0 ||
    Boolean(settings.style.custom_prompt);
  const hasAnyLearning = hasLearned || observingFillers.length > 0;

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
            style={{ "--slider-pct": `${cIdx * 50}%` } as CSSProperties}
            type="range"
            min={0}
            max={2}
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
        </div>
      </PageCard>

      <PageCard>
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
      </PageCard>

      <PageCard>
        <div className="card-head">
          <span className="section-label">自动学习的表达习惯</span>
          {hasLearned ? (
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
              清空已学风格
            </button>
          ) : null}
        </div>

        {!hasAnyLearning ? (
          <span className="subtle">
            无需手动填写。平时在草稿条或输入框里改词、删口癖后，喵言会自动记录并展示在这里，越用越贴合你的风格。
          </span>
        ) : (
          <>
            {observingFillers.length > 0 ? (
              <div className="stack-xs">
                <span className="subtle">正在观察的口癖词（累计删除 2 次自动生效）</span>
                <div className="chip-wrap">
                  {observingFillers.map((obs) => (
                    <span key={obs.word} className="learned-chip">
                      <span>
                        {obs.word} ({obs.count}/{obs.threshold})
                      </span>
                    </span>
                  ))}
                </div>
              </div>
            ) : null}

            {settings.style.remove_fillers.length > 0 ? (
              <div className="stack-xs">
                <span className="subtle">已学会自动去掉的口癖词</span>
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
            ) : null}

            {settings.style.examples.length > 0 ? (
              <>
                {settings.style.remove_fillers.length > 0 ? <Divider /> : null}
                <div className="stack-xs">
                  <span className="subtle">
                    最近自动学到的表达范例（{settings.style.examples.length} 条）
                  </span>
                  <div className="style-example-list">
                    {settings.style.examples.map((ex, idx) => (
                      <div key={`${idx}-${ex.spoken}`} className="style-example-card">
                        <div className="model-info">
                          <div className="preview-raw">原话：{ex.spoken}</div>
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
