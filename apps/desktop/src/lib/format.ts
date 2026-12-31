import type {
  CapabilityStatus,
  Conciseness,
  SettingsDto,
  SettingsPatchDto,
  Tone,
} from "../types/settings";

export function concisenessLabel(c: Conciseness): string {
  switch (c) {
    case "verbatim":
      return "原汁原味";
    case "light":
      return "轻度顺句";
    case "concise":
      return "干练精简";
  }
}

export function toneLabel(t: Tone): string {
  switch (t) {
    case "casual":
      return "活泼口语";
    case "balanced":
      return "平和适中";
    case "formal":
      return "正式严谨";
  }
}

export function normalizeBarHeights(values: number[]): number[] {
  const MIN_H = 8;
  const MAX_H = 92;
  const maxVal = Math.max(0, ...values);
  if (maxVal === 0) {
    return values.map(() => MIN_H);
  }
  return values.map((v) => {
    const ratio = Math.min(1, Math.max(0, v / maxVal));
    return Math.min(MAX_H, Math.max(MIN_H, Math.round(MIN_H + ratio * (MAX_H - MIN_H))));
  });
}

export function formatChartScaleTicks(values: number[]): [string, string, string] {
  const maxVal = Math.max(0, ...values);
  if (maxVal === 0) {
    return ["0 字", "", "0"];
  }
  const mid = Math.floor(maxVal / 2);
  return [`${maxVal} 字`, mid > 0 && mid < maxVal ? `${mid}` : "", "0"];
}

export function formatSavedDuration(secs: number): { value: string; unit: string } {
  if (secs < 60) {
    return { value: String(secs), unit: "秒" };
  }
  return { value: String(Math.floor(secs / 60)), unit: "分钟" };
}

export function shortDateLabel(ymd: string): string {
  const parts = ymd.split("-");
  if (parts.length === 3) {
    return `${parts[1]}/${parts[2]}`;
  }
  return ymd;
}

export function formatBytesHuman(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) {
    return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
  }
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(0)} MB`;
  }
  if (bytes >= 1024) {
    return `${(bytes / 1024).toFixed(0)} KB`;
  }
  return `${bytes} B`;
}

export function capabilityStatusLabel(status: CapabilityStatus): string {
  switch (status) {
    case "available":
      return "可用";
    case "unauthorized":
      return "未授权";
    case "unsupported":
      return "不支持";
    case "unknown":
      return "未知";
  }
}

export function toSettingsPatch(settings: SettingsDto): SettingsPatchDto {
  return {
    recording_max_secs: settings.recording_max_secs,
    draft_ttl_secs: settings.draft_ttl_secs,
    quick_paste_enabled: settings.quick_paste_enabled,
    window_level_paste: settings.window_level_paste,
    auto_expand_draft: settings.auto_expand_draft,
    audio_input_device: settings.audio_input_device,
    audio_fallback_to_default: settings.audio_fallback_to_default,
    model_dir: settings.model_dir,
    polish_enabled: settings.polish.configured ? settings.polish.enabled : null,
    style: { ...settings.style },
    features: { ...settings.features },
    glossary: {
      terms: [...settings.glossary.terms],
      aliases: { ...settings.glossary.aliases },
    },
  };
}
