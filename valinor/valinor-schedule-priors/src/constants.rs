//! The job's constants, in one place, grouped by stage.
//!
//! Every number here is a first guess (see "Not yet decided" in
//! `docs/traffic-priors-from-schedules.md`), kept with its reason so the first planet survey
//! can be used to review it.

/// The version of the survey's output.
///
/// It is part of each per-feed result's path, so a change to what the survey computes
/// (raise this) reruns every feed, while a rerun of the same code skips feeds it has seen.
///
/// Version 5: a merged stretch gives back the hold scheduled at each timepoint merged away
/// inside it, up to [`ASSUMED_DWELL_S`], so the dwell taken out per interior stop doesn't come
/// off on top of a hold the sum of parts already left out.
///
/// Version 6: a trip's run over a merged stretch slower than [`MIN_STRETCH_KMH`] is left out
/// (and counted); and a stretch's hour of the week is the local hour at its first timepoint,
/// converted from the agency's time zone to the stop's (`stop_timezone`, or its parent
/// station's) where the stop has one ([`crate::clock`]).
///
/// Version 7: a run whose length is zero is of unknown length, not too slow.
///
/// Version 8: a `shape_dist_traveled` that doesn't advance between stops that are apart is not
/// a length of 0 (and a trip whose column never advances has no unit); a feed still running at
/// the reference date is surveyed from that date, never back into the timetable it replaced;
/// coaches (route types 200–209) are buses; marking shares count each stop time once; merged
/// patterns are counted for every agency that runs them; and a merged stretch is labelled by its
/// least-trusted part.
pub const SURVEY_VERSION: u32 = 8;

/// Whether a GTFS `route_type` is a bus on the road network: bus (3), trolleybus (11), and
/// the extended coach (200–209), bus (700–799), and trolleybus (800) types.
///
/// Rail, ferries, and the rest say nothing about road traffic.
#[inline]
pub const fn is_road_bus(route_type: i64) -> bool {
    matches!(route_type, 3 | 11 | 200..=209 | 700..=800)
}

/// The share of bus stop times that must carry a value for that value to count as "present".
///
/// The design says "both 0 and 1 present" and "blank times at some stops".
/// A feed of ten million stop times with a handful of stray blanks or zeroes is a feed
/// with a few mistakes, not one that marks timepoints that way, so a value must be on at least
/// 1% of stop times to choose the mode.
pub const MARKING_MIN_SHARE: f64 = 0.01;

/// How far, in seconds, a stop's time may be from the constant-pace line through two
/// timepoints for the stop to count as interpolated.
///
/// "To the second": scheduling software rounds an interpolated time to a whole second,
/// to the nearest or down, so the line and the time differ by less than a second.
pub const INTERPOLATION_TOLERANCE_S: f64 = 1.0;

/// The share of an agency's stop times found inside constant-pace runs for it to be labelled
/// `interpolated`. A label for reporting only: whatever the share, an agency that marks
/// nothing has its timepoints picked from the runs found, and every other timed stop counts.
pub const INTERPOLATED_MIN_SHARE: f64 = 0.2;

/// The share of an agency's stop times that must fall on a whole minute for it to be
/// labelled `whole_minutes` (when not labelled `interpolated`). A label for reporting only.
pub const WHOLE_MINUTE_MIN_SHARE: f64 = 0.99;

/// The shortest scheduled time of a merged stretch, in seconds.
///
/// A time rounded to the minute is off by up to 30 seconds at each end,
/// a quarter of 4 minutes at worst, and that averages out over trips.
pub const MERGED_MIN_SECONDS: u32 = 240;

/// The shortest length of a merged stretch, in metres.
pub const MERGED_MIN_METRES: f64 = 1_000.0;

