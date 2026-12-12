//! Patterns and how their scheduled time varies over the week.
//!
//! A **pattern** is one merged stretch of one stop sequence: the same first and last timepoint
//! and the same stops between. Each trip that runs it adds its scheduled seconds at the hour of
//! the week it leaves the first timepoint, once for each date it runs in the survey window.
//! From those, a pattern's time at an hour of the week is the median over its trips.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::constants::{
    ASSUMED_DWELL_S, DWELL_CAP_SHARE, GRID_RATIOS, LIGHT_FASTEST_PERCENT, LIGHT_MIN_HOURS,
    LIGHT_NEIGHBOUR_HOURS, NIGHT_HOURS, PEAK_HOURS, RATIO_BIN, VARIES_MIN_RATIO,
};
use crate::stats::{Histogram, median, weighted_median_sorted};

/// An hour of the week, Monday 00:00–01:00 being 0 and Sunday 23:00–24:00 being 167.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HourOfWeek(pub u8);

impl HourOfWeek {
    /// The hour a trip is at, given its service date's weekday (Monday 0) and the seconds since
    /// the service day began, which may pass 24 hours into the next day.
    pub fn new(service_weekday: usize, seconds: i64) -> Self {
        let weekday = i64::try_from(service_weekday).unwrap_or(0);
        let day = (weekday + seconds.div_euclid(86_400)).rem_euclid(7);
        let hour = seconds.rem_euclid(86_400) / 3_600;
        // day is in 0..7 and hour in 0..24, so the hour of the week is in 0..168.
        Self(u8::try_from(day * 24 + hour).unwrap_or(0))
    }

    /// The day of the week, Monday 0.
    #[inline]
    pub fn day(self) -> u8 {
        self.0 / 24
    }

    /// The hour of the day, 0–23.
    #[inline]
    pub fn hour(self) -> u8 {
        self.0 % 24
    }

    /// Whether the hour is on a weekday (Monday to Friday).
    #[inline]
    pub fn is_weekday(self) -> bool {
        self.day() < 5
    }

    /// Whether the hour is a weekday peak hour ([`PEAK_HOURS`]).
    #[inline]
    pub fn is_peak(self) -> bool {
        self.is_weekday() && PEAK_HOURS.contains(&self.hour())
    }

    /// Whether the hour is a weekday night hour ([`NIGHT_HOURS`]).
    #[inline]
    pub fn is_night(self) -> bool {
        self.is_weekday() && NIGHT_HOURS.contains(&self.hour())
    }
}

/// The hours of the week a trip leaves a stop, and the trip-dates at each: once for each date
/// its service runs (`weekday_dates`, Monday first) and each trip the row stands for (`offsets`
/// from the trip's own times, in seconds; `[0]` for a trip not given by frequency), at the hour
/// the stop's time `leaves` (seconds since the service day began) puts it on.
///
/// This is how the survey counts a trip at a pattern, and how stage 3 times it, so both weigh
/// the same trips the same way.
#[inline]
pub fn trip_hours(
    weekday_dates: &[u32; 7],
    offsets: &[i64],
    leaves: i32,
    mut add: impl FnMut(HourOfWeek, u64),
) {
    for (weekday, &count) in weekday_dates.iter().enumerate() {
        if count == 0 {
            continue;
        }
        for &offset in offsets {
            add(
                HourOfWeek::new(weekday, i64::from(leaves) + offset),
                u64::from(count),
            );
        }
    }
}

/// What a pattern is, apart from its times.
#[derive(Clone, Copy, Debug, Default)]
pub struct PatternInfo {
    /// The agency of the trips that run it (an index into the feed's agencies).
    pub agency: u32,
    /// The stop index of its first timepoint.
    pub first_stop: u32,
    /// Stops strictly between its two timepoints: where a bus may dwell inside the stretch.
    pub interior_stops: u32,
    /// Trips (rows of `trips.txt`) that run it, and their scheduled seconds summed.
    pub trips: u64,
    pub seconds: u64,
    /// Scheduled bus kilometres per week on it.
    pub weekly_km: f64,
}

/// Every pattern of a feed and its trips' times.
#[derive(Default)]
pub struct PatternTable {
    /// The agency followed by the stops.
    keys: HashMap<Box<[u32]>, u32>,
    pub patterns: Vec<PatternInfo>,
    /// (pattern, hour of week, scheduled seconds) to how many trip-dates.
    times: HashMap<(u32, HourOfWeek, u32), u64>,
    key: Vec<u32>,
}

