export * from "./generated";
export type { CapabilityEntry as CapabilityEntryDto, PlatformCapabilityReport as PlatformCapabilityReportDto } from "./generated";

export type SettingsPageId =
  | "overview"
  | "style"
  | "shortcuts"
  | "glossary"
  | "learning"
  | "models"
  | "general";

export interface MicTestLevelPayload {
  current_rms: number;
  peak_rms: number;
  elapsed_ms: number;
  got_frame: boolean;
}

export interface ModelDownloadProgressPayload {
  id: string;
  downloaded_bytes: number;
  total_bytes: number;
  stage: string;
}

export interface UpdateProgressPayload {
  downloaded_bytes: number;
  total_bytes: number;
  stage: string;
}