/// The slowest a trip may run over a merged stretch, in km/h (the stretch's length over its
/// scheduled seconds, before dwell is taken out), for the run to count; a slower run is left
/// out of the survey's patterns and stage 3's times, and counted
/// ([`crate::stretches::Stretch::is_too_slow`]).
///
/// Slower than a walk over a kilometre or more (merged stretches are at least
/// [`MERGED_MIN_METRES`], unless a whole trip is shorter) is a data fault or a layover, not
/// traffic the model can hold: a priors file holds at most four times the light-traffic time
/// (stage 4's cap on depth), and a bus that takes four times its light-traffic time over a
/// stretch still runs faster than a walk unless its light-traffic speed is under 12 km/h.
/// Some feeds have times that jump by most of a day between consecutive stops (`ro-Oradea` goes
/// from 06:45 to 29:15), and taken at face value two such feeds gave 81% of the planet's
/// held-out squared error.
pub const MIN_STRETCH_KMH: f64 = 3.0;

/// The dwell assumed at each stop inside a stretch, in seconds, for the dwell cap.
pub const ASSUMED_DWELL_S: f64 = 15.0;

/// The share of a pattern's fastest scheduled time that assumed dwell may take up
/// before the dwell cap applies.
pub const DWELL_CAP_SHARE: f64 = 0.5;

/// How much longer a pattern's peak time must be than its light-traffic time to "vary".
pub const VARIES_MIN_RATIO: f64 = 1.05;

/// The peak-over-light ratios at which varying trip-kilometres are also kept, so the report
/// can show other bars exactly. Includes [`VARIES_MIN_RATIO`].
pub const GRID_RATIOS: [f64; 3] = [1.02, VARIES_MIN_RATIO, 1.10];

/// The share of an agency's testable trip-kilometres (weekly scheduled trip-km on its testable
/// patterns) that must be on varying patterns for the agency to pass. Decided by the user.
pub const PASS_MIN_VARYING_KM_SHARE: f64 = 0.2;

/// How many testable patterns an agency needs before its varying share is judged.
///
/// One: the design sets no minimum. Kept so the survey can say whether small feeds
/// pass or fail by noise.
pub const PASS_MIN_TESTABLE_PATTERNS: usize = 1;

/// The share of a feed's bus trips that must have a shape that exists for the feed to have
/// "bus trips with shapes".
///
/// Stage 2 matches shapes to roads, and only shaped trips reach it. A feed where a few
/// trips have shapes would pass on the strength of trips the job then cannot use.
pub const PASS_MIN_SHAPED_TRIP_SHARE: f64 = 0.5;

/// Weekday hours (local, 0–23) at the peak: 07–09 and 16–18.
pub const PEAK_HOURS: [u8; 4] = [7, 8, 16, 17];

/// Weekday night hours (local, 0–23): 21–05.
///
/// The survey's first measure of light traffic, kept to report how much service has no
/// night-time baseline of its own (stage 4 must infer one). An hour belongs to the day its
/// service date and time put it on, so 01:00 on a Monday is a weekday night hour and 01:00 on
/// a Saturday is not.
pub const NIGHT_HOURS: [u8; 8] = [21, 22, 23, 0, 1, 2, 3, 4];

/// The share, in percent, of a pattern's off-peak trip-dates whose hours make up its light time.
///
/// A pattern's light time is the median over its fastest off-peak hours, ranked by their
/// neighbouring hours, holding a quarter of its off-peak service (see `patterns::light_time`).
/// A quarter: enough trips that one odd trip can't set it, few enough that it stays in the quiet
/// hours of a pattern that runs all day.
pub const LIGHT_FASTEST_PERCENT: u64 = 25;

/// The fewest hours of the week outside the peak a pattern must have ranked (see
/// [`LIGHT_NEIGHBOUR_HOURS`]) to have a light time.
///
/// With one or two, the "light" hours would be the peak's shoulders or a single trip.
pub const LIGHT_MIN_HOURS: usize = 3;

/// How far away, in hours, the nearest hour with service before or after an off-peak hour
/// may be and still rank it for the light time.
///
/// An hour is ranked by its neighbours, not its own times, so the choice of light hours is
/// not drawn to whichever hours a rounding or an odd trip made fast. Three hours keeps a
/// pattern that runs every two hours rankable while staying in the same part of the day.
pub const LIGHT_NEIGHBOUR_HOURS: i16 = 3;

