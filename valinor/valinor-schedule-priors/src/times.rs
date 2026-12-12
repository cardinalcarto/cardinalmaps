//! Stage 3 for one feed: each placed pattern's scheduled time by hour of the week ("Stage 3:
//! time each stretch by hour of week" in the design).
//!
//! Stage 2 places a survey pattern on each of the shapes its trips use ([`PlacedPattern`]), and
//! the roads of two shapes can differ, so the unit timed here is the same: a pattern on one
//! shape. [`time_feed`] surveys the feed again exactly as stages 1 and 2 do ([`analyse_with`]),
//! and adds each trip's scheduled seconds on each merged stretch to the placement of its own
//! pattern and shape, at the hours and with the trip-dates the survey counts
//! ([`crate::clock::TripClock::hours`]: once for each date its service runs in the survey
//! window, frequencies expanded, at the local hour at the stretch's first timepoint). Runs the
//! survey leaves out as too slow ([`crate::constants::MIN_STRETCH_KMH`]) are not timed; they are
//! counted. A placement's time at an hour, its light-traffic time, and its peak time are then
//! the survey's own summaries ([`PatternTable::summarise`]): medians over trip-dates.
//!
//! # Dwell
//!
//! A stretch's time runs from leaving its first timepoint to reaching its last, so the dwell in
//! it is at the stops strictly between them. [`dwell_s`] takes [`ASSUMED_DWELL_S`] out for each,
//! the same at every hour, at most [`DWELL_CAP_SHARE`] of the placement's fastest hourly time (so
//! a stretch of many close stops keeps some time to compare). Taking the same seconds out of
//! every trip moves every median and the light time by exactly that much, so a placement keeps
//! its times with dwell and the stage 4 fit can take out any other dwell (its dwell check)
//! without timing the feed again.
//!
//! Trips without a shape, whose shape stage 2 didn't place the pattern on, or that run on no
//! date of the survey window add nothing; they are counted.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::calendar::SurveyWindow;
use crate::constants::{ASSUMED_DWELL_S, DWELL_CAP_SHARE};
use crate::feed::{FeedData, ShapeRef, ShapeTable};
use crate::matching::PlacedPattern;
use crate::patterns::{PatternInfo, PatternTable, PatternTimes};
use crate::survey::{SurveyOptions, analyse_with};

/// One hour of the week a placement runs at.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HourTimes {
    /// The hour of the week, Monday 00:00 being 0 (the survey's
    /// [`crate::patterns::HourOfWeek`]).
    pub hour: u8,
    /// The median scheduled seconds over the hour's trip-dates, dwell included.
    pub seconds: u32,
    /// The same with the placement's dwell taken out.
    pub seconds_without_dwell: f64,
    /// Trip-dates in the survey window at the hour.
    pub trip_dates: u64,
}

/// A placed pattern's times over the week.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacedTimes {
    /// The survey's pattern and the shape stage 2 placed it on: the placement's key.
    pub pattern: u32,
    pub shape_id: String,
    /// Stops strictly between the stretch's two timepoints.
    pub interior_stops: u32,
    /// Trips (rows of `trips.txt`) timed on it: those that added a trip-date.
    pub trips: u64,
    /// The fastest hourly median, dwell included.
    pub fastest_seconds: u32,
    /// The dwell taken out ([`dwell_s`] at [`ASSUMED_DWELL_S`]), and whether the cap set it.
    pub dwell_seconds: f64,
    pub dwell_capped: bool,
    /// The survey's light-traffic and peak times, dwell included
    /// ([`crate::patterns::PatternTimes`]).
    pub light_seconds: Option<u32>,
    pub peak_seconds: Option<u32>,
    /// The hours of the week (as [`HourTimes::hour`]) its light time was taken from, with the
    /// trip-dates in each, in hour order; empty without a light time.
    pub light_hours: Vec<(u8, u64)>,
    /// Whether its peak is at least the survey's bar over its light time, dwell included
    /// (`None` when it can't be tested).
    pub varies: Option<bool>,
    /// Each hour it runs at, in hour order.
    pub hours: Vec<HourTimes>,
}

