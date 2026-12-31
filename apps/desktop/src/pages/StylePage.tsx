import type { CSSProperties } from "react";
import { PageCard, SwitchRow } from "../components/Controls";
import { stylePreviewSample } from "../lib/stylePreview";
import type { Conciseness, SettingsDto, Tone } from "../types/settings";

const CONCISENESS_ORDER: Conciseness[] = ["verbatim", "light", "concise"];
const CONCISENESS_LABELS = ["原汁原味", "轻度顺句", "干练精简"];
const TONE_ORDER: Tone[] = ["casual", "balanced", "formal"];
const TONE_LABELS = ["活泼口语", "平和适中", "正式严谨"];

interface StylePageProps {
  settings: SettingsDto;
  onUpdate: (mutator: (prev: SettingsDto) => SettingsDto) => void;
}

export function StylePage({ settings, onUpdate }: StylePageProps) {
  const cIdx = Math.max(0, CONCISENESS_ORDER.indexOf(settings.style.conciseness));
  const tIdx = Math.max(0, TONE_ORDER.indexOf(settings.style.tone));
  const preview = stylePreviewSample(settings.style);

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
    </div>
  );
}
