//! Finding timepoints: the stops where a schedule gives a real time.
//!
//! Feeds mark timepoints in three ways, and the survey takes the first that applies
//! ("Finding timepoints" in the design):
//!
//! 1. [`TimepointMode::Column`]: the `timepoint` column, with both approximate (0) and exact
//!    (1 or empty) stops.
//! 2. [`TimepointMode::BlankTimes`]: some stops have no time; those with one are timepoints.
//! 3. Every stop has a time and nothing is marked. A run of stops whose times follow one
//!    constant pace along the trip, to the second, is one stretch, and every other timed stop
//!    is a timepoint. Short stretches are merged later, so a stop mistaken for a timepoint
//!    costs little: an interpolated time splits its stretch in proportion, keeping the
//!    stretch's time-of-day ratio, and rounding averages out over trips. Using the runs found
//!    keeps one real stretch from counting as several perfectly correlated patterns.
//!
//!    Such an agency is labelled, for reporting only, [`TimepointMode::Interpolated`] when
//!    many of its stops are in runs, else [`TimepointMode::WholeMinutes`] when its times are
//!    whole minutes, else [`TimepointMode::NotFound`]. No label fails a feed.
//!
//! The first and last timed stops of a trip are always timepoints, since a stretch needs ends.

use serde::{Deserialize, Serialize};

use crate::constants::{
    INTERPOLATED_MIN_SHARE, INTERPOLATION_TOLERANCE_S, MARKING_MIN_SHARE, WHOLE_MINUTE_MIN_SHARE,
};
use crate::feed::{Marking, MarkingCounts, StopTime};

/// How a feed (or an agency) marks its timepoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimepointMode {
    /// The `timepoint` column, with both 0 and 1 (or empty) present.
    Column,
    /// Blank arrival and departure times at some stops.
    BlankTimes,
    /// Every stop timed and nothing marked; at least [`INTERPOLATED_MIN_SHARE`] of stop
    /// times in constant-pace runs.
    Interpolated,
    /// Every stop timed and nothing marked, few runs, and at least [`WHOLE_MINUTE_MIN_SHARE`]
    /// of times on whole minutes.
    WholeMinutes,
    /// Every stop timed and nothing marked, few runs, and times with seconds: the survey can't
    /// tell which stops the agency timed, and takes every timed stop outside the runs found.
    /// A label, not a failure.
    NotFound,
}

impl TimepointMode {
    /// A short, stable name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Column => "column",
            Self::BlankTimes => "blank_times",
            Self::Interpolated => "interpolated",
            Self::WholeMinutes => "whole_minutes",
            Self::NotFound => "not_found",
        }
    }
}