/// What stage 3 counted for a feed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TimesSummary {
    /// Placements given by stage 2, and those with any timed trip.
    pub placements: u64,
    pub placements_timed: u64,
    /// Trips' merged stretches that added a trip-date to a placement, and the trip-dates they
    /// stand for.
    pub stretches_timed: u64,
    pub trip_dates: u64,
    /// Merged stretches of trips with no usable shape, or on a (pattern, shape) stage 2 didn't
    /// place (left out there, or of an agency that doesn't pass), or leaving their first
    /// timepoint at no time, or of trips that run on no date of the survey window (the survey's
    /// `trips_without_dates`).
    pub stretches_without_shape: u64,
    pub stretches_not_placed: u64,
    pub stretches_without_time: u64,
    pub stretches_without_dates: u64,
    /// Trips' runs over a placement's merged stretch left out for being slower than
    /// [`crate::constants::MIN_STRETCH_KMH`] (the survey leaves them out of its patterns too).
    pub stretches_too_slow: u64,
    /// Placements whose dwell the cap set.
    pub dwell_capped: u64,
}

/// Stage 3's result for one feed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FeedTimes {
    /// The survey window's length in weeks: trip-dates over it are trips a week.
    pub window_weeks: f64,
    pub summary: TimesSummary,
    /// One per placement stage 2 gave, in its order; a placement with no timed trip has no hours.
    pub placements: Vec<PlacedTimes>,
}

/// The dwell taken out of a stretch with `interior_stops` stops between its timepoints and a
/// fastest hourly time of `fastest_seconds`, at `per_stop` seconds a stop, and whether the cap
/// set it (see the module documentation).
#[inline]
#[must_use]
pub fn dwell_s(interior_stops: u32, fastest_seconds: u32, per_stop: f64) -> (f64, bool) {
    let assumed = per_stop * f64::from(interior_stops);
    let cap = DWELL_CAP_SHARE * f64::from(fastest_seconds);
    if assumed > cap {
        (cap, true)
    } else {
        (assumed, false)
    }
}

/// Times a feed already read against stage 2's placements of it (see the module documentation).
///
/// `placed` must be stage 2's result for the same feed and survey options, so the survey's
/// pattern numbers are the same.
#[must_use]
pub fn time_feed(
    feed: &FeedData,
    shapes: &ShapeTable,
    options: SurveyOptions,
    placed: &[PlacedPattern],
) -> FeedTimes {
    let index: HashMap<(u32, &str), u32> = placed
        .iter()
        .enumerate()
        .filter_map(|(i, p)| Some(((p.pattern, p.shape_id.as_str()), u32::try_from(i).ok()?)))
        .collect();
    let mut table = PatternTable::default();
    for p in placed {
        table.push(PatternInfo {
            interior_stops: p.interior_stops,
            ..PatternInfo::default()
        });
    }
    let mut summary = TimesSummary {
        placements: placed.len() as u64,
        ..TimesSummary::default()
    };
    let mut trips = vec![0_u64; placed.len()];
    let analysis = analyse_with(feed, options, |visit| {
        let shape_id = feed
            .trips
            .get(visit.trip as usize)
            .and_then(|t| match t.shape {
                // A shape stage 2 could match: one `shapes.txt` gives points for.
                ShapeRef::Named(s)
                    if shapes.shapes.get(s as usize).is_some_and(Option::is_some) =>
                {
                    shapes.shape_ids.get(s as usize).map(String::as_str)
                }
                _ => None,
            });
        if let Some(shape_id) = shape_id {
            summary.stretches_too_slow += visit
                .too_slow
                .iter()
                .filter(|(_, pattern)| index.contains_key(&(*pattern, shape_id)))
                .count() as u64;
        }
        let mut counted = Vec::new();
        for &(stretch, pattern) in visit.merged {
            let Some(shape_id) = shape_id else {
                summary.stretches_without_shape += 1;
                continue;
            };
            let Some(&placement) = index.get(&(pattern, shape_id)) else {
                summary.stretches_not_placed += 1;
                continue;
            };
            let Some((stop, leaves)) = visit
                .stops
                .get(stretch.from)
                .and_then(|s| Some((s.stop, s.leaves()?)))
            else {
                summary.stretches_without_time += 1;
                continue;
            };
            // As the survey takes a stretch's seconds, at its hours.
            let seconds = u32::try_from(stretch.seconds).unwrap_or(u32::MAX);
            let mut dated = false;
            visit.clock.hours(stop, leaves, |hour, weight| {
                table.add_time(placement, hour, seconds, weight);
                summary.trip_dates += weight;
                dated = true;
            });
            // A trip whose service has no date in the survey window, or whose frequencies start
            // no trip, adds no time: it isn't timed on the placement.
            if !dated {
                summary.stretches_without_dates += 1;
                continue;
            }
            summary.stretches_timed += 1;
            if !counted.contains(&placement) {
                counted.push(placement);
                trips[placement as usize] += 1;
            }
        }
    });
    let window_weeks = analysis.survey.window.map_or(0.0, SurveyWindow::weeks);
    let placements = placed
        .iter()
        .zip(table.summarise())
        .zip(trips)
        .map(|((p, times), trips)| {
            let placed = placed_times(p, &times, trips);
            if !placed.hours.is_empty() {
                summary.placements_timed += 1;
                summary.dwell_capped += u64::from(placed.dwell_capped);
            }
            placed
        })
        .collect();
    FeedTimes {
        window_weeks,
        summary,
        placements,
    }
}

