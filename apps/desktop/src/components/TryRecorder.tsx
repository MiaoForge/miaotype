import { useEffect, useState } from "react";
import { rmsToNormalizedLevel } from "../lib/overlay";
import { formatTryDictateScene } from "../lib/stylePreview";
import type { TryDictateSnapshot } from "../types/settings";

const idleBars = [
  7, 15, 25, 13, 29, 38, 24, 12, 19, 9, 15, 27, 17, 10, 6, 12, 20, 13, 7, 4, 9, 6, 3, 5, 3, 3,
];

function InputWave({ recording }: { recording: TryDictateSnapshot | null }) {
  const [levels, setLevels] = useState<number[]>([]);
  const level = rmsToNormalizedLevel(recording?.level_rms ?? 0);
  useEffect(() => {
    if (recording) setLevels((prev) => [level, ...prev.slice(0, idleBars.length - 1)]);
  }, [recording, level]);
  const bars = idleBars.map((h, i) => {
    const height = recording ? 3 + (levels[i] ?? 0) * 36 : h;
    return (
      <rect
        key={i}
        x={i * 7}
        y={(42 - height) / 2}
        width="3"
        height={height}
        rx="1.5"
        opacity={1 - i / idleBars.length}
      />
    );
  });
  return (
    <div
      className="try-wave"
      role={recording ? "meter" : undefined}
      aria-hidden={!recording}
      aria-label={recording ? "麦克风输入音量" : undefined}
      aria-valuenow={recording ? Math.round(level * 100) : undefined}
      aria-valuemin={recording ? 0 : undefined}
      aria-valuemax={recording ? 100 : undefined}
    >
      <svg viewBox="0 0 178 42" aria-hidden="true">
        {bars}
      </svg>
      <svg viewBox="0 0 178 42" aria-hidden="true">
        {bars}
      </svg>
    </div>
  );
}

function MicIcon() {
  return (
    <svg
      aria-hidden="true"
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
    >
      <rect x="9" y="2" width="6" height="13" rx="3" />
      <path d="M5 10v2a7 7 0 0 0 14 0v-2M12 19v3M9 22h6" />
    </svg>
  );
}

interface RecorderProps {
  snapshot: TryDictateSnapshot | null;
  starting: boolean;
  stopping: boolean;
  clearing: boolean;
  error: string | null;
  onStart: () => void;
  onStop: () => void;
  onClear: () => void;
}

export function TryRecorder({
  snapshot,
  starting,
  stopping,
  clearing,
  error,
  onStart,
  onStop,
  onClear,
}: RecorderProps) {
  const recording = snapshot?.phase === "recording" ? snapshot : null;
  const done = snapshot?.phase === "done" && snapshot.original_text;
  const busy = starting || stopping || snapshot?.phase === "transcribing";
  const status = starting
    ? "正在打开麦克风…"
    : stopping
      ? "正在结束录音…"
      : busy
        ? "正在本机识别…"
        : recording
          ? "正在录音"
          : done
            ? "试说结果"
            : "本地试说";
  return (
    <div className="try-recorder">
      <div className="card-head">
        <div className="settings-actions">
          {recording && !stopping && <span className="try-dot" aria-hidden="true" />}
          <span className="card-title" role="status">
            {status}
          </span>
          {recording && !stopping && (
            <span className="try-clock">
              {(recording.elapsed_ms / 1000).toFixed(1)} / {recording.max_duration_ms / 1000} 秒
            </span>
          )}
        </div>
        {recording || busy || done || error || snapshot?.phase === "cancelled" ? (
          <div className="settings-actions">
            <button type="button" className="try-text-btn" onClick={onClear}>
              {recording || busy ? "取消" : "清除"}
            </button>
            {done && (
              <button type="button" className="btn btn-secondary" disabled={clearing} onClick={onStart}>
                <MicIcon />
                再试一次
              </button>
            )}
          </div>
        ) : (
          <span className="try-privacy">
            <svg
              aria-hidden="true"
              width="14"
              height="14"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M12 3 4 6v6c0 4 4 7 8 9 4-2 8-5 8-9V6zM9 12l2 2 4-4" />
            </svg>
            仅本机识别
          </span>
        )}
      </div>
      {done && snapshot ? (
        <div className="take-result">
          <div className="take-line">
            <span>识别原文</span>
            <div className="preview-raw">{snapshot.original_text}</div>
          </div>
          {snapshot.layer1_text && snapshot.layer1_text !== snapshot.original_text ? (
            <div className="take-line">
              <span>基础清理</span>
              <div className="preview-out">{snapshot.layer1_text}</div>
            </div>
          ) : (
            <span className="subtle">基础规则未改动原文。</span>
          )}
          {snapshot.hotword_echo_warning && (
            <div className="error-text">疑似重复识别了热词表，请核对原文后再对比。</div>
          )}
          <span className="subtle">
            {formatTryDictateScene(snapshot.scene)} · {snapshot.hotword_count} 个热词
            {snapshot.asr_elapsed_ms != null && ` · 识别耗时 ${snapshot.asr_elapsed_ms} ms`}
          </span>
        </div>
      ) : (
        <div className="try-stage">
          <div className="try-transport">
            <InputWave key={recording?.generation ?? "idle"} recording={stopping ? null : recording} />
            {busy ? (
              <span className="try-spinner" aria-hidden="true" />
            ) : (
              <button
                type="button"
                className="btn try-record-btn"
                disabled={clearing}
                onClick={recording ? onStop : onStart}
              >
                {recording ? (
                  <>
                    <span className="try-stop-icon" aria-hidden="true" />
                    停止并识别
                  </>
                ) : (
                  <>
                    <MicIcon />
                    {error ? "再试一次" : "试说一次"}
                  </>
                )}
              </button>
            )}
          </div>
          {error ? (
            <span className="error-text" role="alert">
              {error}
            </span>
          ) : (
            <span className="subtle">
              {snapshot?.phase === "transcribing"
                ? "首次加载本地模型可能需要一些时间"
                : recording
                  ? `${formatTryDictateScene(recording.scene)} · ${recording.hotword_count} 个热词`
                  : snapshot?.phase === "cancelled" && snapshot.error_message
                    ? snapshot.error_message
                    : "最长 15 秒 · 不投递，不计入学习或统计"}
            </span>
          )}
        </div>
      )}
      {snapshot?.fell_back_to_default_mic && (
        <span className="subtle">指定麦克风不可用，已改用系统默认输入。</span>
      )}
    </div>
  );
}
