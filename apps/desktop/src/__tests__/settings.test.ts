import { describe, expect, it } from "vitest";
import { settingsApi } from "../lib/api";
import {
  formatBytesHuman,
  formatChartScaleTicks,
  formatSavedDuration,
  normalizeBarHeights,
  shortDateLabel,
  toSettingsPatch,
} from "../lib/format";
import { buildGlossaryRows } from "../lib/glossary";
import { createSerialSaveQueue } from "../lib/saveQueue";
import {
  filterObservedFillers,
  formatFillerObservationLabel,
  stylePreviewSample,
} from "../lib/stylePreview";

describe("settings pure helpers", () => {
  it("normalizes 7-day chart bar heights within [8, 92]", () => {
    expect(normalizeBarHeights([0, 0, 0])).toEqual([8, 8, 8]);
    expect(normalizeBarHeights([0, 50, 100])).toEqual([8, 50, 92]);
    expect(formatChartScaleTicks([0, 0])).toEqual(["0 字", "", "0"]);
    expect(formatChartScaleTicks([10, 100])).toEqual(["100 字", "50", "0"]);
    expect(formatSavedDuration(45)).toEqual({ value: "45", unit: "秒" });
    expect(formatSavedDuration(180)).toEqual({ value: "3", unit: "分钟" });
    expect(shortDateLabel("2027-01-01")).toBe("01/01");
    // Match `miaotype_core::format_bytes_human` binary-unit test fixtures.
    expect(formatBytesHuman(878_702_423)).toBe("838 MiB");
    expect(formatBytesHuman(2_497_281_120)).toBe("2.33 GiB");
    expect(formatBytesHuman(1_107_409_472)).toBe("1.03 GiB");
  });

  it("produces distinct deterministic outputs across all 5 conciseness tiers and 3 tones", () => {
    const concisenesses = ["verbatim", "light", "natural", "concise", "structured"] as const;
    const tones = ["casual", "balanced", "formal"] as const;
    const outputs = new Set<string>();
    for (const conciseness of concisenesses) {
      for (const tone of tones) {
        const sample = stylePreviewSample({
          conciseness,
          tone,
          semantic_formatting: true,
        });
        expect(sample.raw.length).toBeGreaterThan(0);
        expect(sample.output.length).toBeGreaterThan(0);
        expect(sample.output).toContain("staging");
        expect(sample.output).toContain("prod");
        outputs.add(sample.output);
      }
    }
    expect(outputs.size).toBeGreaterThanOrEqual(13);
  });

  it("deduplicates alias targets in All filter while keeping Terms filter independent", () => {
    const glossary = {
      terms: ["Qwen3", "SystemVerilog", "Typeless"],
      aliases: {
        昆山: "Qwen3",
        Typelise: "Typeless",
      },
    };
    const all = buildGlossaryRows(glossary, "all", "");
    expect(all).toHaveLength(3);
    expect(all.filter((r) => r.kind === "alias")).toHaveLength(2);
    expect(all.filter((r) => r.kind === "term")).toEqual([
      { kind: "term", term: "SystemVerilog" },
    ]);

    const onlyTerms = buildGlossaryRows(glossary, "terms", "");
    expect(onlyTerms).toHaveLength(3);

    const search = buildGlossaryRows(glossary, "all", "type");
    expect(search[0]).toEqual({ kind: "alias", from: "Typelise", to: "Typeless" });
  });

  it("updates style preview deterministically across combinations", () => {
    const light = stylePreviewSample({
      conciseness: "light",
      tone: "balanced",
      semantic_formatting: true,
    });
    expect(light.output).toContain("下周二");
    expect(light.output).toContain("别直接上 prod");

    const conciseFormal = stylePreviewSample({
      conciseness: "concise",
      tone: "formal",
      semantic_formatting: true,
    });
    expect(conciseFormal.output).toContain("切勿直接部署至 prod");

    const structuredNoBreak = stylePreviewSample({
      conciseness: "structured",
      tone: "balanced",
      semantic_formatting: false,
    });
    expect(structuredNoBreak.output).not.toContain("\n");
  });

  it("filters filler observations against manual list and formats real counts without thresholds", () => {
    const observations = [
      { word: "呃", count: 5, threshold: 2 },
      { word: " 就是说 ", count: 3, threshold: 2 },
      { word: "那个", count: 0, threshold: 2 },
      { word: "   ", count: 4, threshold: 2 },
    ];
    const filtered = filterObservedFillers(observations, ["就是说"]);
    expect(filtered).toEqual([{ word: "呃", count: 5, threshold: 2 }]);
    expect(formatFillerObservationLabel(filtered[0]!)).toBe("呃（5 次）");
    expect(formatFillerObservationLabel(filtered[0]!)).not.toContain("/");
  });

  it("omits secret fields from SettingsPatchDto and mock settings", async () => {
    const loaded = await settingsApi.getSettings();
    const rawJson = JSON.stringify(loaded);
    expect(rawJson).not.toContain('"api_key"');
    expect(rawJson).not.toContain('"api_key_env"');

    const patch = toSettingsPatch(loaded) as unknown as Record<string, unknown>;
    expect("api_key" in patch).toBe(false);
    expect("api_key_env" in patch).toBe(false);
    expect("endpoint" in patch).toBe(false);
    expect("allow_remote" in patch).toBe(false);
  });

  it("serializes concurrent saves and preserves valid edits when an earlier save fails", async () => {
    const initial = await settingsApi.getSettings();
    const order: string[] = [];
    let inFlight = 0;
    let maxInFlight = 0;
    let failFirst = true;

    const queue = createSerialSaveQueue(initial, async (next) => {
      inFlight += 1;
      maxInFlight = Math.max(maxInFlight, inFlight);
      order.push(`start:${next.style.conciseness}:${next.glossary.terms.length}`);
      await new Promise((r) => setTimeout(r, 15));
      inFlight -= 1;
      if (failFirst) {
        failFirst = false;
        order.push("fail:first");
        throw new Error("disk full");
      }
      order.push(`ok:${next.style.conciseness}:${next.glossary.terms.length}`);
      return {
        settings: next,
        reload_status: "reloaded",
        reload_message: null,
      };
    });

    const errors: unknown[] = [];
    const applied: string[] = [];

    // First edit changes style (will fail); second edit adds a glossary term (must survive!).
    queue.enqueue(
      (s) => ({ ...s, style: { ...s.style, conciseness: "concise" } }),
      false,
      {
        onApplied: () => applied.push("first"),
        onError: (err) => errors.push(err),
      },
    );
    queue.enqueue(
      (s) => ({
        ...s,
        glossary: {
          ...s.glossary,
          terms: [...s.glossary.terms, "SerialCheck"],
        },
      }),
      true,
      {
        onApplied: () => applied.push("second"),
        onError: (err) => errors.push(err),
      },
    );

    await new Promise((r) => setTimeout(r, 80));

    expect(maxInFlight).toBe(1);
    expect(errors).toHaveLength(1);
    expect(applied).toEqual(["second"]);
    expect(queue.pendingCount()).toBe(0);
    // Failed style edit rolled back to `light`, while valid glossary edit persisted!
    expect(queue.currentConfirmed().style.conciseness).toBe("light");
    expect(queue.currentConfirmed().glossary.terms).toContain("SerialCheck");
    expect(order[0]).toBe(`start:concise:${initial.glossary.terms.length}`);
    expect(order[1]).toBe("fail:first");
    expect(order[2]).toBe(`start:light:${initial.glossary.terms.length + 1}`);
  });
});