/// A placement's times, from its summarised table and the trips timed on it.
fn placed_times(p: &PlacedPattern, times: &PatternTimes, trips: u64) -> PlacedTimes {
    let fastest = times.range().map_or(0, |(fastest, _)| fastest);
    let (dwell, capped) = dwell_s(p.interior_stops, fastest, ASSUMED_DWELL_S);
    PlacedTimes {
        pattern: p.pattern,
        shape_id: p.shape_id.clone(),
        interior_stops: p.interior_stops,
        trips,
        fastest_seconds: fastest,
        dwell_seconds: dwell,
        dwell_capped: capped,
        light_seconds: times.light,
        peak_seconds: times.peak,
        light_hours: times
            .light_hours
            .iter()
            .map(|&(hour, dates)| (hour.0, dates))
            .collect(),
        varies: times.varies(),
        hours: hour_times(&table_entries(times), dwell),
    }
}

/// A placement's hourly medians with their trip-dates.
fn table_entries(times: &PatternTimes) -> Vec<(u8, u32, u64)> {
    times
        .hourly_dates
        .iter()
        .zip(&times.hourly)
        .map(|(&dates, &(hour, seconds))| (hour.0, seconds, dates))
        .collect()
}

fn hour_times(entries: &[(u8, u32, u64)], dwell: f64) -> Vec<HourTimes> {
    entries
        .iter()
        .map(|&(hour, seconds, trip_dates)| HourTimes {
            hour,
            seconds,
            seconds_without_dwell: f64::from(seconds) - dwell,
            trip_dates,
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fmt::Write as _;

    use valinor_gtfs::InMemorySource;

    use super::*;
    use crate::feed::read_feed_with_shapes;
    use crate::matching::PlacedPattern;
    use crate::placement::StopMethod;
    use crate::time::parse_date;

    /// Five stops 0.01° apart (about 1,112 m) on a meridian; two shapes over them; weekday
    /// service in December 2026.
    fn source(stop_times: &str, frequencies: Option<&str>) -> InMemorySource {
        let source = InMemorySource::new()
            .with(
                "agency.txt",
                "agency_name,agency_timezone\nA,America/Los_Angeles\n",
            )
            .with("routes.txt", "route_id,route_type\nr,3\n")
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s1\nr,wk,midday,s2\n\
                 r,wk,night,s2\nr,wk,bare,\n",
            )
            .with(
                "calendar.txt",
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
                 wk,1,1,1,1,1,0,0,20261201,20261231\n",
            )
            .with(
                "shapes.txt",
                "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence\n\
                 s1,47.0,-122.0,1\ns1,47.04,-122.0,2\ns2,47.0,-122.0001,1\ns2,47.04,-122.0001,2\n",
            )
            .with(
                "stops.txt",
                "stop_id,stop_lat,stop_lon\na,47.00,-122.0\nb,47.01,-122.0\nc,47.02,-122.0\n\
                 d,47.03,-122.0\ne,47.04,-122.0\n",
            )
            .with("stop_times.txt", stop_times);
        match frequencies {
            Some(f) => source.with("frequencies.txt", f),
            None => source,
        }
    }

    /// A trip's five stops from `start` (HH:MM), with timepoints at a, c, and e, and `first`
    /// and `second` minutes for its two stretches.
    fn trip(id: &str, start: (u32, u32), first: u32, second: u32) -> String {
        let at = |minutes: u32| {
            let m = start.0 * 60 + start.1 + minutes;
            format!("{:02}:{:02}:00", m / 60, m % 60)
        };
        let half = |m: u32| m / 2;
        [
            ("a", 0, 1),
            ("b", half(first), 0),
            ("c", first, 1),
            ("d", first + half(second), 0),
            ("e", first + second, 1),
        ]
        .iter()
        .enumerate()
        .fold(String::new(), |mut rows, (i, (stop, minutes, tp))| {
            let _ = writeln!(rows, "{id},{t},{t},{stop},{},{tp}", i + 1, t = at(*minutes));
            rows
        })
    }

    /// Stage 2's placement of `pattern` on `shape`, with one interior stop and nothing else.
    pub(crate) fn placed(pattern: u32, shape: &str) -> PlacedPattern {
        PlacedPattern {
            pattern,
            agency_id: String::new(),
            from_stop_id: String::new(),
            to_stop_id: String::new(),
            interior_stops: 1,
            shape_id: shape.to_owned(),
            trips: 0,
            weekly_runs: 0.0,
            weekly_km: 0.0,
            stop_method: StopMethod::ShapeDist,
            from_m: 0.0,
            to_m: 0.0,
            from_offset_m: None,
            to_offset_m: None,
            survey_metres: None,
            light_seconds: None,
            matched_metres: 0.0,
            default_seconds: 0.0,
            no_priors_seconds: 0.0,
            cells: Vec::new(),
            no_priors: Vec::new(),
        }
    }

    /// The first day of the test calendar, so the survey window is all of December 2026.
    fn options() -> SurveyOptions {
        SurveyOptions {
            reference: parse_date("20261201").expect("a date"),
        }
    }

    #[test]
    fn each_trip_is_timed_on_its_own_shapes_placement() {
        let stop_times = format!(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n{}{}{}{}",
            trip("peak", (8, 0), 8, 6),
            trip("midday", (11, 0), 6, 6),
            trip("night", (22, 0), 5, 5),
            trip("bare", (12, 0), 6, 6),
        );
        let (feed, shapes) = read_feed_with_shapes(&mut source(&stop_times, None)).expect("reads");
        // Pattern 0 (a→c) on both shapes; pattern 1 (c→e) only on s2.
        let placements = [placed(0, "s1"), placed(0, "s2"), placed(1, "s2")];
        let times = time_feed(&feed, &shapes, options(), &placements);
        assert_eq!(times.placements.len(), 3);
        let s1 = &times.placements[0];
        assert_eq!(s1.trips, 1);
        // Monday 08:00 is hour 8; the peak trip runs a→c in 8 minutes.
        assert_eq!(s1.hours.len(), 5, "{s1:?}");
        assert!(
            s1.hours
                .iter()
                .all(|h| h.seconds == 480 && h.hour % 24 == 8)
        );
        let s2 = &times.placements[1];
        assert_eq!(s2.trips, 2);
        let hours: Vec<(u8, u32)> = s2.hours.iter().map(|h| (h.hour, h.seconds)).collect();
        assert_eq!(&hours[..2], &[(11, 360), (22, 300)]);
        // One interior stop: 15 s of dwell, taken out of every hour.
        assert!((s2.dwell_seconds - 15.0).abs() < 1e-12 && !s2.dwell_capped);
        assert!((s2.hours[0].seconds_without_dwell - 345.0).abs() < 1e-12);
        // Pattern 1 on s1 (the peak trip's c→e) was not placed; the bare trip has no shape.
        assert_eq!(times.summary.stretches_not_placed, 1);
        assert_eq!(times.summary.stretches_without_shape, 2);
        assert_eq!(times.summary.placements_timed, 3);
        let dates: u64 = s1.hours.iter().map(|h| h.trip_dates).sum();
        assert!(dates > 0);
        // A calendar shorter than a year that starts at the reference date is counted whole:
        // its 31 days.
        assert!((times.window_weeks - 31.0 / 7.0).abs() < 1e-9);
    }

    #[test]
    fn runs_too_slow_are_not_timed_and_are_counted() {
        // The midday trip's c→e (2.2 km) is scheduled over 25 hours.
        let stop_times = format!(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n{}{}",
            trip("peak", (8, 0), 8, 6),
            trip("midday", (11, 0), 6, 1_500),
        );
        let (feed, shapes) = read_feed_with_shapes(&mut source(&stop_times, None)).expect("reads");
        let placements = [placed(0, "s1"), placed(0, "s2"), placed(1, "s2")];
        let times = time_feed(&feed, &shapes, options(), &placements);
        assert_eq!(times.summary.stretches_too_slow, 1);
        // The midday trip's a→c is timed on s2; its c→e is not, and nothing else runs it on s2.
        assert_eq!(times.placements[1].trips, 1);
        assert!(times.placements[2].hours.is_empty());
        assert_eq!(times.summary.placements_timed, 2);
        // The peak trip's c→e is on s1, where pattern 1 isn't placed.
        assert_eq!(times.summary.stretches_not_placed, 1);
    }

    #[test]
    fn a_trip_that_runs_on_no_date_of_the_window_is_not_timed_and_is_counted() {
        // The midday trip's service ended long before the survey window.
        let stop_times = format!(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n{}{}",
            trip("peak", (8, 0), 8, 6),
            trip("midday", (11, 0), 6, 6),
        );
        let mut source = source(&stop_times, None)
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s1\nr,old,midday,s2\n",
            )
            .with(
                "calendar.txt",
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
                 wk,1,1,1,1,1,0,0,20261201,20261231\nold,1,1,1,1,1,0,0,20250101,20250131\n",
            );
        let (feed, shapes) = read_feed_with_shapes(&mut source).expect("reads");
        let times = time_feed(
            &feed,
            &shapes,
            options(),
            &[placed(0, "s1"), placed(0, "s2")],
        );
        let s2 = &times.placements[1];
        assert_eq!((s2.trips, s2.hours.len()), (0, 0), "{s2:?}");
        assert_eq!(times.placements[0].trips, 1);
        let s = &times.summary;
        // The peak trip's a→c is timed; the midday trip's is counted as running on no date.
        assert_eq!((s.stretches_timed, s.stretches_without_dates), (1, 1));
        assert_eq!(s.placements_timed, 1);
        // Both trips' c→e (pattern 1) are on placements stage 2 didn't make.
        assert_eq!(s.stretches_not_placed, 2);
    }

    #[test]
    fn frequencies_are_expanded_into_their_hours() {
        let stop_times = format!(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n{}",
            trip("midday", (10, 0), 6, 6),
        );
        let frequencies =
            "trip_id,start_time,end_time,headway_secs\nmidday,10:00:00,12:00:00,1800\n";
        let (feed, shapes) =
            read_feed_with_shapes(&mut source(&stop_times, Some(frequencies))).expect("reads");
        let times = time_feed(&feed, &shapes, options(), &[placed(0, "s2")]);
        let p = &times.placements[0];
        // Trips at 10:00, 10:30, 11:00, 11:30: two an hour at 10 and 11 on each weekday.
        let monday: Vec<(u8, u64)> = p
            .hours
            .iter()
            .filter(|h| h.hour < 24)
            .map(|h| (h.hour, h.trip_dates))
            .collect();
        let dates = monday[0].1;
        assert_eq!(monday, [(10, dates), (11, dates)]);
        assert_eq!(dates % 2, 0);
    }

    #[test]
    fn the_dwell_cap_keeps_half_the_fastest_time() {
        assert_eq!(dwell_s(2, 300, 15.0), (30.0, false));
        assert_eq!(dwell_s(12, 240, 15.0), (120.0, true));
        assert_eq!(dwell_s(0, 240, 30.0), (0.0, false));
        assert_eq!(dwell_s(5, 0, 15.0), (0.0, true));
    }
}
