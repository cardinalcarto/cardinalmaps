//! When services run: `calendar.txt` and `calendar_dates.txt`, counted by weekday.
//!
//! A trip counts once for each date it runs (the design's rule), within the survey window
//! ([`SurveyWindow`]). So a service is summarised by how many of the window's dates it runs on
//! each weekday, which is all the hour-of-week tables need.

use serde::{Deserialize, Serialize};

use crate::constants::WINDOW_DAYS;
use crate::time::Day;

/// A `calendar.txt` row: the weekdays (Monday first) a service runs between two dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Weekly {
    pub start: Day,
    /// Inclusive.
    pub end: Day,
    pub days: [bool; 7],
}

impl Weekly {
    /// Whether the calendar runs on any weekday at all.
    #[inline]
    pub fn runs_any_day(&self) -> bool {
        self.days.contains(&true)
    }

    /// Whether the weekly calendar alone runs on `day`.
    #[inline]
    pub fn runs(&self, day: Day) -> bool {
        self.start <= day && day <= self.end && self.days[day.weekday()]
    }
}

/// One service: its weekly calendar, if any, and its exceptions.
#[derive(Clone, Debug, Default)]
pub struct Service {
    pub weekly: Option<Weekly>,
    /// `calendar_dates.txt` rows: the date, and whether it is added (`true`) or removed.
    /// Sorted and deduplicated by [`Service::normalise`].
    pub exceptions: Vec<(Day, bool)>,
}

impl Service {
    /// Sorts the exceptions and keeps one per date. Where a feed both adds and removes the same
    /// date, which GTFS does not allow, the removal wins: counting a trip that may not run
    /// is the worse mistake.
    pub fn normalise(&mut self) {
        // Removals (false) sort before additions (true) on the same day, and dedup keeps the first.
        self.exceptions.sort_unstable();
        self.exceptions.dedup_by_key(|(day, _)| *day);
    }

    /// Whether the service runs on `day`. Requires [`Service::normalise`].
    pub fn runs(&self, day: Day) -> bool {
        match self.exceptions.binary_search_by_key(&day, |&(d, _)| d) {
            Ok(index) => self.exceptions[index].1,
            Err(_) => self.weekly.is_some_and(|weekly| weekly.runs(day)),
        }
    }

    /// The first date the service runs. Requires [`Service::normalise`].
    pub fn first_active(&self) -> Option<Day> {
        let added = self
            .exceptions
            .iter()
            .find(|&&(_, added)| added)
            .map(|&(day, _)| day);
        let weekly = self.weekly.filter(Weekly::runs_any_day).and_then(|weekly| {
            // A run of removed dates can only be as long as the removals, so this ends.
            let mut day = weekly.start;
            while day <= weekly.end {
                if self.runs(day) {
                    return Some(day);
                }
                day = Day(day.0 + 1);
            }
            None
        });
        min_option(added, weekly)
    }

    /// The last date the service runs. Requires [`Service::normalise`].
    pub fn last_active(&self) -> Option<Day> {
        let added = self
            .exceptions
            .iter()
            .rev()
            .find(|&&(_, added)| added)
            .map(|&(day, _)| day);
        let weekly = self.weekly.filter(Weekly::runs_any_day).and_then(|weekly| {
            let mut day = weekly.end;
            while day >= weekly.start {
                if self.runs(day) {
                    return Some(day);
                }
                day = Day(day.0 - 1);
            }
            None
        });
        max_option(added, weekly)
    }

    /// How many dates of the window the service runs on, by weekday (Monday first).
    /// Requires [`Service::normalise`].
    pub fn weekday_counts(&self, window: SurveyWindow) -> [u32; 7] {
        let mut counts = [0_u32; 7];
        if let Some(weekly) = self.weekly {
            let start = weekly.start.max(window.start);
            let end = weekly.end.min(window.end);
            if start <= end {
                let span = dates_by_weekday(start, end);
                for (count, (&runs, &dates)) in counts.iter_mut().zip(weekly.days.iter().zip(&span))
                {
                    if runs {
                        *count = dates;
                    }
                }
            }
        }
        for &(day, added) in &self.exceptions {
            if day < window.start || day > window.end {
                continue;
            }
            let base = self.weekly.is_some_and(|weekly| weekly.runs(day));
            let weekday = day.weekday();
            if added && !base {
                counts[weekday] += 1;
            } else if !added && base {
                counts[weekday] = counts[weekday].saturating_sub(1);
            }
        }
        counts
    }
}

fn min_option(a: Option<Day>, b: Option<Day>) -> Option<Day> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn max_option(a: Option<Day>, b: Option<Day>) -> Option<Day> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// How many dates in `start..=end` fall on each weekday (Monday first).
pub fn dates_by_weekday(start: Day, end: Day) -> [u32; 7] {
    let mut counts = [0_u32; 7];
    if end < start {
        return counts;
    }
    let days = u32::try_from(end.0 - start.0 + 1).unwrap_or(0);
    let weeks = days / 7;
    counts.fill(weeks);
    let first = start.weekday();
    for offset in 0..(days % 7) as usize {
        counts[(first + offset) % 7] += 1;
    }
    counts
}

/// The dates the survey counts trips over: one year of a feed's service.
///
/// It starts at the reference date (the planet build's date) and runs [`WINDOW_DAYS`],
/// cut short where the feed's bus service ends. A feed whose service starts after the
/// reference date starts the window there; only a feed whose service ended before the
/// reference date takes its last year instead. So a feed still running is weighted by the
/// timetable it runs from the reference date on, never by one it has replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurveyWindow {
    pub start: Day,
    /// Inclusive.
    pub end: Day,
}

