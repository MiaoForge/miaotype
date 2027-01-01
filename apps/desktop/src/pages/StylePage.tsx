import { useState, type CSSProperties } from "react";
import { Divider, PageCard, SwitchRow } from "../components/Controls";
import { CloseIcon } from "../components/Icons";
import { stylePreviewSample } from "../lib/stylePreview";
import type { Conciseness, SettingsDto, Tone } from "../types/settings";

const CONCISENESS_ORDER: Conciseness[] = ["verbatim", "light", "concise"];
const CONCISENESS_LABELS = ["原汁原味", "轻度顺句", "干练精简"];
const TONE_ORDER: Tone[] = ["casual", "balanced", "formal"];
const TONE_LABELS = ["活泼口语", "平和适中", "正式严谨"];

function splitTagInput(raw: string): string[] {
  return raw
    .split(/[,，、\n]/)
    .map((s) => s.trim())
    .filter((s, idx, arr) => s.length > 0 && arr.indexOf(s) === idx)
    .slice(0, 20);
}

interface StylePageProps {
  settings: SettingsDto;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

export function StylePage({ settings, onUpdate }: StylePageProps) {
  const cIdx = Math.max(0, CONCISENESS_ORDER.indexOf(settings.style.conciseness));
  const tIdx = Math.max(0, TONE_ORDER.indexOf(settings.style.tone));
  const preview = stylePreviewSample(settings.style);
  const [customDraft, setCustomDraft] = useState(settings.style.custom_prompt ?? "");
  const [fillersDraft, setFillersDraft] = useState(settings.style.remove_fillers.join("，"));
  const [keepDraft, setKeepDraft] = useState(settings.style.keep_words.join("，"));
  const [newSpoken, setNewSpoken] = useState("");
  const [newPolished, setNewPolished] = useState("");

  const addExample = () => {
    const spoken = newSpoken.trim();
    const polished = newPolished.trim();
    if (!spoken || !polished || settings.style.examples.length >= 8) return;
    onUpdate((prev) => ({
      ...prev,
      style: {
        ...prev.style,
        examples: [...prev.style.examples, { spoken, polished }].slice(0, 8),
      },
    }));
    setNewSpoken("");
    setNewPolished("");
  };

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
        <div className="stack-xs">
          <span className="card-title">个人口吻与口癖偏好</span>
          <span className="subtle">
            仅作用于本地整理提示词，仍严格遵守不回答问题、不篡改否定与数字红线。
          </span>
        </div>

        <div className="field-stack">
          <label className="subtle" htmlFor="style-custom-prompt">
            补充风格说明（可选）
          </label>
          <input
            id="style-custom-prompt"
            className="input"
            type="text"
            maxLength={240}
            placeholder="例如：偏开发口语，少用书面连接词，保留“我觉得”"
            value={customDraft}
            onChange={(e) => setCustomDraft(e.target.value)}
            onBlur={() => {
              const trimmed = customDraft.trim();
              const next = trimmed.length > 0 ? trimmed : null;
              if (next !== (settings.style.custom_prompt ?? null)) {
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, custom_prompt: next },
                }));
              }
            }}
          />
        </div>

        <div className="field-grid-2">
          <div className="field-stack">
            <label className="subtle" htmlFor="style-remove-fillers">
              自定义删除口癖词（逗号分隔）
            </label>
            <input
              id="style-remove-fillers"
              className="input"
              type="text"
              placeholder="就是说，然后的话，怎么说呢"
              value={fillersDraft}
              onChange={(e) => setFillersDraft(e.target.value)}
              onBlur={() => {
                const parsed = splitTagInput(fillersDraft);
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, remove_fillers: parsed },
                }));
              }}
            />
          </div>

          <div className="field-stack">
            <label className="subtle" htmlFor="style-keep-words">
              自定义保留语气词（逗号分隔）
            </label>
            <input
              id="style-keep-words"
              className="input"
              type="text"
              placeholder="我觉得，吧，哈哈"
              value={keepDraft}
              onChange={(e) => setKeepDraft(e.target.value)}
              onBlur={() => {
                const parsed = splitTagInput(keepDraft);
                onUpdate((prev) => ({
                  ...prev,
                  style: { ...prev.style, keep_words: parsed },
                }));
              }}
            />
          </div>
        </div>

        <Divider />

        <div className="card-head">
          <span className="card-title">个人风格范例（{settings.style.examples.length} / 8）</span>
          <span className="subtle">整理时自动参考前 3 条，学习你的语气与断句</span>
        </div>

        {settings.style.examples.length > 0 ? (
          <div className="style-example-list">
            {settings.style.examples.map((ex, idx) => (
              <div key={`${idx}-${ex.spoken}`} className="style-example-card">
                <div className="model-info">
                  <div className="preview-raw">口述：{ex.spoken}</div>
                  <div className="preview-out">整理：{ex.polished}</div>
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
        ) : null}

        {settings.style.examples.length < 8 ? (
          <div className="style-example-form">
            <div className="field-stack">
              <input
                className="input"
                type="text"
                placeholder="口述原话（例：呃就是说我觉得先把测试跑一下吧）"
                value={newSpoken}
                onChange={(e) => setNewSpoken(e.target.value)}
              />
              <input
                className="input"
                type="text"
                placeholder="你满意的整理版（例：我觉得先把测试跑一下吧。）"
                value={newPolished}
                onChange={(e) => setNewPolished(e.target.value)}
              />
            </div>
            <div className="style-example-form-actions">
              <button
                type="button"
                className="btn btn-accent"
                disabled={!newSpoken.trim() || !newPolished.trim()}
                onClick={addExample}
              >
                添加风格范例
              </button>
            </div>
          </div>
        ) : null}
      </PageCard>
    </div>
  );
}
