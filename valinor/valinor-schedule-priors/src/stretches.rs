//! Stretches: the road between consecutive timepoints of a trip, and their merging.
//!
//! Short stretches are merged until each is at least [`MERGED_MIN_SECONDS`] and
//! [`MERGED_MIN_METRES`]. The merge is decided once per *trip pattern* (trips with the same
//! stops and timepoints), not per trip: if a peak trip's stretch passed the bar and an
//! evening trip's did not, the two would merge differently, and the same road would become two
//! patterns that never meet at both hours. The bar is checked against the pattern's fastest
//! trip on each stretch, so every trip's merged stretches meet it.

use serde::{Deserialize, Serialize};

use crate::constants::{
    MERGED_MIN_METRES, MERGED_MIN_SECONDS, MIN_STRETCH_KMH, SHAPE_DIST_SLACK_M,
    SHAPE_DIST_STRETCH_RANGE,
};
use crate::distance::{DistanceUnit, LatLon};
use crate::feed::StopTime;

/// How a stretch's length was measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LengthSource {
    /// From `shape_dist_traveled`, in the feed's inferred unit.
    ShapeDist,
    /// Great-circle distance summed over the stops.
    GreatCircle,
    /// Great-circle distance, because `shape_dist_traveled` disagreed with it by more than
    /// [`SHAPE_DIST_STRETCH_RANGE`] allows.
    ShapeDistRejected,
    /// Neither: a stop has no position and no usable `shape_dist_traveled`.
    Unknown,
}

/// A stretch between two timepoints of one trip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    /// Indices of the two timepoints in the trip's stop times.
    pub from: usize,
    pub to: usize,
    /// Scheduled seconds, from leaving `from` to reaching `to`.
    pub seconds: i64,
    /// Metres, or NaN when unknown.
    pub metres: f64,
    pub source: LengthSource,
}

impl Stretch {
    /// The stops the stretch spans: hops from one stop to the next, so a stretch between two
    /// adjacent stops spans one.
    #[inline]
    pub fn stops(&self) -> usize {
        self.to - self.from
    }

    /// Whether the run is slower than [`MIN_STRETCH_KMH`]: its length over its scheduled
    /// seconds, before dwell is taken out.
    ///
    /// A run of unknown length, or of no time (a feed that gives every stop of a trip one
    /// time), has no speed to judge, and is not too slow. A length of zero is an unknown
    /// length: some feeds give every stop of a trip a distance of 0 along its shape.
    #[inline]
    pub fn is_too_slow(&self) -> bool {
        #[expect(
            clippy::cast_precision_loss,
            reason = "scheduled seconds are far below 2^52"
        )]
        let seconds = self.seconds as f64;
        // metres / seconds × 3.6 < MIN_STRETCH_KMH, without dividing by zero.
        self.metres.is_finite()
            && self.metres > 0.0
            && self.seconds > 0
            && self.metres * 3.6 < MIN_STRETCH_KMH * seconds
    }
}

/// The great-circle distance summed over stops, if every one has a position.
pub fn great_circle(stops: &[StopTime], positions: &[Option<LatLon>]) -> Option<f64> {
    let mut metres = 0.0;
    for pair in stops.windows(2) {
        let a = positions.get(pair[0].stop as usize).copied().flatten()?;
        let b = positions.get(pair[1].stop as usize).copied().flatten()?;
        metres += a.metres_to(b);
    }
    Some(metres)
}

/// Measures the road from stop `from` to stop `to` of a trip, given the trip's
/// `shape_dist_traveled` unit.
///
/// `shape_dist_traveled` is used when both ends have it, it doesn't decrease, the unit is
/// known, and it agrees with great-circle distance within [`SHAPE_DIST_STRETCH_RANGE`];
/// otherwise great-circle distance summed over every stop between.
///
/// A distance that doesn't advance never agrees, unless the stops are known to be in one
/// place: some feeds give every stop of a trip a distance of 0 along its shape, and
/// [`SHAPE_DIST_SLACK_M`] would otherwise take each of their stretches between close stops as
/// 0 m long.
pub fn measure(
    stops: &[StopTime],
    positions: &[Option<LatLon>],
    unit: Option<DistanceUnit>,
    from: usize,
    to: usize,
) -> (f64, LengthSource) {
    let straight = great_circle(&stops[from..=to], positions);
    if let Some(unit) = unit
        && let (Some(a), Some(b)) = (stops[from].dist(), stops[to].dist())
        && b >= a
    {
        let metres = (b - a) * unit.metres();
        let (low, high) = SHAPE_DIST_STRETCH_RANGE;
        let agrees = match straight {
            None => metres > 0.0,
            Some(straight) => {
                (metres > 0.0 || straight <= 0.0)
                    && metres >= low * straight - SHAPE_DIST_SLACK_M
                    && metres <= high * straight + SHAPE_DIST_SLACK_M
            }
        };
        if agrees {
            return (metres, LengthSource::ShapeDist);
        }
        if let Some(straight) = straight {
            return (straight, LengthSource::ShapeDistRejected);
        }
    }
    match straight {
        Some(metres) => (metres, LengthSource::GreatCircle),
        None => (f64::NAN, LengthSource::Unknown),
    }
}