impl SurveyWindow {
    /// The window for a feed whose bus services run from `first` to `last`.
    pub fn new(reference: Day, first: Day, last: Day) -> Self {
        if last < reference {
            let start = Day((last.0 - (WINDOW_DAYS - 1)).max(first.0));
            return Self { start, end: last };
        }
        let start = reference.max(first);
        let end = Day((start.0 + WINDOW_DAYS - 1).min(last.0));
        Self { start, end }
    }

    /// The window's length in weeks (fractional).
    pub fn weeks(self) -> f64 {
        f64::from(self.end.0 - self.start.0 + 1) / 7.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date;
    use proptest::prelude::*;

    fn day(text: &str) -> Day {
        parse_date(text).expect("a date")
    }

    fn weekdays_only(start: &str, end: &str) -> Weekly {
        Weekly {
            start: day(start),
            end: day(end),
            days: [true, true, true, true, true, false, false],
        }
    }

    #[test]
    fn counts_weekdays_with_exceptions() {
        // December 2026: Tuesday the 1st to Thursday the 31st.
        let mut service = Service {
            weekly: Some(weekdays_only("20261201", "20261231")),
            exceptions: vec![
                (day("20261225"), false), // Christmas, a Friday, removed.
                (day("20261226"), true),  // A Saturday, added.
                (day("20261227"), false), // A Sunday the calendar doesn't run: no effect.
                (day("20261201"), true),  // Already running: no effect.
            ],
        };
        service.normalise();
        let window = SurveyWindow {
            start: day("20261201"),
            end: day("20261231"),
        };
        // Mondays 7, 14, 21, 28; Tuesdays 1, 8, 15, 22, 29; Wednesdays 2..30 (5);
        // Thursdays 3..31 (5); Fridays 4, 11, 18 (25 removed); Saturday 26 added.
        assert_eq!(service.weekday_counts(window), [4, 5, 5, 5, 3, 1, 0]);
        assert_eq!(service.first_active(), Some(day("20261201")));
        assert_eq!(service.last_active(), Some(day("20261231")));
    }

    #[test]
    fn conflicting_exceptions_remove() {
        let mut service = Service {
            weekly: None,
            exceptions: vec![(day("20261202"), true), (day("20261202"), false)],
        };
        service.normalise();
        assert!(!service.runs(day("20261202")));
        assert_eq!(service.first_active(), None);
    }

    #[test]
    fn first_active_skips_removed_dates() {
        let mut service = Service {
            weekly: Some(weekdays_only("20261201", "20261204")),
            exceptions: vec![(day("20261201"), false), (day("20261202"), false)],
        };
        service.normalise();
        assert_eq!(service.first_active(), Some(day("20261203")));
        assert_eq!(service.last_active(), Some(day("20261204")));
    }

    #[test]
    fn window_follows_the_feed() {
        let reference = day("20261205");
        // A feed running for years from before the reference date: a year from it.
        let window = SurveyWindow::new(reference, day("20200101"), day("20991231"));
        assert_eq!(window.start, reference);
        assert_eq!(window.end.0 - window.start.0 + 1, WINDOW_DAYS);
        // A feed still running at the reference date that ends within a year: from the
        // reference date to its end, never back into the timetable it replaced.
        let window = SurveyWindow::new(reference, day("20260101"), day("20270301"));
        assert_eq!((window.start, window.end), (reference, day("20270301")));
        // Its last day is the reference date: that one day.
        let window = SurveyWindow::new(reference, day("20260101"), reference);
        assert_eq!((window.start, window.end), (reference, reference));
        // A feed whose service ended: its last year.
        let window = SurveyWindow::new(reference, day("20240101"), day("20250630"));
        assert_eq!(window.end, day("20250630"));
        assert_eq!(window.end.0 - window.start.0 + 1, WINDOW_DAYS);
        // A short feed that ended: all of it.
        let window = SurveyWindow::new(reference, day("20250101"), day("20250301"));
        assert_eq!(
            (window.start, window.end),
            (day("20250101"), day("20250301"))
        );
        // A feed starting after the reference date.
        let window = SurveyWindow::new(reference, day("20270101"), day("20270301"));
        assert_eq!(
            (window.start, window.end),
            (day("20270101"), day("20270301"))
        );
    }

    proptest! {
        #[test]
        fn weekday_counts_match_enumeration(
            start in 0_i32..3_000,
            length in 0_i32..800,
            mask in proptest::array::uniform7(any::<bool>()),
            exceptions in proptest::collection::vec((0_i32..900, any::<bool>()), 0..20),
            window_start in 0_i32..3_000,
            window_length in 0_i32..500,
        ) {
            let weekly = Weekly { start: Day(start), end: Day(start + length), days: mask };
            let mut service = Service {
                weekly: Some(weekly),
                exceptions: exceptions
                    .into_iter()
                    .map(|(offset, added)| (Day(start - 50 + offset), added))
                    .collect(),
            };
            service.normalise();
            let window = SurveyWindow {
                start: Day(window_start),
                end: Day(window_start + window_length),
            };
            let mut expected = [0_u32; 7];
            for d in window.start.0..=window.end.0 {
                if service.runs(Day(d)) {
                    expected[Day(d).weekday()] += 1;
                }
            }
            prop_assert_eq!(service.weekday_counts(window), expected);
            let active: Vec<i32> = (start - 60..start + 1_000)
                .filter(|&d| service.runs(Day(d)))
                .collect();
            prop_assert_eq!(service.first_active(), active.first().map(|&d| Day(d)));
            prop_assert_eq!(service.last_active(), active.last().map(|&d| Day(d)));
        }
    }
}
