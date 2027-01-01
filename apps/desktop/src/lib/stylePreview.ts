import type { StyleDto } from "../types/settings";

/** Zero-latency preview matching `miaotype_core::style_preview_sample`. */
export function stylePreviewSample(
  style: Pick<StyleDto, "conciseness" | "tone" | "semantic_formatting">,
): { raw: string; output: string } {
  const raw =
    "呃不过我觉得这个超时改成十五秒，呃不，五十秒应该还是要很多微调的，对了别碰 prod 啊";

  let output: string;
  if (style.conciseness === "verbatim") {
    output = style.semantic_formatting
      ? "不过我觉得这个超时改成十五秒，呃不，五十秒应该还是要很多微调的。\n对了，别碰 prod 啊。"
      : "不过我觉得这个超时改成十五秒，呃不，五十秒应该还是要很多微调的，对了别碰 prod 啊。";
  } else if (style.conciseness === "concise") {
    if (style.tone === "formal") {
      output = "建议将超时调整为 50 秒，仍需多轮微调。请勿修改 prod 环境。";
    } else if (style.tone === "casual") {
      output = "我觉得超时改 50 秒，后面还得再微调不少，先别碰 prod～";
    } else {
      output = "超时改为 50 秒，预计仍需较多微调；请不要修改 prod。";
    }
  } else {
    if (style.tone === "formal") {
      output = "我认为将该超时调整为 50 秒后，仍需要进行较多微调；另外请勿修改 prod 环境。";
    } else if (style.tone === "casual") {
      output = "不过我觉得超时改成 50 秒，应该还是要很多微调的。对了，别碰 prod 哈。";
    } else {
      output = "不过我觉得超时改成 50 秒，应该还是要很多微调的。另外，别碰 prod。";
    }
  }

  if (!style.semantic_formatting) {
    output = output.replace(/\n/g, " ");
  }

  return { raw, output };
}
