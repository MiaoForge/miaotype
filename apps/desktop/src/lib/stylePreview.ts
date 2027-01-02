import type { FillerObservationDto, StyleDto } from "../types/settings";

/**
 * Filter stats-only filler observations from `learning.json`, omitting blank/zero entries
 * and words already present in the user's manual `remove_fillers` list (trimmed match).
 */
export function filterObservedFillers(
  observations: FillerObservationDto[],
  manualRemoveFillers: string[],
): FillerObservationDto[] {
  const manualSet = new Set(manualRemoveFillers.map((w) => w.trim()).filter(Boolean));
  return observations.filter((obs) => {
    const word = obs.word.trim();
    return word.length > 0 && obs.count > 0 && !manualSet.has(word);
  });
}

/** Display label showing real observed count without any auto-promotion threshold. */
export function formatFillerObservationLabel(obs: Pick<FillerObservationDto, "word" | "count">): string {
  return `${obs.word.trim()}（${obs.count} 次）`;
}

/** Zero-latency static illustrative preview (not live LLM output). */
export function stylePreviewSample(
  style: Pick<StyleDto, "conciseness" | "tone" | "semantic_formatting">,
): { raw: string; output: string } {
  const raw =
    "呃，我觉得我觉得这个版本大概下周二能发吧，不过 staging 还是要先压测一下，别直接上 prod。";

  let output: string;
  switch (style.conciseness) {
    case "verbatim":
      if (style.tone === "formal") {
        output =
          "我觉得我觉得这个版本大概下周二能发布吧，不过 staging 还是要先压测一下，不要直接上 prod。";
      } else if (style.tone === "casual") {
        output =
          "我觉得我觉得这个版本大概下周二能发吧，不过 staging 还是要先压测一下，别直接上 prod。";
      } else {
        output =
          "我觉得我觉得这个版本大概下周二能发吧，不过 staging 还是要先压测一下，不要直接上 prod。";
      }
      break;
    case "natural":
      if (style.tone === "formal") {
        output =
          "我判断该版本预计下周二发布。不过 staging 仍需先行压测，请勿直接部署至 prod。";
      } else if (style.tone === "casual") {
        output =
          "我觉得这版下周二大概能发吧；不过 staging 还是得先压测一下，别直接上 prod。";
      } else {
        output =
          "我觉得这个版本大概下周二能发。不过 staging 还是要先压测一下，不要直接上 prod。";
      }
      break;
    case "concise":
      if (style.tone === "formal") {
        output = "该版本预计下周二发布；请先对 staging 进行压测，切勿直接部署至 prod。";
      } else if (style.tone === "casual") {
        output = "这版下周二大概能发，staging 先压测一下，别直接上 prod。";
      } else {
        output = "这个版本预计下周二发布；staging 先压测，不要直接上 prod。";
      }
      break;
    case "structured":
      if (style.tone === "formal") {
        output = style.semantic_formatting
          ? "该版本预计下周二发布：\n- 请先对 staging 进行压测\n- 切勿直接部署至 prod"
          : "该版本预计下周二发布：请先对 staging 进行压测，切勿直接部署至 prod。";
      } else if (style.tone === "casual") {
        output = style.semantic_formatting
          ? "这版下周二大概能发。\n- staging 先压测一下\n- 别直接上 prod"
          : "这版下周二大概能发。staging 先压测一下，别直接上 prod。";
      } else {
        output = style.semantic_formatting
          ? "这个版本预计下周二发布：\n- staging 先压测\n- 不要直接上 prod"
          : "这个版本预计下周二发布：staging 先压测，不要直接上 prod。";
      }
      break;
    case "light":
    default:
      if (style.tone === "formal") {
        output =
          "我判断这个版本预计下周二可以发布，不过 staging 仍需先压测一下，请勿直接上 prod。";
      } else if (style.tone === "casual") {
        output = "我觉得这个版本下周二大概能发吧，不过 staging 得先压测一下，别直接上 prod。";
      } else {
        output = "我觉得这个版本下周二大概能发，不过 staging 还是先压测一下，别直接上 prod。";
      }
      break;
  }

  if (!style.semantic_formatting) {
    output = output.replace(/\n/g, " ");
  }

  return { raw, output };
}

export function formatTryDictateScene(scene: string): string {
  switch (scene) {
    case "ai_coding":
      return "AI 编程";
    case "linux":
      return "Linux / 系统";
    case "hardware":
      return "硬件 / FPGA";
    default:
      return "通用";
  }
}

export function shouldPollTryDictate(phase: string): boolean {
  return phase === "recording" || phase === "transcribing";
}

export function needsRemotePreviewConfirm(polish: {
  enabled: boolean;
  is_remote: boolean;
  allow_remote: boolean;
}): boolean {
  return Boolean(polish.enabled && polish.is_remote && polish.allow_remote);
}

/**
 * Guard an async `startTryDictate` call with a monotonic sequence token so a late
 * response from an older start only cancels **its own** generation (never a newer
 * session started in the meantime).
 */
export async function runGuardedTryDictateStart<T extends { generation: number }>(opts: {
  start: () => Promise<T>;
  cancelGeneration: (generation: number) => Promise<void> | void;
  isCurrent: () => boolean;
  onSuccess: (snap: T) => void;
  onError: (err: unknown) => void;
  onSettled?: () => void;
}): Promise<boolean> {
  try {
    const snap = await opts.start();
    if (opts.isCurrent()) {
      opts.onSuccess(snap);
      return true;
    }
    await opts.cancelGeneration(snap.generation);
    return false;
  } catch (err) {
    if (opts.isCurrent()) {
      opts.onError(err);
      return true;
    }
    return false;
  } finally {
    if (opts.isCurrent()) {
      opts.onSettled?.();
    }
  }
}

/** A finished take is the initial source. Never silently substitute a sample for a cleared take. */
export function comparisonInput(
  manualText: string,
  take: { phase: string; original_text: string | null } | null,
  editedTake: string | null,
  useManual: boolean,
) {
  const hasTake = take?.phase === "done" && Boolean(take.original_text);
  const usingTake = hasTake && !useManual;
  return { hasTake, usingTake, text: usingTake ? editedTake ?? take.original_text ?? "" : manualText };
}
