//! When a feed is next refreshed.
//!
//! Each feed has its own schedule, so a slow or failing feed never holds up another.
//! A healthy feed is due one interval after its last refresh *started*:
//! measuring from the start keeps the cadence steady whatever a refresh takes,
//! and a refresh that overran its interval is followed at once, not by a burst of catch-up.
//! A failing feed is retried with exponential backoff, from 15 seconds to 5 minutes,
//! and a feed the provider refuses (403) or throttles (429) waits the full 5 minutes at once:
//! asking again sooner is what the provider just objected to.

use core::time::Duration;
use std::time::Instant;

/// The wait after a first failure.
pub const RETRY_BASE: Duration = Duration::from_secs(15);
/// The longest wait after a failure.
pub const RETRY_MAX: Duration = Duration::from_mins(5);

/// How a refresh ended, as far as the schedule cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    Failed,
    /// The provider answered 403 or 429.
    Refused,
}

/// How long to wait after the `failures`th failure in a row (1 for the first).
pub fn retry_delay(failures: u32) -> Duration {
    // 15, 30, 60, 120, 240, then 300 seconds.
    let doublings = failures.saturating_sub(1).min(5);
    RETRY_BASE.saturating_mul(1 << doublings).min(RETRY_MAX)
}

/// One feed's schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    interval: Duration,
    failures: u32,
}

impl Schedule {
    /// The schedule of a feed refreshed every `interval`.
    pub const fn new(interval: Duration) -> Self {
        Self {
            interval,
            failures: 0,
        }
    }

    /// How many refreshes have failed in a row.
    pub const fn failures(&self) -> u32 {
        self.failures
    }

    /// Records a refresh that started at `started` and ended at `finished`,
    /// and says when the next is due.
    pub fn next(&mut self, outcome: Outcome, started: Instant, finished: Instant) -> Instant {
        match outcome {
            Outcome::Succeeded => {
                self.failures = 0;
                (started + self.interval).max(finished)
            }
            Outcome::Failed => {
                self.failures = self.failures.saturating_add(1);
                finished + retry_delay(self.failures)
            }
            Outcome::Refused => {
                self.failures = self.failures.saturating_add(1);
                finished + RETRY_MAX
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn retries_back_off_from_15_seconds_to_5_minutes() {
        let delays: Vec<u64> = (1..=8).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(delays, vec![15, 30, 60, 120, 240, 300, 300, 300]);
        // Zero failures is never asked for, and is no shorter than the first.
        assert_eq!(retry_delay(0), secs(15));
        assert_eq!(retry_delay(u32::MAX), secs(300));
    }

    #[test]
    fn a_healthy_feed_is_due_one_interval_after_it_started() {
        let mut schedule = Schedule::new(secs(60));
        let t0 = Instant::now();
        assert_eq!(
            schedule.next(Outcome::Succeeded, t0, t0 + secs(2)),
            t0 + secs(60)
        );
        // However long the refresh took.
        assert_eq!(
            schedule.next(Outcome::Succeeded, t0, t0 + secs(59)),
            t0 + secs(60)
        );
    }

    #[test]
    fn an_overrun_is_followed_at_once_without_catching_up() {
        let mut schedule = Schedule::new(secs(60));
        let t0 = Instant::now();
        // The refresh took 150 seconds: the next starts now, and the one after a full
        // interval after that, not the two that were "missed" in a burst.
        let due = schedule.next(Outcome::Succeeded, t0, t0 + secs(150));
        assert_eq!(due, t0 + secs(150));
        assert_eq!(
            schedule.next(Outcome::Succeeded, due, due + secs(1)),
            due + secs(60)
        );
    }

    #[test]
    fn failures_back_off_from_when_they_ended_and_success_resets_them() {
        let mut schedule = Schedule::new(secs(60));
        let t0 = Instant::now();
        let ended = t0 + secs(30);
        assert_eq!(schedule.next(Outcome::Failed, t0, ended), ended + secs(15));
        assert_eq!(schedule.next(Outcome::Failed, t0, ended), ended + secs(30));
        assert_eq!(schedule.next(Outcome::Failed, t0, ended), ended + secs(60));
        assert_eq!(schedule.failures(), 3);
        assert_eq!(
            schedule.next(Outcome::Succeeded, t0, t0 + secs(1)),
            t0 + secs(60)
        );
        assert_eq!(schedule.failures(), 0);
        assert_eq!(schedule.next(Outcome::Failed, t0, ended), ended + secs(15));
    }

    #[test]
    fn a_long_outage_settles_at_5_minutes() {
        let mut schedule = Schedule::new(secs(60));
        let t0 = Instant::now();
        let mut last = Duration::ZERO;
        for _ in 0..100 {
            last = schedule.next(Outcome::Failed, t0, t0) - t0;
        }
        assert_eq!(last, secs(300));
    }

    #[test]
    fn a_refusal_waits_the_longest_at_once() {
        let mut schedule = Schedule::new(secs(60));
        let t0 = Instant::now();
        assert_eq!(
            schedule.next(Outcome::Refused, t0, t0 + secs(1)),
            t0 + secs(301)
        );
        assert_eq!(schedule.failures(), 1);
        // An ordinary failure after it continues the backoff from the count so far.
        assert_eq!(schedule.next(Outcome::Failed, t0, t0), t0 + secs(30));
    }
}
