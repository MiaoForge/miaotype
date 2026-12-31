import type { SaveSettingsResultDto, SettingsDto } from "../types/settings";

export interface QueuedSaveOutcome {
  confirmed: SettingsDto;
  result: SaveSettingsResultDto;
  pendingCount: number;
}

export interface SerialSaveQueue {
  enqueue: (
    mutator: (base: SettingsDto) => SettingsDto,
    glossaryOnly: boolean,
    callbacks: {
      onApplied: (outcome: QueuedSaveOutcome) => void;
      onError: (err: unknown, confirmed: SettingsDto, pendingCount: number) => void;
    },
  ) => SettingsDto;
  currentConfirmed: () => SettingsDto;
  currentOptimistic: () => SettingsDto;
  pendingCount: () => number;
}

/**
 * Strictly serialized FIFO save queue that composes mutations against the latest
 * disk-confirmed snapshot so concurrent/rapid edits can never land out of order
 * and a single failed write cannot clobber unrelated edits.
 */
export function createSerialSaveQueue(
  initial: SettingsDto,
  persist: (next: SettingsDto, glossaryOnly: boolean, base: SettingsDto) => Promise<SaveSettingsResultDto>,
): SerialSaveQueue {
  let confirmed = initial;
  let optimistic = initial;
  let chain: Promise<void> = Promise.resolve();
  let pending: {
    mutator: (base: SettingsDto) => SettingsDto;
    glossaryOnly: boolean;
  }[] = [];

  const recomputeOptimistic = (): SettingsDto => {
    let cur = confirmed;
    for (const item of pending) {
      cur = item.mutator(cur);
    }
    optimistic = cur;
    return cur;
  };

  return {
    enqueue(mutator, glossaryOnly, callbacks) {
      const entry = { mutator, glossaryOnly };
      pending.push(entry);
      const nextOptimistic = recomputeOptimistic();

      chain = chain.then(async () => {
        const candidate = entry.mutator(confirmed);
        try {
          const result = await persist(candidate, entry.glossaryOnly, confirmed);
          confirmed = result.settings;
          pending = pending.filter((p) => p !== entry);
          recomputeOptimistic();
          callbacks.onApplied({
            confirmed,
            result,
            pendingCount: pending.length,
          });
        } catch (err) {
          pending = pending.filter((p) => p !== entry);
          const rolledBack = recomputeOptimistic();
          callbacks.onError(err, rolledBack, pending.length);
        }
      });

      return nextOptimistic;
    },
    currentConfirmed: () => confirmed,
    currentOptimistic: () => optimistic,
    pendingCount: () => pending.length,
  };
}
