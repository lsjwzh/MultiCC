//! Per-operation retry backoff for cross-machine reconciliation.
//!
//! Recovery used to probe every non-terminal dispatch on a fixed two second
//! tick, so one powered-off peer with a handful of unfinished operations
//! produced a permanent HTTP retry storm. The ladder below keeps the first
//! retries prompt and then widens to two minutes per operation, and lets the
//! loop itself idle while nothing is due.
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

/// Consecutive-failure ladder in seconds; the last entry is the ceiling.
const LADDER: [u64; 4] = [2, 8, 30, 120];
/// Operations not seen in a batch for this long are forgotten (deleted rows).
const FORGET_AFTER: Duration = Duration::from_secs(900);
/// Longest the loop may sleep while every known operation is backing off.
pub(crate) const MAX_IDLE: Duration = Duration::from_secs(30);
/// Shortest recovery tick; identical to the original fixed poll.
pub(crate) const MIN_IDLE: Duration = Duration::from_secs(2);

/// Delay owed after `failures` consecutive failures (`failures >= 1`).
pub(crate) fn delay(failures: u32) -> Duration {
    let index = (failures.max(1) as usize - 1).min(LADDER.len() - 1);
    Duration::from_secs(LADDER[index])
}

struct Entry {
    failures: u32,
    next_attempt: Instant,
    seen: Instant,
}

#[derive(Default)]
pub(crate) struct Backoff {
    entries: HashMap<String, Entry>,
}

impl Backoff {
    /// True when the operation may be probed now. Unknown operations are due,
    /// so a freshly created or newly recovered dispatch is never delayed.
    pub(crate) fn due(&mut self, id: &str, now: Instant) -> bool {
        match self.entries.get_mut(id) {
            Some(entry) => {
                entry.seen = now;
                entry.next_attempt <= now
            }
            None => true,
        }
    }

    /// Success clears the operation's history; failure widens its window.
    pub(crate) fn record(&mut self, id: &str, ok: bool, now: Instant) {
        if ok {
            self.entries.remove(id);
            return;
        }
        let failures = self
            .entries
            .get(id)
            .map_or(0, |entry| entry.failures)
            .saturating_add(1);
        self.entries.insert(
            id.to_owned(),
            Entry {
                failures,
                next_attempt: now + delay(failures),
                seen: now,
            },
        );
    }

    /// How long the loop may sleep: until the earliest pending retry, clamped
    /// to the tick range. With nothing backing off this is the original tick.
    pub(crate) fn idle(&self, now: Instant) -> Duration {
        self.entries
            .values()
            .map(|entry| entry.next_attempt)
            .min()
            .map(|at| at.saturating_duration_since(now))
            .unwrap_or(MIN_IDLE)
            .clamp(MIN_IDLE, MAX_IDLE)
    }

    /// Drop operations that stopped appearing in the outgoing batches. Called
    /// once per completed pass so the map cannot grow with retention deletes.
    pub(crate) fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.seen) < FORGET_AFTER);
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_widens_then_caps_at_two_minutes() {
        assert_eq!(delay(0), Duration::from_secs(2));
        assert_eq!(delay(1), Duration::from_secs(2));
        assert_eq!(delay(2), Duration::from_secs(8));
        assert_eq!(delay(3), Duration::from_secs(30));
        assert_eq!(delay(4), Duration::from_secs(120));
        assert_eq!(delay(99), Duration::from_secs(120));
        assert_eq!(delay(u32::MAX), Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreachable_operation_is_probed_on_the_ladder_not_every_tick() {
        let mut backoff = Backoff::default();
        let start = Instant::now();
        assert!(backoff.due("op", start), "a new operation is always due");
        backoff.record("op", false, start);

        // The original loop would retry at +2s, +4s, +6s ... forever. Walk the
        // ladder instead and count the probes a two-second tick would make.
        let mut probes = 0;
        let mut elapsed = Duration::ZERO;
        while elapsed < Duration::from_secs(600) {
            elapsed += MIN_IDLE;
            tokio::time::advance(MIN_IDLE).await;
            let now = Instant::now();
            if backoff.due("op", now) {
                probes += 1;
                backoff.record("op", false, now);
            }
        }
        // 2s, +8s, +30s, then every 120s over ten minutes.
        assert_eq!(probes, 7, "ladder must throttle an unreachable peer");
    }

    #[tokio::test(start_paused = true)]
    async fn recovery_resets_the_window_and_the_loop_idles_while_backing_off() {
        let mut backoff = Backoff::default();
        backoff.record("op", false, Instant::now());
        backoff.record("op", false, Instant::now());
        backoff.record("op", false, Instant::now());
        // Third failure owes 30s, so the loop may sleep its full idle budget.
        assert_eq!(backoff.idle(Instant::now()), MAX_IDLE);
        assert!(!backoff.due("op", Instant::now()));

        tokio::time::advance(Duration::from_secs(30)).await;
        assert!(backoff.due("op", Instant::now()));
        backoff.record("op", true, Instant::now());
        assert_eq!(backoff.tracked(), 0, "success forgets the operation");
        assert_eq!(
            backoff.idle(Instant::now()),
            MIN_IDLE,
            "an idle-free loop keeps the original tick"
        );
        assert!(backoff.due("op", Instant::now()));
        backoff.record("op", false, Instant::now());
        assert_eq!(
            backoff.idle(Instant::now()),
            Duration::from_secs(2),
            "the ladder restarts from the top after a success"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn forgotten_operations_do_not_accumulate() {
        let mut backoff = Backoff::default();
        backoff.record("gone", false, Instant::now());
        backoff.record("live", false, Instant::now());
        tokio::time::advance(FORGET_AFTER + Duration::from_secs(1)).await;
        backoff.due("live", Instant::now());
        backoff.prune(Instant::now());
        assert_eq!(
            backoff.tracked(),
            1,
            "only the still-listed operation stays"
        );
        assert!(backoff.due("gone", Instant::now()));
    }
}