impl PatternTable {
    /// The pattern of an agency's stop sequence (its stops, first and last timepoints
    /// included), numbered in the order first seen. Two agencies running the same stops
    /// have two patterns, so each agency's evidence stays its own.
    pub fn pattern(&mut self, agency: u32, stops: &[u32]) -> u32 {
        self.key.clear();
        self.key.push(agency);
        self.key.extend_from_slice(stops);
        if let Some(&id) = self.keys.get(self.key.as_slice()) {
            return id;
        }
        let id = u32::try_from(self.patterns.len()).unwrap_or(u32::MAX);
        self.keys.insert(self.key.as_slice().into(), id);
        self.patterns.push(PatternInfo {
            agency,
            first_stop: stops.first().copied().unwrap_or(0),
            interior_stops: u32::try_from(stops.len().saturating_sub(2)).unwrap_or(u32::MAX),
            ..PatternInfo::default()
        });
        id
    }

    /// A pattern numbered next, with no stop sequence to find it by: for a later stage's own
    /// units (stage 3 times a pattern on each of its shapes apart), summarised exactly as the
    /// survey's patterns are.
    pub fn push(&mut self, info: PatternInfo) -> u32 {
        let id = u32::try_from(self.patterns.len()).unwrap_or(u32::MAX);
        self.patterns.push(info);
        id
    }

    /// Adds `weight` trip-dates of `seconds` at `hour` to a pattern.
    pub fn add_time(&mut self, pattern: u32, hour: HourOfWeek, seconds: u32, weight: u64) {
        if weight > 0 {
            *self.times.entry((pattern, hour, seconds)).or_default() += weight;
        }
    }

    /// Each pattern's times, summarised, in pattern order. Consumes the table's times.
    pub fn summarise(&mut self) -> Vec<PatternTimes> {
        let mut times: Vec<Entry> = self.times.drain().collect();
        times.sort_unstable_by_key(|&(key, _)| key);
        let mut summaries = vec![PatternTimes::default(); self.patterns.len()];
        for group in times.chunk_by(|a, b| a.0.0 == b.0.0) {
            let pattern = group[0].0.0;
            if let Some(summary) = summaries.get_mut(pattern as usize) {
                *summary = PatternTimes::from_sorted(group, u64::from(pattern));
            }
        }
        summaries
    }
}

/// `((pattern, hour of week, seconds), trip-dates)`.
type Entry = ((u32, HourOfWeek, u32), u64);

/// The weighted median of the entries whose hour `keep` accepts.
fn pooled(entries: &[Entry], keep: impl Fn(HourOfWeek) -> bool) -> Option<u32> {
    let mut pairs: Vec<(u32, u64)> = entries
        .iter()
        .filter(|((_, hour, _), _)| keep(*hour))
        .map(|&((_, _, s), w)| (s, w))
        .collect();
    pairs.sort_unstable();
    weighted_median_sorted(&pairs)
}

