/**
 * Monotonic request sequence gate ensuring:
 * 1. Older in-flight refreshes can never overwrite newer action results or errors.
 * 2. A refresh triggered by tab switching while a write action is in-flight is
 *    skipped instead of preempting the action or suppressing its `onSettled` cleanup.
 */
export interface LearningSeqGate {
  next: () => number;
  isCurrent: (seq: number) => boolean;
  current: () => number;
  hasPendingAction: () => boolean;
  beginAction: () => { seq: number; finish: () => void };
  tryBeginRefresh: () => number | null;
}

export function createLearningSeqGate(): LearningSeqGate {
  let seq = 0;
  let activeActions = 0;
  return {
    next: () => {
      seq += 1;
      return seq;
    },
    isCurrent: (candidate: number) => candidate === seq,
    current: () => seq,
    hasPendingAction: () => activeActions > 0,
    beginAction: () => {
      activeActions += 1;
      seq += 1;
      const actionSeq = seq;
      let finished = false;
      return {
        seq: actionSeq,
        finish: () => {
          if (!finished) {
            finished = true;
            activeActions = Math.max(0, activeActions - 1);
          }
        },
      };
    },
    tryBeginRefresh: () => {
      if (activeActions > 0) {
        return null;
      }
      seq += 1;
      return seq;
    },
  };
}

export interface SequencedCallbacks<T> {
  onSuccess: (value: T) => void;
  onError: (error: unknown) => void;
  onSettled?: () => void;
}

/**
 * Execute a read-only refresh guarded by `gate`.
 * If a write action is currently in-flight, the refresh is skipped immediately
 * without advancing the sequence or touching busy/error state.
 */
export async function runSequencedLearningRefresh<T>(
  gate: LearningSeqGate,
  request: () => Promise<T>,
  callbacks: SequencedCallbacks<T>,
): Promise<boolean> {
  const seq = gate.tryBeginRefresh();
  if (seq === null) {
    return false;
  }
  try {
    const value = await request();
    if (!gate.isCurrent(seq)) {
      return false;
    }
    callbacks.onSuccess(value);
    return true;
  } catch (err) {
    if (!gate.isCurrent(seq)) {
      return false;
    }
    callbacks.onError(err);
    return true;
  } finally {
    if (gate.isCurrent(seq)) {
      callbacks.onSettled?.();
    }
  }
}

/**
 * Execute a write action guarded by `gate`.
 * Invalidates any older in-flight refresh, blocks newer refreshes from preempting
 * it, and **always** runs `onSettled` so `learningBusy` can never get stuck.
 */
export async function runSequencedLearningAction<T>(
  gate: LearningSeqGate,
  request: () => Promise<T>,
  callbacks: SequencedCallbacks<T>,
): Promise<boolean> {
  const handle = gate.beginAction();
  try {
    const value = await request();
    if (!gate.isCurrent(handle.seq)) {
      return false;
    }
    callbacks.onSuccess(value);
    return true;
  } catch (err) {
    if (!gate.isCurrent(handle.seq)) {
      return false;
    }
    callbacks.onError(err);
    return true;
  } finally {
    handle.finish();
    callbacks.onSettled?.();
  }
}

/** Backward-compatible helper for generic sequenced requests. */
export async function runSequencedLearningRequest<T>(
  gate: LearningSeqGate,
  request: () => Promise<T>,
  callbacks: SequencedCallbacks<T>,
): Promise<boolean> {
  return runSequencedLearningRefresh(gate, request, callbacks);
}
