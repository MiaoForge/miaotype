import { describe, expect, it, vi } from "vitest";
import {
  createLearningSeqGate,
  runSequencedLearningAction,
  runSequencedLearningRefresh,
} from "./learning";
import { filterLearningRules } from "../pages/LearningPage";
import type { LearningRuleDto } from "../types/settings";

const SAMPLE_RULES: LearningRuleDto[] = [
  {
    from: "海普兰",
    to: "Hyprland",
    source: "draft_edit",
    source_label: "草稿编辑",
    state: "active",
    state_label: "已生效",
    count: 2,
    threshold: 2,
    last_seen_unix_ms: 1700000002000,
    last_seen_label: "2023-11-14 22:13:22 UTC",
    reason: "跨次无冲突修正，已作为自动叠加规则启用",
    scope: "全局词表叠加（手动优先）",
    auto_promotable: true,
  },
  {
    from: "code",
    to: "tool call",
    source: "clipboard_watch",
    source_label: "剪贴板观察",
    state: "candidate",
    state_label: "待确认",
    count: 1,
    threshold: 2,
    last_seen_unix_ms: 1700000003000,
    last_seen_label: "2023-11-14 22:13:23 UTC",
    reason: "歧义候选（不会自动晋升，请手动选择处理方式）",
    scope: "仅人工确认（绝不自动生效）",
    auto_promotable: false,
  },
  {
    from: "维瓦多",
    to: "Vivado",
    source: "draft_edit",
    source_label: "草稿编辑",
    state: "conflict",
    state_label: "已冻结(冲突)",
    count: 1,
    threshold: 2,
    last_seen_unix_ms: 1700000004000,
    last_seen_label: "2023-11-14 22:13:24 UTC",
    reason: "与手动词表冲突（手动优先，已冻结）",
    scope: "已冻结（不生效）",
    auto_promotable: false,
  },
  {
    from: "海帕兰",
    to: "HyperOS",
    source: "legacy_unknown",
    source_label: "历史未知来源",
    state: "ignored",
    state_label: "已忽略",
    count: 0,
    threshold: 2,
    last_seen_unix_ms: null,
    last_seen_label: "未知",
    reason: "用户已永久忽略，不会再次自动学习或复活",
    scope: "永久忽略（不生效）",
    auto_promotable: false,
  },
];

describe("filterLearningRules", () => {
  it("filters by lifecycle state tab", () => {
    expect(filterLearningRules(SAMPLE_RULES, "all", "")).toHaveLength(4);
    expect(filterLearningRules(SAMPLE_RULES, "active", "").map((r) => r.from)).toEqual([
      "海普兰",
    ]);
    expect(filterLearningRules(SAMPLE_RULES, "candidate", "").map((r) => r.from)).toEqual([
      "code",
    ]);
    expect(filterLearningRules(SAMPLE_RULES, "conflict", "").map((r) => r.from)).toEqual([
      "维瓦多",
    ]);
    expect(filterLearningRules(SAMPLE_RULES, "ignored", "").map((r) => r.from)).toEqual([
      "海帕兰",
    ]);
  });

  it("searches across terms, source labels, and reason text case-insensitively", () => {
    expect(filterLearningRules(SAMPLE_RULES, "all", "hyprland")).toHaveLength(1);
    expect(filterLearningRules(SAMPLE_RULES, "all", "剪贴板")).toHaveLength(1);
    expect(filterLearningRules(SAMPLE_RULES, "all", "不会自动晋升")).toHaveLength(1);
    expect(filterLearningRules(SAMPLE_RULES, "conflict", "手动")).toHaveLength(1);
    expect(filterLearningRules(SAMPLE_RULES, "active", "剪贴板")).toHaveLength(0);
  });
});

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("createLearningSeqGate", () => {
  it("ignores stale refresh responses resolving after a newer action", async () => {
    const gate = createLearningSeqGate();
    const slowRefresh = createDeferred<string>();
    const fastAction = createDeferred<string>();
    const applied: string[] = [];
    const errors: unknown[] = [];
    const settled = vi.fn();

    const refreshTask = runSequencedLearningRefresh(gate, () => slowRefresh.promise, {
      onSuccess: (v) => applied.push(`refresh:${v}`),
      onError: (e) => errors.push(e),
      onSettled: () => settled("refresh"),
    });
    const actionTask = runSequencedLearningAction(gate, () => fastAction.promise, {
      onSuccess: (v) => applied.push(`action:${v}`),
      onError: (e) => errors.push(e),
      onSettled: () => settled("action"),
    });

    fastAction.resolve("paused");
    expect(await actionTask).toBe(true);

    // Late initial refresh finishes after the user's action — must be discarded.
    slowRefresh.resolve("running");
    expect(await refreshTask).toBe(false);

    expect(applied).toEqual(["action:paused"]);
    expect(errors).toEqual([]);
    expect(settled).toHaveBeenCalledTimes(1);
    expect(settled).toHaveBeenCalledWith("action");
  });

  it("skips tab-switch refresh while an action is in-flight so action settles and applies", async () => {
    const gate = createLearningSeqGate();
    const pendingAction = createDeferred<string>();
    const applied: string[] = [];
    const errors: unknown[] = [];
    let busy = true;
    const refreshReq = vi.fn(() => Promise.resolve("stale-disk"));

    const actionTask = runSequencedLearningAction(gate, () => pendingAction.promise, {
      onSuccess: (v) => applied.push(`action:${v}`),
      onError: (e) => errors.push(e),
      onSettled: () => {
        busy = false;
      },
    });

    // User switches away and back to Learning tab while action is still in-flight.
    const skipped = await runSequencedLearningRefresh(gate, refreshReq, {
      onSuccess: (v) => applied.push(`refresh:${v}`),
      onError: (e) => errors.push(e),
    });
    expect(skipped).toBe(false);
    expect(refreshReq).not.toHaveBeenCalled();
    expect(busy).toBe(true);

    // Action resolves afterward: result applies and busy clears cleanly.
    pendingAction.resolve("cleared");
    expect(await actionTask).toBe(true);
    expect(busy).toBe(false);
    expect(applied).toEqual(["action:cleared"]);
    expect(errors).toEqual([]);
    expect(gate.hasPendingAction()).toBe(false);

    // Subsequent refresh after action finishes works normally.
    const after = await runSequencedLearningRefresh(gate, () => Promise.resolve("fresh"), {
      onSuccess: (v) => applied.push(`refresh:${v}`),
      onError: (e) => errors.push(e),
    });
    expect(after).toBe(true);
    expect(applied).toEqual(["action:cleared", "refresh:fresh"]);
  });

  it("ignores stale refresh errors after a newer request starts", async () => {
    const gate = createLearningSeqGate();
    const slowRefresh = createDeferred<string>();
    const fastRefresh = createDeferred<string>();
    const applied: string[] = [];
    const errors: unknown[] = [];

    const first = runSequencedLearningRefresh(gate, () => slowRefresh.promise, {
      onSuccess: (v) => applied.push(v),
      onError: (e) => errors.push(e),
    });
    const second = runSequencedLearningRefresh(gate, () => fastRefresh.promise, {
      onSuccess: (v) => applied.push(v),
      onError: (e) => errors.push(e),
    });

    fastRefresh.resolve("latest");
    expect(await second).toBe(true);

    slowRefresh.reject(new Error("stale network error"));
    expect(await first).toBe(false);

    expect(applied).toEqual(["latest"]);
    expect(errors).toEqual([]);
  });
});