/// A pattern's light-traffic time: its time in its own fastest hours outside the weekday
/// peak, weekends included.
///
/// Each hour outside the peak is ranked by its **neighbours**: the weighted median of the
/// nearest hours with service before and after it, each at most [`LIGHT_NEIGHBOUR_HOURS`]
/// away (peak hours included). The hours are taken fastest first until they hold
/// [`LIGHT_FASTEST_PERCENT`] of the off-peak trip-dates in ranked hours, and the light time is
/// the weighted median over every trip-date in the hours taken.
///
/// Ranking an hour by its own times would pick whichever hours happen to be fastest, and with
/// times rounded to the minute, or simply spread trip to trip, that pick is faster than the
/// pattern's typical quiet-hour time even when the hour says nothing about the time: a pattern
/// with no daily cycle at all would look 5% slower at the peak. Ranking by the neighbours
/// keeps the choice of hours apart from the times measured in them, while traffic, which
/// changes smoothly hour to hour, still steers the choice to the quiet hours. A lone fast trip
/// moves only its neighbours up the ranking, and they are measured by their own trips; and the
/// hours taken must hold a quarter of the service, so no one trip sets the light time.
///
/// `None` when fewer than [`LIGHT_MIN_HOURS`] hours outside the peak can be ranked: then
/// there is too little service to say what light traffic looks like, and a "light time" would
/// be the peak's own shoulders. Otherwise the light time, and the hours taken with the
/// trip-dates in each (in hour order): what the median was taken over.
///
/// `entries` must be sorted by hour.
fn light_time(entries: &[Entry]) -> Option<(u32, Vec<(HourOfWeek, u64)>)> {
    let hours: Vec<(HourOfWeek, &[Entry])> = entries
        .chunk_by(|a, b| a.0.1 == b.0.1)
        .map(|hour| (hour[0].0.1, hour))
        .collect();
    let count = hours.len();
    let apart =
        |from: HourOfWeek, to: HourOfWeek| (i16::from(to.0) - i16::from(from.0)).rem_euclid(168);
    let mut ranked: Vec<(u32, HourOfWeek, &[Entry])> = Vec::new();
    for (index, &(hour, own)) in hours.iter().enumerate() {
        if hour.is_peak() || count < 2 {
            continue;
        }
        let before = hours[(index + count - 1) % count];
        let after = hours[(index + 1) % count];
        let mut pairs: Vec<(u32, u64)> = Vec::new();
        if apart(before.0, hour) <= LIGHT_NEIGHBOUR_HOURS {
            pairs.extend(before.1.iter().map(|&((_, _, s), w)| (s, w)));
        }
        // With two hours of service, the one before is the one after: count it once.
        if apart(hour, after.0) <= LIGHT_NEIGHBOUR_HOURS && (count > 2 || pairs.is_empty()) {
            pairs.extend(after.1.iter().map(|&((_, _, s), w)| (s, w)));
        }
        pairs.sort_unstable();
        if let Some(rank) = weighted_median_sorted(&pairs) {
            ranked.push((rank, hour, own));
        }
    }
    if ranked.len() < LIGHT_MIN_HOURS {
        return None;
    }
    ranked.sort_unstable_by_key(|&(rank, hour, _)| (rank, hour));
    let total: u64 = ranked
        .iter()
        .flat_map(|(_, _, entries)| entries.iter().map(|&(_, w)| w))
        .sum();
    let mut taken: Vec<(u32, u64)> = Vec::new();
    let mut hours_taken: Vec<(HourOfWeek, u64)> = Vec::new();
    let mut weight = 0_u64;
    for (_, hour_of_week, hour) in &ranked {
        let dates = hour.iter().map(|&(_, w)| w).sum::<u64>();
        taken.extend(hour.iter().map(|&((_, _, s), w)| (s, w)));
        hours_taken.push((*hour_of_week, dates));
        weight += dates;
        // weight / total >= LIGHT_FASTEST_PERCENT / 100, in integers.
        if weight * 100 >= total * LIGHT_FASTEST_PERCENT {
            break;
        }
    }
    taken.sort_unstable();
    hours_taken.sort_unstable();
    weighted_median_sorted(&taken).map(|light| (light, hours_taken))
}

/// A small deterministic generator (`SplitMix64`) for the shuffled null.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `0..bound` (bound > 0); the slight bias of a modulus doesn't matter here.
    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound as u64)).unwrap_or(0)
    }
}

/// A pattern's times over the week.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PatternTimes {
    /// The median scheduled seconds at each hour of the week the pattern runs.
    pub hourly: Vec<(HourOfWeek, u32)>,
    /// The trip-dates behind each of `hourly`, parallel to it.
    pub hourly_dates: Vec<u64>,
    /// The median over every trip-date at a weekday peak hour.
    pub peak: Option<u32>,
    /// The light-traffic time: the pattern's fastest hours outside the peak (see `light_time`).
    pub light: Option<u32>,
    /// The hours the light time was taken from, with the trip-dates in each, in hour order
    /// (empty without a light time).
    pub light_hours: Vec<(HourOfWeek, u64)>,
    /// The median over every trip-date at a weekday night hour ([`NIGHT_HOURS`]):
    /// the survey's first light-traffic measure, kept for comparison.
    pub night: Option<u32>,
    /// The peak and light times with the pattern's times shuffled among its hours:
    /// what the rule finds when the hour says nothing about the time.
    pub null_peak: Option<u32>,
    pub null_light: Option<u32>,
    /// The weekday night time in the shuffled null, for the first measure's noise.
    pub null_night: Option<u32>,
}

