import { useEffect, useState } from "react";
import { Divider, MetricCard, PageCard, StatusDot } from "../components/Controls";
import { settingsApi } from "../lib/api";
import {
  concisenessLabel,
  formatChartScaleTicks,
  formatSavedDuration,
  normalizeBarHeights,
  shortDateLabel,
  toneLabel,
} from "../lib/format";
import type {
  MicTestResultDto,
  SettingsDto,
  SettingsOverviewDto,
  SettingsPageId,
  UsageStatsDto,
} from "../types/settings";

function rmsToMeterPercent(rms: number): number {
  if (rms <= 0.0005) return 0;
  const db = 20 * Math.log10(Math.min(1, rms));
  return Math.round(Math.min(100, Math.max(4, ((db + 55) / 45) * 100)));
}

interface OverviewPageProps {
  settings: SettingsDto;
  stats: UsageStatsDto;
  overview: SettingsOverviewDto;
  onNavigate: (page: SettingsPageId) => void;
}

export function OverviewPage({
  settings,
  stats,
  overview,
  onNavigate,
}: OverviewPageProps) {
  const [testingMic, setTestingMic] = useState(false);
  const [liveLevel, setLiveLevel] = useState(0);
  const [micResult, setMicResult] = useState<MicTestResultDto | null>(null);
  const [micError, setMicError] = useState<string | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void settingsApi.listenMicTestLevel((payload) => {
      setLiveLevel(rmsToMeterPercent(payload.current_rms));
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
      // Release any active mic test capture handle immediately when leaving this page.
      void settingsApi.stopMicTest();
    };
  }, []);

  const asrFilesOk = overview.asr.state === "files_present" || overview.asr.state === "ready";
  const portalConfirmed = overview.portal.state === "available";
  const portalWarn =
    overview.portal.state === "unavailable" || overview.portal.state === "probe_only";
  const needsRecovery = !asrFilesOk || overview.portal.state === "unavailable";

  const saved = formatSavedDuration(stats.estimated_saved_secs);
  const dayValues = stats.last_7_days.map((d) => d.chars);
  const barHeights = normalizeBarHeights(dayValues);
  const [yTop, yMid, yZero] = formatChartScaleTicks(dayValues);

  const handleMicTest = async () => {
    if (testingMic) {
      await settingsApi.stopMicTest();
      return;
    }
    setTestingMic(true);
    setLiveLevel(0);
    setMicError(null);
    setMicResult(null);
    try {
      const res = await settingsApi.runMicTest(settings.audio_input_device);
      setMicResult(res);
    } catch (err) {
      setMicError(err instanceof Error ? err.message : String(err));
    } finally {
      setTestingMic(false);
      setLiveLevel(0);
    }
  };

  return (
    <div className="page">
      <h1 className="page-title">总览</h1>

      <PageCard>
        <div className="card-head">
          <span className="card-title">当前就绪状态</span>
          <button
            type="button"
            className={`btn ${needsRecovery ? "btn-accent" : "btn-secondary"}`}
            onClick={() => onNavigate("general")}
          >
            诊断自检
          </button>
        </div>

        <div className="card-row">
          <div className="card-row-left">
            <StatusDot state={overview.asr.state === "ready" ? "ok" : "warn"} />
            <span className="card-title">语音模型</span>
          </div>
          <div className="card-row-right">
            <span className="muted ellipsis">{overview.asr.label}</span>
            {!asrFilesOk ? (
              <button
                type="button"
                className="btn btn-accent"
                onClick={() => onNavigate("models")}
              >
                去配置模型
              </button>
            ) : null}
          </div>
        </div>

        <Divider />

        <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
          <div className="card-row">
            <div className="card-row-left">
              <StatusDot
                state={
                  micResult?.status === "passed"
                    ? "ok"
                    : micResult?.status === "no_frames" || micError
                      ? "err"
                      : "muted"
                }
              />
              <span className="card-title">麦克风</span>
            </div>
            <div className="card-row-right">
              <span className="muted ellipsis">
                {settings.audio_input_device
                  ? `指定设备：${settings.audio_input_device}`
                  : "系统默认麦克风"}
              </span>
              <button
                type="button"
                className="btn btn-secondary"
                title="测试麦克风音量 5 秒（自动停止，不保存也不识别音频）"
                onClick={() => void handleMicTest()}
              >
                {testingMic ? "停止试音" : "试音"}
              </button>
            </div>
          </div>
          {testingMic ? (
            <>
              <div className="progress" aria-label="麦克风实时电平">
                <div className="progress-fill" style={{ width: `${liveLevel}%` }} />
              </div>
              <span className="subtle">正在检测麦克风音量（5 秒自动停止，不保存音频）…</span>
            </>
          ) : null}
          {micResult ? (
            <span className={micResult.status === "passed" ? "muted" : "subtle"}>
              {micResult.message}（峰值 RMS：{micResult.peak_rms}）
            </span>
          ) : null}
          {micError ? <span className="error-text">试音失败：{micError}</span> : null}
        </div>

        <Divider />

        <div className="card-row">
          <div className="card-row-left">
            <StatusDot state={portalConfirmed ? "ok" : portalWarn ? "warn" : "muted"} />
            <span className="card-title">快捷键</span>
          </div>
          <div className="card-row-right">
            <span className="muted ellipsis">{overview.portal.label}</span>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => onNavigate("shortcuts")}
            >
              去配置
            </button>
          </div>
        </div>
      </PageCard>

      <div className="grid-3">
        <MetricCard label="今日听写" value={String(stats.today_chars)} unit="字" />
        <MetricCard
          label="累计节省（估算）"
          value={saved.value}
          unit={saved.unit}
          tooltip="按 65 字/分钟基准打字速度减去口述时长估算，仅供参考"
        />
        <MetricCard
          label="离线配置"
          value={settings.is_fully_offline ? "100%" : "含远端"}
          unit={settings.is_fully_offline ? "本地" : undefined}
          tone={settings.is_fully_offline ? "green" : "amber"}
          tooltip="反映当前本地/远端整理配置状态，不对外部服务或桌面剪贴板历史作零留存担保"
        />
      </div>

      <PageCard>
        <div className="card-head">
          <span className="card-title">最近 7 天听写</span>
          <span className="subtle">单位：字</span>
        </div>
        <div className="chart-body">
          <div className="chart-y-axis">
            <span>{yTop}</span>
            <span>{yMid}</span>
            <span>{yZero}</span>
          </div>
          <div className="chart-cols">
            <div className="chart-bars">
              {stats.last_7_days.map((day, idx) => (
                <div key={day.date} className="chart-slot" title={`${day.date}：${day.chars} 字`}>
                  <span className="chart-val">{day.chars > 0 ? day.chars : ""}</span>
                  <div
                    className={`chart-bar ${idx === stats.last_7_days.length - 1 ? "today" : ""}`}
                    style={{ height: barHeights[idx] }}
                  />
                </div>
              ))}
            </div>
            <div className="chart-dates">
              {stats.last_7_days.map((day, idx) => (
                <span
                  key={day.date}
                  className={idx === stats.last_7_days.length - 1 ? "today" : ""}
                >
                  {shortDateLabel(day.date)}
                </span>
              ))}
            </div>
          </div>
        </div>
      </PageCard>

      <div className="grid-2">
        <button type="button" className="quick-jump" onClick={() => onNavigate("style")}>
          <span className="muted">当前风格</span>
          <span className="card-title">
            {concisenessLabel(settings.style.conciseness)} · {toneLabel(settings.style.tone)}
          </span>
        </button>
        <button type="button" className="quick-jump" onClick={() => onNavigate("glossary")}>
          <span className="muted">个人词表</span>
          <span className="card-title">
            {settings.glossary.terms.length} 术语 ·{" "}
            {Object.keys(settings.glossary.aliases).length} 纠错
          </span>
        </button>
      </div>
    </div>
  );
}