/// The stretches of a trip between consecutive timepoints of `mask`.
///
/// `None` when a stretch's scheduled time runs backwards (the trip's times are out of order),
/// or a timepoint has no time.
pub fn stretches_of(
    stops: &[StopTime],
    mask: &[bool],
    positions: &[Option<LatLon>],
    unit: Option<DistanceUnit>,
) -> Option<Vec<Stretch>> {
    let timepoints: Vec<usize> = (0..stops.len()).filter(|&i| mask[i]).collect();
    let mut stretches = Vec::with_capacity(timepoints.len().saturating_sub(1));
    for pair in timepoints.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let seconds = i64::from(stops[to].reaches()?) - i64::from(stops[from].leaves()?);
        if seconds < 0 {
            return None;
        }
        let (metres, source) = measure(stops, positions, unit, from, to);
        stretches.push(Stretch {
            from,
            to,
            seconds,
            metres,
            source,
        });
    }
    Some(stretches)
}

/// Where merged stretches start, as indices into a trip pattern's stretches, given each
/// stretch's fastest scheduled seconds and its metres (NaN when unknown); the last merged
/// stretch ends at the end. Empty for no stretches.
///
/// Greedy from the start: stretches are added to the current merged stretch until it is at
/// least [`MERGED_MIN_SECONDS`] and [`MERGED_MIN_METRES`]. A short remainder at the end joins
/// the merged stretch before it; a pattern shorter than the bar is one merged stretch.
/// An unknown length counts as meeting the length bar, so the time bar alone decides.
pub fn merge_starts(seconds: &[i64], metres: &[f64]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut start = 0;
    let (mut acc_seconds, mut acc_metres, mut known) = (0_i64, 0.0, true);
    for (index, (&s, &m)) in seconds.iter().zip(metres).enumerate() {
        acc_seconds += s;
        if m.is_finite() {
            acc_metres += m;
        } else {
            known = false;
        }
        let long_enough = !known || acc_metres >= MERGED_MIN_METRES;
        if acc_seconds >= i64::from(MERGED_MIN_SECONDS) && long_enough {
            starts.push(start);
            start = index + 1;
            (acc_seconds, acc_metres, known) = (0, 0.0, true);
        }
    }
    if start < seconds.len() {
        // A short remainder: its own merged stretch only if nothing came before it.
        if starts.is_empty() {
            starts.push(start);
        }
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::{Marking, NO_TIME};

    fn stop(stop: u32, time: Option<i32>, dist: f32) -> StopTime {
        let time = time.unwrap_or(NO_TIME);
        StopTime {
            trip: 0,
            sequence: stop,
            stop,
            arrival: time,
            departure: time,
            dist,
            marking: Marking::Unmarked,
        }
    }

    #[test]
    fn merges_until_both_bars_are_met() {
        // Times bar alone: 120 + 150 = 270 s, then 300 s, then a 60 s remainder.
        assert_eq!(merge_starts(&[120, 150, 300, 60], &[2_000.0; 4]), [0, 2]);
        // Length bar: 300 s but 600 m needs the next stretch.
        assert_eq!(
            merge_starts(&[300, 300, 300], &[600.0, 600.0, 1_500.0]),
            [0, 2]
        );
        // Everything passes: no merging.
        assert_eq!(merge_starts(&[240, 240], &[1_000.0, 1_000.0]), [0, 1]);
        // A trip shorter than the bar is one stretch.
        assert_eq!(merge_starts(&[60, 60], &[100.0, 100.0]), [0]);
        assert!(merge_starts(&[], &[]).is_empty());
        // Unknown lengths: time decides.
        assert_eq!(
            merge_starts(&[240, 100, 200], &[f64::NAN, 10.0, f64::NAN]),
            [0, 1]
        );
    }

    #[test]
    fn a_run_slower_than_a_walk_is_too_slow() {
        let run = |metres: f64, seconds: i64| Stretch {
            from: 0,
            to: 1,
            seconds,
            metres,
            source: LengthSource::ShapeDist,
        };
        // 3 km/h is 1 km in 20 minutes: exactly that counts, a second longer doesn't.
        assert!(!run(1_000.0, 1_200).is_too_slow());
        assert!(run(1_000.0, 1_201).is_too_slow());
        // 06:45 to 29:15 over 2 km.
        assert!(run(2_000.0, 22 * 3_600 + 1_800).is_too_slow());
        // An ordinary bus: 2.4 km in 6.5 minutes.
        assert!(!run(2_400.0, 390).is_too_slow());
        // No speed to judge: unknown length (a zero is one too), or no time.
        assert!(!run(f64::NAN, 100_000).is_too_slow());
        assert!(!run(1_000.0, 0).is_too_slow());
        assert!(!run(0.0, 0).is_too_slow());
        assert!(!run(0.0, 60).is_too_slow());
    }

    #[test]
    fn stretches_and_lengths() {
        let positions = vec![
            LatLon::new(47.0, -122.0),
            LatLon::new(47.005, -122.0),
            LatLon::new(47.01, -122.0),
            None,
        ];
        let stops = [
            stop(0, Some(0), 0.0),
            stop(1, Some(100), 600.0),
            stop(2, Some(300), 1_200.0),
        ];
        let mask = [true, false, true];
        let with_dist =
            stretches_of(&stops, &mask, &positions, Some(DistanceUnit::Metres)).expect("ordered");
        assert_eq!(with_dist.len(), 1);
        assert_eq!(with_dist[0].seconds, 300);
        assert_eq!(with_dist[0].stops(), 2);
        assert_eq!(with_dist[0].source, LengthSource::ShapeDist);
        assert!((with_dist[0].metres - 1_200.0).abs() < 1e-9);
        let great_circle = stretches_of(&stops, &mask, &positions, None).expect("ordered");
        assert_eq!(great_circle[0].source, LengthSource::GreatCircle);
        assert!((great_circle[0].metres - 1_112.0).abs() < 5.0);
        // A stop without a position and no distance: unknown.
        let unplaced = [stop(0, Some(0), f32::NAN), stop(3, Some(60), f32::NAN)];
        let stretches = stretches_of(&unplaced, &[true, true], &positions, None).expect("ordered");
        assert_eq!(stretches[0].source, LengthSource::Unknown);
        assert!(stretches[0].metres.is_nan());
        // A distance far longer than the stops are apart: great-circle instead.
        let wrong = [stop(0, Some(0), 0.0), stop(2, Some(300), 50_000.0)];
        let stretches = stretches_of(
            &wrong,
            &[true, true],
            &positions,
            Some(DistanceUnit::Metres),
        )
        .expect("ordered");
        assert_eq!(stretches[0].source, LengthSource::ShapeDistRejected);
        assert!((stretches[0].metres - 1_112.0).abs() < 5.0);
        // A distance that doesn't advance between stops 556 m apart, within the slack: still not
        // 0 m long.
        let zero = [stop(0, Some(0), 0.0), stop(1, Some(60), 0.0)];
        let units = Some(DistanceUnit::Metres);
        let stretches = stretches_of(&zero, &[true, true], &positions, units).expect("ordered");
        assert_eq!(stretches[0].source, LengthSource::ShapeDistRejected);
        assert!((stretches[0].metres - 556.0).abs() < 5.0);
        // Nor is it without positions: unknown.
        let unplaced = [stop(3, Some(0), 0.0), stop(3, Some(60), 0.0)];
        let stretches = stretches_of(&unplaced, &[true, true], &positions, units).expect("ordered");
        assert_eq!(stretches[0].source, LengthSource::Unknown);
        // Stops in one place: 0 m is right.
        let same_place = [stop(1, Some(0), 600.0), stop(1, Some(60), 600.0)];
        let stretches =
            stretches_of(&same_place, &[true, true], &positions, units).expect("ordered");
        assert_eq!(stretches[0].source, LengthSource::ShapeDist);
        assert!(stretches[0].metres.abs() < 1e-9);
        // Times running backwards.
        let backwards = [stop(0, Some(100), 0.0), stop(1, Some(50), 10.0)];
        assert!(stretches_of(&backwards, &[true, true], &positions, None).is_none());
    }
}