impl PatternTimes {
    /// Summarises one pattern's entries, sorted by hour and seconds. `seed` makes the
    /// shuffled null the same on every run.
    fn from_sorted(entries: &[Entry], seed: u64) -> Self {
        let (hourly, hourly_dates) = entries
            .chunk_by(|a, b| a.0.1 == b.0.1)
            .filter_map(|hour| {
                let pairs: Vec<(u32, u64)> = hour.iter().map(|&((_, _, s), w)| (s, w)).collect();
                let dates = pairs.iter().map(|&(_, w)| w).sum::<u64>();
                weighted_median_sorted(&pairs).map(|median| ((hour[0].0.1, median), dates))
            })
            .unzip();
        // The null: each (seconds, trip-dates) cell moved to another cell's hour at random.
        let mut values: Vec<(u32, u64)> = entries.iter().map(|&((_, _, s), w)| (s, w)).collect();
        let mut random = SplitMix(seed);
        for i in (1..values.len()).rev() {
            values.swap(i, random.below(i + 1));
        }
        let mut shuffled: Vec<Entry> = entries
            .iter()
            .zip(values)
            .map(|(&((pattern, hour, _), _), (seconds, weight))| ((pattern, hour, seconds), weight))
            .collect();
        shuffled.sort_unstable_by_key(|&(key, _)| key);
        let (light, light_hours) = light_time(entries).unzip();
        Self {
            hourly,
            hourly_dates,
            peak: pooled(entries, HourOfWeek::is_peak),
            light,
            light_hours: light_hours.unwrap_or_default(),
            night: pooled(entries, HourOfWeek::is_night),
            null_peak: pooled(&shuffled, HourOfWeek::is_peak),
            null_light: light_time(&shuffled).map(|(light, _)| light),
            null_night: pooled(&shuffled, HourOfWeek::is_night),
        }
    }

    /// The fastest and slowest hourly medians.
    pub fn range(&self) -> Option<(u32, u32)> {
        let fastest = self.hourly.iter().map(|&(_, s)| s).min()?;
        let slowest = self.hourly.iter().map(|&(_, s)| s).max()?;
        Some((fastest, slowest))
    }

    /// Whether the pattern can be tested: it runs at the peak and has a light time above
    /// zero (a feed that gives every stop of a trip one time has stretches of no time, which
    /// can't vary).
    pub fn is_testable(&self) -> bool {
        self.varies().is_some()
    }

    /// Whether the pattern's peak time is at least [`VARIES_MIN_RATIO`] of its light time.
    /// `None` unless it is testable.
    pub fn varies(&self) -> Option<bool> {
        at_least(self.peak?, self.light?)
    }

    /// The same for the first measure, against weekday nights.
    pub fn varies_against_night(&self) -> Option<bool> {
        at_least(self.peak?, self.night?)
    }

    /// The same for the shuffled null.
    pub fn varies_in_null(&self) -> Option<bool> {
        at_least(self.null_peak?, self.null_light?)
    }

    /// The first measure, against weekday nights, in the shuffled null.
    pub fn varies_against_night_in_null(&self) -> Option<bool> {
        at_least(self.null_peak?, self.null_night?)
    }

    /// The pattern's weekday time at each hour of the day relative to its light time: for
    /// each hour, the median over Monday to Friday of the hourly medians. Empty for a pattern
    /// with no light time (or one of zero).
    pub fn weekday_curve(&self) -> [Option<f64>; 24] {
        let mut curve = [None; 24];
        let Some(light) = self.light.filter(|&light| light > 0) else {
            return curve;
        };
        let mut by_hour: [Vec<f64>; 24] = Default::default();
        for &(hour, seconds) in &self.hourly {
            if hour.is_weekday() {
                by_hour[hour.hour() as usize].push(f64::from(seconds));
            }
        }
        for (value, mut seconds) in curve.iter_mut().zip(by_hour) {
            *value = median(&mut seconds).map(|s| s / f64::from(light));
        }
        curve
    }
}

/// Whether `peak` is at least [`VARIES_MIN_RATIO`] of `light`; `None` for a light time of
/// zero, against which no ratio means anything.
fn at_least(peak: u32, light: u32) -> Option<bool> {
    (light > 0).then(|| f64::from(peak) >= VARIES_MIN_RATIO * f64::from(light))
}

