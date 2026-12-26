//! Host-side `setTimeout` queue.
//!
//! JavaScript's `setTimeout` cannot sleep: the callback is registered here and
//! [`super::runtime::ScriptEngine`] fires it once the QuickJS job queue has
//! drained, which is exactly the point where the promise can no longer make
//! progress on its own.

use std::time::Instant;

/// A queue of pending host timers, keyed by the id handed back to JavaScript.
#[derive(Clone, Debug, Default)]
pub struct HostTimers {
    entries: Vec<(Instant, u64)>,
}

impl HostTimers {
    /// Creates an empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedules `id` to become due at `due`.
    pub fn schedule(&mut self, due: Instant, id: u64) {
        self.entries.push((due, id));
    }

    /// Removes and returns every id that is due at `now`, earliest first.
    pub fn due_now(&mut self, now: Instant) -> Vec<u64> {
        let mut due: Vec<(Instant, u64)> = Vec::new();
        let mut pending: Vec<(Instant, u64)> = Vec::with_capacity(self.entries.len());

        for entry in self.entries.drain(..) {
            if entry.0 <= now {
                due.push(entry);
            } else {
                pending.push(entry);
            }
        }

        self.entries = pending;
        due.sort_by_key(|(at, id)| (*at, *id));
        due.into_iter().map(|(_, id)| id).collect()
    }

    /// Reports whether nothing is pending.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of pending timers.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Drops every pending entry for `id`, backing `clearTimeout`.
    pub fn clear(&mut self, id: u64) {
        self.entries.retain(|(_, pending)| *pending != id);
    }

    /// The earliest due instant, used to bound how long the host may idle.
    pub fn next_due(&self) -> Option<Instant> {
        self.entries.iter().map(|(at, _)| *at).min()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::HostTimers;

    #[test]
    fn due_now_returns_ready_timers_in_order() {
        let now = Instant::now();
        let mut timers = HostTimers::new();
        timers.schedule(now + Duration::from_millis(50), 2);
        timers.schedule(now, 1);

        assert_eq!(timers.due_now(now), vec![1]);
        assert_eq!(timers.len(), 1);
        assert_eq!(timers.due_now(now + Duration::from_millis(60)), vec![2]);
        assert!(timers.is_empty());
    }

    #[test]
    fn clear_drops_pending_entries() {
        let now = Instant::now();
        let mut timers = HostTimers::new();
        timers.schedule(now, 7);
        timers.clear(7);

        assert!(timers.is_empty());
        assert!(timers.due_now(now).is_empty());
    }

    #[test]
    fn next_due_reports_the_earliest_instant() {
        let now = Instant::now();
        let mut timers = HostTimers::new();
        timers.schedule(now + Duration::from_millis(30), 1);
        timers.schedule(now + Duration::from_millis(10), 2);

        assert_eq!(timers.next_due(), Some(now + Duration::from_millis(10)));
    }
}