/// How many days of calendar the survey weights trips over.
///
/// A trip counts once per date it runs. A calendar that claims to run until 2099 would
/// otherwise outweigh a real one by decades, and a feed that keeps last year's timetable would
/// be weighted toward it. So the survey counts dates within one year (52 weeks) from the
/// reference date (see [`crate::calendar::SurveyWindow`]).
pub const WINDOW_DAYS: i32 = 364;

/// The most trips a single `frequencies.txt` row may stand for.
///
/// A headway of one second over a day would otherwise be 86,400 trips; a minute's headway
/// for 24 hours is 1,440. Rows beyond this are cut short and counted.
pub const MAX_FREQUENCY_TRIPS_PER_ROW: u32 = 1_440;

/// The most bus stop times a feed may have.
///
/// The largest feed of the 2026-12-05 planet (Germany) has about 70 million stop times in all.
/// A feed that claims more is refused rather than allowed to exhaust memory and end the run.
pub const MAX_BUS_STOP_TIMES: usize = 300_000_000;

/// The side of a region square, in degrees: Valhalla's level-0 tiles.
pub const REGION_DEGREES: i16 = 4;

/// The fewest patterns from passing feeds for a region to count as well covered.
///
/// From the design: a region and class group enters the priors file with at least 50.
///
/// In stage 4, counted in distinct survey patterns (an agency's stop sequence, on however many
/// shapes) that give the fit observations, after patterns whose baseline fails are left out;
/// not in placements.
pub const REGION_MIN_PATTERNS: u64 = 50;

/// The width of a length bin in the stretch histograms, in metres.
pub const LENGTH_BIN_M: f64 = 10.0;

/// The quantiles every distribution reports.
pub const QUANTILES: [f64; 5] = [0.10, 0.25, 0.50, 0.75, 0.90];

/// The width of a bin of a pattern's slowest-over-fastest ratio, in the histograms.
pub const RATIO_BIN: f64 = 0.01;

/// The units `shape_dist_traveled` may be in, with metres per unit.
pub const DISTANCE_UNITS: [(crate::distance::DistanceUnit, f64); 4] = [
    (crate::distance::DistanceUnit::Metres, 1.0),
    (crate::distance::DistanceUnit::Kilometres, 1_000.0),
    (crate::distance::DistanceUnit::Miles, 1_609.344),
    (crate::distance::DistanceUnit::Feet, 0.3048),
];

/// The typical ratio of road distance to great-circle distance between consecutive stops.
///
/// `shape_dist_traveled` in metres runs a little longer than the straight line between stops;
/// the unit chosen is the one that puts the feed's ratio nearest this.
/// Stops are close together, so the straight lines between them follow the road closely:
/// King County Metro's feed (in feet) gives 1.08.
pub const TYPICAL_DETOUR: f64 = 1.1;

/// The range of road-over-great-circle ratios a unit must give to be accepted.
///
/// Outside it, the column is not a distance in any unit we know (some feeds put shape point
/// indices there), and lengths fall back to great-circle distance.
pub const DETOUR_RANGE: (f64, f64) = (0.9, 2.5);

/// The shortest great-circle trip, in metres, used to infer the distance unit.
///
/// Short trips (a loop around one block) give a noisy ratio; they take the feed's unit.
pub const UNIT_MIN_TRIP_M: f64 = 500.0;

/// The range of road-over-great-circle ratios a single stretch's `shape_dist_traveled` length
/// may have, with [`SHAPE_DIST_SLACK_M`] either way; outside it, the stretch is measured by
/// great-circle distance instead.
///
/// The unit is inferred per trip, since a regional feed merges agencies that each use their own
/// (the San Francisco Bay Area feed mixes metres, feet, and miles). This guard catches the rest:
/// a single stop with a wrong distance.
pub const SHAPE_DIST_STRETCH_RANGE: (f64, f64) = (0.8, 5.0);

/// The slack around [`SHAPE_DIST_STRETCH_RANGE`], in metres, for stretches between close stops,
/// whose positions and distances are each off by a few metres.
pub const SHAPE_DIST_SLACK_M: f64 = 500.0;