/// How a set of patterns varies.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Variation {
    /// Patterns with any trip-date in the window.
    pub patterns: u64,
    /// Patterns with peak service and a light time ([`PatternTimes::is_testable`]).
    pub testable: u64,
    /// Of those, the patterns whose peak time is at least [`VARIES_MIN_RATIO`] of their light time.
    pub varying: u64,
    /// `varying / testable`.
    pub varying_share: Option<f64>,
    /// Weekly trip-kilometres on testable patterns and on those varying, and their ratio: the
    /// pass rule's measure. A pattern of unknown length weighs nothing.
    pub testable_km: f64,
    pub varying_km: f64,
    pub varying_km_share: Option<f64>,
    /// Weekly trip-kilometres on testable patterns whose peak is at least each ratio of
    /// [`GRID_RATIOS`] times their light time, so other bars can be tried exactly.
    pub varying_km_at: Vec<f64>,
    /// The same with each pattern's times shuffled among its hours.
    pub null_testable: u64,
    pub null_varying: u64,
    pub null_varying_share: Option<f64>,
    pub null_testable_km: f64,
    pub null_varying_km: f64,
    pub null_varying_km_share: Option<f64>,
    pub null_varying_km_at: Vec<f64>,
    /// The first measure: patterns at the peak and on weekday nights, and those varying.
    pub night_testable: u64,
    pub night_varying: u64,
    pub night_varying_share: Option<f64>,
    /// Of the patterns testable against nights, those also testable with a light time, and
    /// those of them varying against their light time: the new rule on the old population.
    pub night_and_light_testable: u64,
    pub night_and_light_varying: u64,
    /// The first measure in the shuffled null.
    pub null_night_testable: u64,
    pub null_night_varying: u64,
    pub null_night_varying_share: Option<f64>,
    /// Slowest hourly median over the light time, per testable pattern ([`RATIO_BIN`] bins).
    pub slowest_over_light: Histogram,
    /// The network's weekday curve: for each hour of the day, the mean over testable patterns
    /// running then of their time relative to their light time, weighted by trip-km.
    pub weekday_curve: Vec<Option<f64>>,
    /// Weekly bus trip-kilometres on patterns, in all.
    pub weekly_km: f64,
    /// The share of weekly trip-kilometres on patterns with no weekday night (21–05) service,
    /// whose baseline stage 4 must infer.
    pub no_night_km_share: Option<f64>,
    /// The share on patterns that run at the peak but never on weekday nights.
    pub peak_no_night_km_share: Option<f64>,
    /// The share on testable patterns.
    pub testable_km_share: Option<f64>,
}

/// The dwell cap: where assumed dwell would take more than [`DWELL_CAP_SHARE`] of a pattern's
/// fastest time.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct DwellCap {
    /// The share of merged stretches (trips over patterns) the cap would apply to.
    pub stretch_share: Option<f64>,
    /// The share of their scheduled time.
    pub time_share: Option<f64>,
    /// The counts behind the shares, so they add across feeds.
    pub capped_stretches: u64,
    pub stretches: u64,
    pub capped_seconds: u64,
    pub seconds: u64,
}

/// Adds `km` to each ratio of [`GRID_RATIOS`] that `peak` reaches over `light` (above zero).
fn add_at_ratios(at: &mut [f64], peak: u32, light: u32, km: f64) {
    for (sum, &ratio) in at.iter_mut().zip(&GRID_RATIOS) {
        if f64::from(peak) >= ratio * f64::from(light) {
            *sum += km;
        }
    }
}

