//! Progress lines for the phases that take minutes on a planet.
//!
//! On a planet (some 210,000 tiles and 1.16 billion directed edges) surveying the tiles,
//! making, checking, and resetting the extract, and above all the first static match
//! each take from seconds to many minutes. Without a word while they run,
//! a slow conflator can't be told from a stuck one.
//! So each such phase logs a line when it starts, one at least every [`PROGRESS_EVERY`]
//! while it runs (how far along it is, and for how long), and one when it ends,
//! with its duration.
//!
//! A [`Progress`] is driven from one thread: the loop of a sequential phase calls
//! [`Progress::update`] as it goes (it only reads the clock, and logs when a line is due),
//! and a parallel phase's coordinating thread calls it as workers report.
//! Nothing is shared with the workers, so it adds no contention to hot loops.

use core::time::Duration;
use std::time::Instant;

/// The longest a phase runs without a progress line.
pub const PROGRESS_EVERY: Duration = Duration::from_secs(30);

/// Progress through one phase of `total` units of work; see the [module docs](self).
#[derive(Debug)]
pub struct Progress {
    phase: String,
    total: u64,
    unit: &'static str,
    started: Instant,
    /// When the next progress line is due.
    due: Instant,
    every: Duration,
}

impl Progress {
    /// Starts a phase of `total` `unit`s (a plural noun, "tiles") and logs that it started.
    pub fn start(phase: impl Into<String>, total: u64, unit: &'static str) -> Self {
        let progress = Self::start_at(phase, total, unit, Instant::now(), PROGRESS_EVERY);
        tracing::info!("{}", progress.start_line());
        progress
    }

    /// A phase started at `now`, with a line due every `every` (for tests; logs nothing).
    pub fn start_at(
        phase: impl Into<String>,
        total: u64,
        unit: &'static str,
        now: Instant,
        every: Duration,
    ) -> Self {
        Self {
            phase: phase.into(),
            total,
            unit,
            started: now,
            due: now + every,
            every,
        }
    }

    /// The line [`Progress::start`] logs.
    pub fn start_line(&self) -> String {
        format!("{}: started, {} {}", self.phase, self.total, self.unit)
    }

    /// Logs how far along the phase is, if a line is due: `done` units of the total.
    ///
    /// # Performance
    ///
    /// It reads the clock, and formats nothing unless a line is due;
    /// call it once per unit of work that takes at least a microsecond or so.
    #[inline]
    pub fn update(&mut self, done: u64) {
        self.update_with(done, String::new);
    }

    /// [`Progress::update`], with `detail` (made only when a line is due) after the counts.
    #[inline]
    pub fn update_with(&mut self, done: u64, detail: impl FnOnce() -> String) {
        if let Some(line) = self.line_at(done, Instant::now(), detail) {
            tracing::info!("{line}");
        }
    }

    /// The progress line due at `now`, if one is, and the next one then falls due
    /// a whole interval later.
    pub fn line_at(
        &mut self,
        done: u64,
        now: Instant,
        detail: impl FnOnce() -> String,
    ) -> Option<String> {
        if now < self.due {
            return None;
        }
        self.due = now + self.every;
        Some(format!(
            "{}: {} after {}{}",
            self.phase,
            self.counts(done),
            elapsed(now.saturating_duration_since(self.started)),
            detail()
        ))
    }

    /// How long until the next progress line is due (zero if one is due now),
    /// for a coordinating thread that waits on its workers.
    pub fn until_due(&self) -> Duration {
        self.due.saturating_duration_since(Instant::now())
    }

    /// Logs that the phase ended, with how long it took and `summary` after it,
    /// and returns how long it took.
    pub fn finish(self, summary: &str) -> Duration {
        let now = Instant::now();
        tracing::info!("{}", self.finish_line(now, summary));
        now.saturating_duration_since(self.started)
    }

    /// The line [`Progress::finish`] logs at `now`.
    pub fn finish_line(&self, now: Instant, summary: &str) -> String {
        format!(
            "{}: done, {} {} in {}{summary}",
            self.phase,
            self.total,
            self.unit,
            elapsed(now.saturating_duration_since(self.started))
        )
    }

    /// `done of total unit (percent)`.
    fn counts(&self, done: u64) -> String {
        if self.total == 0 {
            return format!("{done} {}", self.unit);
        }
        // Precision is no concern for a percentage in a log line.
        #[expect(clippy::cast_precision_loss, reason = "a percentage for a log line")]
        let percent = done as f64 / self.total as f64 * 100.0;
        format!("{done} of {} {} ({percent:.1}%)", self.total, self.unit)
    }
}

/// A duration for a log line: `12.3 s` under a minute, `4 min 05 s` above.
pub fn elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{:.1} s", duration.as_secs_f64())
    } else {
        format!("{} min {:02} s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_come_at_most_once_an_interval() {
        let t0 = Instant::now();
        let every = Duration::from_secs(30);
        let mut progress = Progress::start_at("surveying the tiles", 209_958, "tiles", t0, every);
        assert_eq!(
            progress.start_line(),
            "surveying the tiles: started, 209958 tiles"
        );
        // Nothing before the first interval has passed.
        for second in [0, 1, 29] {
            let at = t0 + Duration::from_secs(second);
            assert_eq!(progress.line_at(1000 * second, at, String::new), None);
        }
        let line = progress.line_at(52_489, t0 + Duration::from_secs(30), String::new);
        assert_eq!(
            line.as_deref(),
            Some("surveying the tiles: 52489 of 209958 tiles (25.0%) after 30.0 s")
        );
        // The next one a whole interval after the last line, not after the start.
        let late = t0 + Duration::from_millis(59_999);
        assert_eq!(progress.line_at(52_490, late, String::new), None);
        let line = progress.line_at(100_000, t0 + Duration::from_secs(90), || {
            "; matching 005 northbound".to_owned()
        });
        assert_eq!(
            line.as_deref(),
            Some(
                "surveying the tiles: 100000 of 209958 tiles (47.6%) after 1 min 30 s; \
                 matching 005 northbound"
            )
        );
        // A coordinating thread that stalls past several intervals gets one line, not a burst.
        let stalled = t0 + Duration::from_secs(400);
        assert!(progress.line_at(100_001, stalled, String::new).is_some());
        assert_eq!(
            progress.line_at(100_002, stalled + Duration::from_secs(1), String::new),
            None
        );
        assert_eq!(
            progress.finish_line(t0 + Duration::from_secs(1265), ""),
            "surveying the tiles: done, 209958 tiles in 21 min 05 s"
        );
        assert_eq!(
            progress.finish_line(t0 + Duration::from_millis(4250), "; 3 cached"),
            "surveying the tiles: done, 209958 tiles in 4.2 s; 3 cached"
        );
    }

    #[test]
    fn an_empty_phase_has_no_percentage() {
        let t0 = Instant::now();
        let mut progress = Progress::start_at("expanding", 0, "shortcuts", t0, Duration::ZERO);
        assert_eq!(
            progress.line_at(0, t0, String::new).as_deref(),
            Some("expanding: 0 shortcuts after 0.0 s")
        );
    }

    #[test]
    fn durations_read_as_seconds_or_minutes() {
        assert_eq!(elapsed(Duration::from_millis(250)), "0.2 s");
        assert_eq!(elapsed(Duration::from_millis(59_940)), "59.9 s");
        assert_eq!(elapsed(Duration::from_secs(60)), "1 min 00 s");
        assert_eq!(elapsed(Duration::from_secs(3725)), "62 min 05 s");
    }
}
