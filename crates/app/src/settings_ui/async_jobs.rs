//! Background job runner for GTK settings pages with bounded timeouts and
//! monotonic generation tokens to discard stale completions.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::glib;

/// Monotonic generation token shared on the GTK main thread.
///
/// Each newly launched request calls [`GenerationGate::next`]; when a background
/// completion arrives later, [`GenerationGate::is_current`] returns `false` if a
/// newer request superseded it, ensuring late results never overwrite fresh UI state.
#[derive(Clone, Default)]
pub struct GenerationGate {
    current: Rc<Cell<u64>>,
}

impl GenerationGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance the generation counter and return the new token.
    pub fn next(&self) -> u64 {
        let next = self.current.get().wrapping_add(1);
        self.current.set(next);
        next
    }

    /// Return `true` only if `token` is still the latest issued generation.
    pub fn is_current(&self, token: u64) -> bool {
        self.current.get() == token
    }

    /// Invalidate any currently in-flight generation without starting a new job.
    pub fn invalidate(&self) {
        let _ = self.next();
    }
}

/// Terminal outcome of a bounded background task polled on the GTK main loop.
#[derive(Debug, PartialEq, Eq)]
pub enum AsyncJobOutcome<T> {
    Completed(T),
    TimedOut,
    Disconnected,
}

/// Pure deadline-aware channel poll helper (separated for deterministic unit testing).
pub fn poll_once_with_deadline<T>(
    rx: &mpsc::Receiver<T>,
    now: Instant,
    deadline: Instant,
) -> Option<AsyncJobOutcome<T>> {
    match rx.try_recv() {
        Ok(value) => Some(AsyncJobOutcome::Completed(value)),
        Err(mpsc::TryRecvError::Disconnected) => Some(AsyncJobOutcome::Disconnected),
        Err(mpsc::TryRecvError::Empty) => {
            if now >= deadline {
                Some(AsyncJobOutcome::TimedOut)
            } else {
                None
            }
        }
    }
}

/// Spawn `work` on a background thread and invoke `on_done` on the GTK main thread
/// unless superseded by a newer generation in `gate` or `timeout` elapses first.
pub fn run_bg_with_timeout<T, W, C>(gate: &GenerationGate, timeout: Duration, work: W, on_done: C)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    C: FnOnce(AsyncJobOutcome<T>) + 'static,
{
    let token = gate.next();
    let gate_poll = gate.clone();
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel::<T>();
    thread::spawn(move || {
        let _ = tx.send(work());
    });

    let mut callback = Some(on_done);
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if !gate_poll.is_current(token) {
            return glib::ControlFlow::Break;
        }
        if let Some(outcome) = poll_once_with_deadline(&rx, Instant::now(), deadline) {
            if gate_poll.is_current(token)
                && let Some(cb) = callback.take()
            {
                cb(outcome);
            }
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_gate_discards_superseded_tokens() {
        let gate = GenerationGate::new();
        let t1 = gate.next();
        assert!(gate.is_current(t1));
        let t2 = gate.next();
        assert!(!gate.is_current(t1));
        assert!(gate.is_current(t2));
        gate.invalidate();
        assert!(!gate.is_current(t2));
    }

    #[test]
    fn poll_once_with_deadline_distinguishes_completed_timeout_and_disconnect() {
        let now = Instant::now();
        let future = now + Duration::from_secs(5);
        let past = now;

        let (tx, rx) = mpsc::channel::<u32>();
        assert_eq!(poll_once_with_deadline(&rx, now, future), None);
        assert_eq!(
            poll_once_with_deadline(&rx, now, past),
            Some(AsyncJobOutcome::TimedOut)
        );
        tx.send(42).unwrap();
        assert_eq!(
            poll_once_with_deadline(&rx, now, past),
            Some(AsyncJobOutcome::Completed(42))
        );
        drop(tx);
        assert_eq!(
            poll_once_with_deadline(&rx, now, future),
            Some(AsyncJobOutcome::Disconnected)
        );
    }
}
