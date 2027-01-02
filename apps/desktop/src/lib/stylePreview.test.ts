import { describe, expect, it, vi } from "vitest";
import {
  formatTryDictateScene,
  needsRemotePreviewConfirm,
  runGuardedTryDictateStart,
  shouldPollTryDictate,
} from "./stylePreview";

describe("stylePreview try-dictate helpers", () => {
  it("formats scene labels for try-dictate readouts", () => {
    expect(formatTryDictateScene("general")).toBe("通用");
    expect(formatTryDictateScene("ai_coding")).toBe("AI 编程");
    expect(formatTryDictateScene("linux")).toBe("Linux / 系统");
    expect(formatTryDictateScene("hardware")).toBe("硬件 / FPGA");
  });

  it("polls only while recording or transcribing", () => {
    expect(shouldPollTryDictate("recording")).toBe(true);
    expect(shouldPollTryDictate("transcribing")).toBe(true);
    expect(shouldPollTryDictate("idle")).toBe(false);
    expect(shouldPollTryDictate("done")).toBe(false);
    expect(shouldPollTryDictate("cancelled")).toBe(false);
    expect(shouldPollTryDictate("error")).toBe(false);
  });

  it("requires explicit confirmation before sending preview to an authorized remote endpoint", () => {
    expect(
      needsRemotePreviewConfirm({ enabled: true, is_remote: true, allow_remote: true }),
    ).toBe(true);
    expect(
      needsRemotePreviewConfirm({ enabled: true, is_remote: true, allow_remote: false }),
    ).toBe(false);
    expect(
      needsRemotePreviewConfirm({ enabled: true, is_remote: false, allow_remote: true }),
    ).toBe(false);
    expect(
      needsRemotePreviewConfirm({ enabled: false, is_remote: true, allow_remote: true }),
    ).toBe(false);
  });

  it("cancels only the stale generation when an older start resolves after a newer start", async () => {
    let seq = 0;
    let resolveFirst!: (snap: { generation: number }) => void;
    let resolveSecond!: (snap: { generation: number }) => void;
    const firstPromise = new Promise<{ generation: number }>((res) => {
      resolveFirst = res;
    });
    const secondPromise = new Promise<{ generation: number }>((res) => {
      resolveSecond = res;
    });
    const cancelledGens: number[] = [];
    const applied: number[] = [];
    const onError = vi.fn();

    const seq1 = ++seq;
    const t1 = runGuardedTryDictateStart({
      start: () => firstPromise,
      cancelGeneration: (g) => {
        cancelledGens.push(g);
      },
      isCurrent: () => seq === seq1,
      onSuccess: (s) => applied.push(s.generation),
      onError,
    });

    // User cancels/clears and launches a new start before start #1 resolves.
    const seq2 = ++seq;
    const t2 = runGuardedTryDictateStart({
      start: () => secondPromise,
      cancelGeneration: (g) => {
        cancelledGens.push(g);
      },
      isCurrent: () => seq === seq2,
      onSuccess: (s) => applied.push(s.generation),
      onError,
    });

    resolveSecond({ generation: 2 });
    expect(await t2).toBe(true);
    // Late start #1 arrives afterward -> cancels ONLY generation 1, never generation 2!
    resolveFirst({ generation: 1 });
    expect(await t1).toBe(false);

    expect(applied).toEqual([2]);
    expect(cancelledGens).toEqual([1]);
    expect(onError).not.toHaveBeenCalled();
  });
});