/// The marking a feed's stop times declare, before any look for interpolation:
/// `Some(mode)` for the column or blank times, `None` for a fully timed, unmarked feed.
pub fn declared_mode(markings: &MarkingCounts) -> Option<TimepointMode> {
    let total = markings.timed + markings.untimed;
    if total == 0 {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
    let share = |count: u64| count as f64 / total as f64;
    if markings.has_timepoint_column
        && share(markings.approximate) >= MARKING_MIN_SHARE
        && share(markings.exact + markings.unmarked) >= MARKING_MIN_SHARE
    {
        return Some(TimepointMode::Column);
    }
    if share(markings.untimed) >= MARKING_MIN_SHARE {
        return Some(TimepointMode::BlankTimes);
    }
    None
}

/// The label of a fully timed, unmarked agency, from its markings and the share of its stop
/// times found inside constant-pace runs.
pub fn undeclared_mode(markings: &MarkingCounts, interpolated_share: f64) -> TimepointMode {
    if interpolated_share >= INTERPOLATED_MIN_SHARE {
        TimepointMode::Interpolated
    } else if whole_minutes(markings) {
        TimepointMode::WholeMinutes
    } else {
        TimepointMode::NotFound
    }
}

/// Whether a feed's times are whole minutes.
#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
pub fn whole_minutes(markings: &MarkingCounts) -> bool {
    markings.timed > 0
        && markings.whole_minute as f64 / markings.timed as f64 >= WHOLE_MINUTE_MIN_SHARE
}

/// The timepoints of a trip as its stop times mark them: in `Column` mode, timed stops not
/// marked approximate; otherwise every timed stop. The first and last timed stops always count.
pub fn marked_timepoints(stops: &[StopTime], mode: TimepointMode) -> Vec<bool> {
    let mut mask: Vec<bool> = stops
        .iter()
        .map(|stop| {
            stop.is_timed()
                && !(mode == TimepointMode::Column && stop.marking == Marking::Approximate)
        })
        .collect();
    force_ends(stops, &mut mask);
    mask
}

/// Marks the first and last timed stops as timepoints.
fn force_ends(stops: &[StopTime], mask: &mut [bool]) {
    if let Some(first) = stops.iter().position(StopTime::is_timed) {
        mask[first] = true;
    }
    if let Some(last) = stops.iter().rposition(StopTime::is_timed) {
        mask[last] = true;
    }
}

/// The timepoints of a fully timed trip, found from constant-pace runs over `positions`
/// (one per stop, in any unit, nondecreasing along the trip; `None` when the trip can't be
/// placed, which leaves every timed stop a timepoint).
///
/// Returns the mask and how many stops were found inside runs.
pub fn interpolated_timepoints(
    stops: &[StopTime],
    positions: Option<&[f64]>,
) -> (Vec<bool>, usize) {
    let mut mask: Vec<bool> = stops.iter().map(StopTime::is_timed).collect();
    let Some(positions) = positions else {
        force_ends(stops, &mut mask);
        return (mask, 0);
    };
    // Detect over the timed stops only; an untimed stop (a stray blank) is never a timepoint.
    let timed: Vec<usize> = (0..stops.len()).filter(|&i| mask[i]).collect();
    let seconds: Vec<f64> = timed
        .iter()
        .filter_map(|&i| stops[i].leaves().map(f64::from))
        .collect();
    let places: Vec<f64> = timed.iter().map(|&i| positions[i]).collect();
    let interior = constant_pace_interior(&seconds, &places);
    let mut found = 0;
    for (k, &inside) in interior.iter().enumerate() {
        if inside {
            mask[timed[k]] = false;
            found += 1;
        }
    }
    force_ends(stops, &mut mask);
    (mask, found)
}

/// Which points lie strictly inside a constant-pace run.
///
/// Walks the trip greedily: from an anchor, the run extends to each next point while every
/// point between lies within [`INTERPOLATION_TOLERANCE_S`] of the straight line from the anchor
/// to it, time against position. The run's last point becomes the next anchor.
/// A run needs time and position to advance from its anchor to its end.
///
/// # Performance
///
/// Linear in the number of points: the slopes of lines from the anchor that keep every point
/// so far within tolerance form an interval, narrowed as the run grows.
pub fn constant_pace_interior(times: &[f64], positions: &[f64]) -> Vec<bool> {
    let n = times.len().min(positions.len());
    let mut interior = vec![false; n];
    let tolerance = INTERPOLATION_TOLERANCE_S;
    let mut anchor = 0;
    while anchor + 1 < n {
        let (t0, x0) = (times[anchor], positions[anchor]);
        // The slopes (seconds per unit of position) that keep the interior within tolerance.
        let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
        // Interior points at the anchor's own position must match its time.
        let mut end = anchor + 1;
        let mut interior_ok = true;
        // Add point `end` to the interior constraints, then try extending past it.
        while end + 1 < n {
            let (t, x) = (times[end], positions[end]);
            if x < x0 || t < t0 || positions[end + 1] < x || times[end + 1] < t {
                break;
            }
            if x > x0 {
                lo = lo.max((t - tolerance - t0) / (x - x0));
                hi = hi.min((t + tolerance - t0) / (x - x0));
            } else {
                interior_ok &= (t - t0).abs() <= tolerance;
            }
            let (tn, xn) = (times[end + 1], positions[end + 1]);
            if !interior_ok || xn <= x0 || tn <= t0 {
                break;
            }
            let slope = (tn - t0) / (xn - x0);
            if slope < lo || slope > hi {
                break;
            }
            end += 1;
        }
        for flag in &mut interior[anchor + 1..end] {
            *flag = true;
        }
        anchor = end;
    }
    interior
}

/// How a trip's second-precise times sit between its whole-minute ones.
///
/// For each gap between two consecutive whole-minute stops with second-precise stops between,
/// the largest distance in seconds of a second-precise time from the constant-pace line
/// joining the two whole-minute stops. If a feed's whole-minute stops are its timepoints and
/// the others were interpolated (along some distance), these are small.
/// `None` for a gap whose positions don't advance.
pub fn minute_anchored_residuals(stops: &[StopTime], positions: &[f64]) -> Vec<Option<f64>> {
    let timed: Vec<(usize, i32)> = stops
        .iter()
        .enumerate()
        .filter_map(|(i, stop)| stop.leaves().map(|t| (i, t)))
        .collect();
    let mut residuals = Vec::new();
    let mut anchor: Option<(usize, i32)> = None;
    let mut between: Vec<(usize, i32)> = Vec::new();
    for &(index, time) in &timed {
        if time % 60 != 0 {
            between.push((index, time));
            continue;
        }
        if let Some((a, ta)) = anchor
            && !between.is_empty()
        {
            let (xa, xb) = (positions[a], positions[index]);
            let residual = (xb > xa && time > ta).then(|| {
                between
                    .iter()
                    .map(|&(i, t)| {
                        let line =
                            f64::from(ta) + f64::from(time - ta) * (positions[i] - xa) / (xb - xa);
                        (f64::from(t) - line).abs()
                    })
                    .fold(0.0, f64::max)
            });
            residuals.push(residual);
        }
        anchor = Some((index, time));
        between.clear();
    }
    residuals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::NO_TIME;

    fn stop(time: Option<i32>, marking: Marking) -> StopTime {
        let time = time.unwrap_or(NO_TIME);
        StopTime {
            trip: 0,
            sequence: 0,
            stop: 0,
            arrival: time,
            departure: time,
            dist: f32::NAN,
            marking,
        }
    }

    fn counts(approximate: u64, exact: u64, unmarked: u64, untimed: u64) -> MarkingCounts {
        MarkingCounts {
            has_timepoint_column: true,
            approximate,
            exact,
            unmarked,
            invalid: 0,
            untimed,
            timed: approximate + exact + unmarked,
            half_minute: approximate + exact + unmarked,
            five_seconds: approximate + exact + unmarked,
            whole_minute: approximate + exact + unmarked,
            with_dist: 0,
        }
    }

    #[test]
    fn column_mode_needs_both_values() {
        // King County Metro: zeroes and empties, no ones.
        assert_eq!(
            declared_mode(&counts(890, 0, 209, 0)),
            Some(TimepointMode::Column)
        );
        assert_eq!(
            declared_mode(&counts(300, 700, 0, 0)),
            Some(TimepointMode::Column)
        );
        // All ones: not the column; nothing blank either.
        assert_eq!(declared_mode(&counts(0, 1000, 0, 0)), None);
        // A stray zero is not a marking.
        assert_eq!(declared_mode(&counts(1, 999_999, 0, 0)), None);
        // Blank times.
        assert_eq!(
            declared_mode(&counts(0, 0, 600, 400)),
            Some(TimepointMode::BlankTimes)
        );
        assert_eq!(declared_mode(&MarkingCounts::default()), None);
    }

    #[test]
    fn undeclared_modes() {
        let mut markings = counts(0, 0, 100, 0);
        assert_eq!(undeclared_mode(&markings, 0.6), TimepointMode::Interpolated);
        assert_eq!(
            undeclared_mode(&markings, 0.01),
            TimepointMode::WholeMinutes
        );
        markings.whole_minute = 50;
        assert_eq!(undeclared_mode(&markings, 0.01), TimepointMode::NotFound);
    }

    #[test]
    fn column_marks_approximate_stops_and_forces_ends() {
        let stops = [
            stop(Some(0), Marking::Approximate),
            stop(Some(60), Marking::Unmarked),
            stop(Some(120), Marking::Approximate),
            stop(Some(180), Marking::Exact),
            stop(None, Marking::Exact),
            stop(Some(240), Marking::Approximate),
        ];
        assert_eq!(
            marked_timepoints(&stops, TimepointMode::Column),
            [true, true, false, true, false, true]
        );
        assert_eq!(
            marked_timepoints(&stops, TimepointMode::BlankTimes),
            [true, true, true, true, false, true]
        );
    }

    #[test]
    fn finds_king_county_style_interpolation() {
        // From King County Metro's trip 552955281: timepoints at 0, 1526.6, 2463.6, 7147.1,
        // and 13228 metres; the stops between were interpolated along the shape and rounded.
        let times = [
            0.0, 120.0, 240.0, 455.0, 559.0, 780.0, 955.0, 1152.0, 1375.0, 1500.0,
        ];
        let places = [
            0.0, 1526.6, 2463.6, 4326.8, 5227.4, 7147.1, 8627.5, 10283.9, 12173.4, 13228.0,
        ];
        let interior = constant_pace_interior(&times, &places);
        assert_eq!(
            interior,
            [
                false, false, false, true, true, false, true, true, true, false
            ]
        );
    }

    #[test]
    fn whole_minute_times_rarely_line_up() {
        // Real timepoints to the minute at uneven spacing: no runs.
        let times = [0.0, 60.0, 180.0, 240.0, 420.0];
        let places = [0.0, 300.0, 700.0, 1_400.0, 1_900.0];
        assert_eq!(constant_pace_interior(&times, &places), [false; 5]);
    }

    #[test]
    fn standing_still_is_not_a_run() {
        // Equal times (a whole-minute schedule's short hops) never make a run.
        let times = [0.0, 0.0, 0.0, 60.0];
        let places = [0.0, 100.0, 200.0, 300.0];
        assert_eq!(constant_pace_interior(&times, &places), [false; 4]);
    }

    #[test]
    fn a_run_stops_where_the_pace_changes() {
        // 1 s per metre for three hops, then 2 s per metre.
        let times = [0.0, 100.0, 200.0, 300.0, 500.0, 700.0];
        let places = [0.0, 100.0, 200.0, 300.0, 400.0, 500.0];
        assert_eq!(
            constant_pace_interior(&times, &places),
            [false, true, true, false, true, false]
        );
    }

    #[test]
    fn backwards_positions_end_a_run() {
        let times = [0.0, 100.0, 200.0, 300.0];
        let places = [0.0, 100.0, 50.0, 300.0];
        assert_eq!(constant_pace_interior(&times, &places), [false; 4]);
    }

    #[test]
    fn residuals_between_whole_minutes() {
        // 08:00 and 08:06 at 0 and 600 m; between them 08:02:30 at 250 m lies on the line
        // (and 08:04:10 at 400 m is 10 s off it). Then 08:06 to 08:07 with nothing between.
        let stops = [
            stop(Some(28_800), Marking::Unmarked),
            stop(Some(28_950), Marking::Unmarked),
            stop(Some(29_050), Marking::Unmarked),
            stop(Some(29_160), Marking::Unmarked),
            stop(Some(29_220), Marking::Unmarked),
        ];
        let places = [0.0, 250.0, 400.0, 600.0, 700.0];
        let residuals = minute_anchored_residuals(&stops, &places);
        assert_eq!(residuals.len(), 1);
        assert!((residuals[0].expect("advances") - 10.0).abs() < 1e-9);
    }

    #[test]
    fn interpolated_mask_keeps_ends_and_blanks() {
        let stops = [
            stop(Some(0), Marking::Unmarked),
            stop(Some(100), Marking::Unmarked),
            stop(None, Marking::Unmarked),
            stop(Some(200), Marking::Unmarked),
        ];
        let places = [0.0, 100.0, 150.0, 200.0];
        let (mask, found) = interpolated_timepoints(&stops, Some(&places));
        assert_eq!(mask, [true, false, false, true]);
        assert_eq!(found, 1);
        let (mask, found) = interpolated_timepoints(&stops, None);
        assert_eq!(mask, [true, true, false, true]);
        assert_eq!(found, 0);
    }
}