fn km_ratio(part: f64, whole: f64) -> Option<f64> {
    (whole > 0.0).then(|| part / whole)
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// The variation and dwell cap of a set of patterns.
pub fn variation<'a>(
    patterns: impl IntoIterator<Item = (&'a PatternInfo, &'a PatternTimes)>,
) -> (Variation, DwellCap) {
    let mut result = Variation {
        slowest_over_light: Histogram::new(RATIO_BIN),
        varying_km_at: vec![0.0; GRID_RATIOS.len()],
        null_varying_km_at: vec![0.0; GRID_RATIOS.len()],
        ..Variation::default()
    };
    // Per hour of the day: trip-km times the pattern's ratio, and trip-km.
    let mut curves = [(0.0_f64, 0.0_f64); 24];
    let (mut no_night_km, mut peak_no_night_km) = (0.0, 0.0);
    let (mut capped, mut all, mut capped_s, mut all_s) = (0_u64, 0_u64, 0_u64, 0_u64);
    for (info, times) in patterns {
        let Some((fastest, slowest)) = times.range() else {
            continue;
        };
        result.patterns += 1;
        let km = info.weekly_km;
        if let (Some(varies), Some(peak), Some(light)) = (times.varies(), times.peak, times.light) {
            result.testable += 1;
            result.varying += u64::from(varies);
            result.testable_km += km;
            if varies {
                result.varying_km += km;
            }
            add_at_ratios(&mut result.varying_km_at, peak, light, km);
            result
                .slowest_over_light
                .add(f64::from(slowest) / f64::from(light), 1);
        }
        if let (Some(varies), Some(peak), Some(light)) =
            (times.varies_in_null(), times.null_peak, times.null_light)
        {
            result.null_testable += 1;
            result.null_varying += u64::from(varies);
            result.null_testable_km += km;
            if varies {
                result.null_varying_km += km;
            }
            add_at_ratios(&mut result.null_varying_km_at, peak, light, km);
        }
        if let Some(varies) = times.varies_against_night() {
            result.night_testable += 1;
            result.night_varying += u64::from(varies);
            if let Some(varies) = times.varies() {
                result.night_and_light_testable += 1;
                result.night_and_light_varying += u64::from(varies);
            }
        }
        if let Some(varies) = times.varies_against_night_in_null() {
            result.null_night_testable += 1;
            result.null_night_varying += u64::from(varies);
        }
        for (sums, value) in curves.iter_mut().zip(times.weekday_curve()) {
            if let Some(value) = value {
                sums.0 += value * km;
                sums.1 += km;
            }
        }
        result.weekly_km += info.weekly_km;
        if times.night.is_none() {
            no_night_km += info.weekly_km;
            if times.peak.is_some() {
                peak_no_night_km += info.weekly_km;
            }
        }
        all += info.trips;
        all_s += info.seconds;
        let dwell = f64::from(info.interior_stops) * ASSUMED_DWELL_S;
        if dwell > DWELL_CAP_SHARE * f64::from(fastest) {
            capped += info.trips;
            capped_s += info.seconds;
        }
    }
    result.varying_share = ratio(result.varying, result.testable);
    result.null_varying_share = ratio(result.null_varying, result.null_testable);
    result.varying_km_share = km_ratio(result.varying_km, result.testable_km);
    result.null_varying_km_share = km_ratio(result.null_varying_km, result.null_testable_km);
    result.night_varying_share = ratio(result.night_varying, result.night_testable);
    result.null_night_varying_share = ratio(result.null_night_varying, result.null_night_testable);
    result.weekday_curve = curves
        .iter()
        .map(|&(weighted, km)| (km > 0.0).then(|| weighted / km))
        .collect();
    if result.weekly_km > 0.0 {
        result.no_night_km_share = Some(no_night_km / result.weekly_km);
        result.peak_no_night_km_share = Some(peak_no_night_km / result.weekly_km);
        result.testable_km_share = Some(result.testable_km / result.weekly_km);
    }
    let dwell = DwellCap {
        stretch_share: ratio(capped, all),
        time_share: ratio(capped_s, all_s),
        capped_stretches: capped,
        stretches: all,
        capped_seconds: capped_s,
        seconds: all_s,
    };
    (result, dwell)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_of_the_week() {
        // Monday 08:30.
        let hour = HourOfWeek::new(0, 8 * 3600 + 1800);
        assert_eq!((hour.day(), hour.hour()), (0, 8));
        assert!(hour.is_peak() && !hour.is_night());
        // Friday's service at 25:30 is Saturday 01:30: not a weekday night hour.
        let hour = HourOfWeek::new(4, 25 * 3600 + 1800);
        assert_eq!((hour.day(), hour.hour()), (5, 1));
        assert!(!hour.is_night());
        // Sunday's service at 24:10 is Monday 00:10: a weekday night hour.
        let hour = HourOfWeek::new(6, 24 * 3600 + 600);
        assert_eq!(hour, HourOfWeek(0));
        assert!(hour.is_night());
        // Saturday 08:00 is no peak.
        assert!(!HourOfWeek::new(5, 8 * 3600).is_peak());
        assert_eq!(HourOfWeek::new(6, 23 * 3600 + 3599), HourOfWeek(167));
    }

    #[test]
    fn a_trip_counts_once_per_date_and_frequency_trip() {
        let mut got = Vec::new();
        // Mondays twice, Saturdays once; a frequency row standing for trips at +0 and +1 h; the
        // stop left at 23:30, so the second trip is on the next day.
        trip_hours(
            &[2, 0, 0, 0, 0, 1, 0],
            &[0, 3_600],
            23 * 3_600 + 1_800,
            |h, w| {
                got.push((h, w));
            },
        );
        assert_eq!(
            got,
            [
                (HourOfWeek(23), 2),
                (HourOfWeek(24), 2),
                (HourOfWeek(5 * 24 + 23), 1),
                (HourOfWeek(6 * 24), 1),
            ]
        );
        // A table's pushed pattern is summarised like any other.
        let mut table = PatternTable::default();
        let id = table.push(PatternInfo::default());
        table.add_time(id, HourOfWeek(10), 300, 2);
        assert_eq!(
            table.summarise()[id as usize].hourly,
            [(HourOfWeek(10), 300)]
        );
    }

    /// A table with one pattern and `(hour of week, seconds, trip-dates)` times.
    fn summarise(times: &[(u8, u32, u64)]) -> PatternTimes {
        let mut table = PatternTable::default();
        let pattern = table.pattern(0, &[1, 2, 3]);
        for &(hour, seconds, weight) in times {
            table.add_time(pattern, HourOfWeek(hour), seconds, weight);
        }
        table.summarise().swap_remove(pattern as usize)
    }

    #[test]
    fn light_hours_are_ranked_by_their_neighbours() {
        // Monday: peak 400 s at 08:00; off peak 330 s at 10:00 and 12:00, 320 s at 20:00,
        // and 300 s at 21:00 and 22:00.
        let times = summarise(&[
            (8, 400, 4),
            (10, 330, 2),
            (12, 330, 2),
            (20, 320, 2),
            (21, 300, 1),
            (22, 300, 1),
        ]);
        assert_eq!(times.peak, Some(400));
        // Ranks, from the nearest hours with service within 3 hours either side: 10:00 by
        // 08:00 and 12:00 (400), 12:00 by 10:00 (330), 20:00 by 21:00 (300), 21:00 by 20:00
        // and 22:00 (320), 22:00 by 21:00 (300). A quarter of the 8 off-peak trip-dates is 2,
        // which 20:00 holds alone: the light time is 20:00's own 320 s, not the 300 s that
        // 21:00 and 22:00 would give if each hour ranked itself.
        assert_eq!(times.light, Some(320));
        assert_eq!(times.light_hours, [(HourOfWeek(20), 2)]);
        assert_eq!(times.night, Some(300));
        assert!(times.is_testable());
        assert_eq!(times.varies(), Some(true));
        assert_eq!(times.range(), Some((300, 400)));
        let curve = times.weekday_curve();
        // The curve is relative to the light time.
        assert_eq!(curve[8], Some(400.0 / 320.0));
        assert_eq!(curve[3], None);
    }

    #[test]
    fn varying_is_weighed_by_trip_km_and_kept_at_each_grid_ratio() {
        let mut table = PatternTable::default();
        let varied = table.pattern(0, &[1, 2]);
        let flat = table.pattern(0, &[3, 4]);
        // Peak 8% over light on one pattern, none on the other.
        table.add_time(varied, HourOfWeek(8), 324, 3);
        table.add_time(flat, HourOfWeek(8), 300, 3);
        for hour in [10, 12, 14] {
            table.add_time(varied, HourOfWeek(hour), 300, 3);
            table.add_time(flat, HourOfWeek(hour), 300, 3);
        }
        table.patterns[varied as usize].weekly_km = 10.0;
        table.patterns[flat as usize].weekly_km = 30.0;
        let times = table.summarise();
        let (variation, _) = variation(table.patterns.iter().zip(&times));
        assert_eq!((variation.testable, variation.varying), (2, 1));
        assert_eq!(variation.varying_share, Some(0.5));
        assert!((variation.testable_km - 40.0).abs() < 1e-9);
        assert_eq!(variation.varying_km_share, Some(0.25));
        // 1.08 reaches 1.02 and 1.05, not 1.10.
        assert_eq!(variation.varying_km_at, [10.0, 10.0, 0.0]);
        assert_eq!(variation.slowest_over_light.count(), 2);
    }

    #[test]
    fn one_odd_fast_trip_does_not_set_the_light_time() {
        // A lone 200 s trip at 23:00 after 40 trip-dates a day at 333-335 s.
        let times = summarise(&[
            (8, 350, 10),
            (10, 335, 10),
            (11, 335, 10),
            (12, 335, 10),
            (20, 333, 10),
            (23, 200, 1),
        ]);
        // The odd trip ranks its neighbour 20:00 first, but 20:00 is measured by its own trips;
        // 23:00 (ranked by 20:00's 333 s) comes next, then 10:00 (335 s), reaching a quarter of
        // the 41 off-peak trip-dates. The median of those 21 trip-dates is 333 s.
        assert_eq!(times.light, Some(333));
        // The hours taken: 20:00 and 23:00, whose 11 trip-dates already reach a quarter of 41.
        assert_eq!(
            times.light_hours,
            [(HourOfWeek(20), 10), (HourOfWeek(23), 1)]
        );
        assert_eq!(times.varies(), Some(true));
    }

    #[test]
    fn too_little_off_peak_service_is_untestable() {
        // Peak hours and two other hours: no light time.
        let times = summarise(&[(8, 400, 5), (17, 420, 5), (10, 300, 1), (11, 300, 1)]);
        assert_eq!(times.light, None);
        assert!(times.light_hours.is_empty());
        assert!(!times.is_testable());
        assert_eq!(times.varies(), None);
        // Peak hours on several weekdays are still peak.
        let times = summarise(&[(8, 400, 5), (24 + 8, 400, 5), (48 + 17, 420, 5)]);
        assert_eq!(times.light, None);
        // Off-peak hours with no service within 3 hours either side can't be ranked.
        let times = summarise(&[
            (8, 400, 5),
            (13, 300, 1),
            (24 + 13, 300, 1),
            (48 + 13, 300, 1),
        ]);
        assert_eq!(times.light, None);
    }

    #[test]
    fn patterns_of_no_time_are_untestable() {
        // Every stop of every trip at one time: stretches of 0 s, at the peak and off it.
        let times = summarise(&[(8, 0, 3), (10, 0, 3), (12, 0, 3), (14, 0, 3)]);
        assert_eq!(times.light, Some(0));
        assert!(!times.is_testable());
        assert_eq!(times.varies(), None);
        assert_eq!(times.varies_in_null(), None);
    }

    #[test]
    fn the_null_is_deterministic_and_flat_patterns_stay_flat() {
        let flat = [
            (8, 300, 3),
            (10, 300, 3),
            (12, 300, 3),
            (14, 300, 3),
            (20, 300, 3),
            (22, 300, 3),
        ];
        let times = summarise(&flat);
        assert_eq!(times.varies(), Some(false));
        assert_eq!(times.varies_in_null(), Some(false));
        assert_eq!(times.varies_against_night_in_null(), Some(false));
        let varied = [
            (8, 420, 3),
            (10, 330, 3),
            (12, 300, 3),
            (22, 290, 3),
            (17, 400, 3),
        ];
        assert_eq!(summarise(&varied), summarise(&varied));
    }

    #[test]
    fn variation_over_patterns() {
        let mut table = PatternTable::default();
        let flat = table.pattern(0, &[1, 2]);
        let peak_only = table.pattern(0, &[2, 3, 4, 5]);
        // The same stops for another agency are another pattern.
        assert_ne!(table.pattern(1, &[1, 2]), flat);
        for hour in [8, 10, 12, 14, 22] {
            table.add_time(flat, HourOfWeek(hour), 300, 1);
        }
        table.add_time(peak_only, HourOfWeek(17), 600, 5);
        table.add_time(peak_only, HourOfWeek(5 * 24 + 12), 500, 1);
        table.patterns[flat as usize].weekly_km = 10.0;
        table.patterns[peak_only as usize].weekly_km = 30.0;
        // The peak-only pattern's two interior stops dwell 30 s of its 500: no cap.
        table.patterns[peak_only as usize].trips = 1;
        table.patterns[peak_only as usize].seconds = 600;
        table.patterns[flat as usize].trips = 2;
        table.patterns[flat as usize].seconds = 590;
        let times = table.summarise();
        assert_eq!(times[flat as usize].varies(), Some(false));
        assert_eq!(times[peak_only as usize].varies(), None);
        let (variation, dwell) = variation(table.patterns.iter().zip(&times));
        assert_eq!(variation.patterns, 2);
        assert_eq!(variation.testable, 1);
        assert_eq!(variation.varying, 0);
        assert_eq!(variation.varying_share, Some(0.0));
        assert_eq!(variation.night_testable, 1);
        assert_eq!(
            (
                variation.night_and_light_testable,
                variation.night_and_light_varying
            ),
            (1, 0)
        );
        assert_eq!(variation.no_night_km_share, Some(0.75));
        assert_eq!(variation.peak_no_night_km_share, Some(0.75));
        assert_eq!(variation.testable_km_share, Some(0.25));
        assert_eq!(dwell.stretch_share, Some(0.0));
    }

    #[test]
    fn dwell_cap_applies_to_many_stops_in_little_time() {
        let mut table = PatternTable::default();
        // Ten interior stops (150 s of dwell) in a 240 s stretch: more than half.
        let stops: Vec<u32> = (0..12).collect();
        let busy = table.pattern(0, &stops);
        table.add_time(busy, HourOfWeek(10), 240, 1);
        table.patterns[busy as usize].trips = 4;
        table.patterns[busy as usize].seconds = 1_000;
        let quiet = table.pattern(0, &[100, 101]);
        table.add_time(quiet, HourOfWeek(10), 240, 1);
        table.patterns[quiet as usize].trips = 4;
        table.patterns[quiet as usize].seconds = 3_000;
        let times = table.summarise();
        let (_, dwell) = variation(table.patterns.iter().zip(&times));
        assert_eq!(dwell.stretch_share, Some(0.5));
        assert_eq!(dwell.time_share, Some(0.25));
    }
}
