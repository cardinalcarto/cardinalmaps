//! Stage 1: the survey of one feed.
//!
//! [`survey_feed`] reads a feed ([`crate::feed`]) and decides whether its schedule can say
//! anything about traffic ("Stage 1: survey each feed" in the design). It records the feed's
//! bus service, calendars, shapes, how it marks timepoints, its stretches before and after
//! merging, the dwell cap, how its patterns vary, a verdict, and its evidence by region.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use valinor_gtfs::GtfsSource;

use crate::calendar::{Service, SurveyWindow};
use crate::clock::{FeedClock, ServiceDays, TripClock};
use crate::constants::{
    ASSUMED_DWELL_S, INTERPOLATION_TOLERANCE_S, LENGTH_BIN_M, PASS_MIN_SHAPED_TRIP_SHARE,
    PASS_MIN_TESTABLE_PATTERNS, PASS_MIN_VARYING_KM_SHARE, UNIT_MIN_TRIP_M,
};
use crate::distance::{DistanceUnit, LatLon, infer_unit};
use crate::error::FeedError;
use crate::feed::{
    FeedData, MarkingCounts, ReadCounts, ShapeRef, StopTime, count_markings, read_feed,
};
use crate::patterns::{DwellCap, PatternInfo, PatternTable, PatternTimes, Variation, variation};
use crate::region::Region;
use crate::stats::{Histogram, Quantiles, median};
use crate::stretches::{LengthSource, Stretch, great_circle, merge_starts, stretches_of};
use crate::time::Day;
use crate::timepoints::{
    TimepointMode, declared_mode, interpolated_timepoints, marked_timepoints,
    minute_anchored_residuals, undeclared_mode, whole_minutes,
};

/// A trip pattern: its stops, and which are timepoints.
type TripPatternKey = (Box<[u32]>, Box<[bool]>);

/// What the survey needs besides the feed.
#[derive(Clone, Copy, Debug)]
pub struct SurveyOptions {
    /// The planet build's date: where each feed's survey window starts
    /// (see [`SurveyWindow`]).
    pub reference: Day,
}

/// Why a feed does not pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    /// No bus trip with a stretch: no bus routes, no stop times, or none in order.
    NoBusTrips,
    /// Fewer than [`PASS_MIN_SHAPED_TRIP_SHARE`] of bus trips have a shape that exists.
    NoShapes,
    /// No bus trip runs on any date of the calendars.
    NoServiceDates,
    /// No pattern is testable: none runs at the weekday peak with enough other service to have
    /// a light time above zero ([`crate::patterns::PatternTimes::is_testable`]).
    NoPeakAndLight,
    /// Less than [`PASS_MIN_VARYING_KM_SHARE`] of the weekly trip-kilometres on testable
    /// patterns is on patterns that vary.
    Flat,
}

impl FailReason {
    /// A short, stable name.
    pub fn name(self) -> &'static str {
        match self {
            Self::NoBusTrips => "no_bus_trips",
            Self::NoShapes => "no_shapes",
            Self::NoServiceDates => "no_service_dates",
            Self::NoPeakAndLight => "no_peak_and_light",
            Self::Flat => "flat",
        }
    }
}

/// Whether a feed passes, and why not.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Verdict {
    pub passes: bool,
    /// Every reason that applies, in the order of [`FailReason`]; the first is the main one.
    pub reasons: Vec<FailReason>,
    /// Whether the feed would pass if shapes were not required.
    pub passes_without_shapes: bool,
}

/// The distributions of a set of stretches, one entry per trip that runs them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StretchStats {
    pub count: u64,
    pub metres: Histogram,
    pub seconds: Histogram,
    pub stops: Histogram,
    pub metres_quantiles: Quantiles,
    pub seconds_quantiles: Quantiles,
    pub stops_quantiles: Quantiles,
    /// How many stretches were measured each way.
    pub length_shape_dist: u64,
    pub length_great_circle: u64,
    /// Measured by great-circle distance because `shape_dist_traveled` disagreed.
    #[serde(default)]
    pub length_shape_dist_rejected: u64,
    pub length_unknown: u64,
}

impl StretchStats {
    fn new() -> Self {
        Self {
            metres: Histogram::new(LENGTH_BIN_M),
            seconds: Histogram::whole(),
            stops: Histogram::whole(),
            ..Self::default()
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "stop counts and seconds are small"
    )]
    fn add(&mut self, metres: f64, seconds: i64, stops: usize, source: LengthSource) {
        self.count += 1;
        self.metres.add(metres, 1);
        self.seconds.add(seconds as f64, 1);
        self.stops.add(stops as f64, 1);
        match source {
            LengthSource::ShapeDist => self.length_shape_dist += 1,
            LengthSource::GreatCircle => self.length_great_circle += 1,
            LengthSource::ShapeDistRejected => self.length_shape_dist_rejected += 1,
            LengthSource::Unknown => self.length_unknown += 1,
        }
    }

    /// Adds another set's stretches (before [`StretchStats::finish`]).
    fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.metres.merge(&other.metres);
        self.seconds.merge(&other.seconds);
        self.stops.merge(&other.stops);
        self.length_shape_dist += other.length_shape_dist;
        self.length_great_circle += other.length_great_circle;
        self.length_shape_dist_rejected += other.length_shape_dist_rejected;
        self.length_unknown += other.length_unknown;
    }

    fn finish(&mut self) {
        self.metres_quantiles = self.metres.quantiles();
        self.seconds_quantiles = self.seconds.quantiles();
        self.stops_quantiles = self.stops.quantiles();
    }
}

/// A feed's evidence in one region: patterns whose first stop is there.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RegionEvidence {
    pub region: Region,
    pub patterns: u64,
    pub weekly_km: f64,
    /// The part of it from passing agencies.
    pub passing_patterns: u64,
    pub passing_weekly_km: f64,
}

/// A feed's evidence that counts: its passing agencies' trips, stretches, and patterns.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PassingEvidence {
    /// Agencies passing, of those with bus trips.
    pub agencies: u64,
    pub agencies_with_trips: u64,
    pub trips: u64,
    pub trips_with_shape: u64,
    pub stretches: StretchStats,
    pub merged: StretchStats,
    pub variation: Variation,
    pub dwell_cap: DwellCap,
}

/// One agency of a feed: how it marks timepoints, how its patterns vary, and whether it
/// would pass alone.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgencySurvey {
    /// The `agency_id` of its routes ("" for routes that name none).
    pub agency_id: String,
    /// Its bus routes.
    pub routes: u64,
    /// Bus trips with at least two stop times, and those with a shape that exists.
    pub trips: u64,
    pub trips_with_shape: u64,
    pub stop_times: u64,
    pub timepoint_mode: Option<TimepointMode>,
    pub timepoint_share: Option<f64>,
    /// Shares of timed stop times on whole minutes, whole half minutes, and multiples of
    /// five seconds.
    pub whole_minute_share: Option<f64>,
    pub half_minute_share: Option<f64>,
    pub five_seconds_share: Option<f64>,
    pub approximate_share: Option<f64>,
    pub untimed_share: Option<f64>,
    /// For an agency that is fully timed and marks nothing: the share of its timed stop times
    /// inside constant-pace runs, and the same for its second-precise and its whole-minute
    /// stop times apart.
    pub interpolated_share: Option<f64>,
    pub seconds_in_runs_share: Option<f64>,
    pub minutes_in_runs_share: Option<f64>,
    /// Gaps between consecutive whole-minute stops with second-precise stops between, and the
    /// shares of them where every second-precise time is within 1 s and within 15 s of the
    /// constant-pace line between the whole-minute stops.
    pub minute_gaps: u64,
    pub minute_gaps_within_1s_share: Option<f64>,
    pub minute_gaps_within_15s_share: Option<f64>,
    pub patterns: u64,
    pub testable: u64,
    pub varying: u64,
    pub varying_share: Option<f64>,
    pub null_varying_share: Option<f64>,
    pub night_varying_share: Option<f64>,
    /// Weekly trip-kilometres on testable patterns, and the shares of them varying (the pass
    /// rule's measure) and varying in the shuffled null.
    pub testable_km: f64,
    pub varying_km_share: Option<f64>,
    pub null_varying_km_share: Option<f64>,
    /// Varying trip-kilometres at each ratio of [`crate::constants::GRID_RATIOS`], and the
    /// same in the null with its own testable trip-kilometres.
    pub varying_km_at: Vec<f64>,
    pub null_testable_km: f64,
    pub null_varying_km_at: Vec<f64>,
    pub weekly_km: f64,
    pub verdict: Verdict,
}

/// The survey of one feed.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FeedSurvey {
    // Bus routes and trips.
    pub routes: u64,
    pub bus_routes: u64,
    pub bus_trips: u64,
    /// Bus trips whose `shape_id` names a shape in `shapes.txt`.
    pub trips_with_shape: u64,
    /// Bus trips naming a shape that `shapes.txt` lacks.
    pub trips_shape_missing: u64,
    /// Bus trips with no `shape_id`.
    pub trips_without_shape: u64,
    /// Bus trips with fewer than two stop times.
    pub trips_without_stop_times: u64,

    // Time zones and calendars.
    pub timezones: Vec<String>,
    pub calendar_span: Option<(Day, Day)>,
    pub window: Option<SurveyWindow>,
    pub frequency_trips: u64,

    // Placing stops along shapes.
    pub bus_stop_times: u64,
    pub stop_times_with_dist_share: Option<f64>,
    /// The share of the points of bus shapes that carry `shape_dist_traveled`.
    pub shape_points_with_dist_share: Option<f64>,
    /// The unit most of the feed's trips use; trips too short to tell take it.
    pub distance_unit: Option<DistanceUnit>,
    /// How many trips' `shape_dist_traveled` is in each unit, inferred trip by trip,
    /// and how many have the column but in no unit the survey knows.
    pub trip_units: BTreeMap<String, u64>,
    /// The median over trips of `shape_dist_traveled` in metres (in the trip's unit)
    /// over great-circle distance.
    pub detour_ratio: Option<f64>,

    // Timepoints, decided agency by agency.
    /// The mode of most bus trips.
    pub timepoint_mode: Option<TimepointMode>,
    /// Bus trips (with stop times) by their agency's mode.
    pub trips_by_mode: BTreeMap<String, u64>,
    pub timepoint_share: Option<f64>,
    pub whole_minutes: bool,
    /// The shares of timed bus stop times on a whole minute, of bus stop times marked
    /// approximate (`timepoint` 0), and of bus stop times with no time: what chose the mode.
    pub whole_minute_share: Option<f64>,
    pub approximate_share: Option<f64>,
    pub untimed_share: Option<f64>,
    /// For the fully timed, unmarked agencies: the share of their stop times inside
    /// constant-pace runs.
    pub interpolated_share: Option<f64>,

    // Stretches.
    pub stretches: StretchStats,
    pub merged: StretchStats,
    /// Trips left out of the stretches: times out of order, or fewer than two timepoints.
    pub trips_out_of_order: u64,
    pub trips_too_few_timepoints: u64,
    /// Trips that run on no date of the window.
    pub trips_without_dates: u64,
    /// Trips' runs over merged stretches left out for being slower than
    /// [`crate::constants::MIN_STRETCH_KMH`] ([`Stretch::is_too_slow`]), the trips with any,
    /// and those runs' scheduled trip-kilometres a week (frequencies expanded).
    pub slow_runs: u64,
    pub slow_trips: u64,
    pub slow_weekly_km: f64,
    /// Trip-dates at a stretch's first timepoint in another time zone than the agency's,
    /// converted to the stop's local hour ([`crate::clock`]); those whose hour of the week the
    /// conversion moved; and the moved ones' scheduled trip-kilometres a week.
    pub zone_converted_trip_dates: u64,
    pub zone_moved_trip_dates: u64,
    pub zone_moved_weekly_km: f64,
    /// Time zone names (agencies' or stops') the time zone database doesn't know: times in or
    /// into them stay in the agency's zone.
    pub unknown_zones: Vec<String>,
    pub dwell_cap: DwellCap,

    // Variation.
    pub variation: Variation,

    /// The feed's verdict, from its agencies': it passes when any agency passes.
    pub verdict: Verdict,
    /// Whether every agency with bus trips passes.
    pub all_agencies_pass: bool,
    /// Each agency's timepoints, variation, and verdict.
    pub agencies: Vec<AgencySurvey>,
    /// The evidence of the passing agencies.
    pub passing: PassingEvidence,
    pub regions: Vec<RegionEvidence>,
    /// Patterns whose first stop has no position, so no region.
    pub patterns_without_region: u64,
    /// Merged patterns as found (timepoints from the runs found where a feed marks nothing),
    /// and as they would be if every timed stop of such agencies were a timepoint: how much
    /// counting interpolated stops as timepoints would inflate the pattern count.
    pub merged_patterns: u64,
    pub merged_patterns_without_runs: u64,
    pub counts: ReadCounts,
}

/// Reads and surveys one feed.
///
/// # Errors
///
/// If the feed can't be read (see [`read_feed`]); a feed that reads but has nothing usable
/// is a survey with a failing verdict, not an error.
pub fn survey_feed(
    source: &mut dyn GtfsSource,
    options: SurveyOptions,
) -> Result<FeedSurvey, FeedError> {
    let feed = read_feed(source)?;
    Ok(analyse(&feed, options))
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// One trip's merged stretches and their patterns, as the survey counts them: what the later
/// stages place on roads and time ([`analyse_with`]).
#[derive(Clone, Copy, Debug)]
pub struct TripStretches<'a> {
    /// The trip: an index into [`FeedData::trips`].
    pub trip: u32,
    /// Where the trip's stop times start in [`FeedData::stop_times`].
    pub first_stop_time: usize,
    /// The trip's stop times, in order.
    pub stops: &'a [StopTime],
    /// The unit of the trip's `shape_dist_traveled`, as the survey inferred it.
    pub unit: Option<DistanceUnit>,
    /// Each merged stretch (its `from` and `to` index `stops`) and its pattern
    /// (an index into [`Analysis::patterns`]), runs too slow to count left out.
    pub merged: &'a [(Stretch, u32)],
    /// The trip's runs over merged stretches left out for being slower than
    /// [`crate::constants::MIN_STRETCH_KMH`], with their patterns: for counting only.
    pub too_slow: &'a [(Stretch, u32)],
    /// How many times a week the trip runs in the survey window, frequencies expanded:
    /// the weight the survey gives its trip-kilometres.
    pub weekly_runs: f64,
    /// How the trip's times become hours of the week and trip-dates at its stops
    /// ([`TripClock::hours`]): its dates in the survey window, the trips its row stands for,
    /// and its agency's time zone.
    pub clock: TripClock<'a>,
}

/// A feed's survey, and the patterns behind it.
#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub survey: FeedSurvey,
    /// Every pattern, numbered in the order first seen (so the same feed always numbers its
    /// patterns the same way).
    pub patterns: Vec<PatternInfo>,
    /// Each pattern's times, parallel to `patterns`.
    pub times: Vec<PatternTimes>,
}

/// Surveys a feed already read.
pub fn analyse(feed: &FeedData, options: SurveyOptions) -> FeedSurvey {
    analyse_with(feed, options, |_| {}).survey
}

/// Surveys a feed already read, calling `visit` with each trip's merged stretches as they are
/// counted, and returns the survey with its patterns.
///
/// Every trip that has merged stretches is visited once, in feed order, whatever its agency's
/// verdict (verdicts come last); trips the survey leaves out (times out of order, fewer than two
/// timepoints) are not. This is how the later stages see exactly the timepoints, merged
/// stretches, and patterns the survey judged.
#[expect(clippy::too_many_lines, reason = "one pass over the stages, in order")]
#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
pub fn analyse_with(
    feed: &FeedData,
    options: SurveyOptions,
    mut visit: impl FnMut(&TripStretches<'_>),
) -> Analysis {
    let mut survey = FeedSurvey {
        routes: feed.routes,
        bus_routes: feed.bus_routes,
        bus_trips: feed.trips.len() as u64,
        timezones: feed.timezones.iter().cloned().collect(),
        calendar_span: feed.calendar_span,
        bus_stop_times: feed.stop_times.len() as u64,
        whole_minutes: whole_minutes(&feed.markings),
        counts: feed.counts.clone(),
        ..FeedSurvey::default()
    };
    survey.stop_times_with_dist_share = share(feed.markings.with_dist, survey.bus_stop_times);
    survey.whole_minute_share = share(feed.markings.whole_minute, feed.markings.timed);
    survey.approximate_share = share(feed.markings.approximate, survey.bus_stop_times);
    survey.untimed_share = share(feed.markings.untimed, survey.bus_stop_times);
    count_trips(feed, &mut survey);

    // Calendars: the window, and each service's dates in it by weekday.
    let first = feed.services.iter().filter_map(Service::first_active).min();
    let last = feed.services.iter().filter_map(Service::last_active).max();
    let window = first
        .zip(last)
        .map(|(first, last)| SurveyWindow::new(options.reference, first, last));
    survey.window = window;
    let weekdays: Vec<[u32; 7]> = feed
        .services
        .iter()
        .map(|service| window.map_or([0; 7], |window| service.weekday_counts(window)))
        .collect();
    // Time zones: each stretch's hours are local at its first timepoint.
    let clock = FeedClock::new(feed);
    survey.unknown_zones = clock
        .unknown()
        .filter_map(|index| feed.zone_names.get(index).cloned())
        .collect();
    let mut service_days = ServiceDays::new(window);

    // The distance unit, the feed's and each trip's.
    let units = infer_units(feed);
    survey.distance_unit = units.feed;
    survey.detour_ratio = units.detour;
    survey.trip_units = units.counts;

    // Timepoints, agency by agency.
    let Timepoints {
        mask,
        agencies: agency_timepoints,
        interpolated_share,
    } = find_timepoints(feed);
    survey.interpolated_share = interpolated_share;
    survey.timepoint_share = share(
        mask.iter().filter(|&&m| m).count() as u64,
        survey.bus_stop_times,
    );
    let agency_count = agency_timepoints.len();
    let mut agency_trips = vec![0_u64; agency_count];
    let mut agency_shaped = vec![0_u64; agency_count];
    for (trip, stops) in feed.trip_stop_times() {
        if stops.len() < 2 {
            continue;
        }
        let agency = agency_index(feed, trip, agency_count);
        agency_trips[agency] += 1;
        if feed
            .trips
            .get(trip as usize)
            .is_some_and(|t| has_shape(feed, t.shape))
        {
            agency_shaped[agency] += 1;
        }
    }
    let mut by_mode: BTreeMap<TimepointMode, u64> = BTreeMap::new();
    for (agency, &trips) in agency_timepoints.iter().zip(&agency_trips) {
        if let Some(mode) = agency.mode {
            *by_mode.entry(mode).or_default() += trips;
        }
    }
    survey.timepoint_mode = by_mode
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(&mode, _)| mode);
    survey.trips_by_mode = by_mode
        .iter()
        .map(|(mode, &trips)| (mode.name().to_owned(), trips))
        .collect();
    survey.merged_patterns = count_merged_patterns(feed, &mask, &units.trips);
    survey.merged_patterns_without_runs = if agency_timepoints.iter().any(|a| a.in_runs > 0) {
        let unmarked: Vec<bool> = agency_timepoints
            .iter()
            .map(|a| declared_mode(&a.markings).is_none())
            .collect();
        let mut every_stop = mask.clone();
        for (trip, range) in trip_ranges(&feed.stop_times) {
            if unmarked[agency_index(feed, trip, agency_count)] {
                let stops = &feed.stop_times[range.clone()];
                every_stop[range]
                    .copy_from_slice(&marked_timepoints(stops, TimepointMode::WholeMinutes));
            }
        }
        count_merged_patterns(feed, &every_stop, &units.trips)
    } else {
        survey.merged_patterns
    };
    let mut agency_stretches = vec![0_u64; agency_count];

    // Stretches, merged once per trip pattern.
    let trips: Vec<(u32, core::ops::Range<usize>)> = trip_ranges(&feed.stop_times);
    let mut groups: HashMap<TripPatternKey, u32> = HashMap::new();
    let mut group_of: Vec<Option<u32>> = vec![None; trips.len()];
    // Per group: the fastest seconds and the first trip's metres, per stretch.
    let mut group_seconds: Vec<Vec<i64>> = Vec::new();
    let mut group_metres: Vec<Vec<f64>> = Vec::new();
    for (index, (_, range)) in trips.iter().enumerate() {
        let stops = &feed.stop_times[range.clone()];
        let mask = &mask[range.clone()];
        let unit = units.trips.get(index).copied().flatten();
        let Some(stretches) = stretches_of(stops, mask, &feed.stops, unit) else {
            survey.trips_out_of_order += 1;
            continue;
        };
        if stretches.is_empty() {
            survey.trips_too_few_timepoints += 1;
            continue;
        }
        let key = (
            stops.iter().map(|s| s.stop).collect::<Box<[u32]>>(),
            Box::<[bool]>::from(mask),
        );
        let next = u32::try_from(groups.len()).unwrap_or(u32::MAX);
        let group = *groups.entry(key).or_insert(next);
        group_of[index] = Some(group);
        if group == next {
            group_seconds.push(stretches.iter().map(|s| s.seconds).collect());
            group_metres.push(stretches.iter().map(|s| s.metres).collect());
        } else if let Some(fastest) = group_seconds.get_mut(group as usize) {
            for (fastest, stretch) in fastest.iter_mut().zip(&stretches) {
                *fastest = (*fastest).min(stretch.seconds);
            }
        }
    }
    drop(groups);
    let group_starts: Vec<Vec<usize>> = group_seconds
        .iter()
        .zip(&group_metres)
        .map(|(seconds, metres)| merge_starts(seconds, metres))
        .collect();
    drop((group_seconds, group_metres));

    let mut patterns = PatternTable::default();
    let mut raw_stats = StretchStats::new();
    let mut merged_stats = StretchStats::new();
    let mut agency_raw: Vec<StretchStats> =
        (0..agency_count).map(|_| StretchStats::new()).collect();
    let mut agency_merged: Vec<StretchStats> =
        (0..agency_count).map(|_| StretchStats::new()).collect();
    let weeks = window.map_or(0.0, SurveyWindow::weeks);
    let mut pattern_stops: Vec<u32> = Vec::new();
    let mut trip_merged: Vec<(Stretch, u32)> = Vec::new();
    let mut trip_too_slow: Vec<(Stretch, u32)> = Vec::new();
    let (mut moved_km_dates, mut slow_km_runs) = (0.0_f64, 0.0_f64);
    for (index, (trip_index, range)) in trips.iter().enumerate() {
        let Some(group) = group_of[index] else {
            continue;
        };
        let stops = &feed.stop_times[range.clone()];
        let unit = units.trips.get(index).copied().flatten();
        let Some(stretches) = stretches_of(stops, &mask[range.clone()], &feed.stops, unit) else {
            continue;
        };
        let agency = agency_index(feed, *trip_index, agency_count);
        agency_stretches[agency] += stretches.len() as u64;
        for stretch in &stretches {
            raw_stats.add(
                stretch.metres,
                stretch.seconds,
                stretch.stops(),
                stretch.source,
            );
            agency_raw[agency].add(
                stretch.metres,
                stretch.seconds,
                stretch.stops(),
                stretch.source,
            );
        }
        let Some(trip) = feed.trips.get(*trip_index as usize) else {
            continue;
        };
        let counts = weekdays
            .get(trip.service as usize)
            .copied()
            .unwrap_or([0; 7]);
        let first_departure = stops.iter().find_map(StopTime::leaves).unwrap_or(0);
        // Each trip the row stands for, as an offset from the trip's own times.
        let offsets: Vec<i64> = if trip.frequencies.is_empty() {
            vec![0]
        } else {
            trip.frequencies
                .iter()
                .flat_map(|frequency| frequency.starts())
                .map(|start| i64::from(start) - i64::from(first_departure))
                .collect()
        };
        let dates: u32 = counts.iter().sum();
        if dates == 0 || offsets.is_empty() {
            survey.trips_without_dates += 1;
        }
        let weekly_runs = if weeks > 0.0 {
            f64::from(dates) * offsets.len() as f64 / weeks
        } else {
            0.0
        };
        let starts = group_starts
            .get(group as usize)
            .map_or(&[][..], Vec::as_slice);
        let clock = TripClock::new(
            &clock,
            &mut service_days,
            &feed.services,
            (trip.agency, trip.service),
            stops.iter().map(|s| s.stop),
            counts,
            &offsets,
        );
        trip_merged.clear();
        trip_too_slow.clear();
        for merged in merge(stops, &stretches, starts) {
            merged_stats.add(merged.metres, merged.seconds, merged.stops(), merged.source);
            agency_merged[agency].add(merged.metres, merged.seconds, merged.stops(), merged.source);
            pattern_stops.clear();
            pattern_stops.extend(stops[merged.from..=merged.to].iter().map(|s| s.stop));
            // Numbered even when the run is left out, so a pattern's number doesn't depend on
            // which of its trips run too slowly.
            let pattern = patterns.pattern(trip.agency, &pattern_stops);
            if merged.is_too_slow() {
                trip_too_slow.push((merged, pattern));
                survey.slow_runs += 1;
                slow_km_runs += merged.metres / 1_000.0 * weekly_runs;
                continue;
            }
            trip_merged.push((merged, pattern));
            let seconds = u32::try_from(merged.seconds).unwrap_or(u32::MAX);
            if let Some(info) = patterns.patterns.get_mut(pattern as usize) {
                info.trips += 1;
                info.seconds += u64::from(seconds);
                if merged.metres.is_finite() {
                    info.weekly_km += merged.metres / 1_000.0 * weekly_runs;
                }
            }
            let Some(leaves) = stops[merged.from].leaves() else {
                continue;
            };
            let shift = clock.hours(stops[merged.from].stop, leaves, |hour, weight| {
                patterns.add_time(pattern, hour, seconds, weight);
            });
            survey.zone_converted_trip_dates += shift.converted;
            survey.zone_moved_trip_dates += shift.moved;
            if merged.metres.is_finite() {
                moved_km_dates += merged.metres / 1_000.0 * shift.moved as f64;
            }
        }
        survey.slow_trips += u64::from(!trip_too_slow.is_empty());
        visit(&TripStretches {
            trip: *trip_index,
            first_stop_time: range.start,
            stops,
            unit,
            merged: &trip_merged,
            too_slow: &trip_too_slow,
            weekly_runs,
            clock,
        });
    }
    raw_stats.finish();
    merged_stats.finish();
    survey.stretches = raw_stats;
    survey.merged = merged_stats;
    survey.slow_weekly_km = slow_km_runs;
    survey.zone_moved_weekly_km = if weeks > 0.0 {
        moved_km_dates / weeks
    } else {
        0.0
    };

    let times = patterns.summarise();
    let (feed_variation, dwell_cap) = variation(patterns.patterns.iter().zip(&times));
    survey.variation = feed_variation;
    survey.dwell_cap = dwell_cap;

    // Each agency alone.
    let mut agency_patterns: Vec<Vec<usize>> = vec![Vec::new(); agency_count];
    for (index, info) in patterns.patterns.iter().enumerate() {
        agency_patterns[(info.agency as usize).min(agency_count - 1)].push(index);
    }
    survey.agencies = agency_timepoints
        .iter()
        .enumerate()
        .map(|(agency, found)| {
            let (alone, _) = variation(
                agency_patterns[agency]
                    .iter()
                    .map(|&i| (&patterns.patterns[i], &times[i])),
            );
            let verdict = judge(&Evidence {
                stretches: agency_stretches[agency],
                trips: agency_trips[agency],
                trips_with_shape: agency_shaped[agency],
                variation: &alone,
            });
            found.survey(
                feed.agencies.get(agency).cloned().unwrap_or_default(),
                feed.agency_routes.get(agency).copied().unwrap_or(0),
                agency_trips[agency],
                agency_shaped[agency],
                &alone,
                verdict,
            )
        })
        .collect();

    // The passing agencies' evidence.
    let passing: Vec<bool> = survey.agencies.iter().map(|a| a.verdict.passes).collect();
    let passes = |agency: u32| passing.get(agency as usize).copied().unwrap_or(false);
    let mut evidence = PassingEvidence {
        stretches: StretchStats::new(),
        merged: StretchStats::new(),
        ..PassingEvidence::default()
    };
    for (agency, alone) in survey.agencies.iter().enumerate() {
        if alone.trips > 0 {
            evidence.agencies_with_trips += 1;
        }
        if alone.verdict.passes {
            evidence.agencies += 1;
            evidence.trips += alone.trips;
            evidence.trips_with_shape += alone.trips_with_shape;
            evidence.stretches.merge(&agency_raw[agency]);
            evidence.merged.merge(&agency_merged[agency]);
        }
    }
    evidence.stretches.finish();
    evidence.merged.finish();
    (evidence.variation, evidence.dwell_cap) = variation(
        patterns
            .patterns
            .iter()
            .zip(&times)
            .filter(|(info, _)| passes(info.agency)),
    );
    survey.passing = evidence;

    // Regions: each pattern with service, by its first stop.
    let mut regions: BTreeMap<Region, RegionEvidence> = BTreeMap::new();
    for (info, times) in patterns.patterns.iter().zip(&times) {
        if times.hourly.is_empty() {
            continue;
        }
        let Some(position) = feed.stops.get(info.first_stop as usize).copied().flatten() else {
            survey.patterns_without_region += 1;
            continue;
        };
        let region = Region::of(position);
        let evidence = regions.entry(region).or_insert(RegionEvidence {
            region,
            ..RegionEvidence::default()
        });
        evidence.patterns += 1;
        evidence.weekly_km += info.weekly_km;
        if passes(info.agency) {
            evidence.passing_patterns += 1;
            evidence.passing_weekly_km += info.weekly_km;
        }
    }
    survey.regions = regions.into_values().collect();

    // The feed's verdict, from its agencies'.
    let with_trips: Vec<&AgencySurvey> = survey.agencies.iter().filter(|a| a.trips > 0).collect();
    survey.verdict = if with_trips.is_empty() {
        judge(&Evidence {
            stretches: survey.stretches.count,
            trips: survey.bus_trips,
            trips_with_shape: survey.trips_with_shape,
            variation: &survey.variation,
        })
    } else {
        let passes = with_trips.iter().any(|a| a.verdict.passes);
        let mut reasons: Vec<FailReason> = if passes {
            Vec::new()
        } else {
            with_trips
                .iter()
                .flat_map(|a| a.verdict.reasons.iter().copied())
                .collect()
        };
        reasons.sort_unstable();
        reasons.dedup();
        Verdict {
            passes,
            reasons,
            passes_without_shapes: with_trips.iter().any(|a| a.verdict.passes_without_shapes),
        }
    };
    survey.all_agencies_pass =
        !with_trips.is_empty() && with_trips.iter().all(|a| a.verdict.passes);
    Analysis {
        survey,
        patterns: core::mem::take(&mut patterns.patterns),
        times,
    }
}

/// The index of a trip's agency, within `0..count`.
fn agency_index(feed: &FeedData, trip: u32, count: usize) -> usize {
    feed.trips
        .get(trip as usize)
        .map_or(0, |t| t.agency as usize)
        .min(count.saturating_sub(1))
}

/// Whether a trip's shape exists.
fn has_shape(feed: &FeedData, shape: ShapeRef) -> bool {
    match shape {
        ShapeRef::None => false,
        ShapeRef::Named(shape) => feed.shapes.get(shape as usize).is_some_and(Option::is_some),
    }
}

/// Counts bus trips by shape, frequency, and stop times.
fn count_trips(feed: &FeedData, survey: &mut FeedSurvey) {
    let mut stop_counts = vec![0_u32; feed.trips.len()];
    for stop in &feed.stop_times {
        if let Some(count) = stop_counts.get_mut(stop.trip as usize) {
            *count = count.saturating_add(1);
        }
    }
    let (mut points, mut with_dist) = (0, 0);
    for info in feed.shapes.iter().flatten() {
        points += info.points;
        with_dist += info.points_with_dist;
    }
    survey.shape_points_with_dist_share = share(with_dist, points);
    for (trip, &stops) in feed.trips.iter().zip(&stop_counts) {
        match trip.shape {
            ShapeRef::None => survey.trips_without_shape += 1,
            ShapeRef::Named(shape) => {
                if feed.shapes.get(shape as usize).is_some_and(Option::is_some) {
                    survey.trips_with_shape += 1;
                } else {
                    survey.trips_shape_missing += 1;
                }
            }
        }
        survey.frequency_trips += u64::from(!trip.frequencies.is_empty());
        survey.trips_without_stop_times += u64::from(stops < 2);
    }
}

/// Each trip's range in the sorted stop times.
fn trip_ranges(stop_times: &[StopTime]) -> Vec<(u32, core::ops::Range<usize>)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for chunk in stop_times.chunk_by(|a, b| a.trip == b.trip) {
        ranges.push((chunk[0].trip, start..start + chunk.len()));
        start += chunk.len();
    }
    ranges
}

/// The units of `shape_dist_traveled`: the feed's, and each trip's.
struct Units {
    /// The unit of the feed's median trip.
    feed: Option<DistanceUnit>,
    /// Each trip's unit, in the order of [`trip_ranges`].
    trips: Vec<Option<DistanceUnit>>,
    counts: BTreeMap<String, u64>,
    detour: Option<f64>,
}

/// Infers the unit of `shape_dist_traveled` trip by trip, from the ratio of the column to
/// great-circle distance over the trip's stops.
///
/// Trip by trip, because a regional feed merges agencies that each use their own unit.
/// A trip too short to tell ([`UNIT_MIN_TRIP_M`]), or whose stops can't all be placed,
/// takes the unit of the feed's median trip. A trip whose column doesn't advance (some feeds
/// give every stop a distance of 0) has no unit: it is measured by great-circle distance.
fn infer_units(feed: &FeedData) -> Units {
    let spans: Vec<Option<(f64, Option<f64>)>> = feed
        .trip_stop_times()
        .map(|(_, stops)| column_and_great_circle(stops, &feed.stops))
        .collect();
    let ratio = |&(column, metres): &(f64, Option<f64>)| match metres {
        Some(metres) if metres >= UNIT_MIN_TRIP_M && column > 0.0 => Some(column / metres),
        _ => None,
    };
    let mut ratios: Vec<f64> = spans.iter().flatten().filter_map(ratio).collect();
    let feed_unit = median(&mut ratios).and_then(infer_unit);
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut detours = Vec::new();
    let trips = spans
        .iter()
        .map(|span| {
            let span = span.as_ref()?;
            let unit = match ratio(span) {
                Some(ratio) => {
                    let unit = infer_unit(ratio);
                    if let Some(unit) = unit {
                        detours.push(ratio * unit.metres());
                    }
                    unit
                }
                None if span.0 <= 0.0 => None,
                None => feed_unit,
            };
            let name =
                unit.map_or_else(|| "unknown".to_owned(), |u| format!("{u:?}").to_lowercase());
            *counts.entry(name).or_default() += 1;
            unit
        })
        .collect();
    Units {
        feed: feed_unit,
        trips,
        counts,
        detour: median(&mut detours),
    }
}

/// How far `shape_dist_traveled` says a trip runs, from its first stop with a distance to its
/// last, and the great-circle distance over the same stops (if they can all be placed).
/// `None` when fewer than two stops have a distance or the distances decrease.
fn column_and_great_circle(
    stops: &[StopTime],
    positions: &[Option<LatLon>],
) -> Option<(f64, Option<f64>)> {
    let first = stops.iter().position(|s| s.dist().is_some())?;
    let last = stops.iter().rposition(|s| s.dist().is_some())?;
    if last <= first {
        return None;
    }
    let mut previous = f64::NEG_INFINITY;
    for dist in stops[first..=last].iter().filter_map(StopTime::dist) {
        if dist < previous {
            return None;
        }
        previous = dist;
    }
    let column = stops[last].dist()? - stops[first].dist()?;
    Some((column, great_circle(&stops[first..=last], positions)))
}

/// Whether every stop of a trip has `shape_dist_traveled` and it never decreases.
fn column_span(stops: &[StopTime]) -> Option<f64> {
    let mut previous = f64::NEG_INFINITY;
    for stop in stops {
        let dist = stop.dist()?;
        if dist < previous {
            return None;
        }
        previous = dist;
    }
    Some(stops.last()?.dist()? - stops.first()?.dist()?)
}

/// Positions along a trip for finding interpolation: `shape_dist_traveled` where every stop
/// has it and it never decreases (its unit doesn't matter for a constant pace), otherwise
/// great-circle distance from the first stop.
fn trip_positions(stops: &[StopTime], positions: &[Option<LatLon>]) -> Option<Vec<f64>> {
    if column_span(stops).is_some() {
        return stops.iter().map(StopTime::dist).collect();
    }
    let mut along = Vec::with_capacity(stops.len());
    let mut metres = 0.0;
    let mut previous: Option<LatLon> = None;
    for stop in stops {
        let here = positions.get(stop.stop as usize).copied().flatten()?;
        if let Some(previous) = previous {
            metres += previous.metres_to(here);
        }
        along.push(metres);
        previous = Some(here);
    }
    Some(along)
}

/// What finding timepoints gives: a mask parallel to the stop times, each agency's marking
/// and mode, and the share of stop times in constant-pace runs over the agencies that mark
/// nothing.
struct Timepoints {
    mask: Vec<bool>,
    agencies: Vec<AgencyTimepoints>,
    interpolated_share: Option<f64>,
}

/// One agency's markings, mode, and what the look for interpolation found.
#[derive(Clone, Debug, Default)]
struct AgencyTimepoints {
    markings: MarkingCounts,
    mode: Option<TimepointMode>,
    timepoints: u64,
    /// Timed stop times looked at for interpolation, and those inside runs.
    looked_at: u64,
    in_runs: u64,
    seconds: u64,
    seconds_in_runs: u64,
    minutes: u64,
    minutes_in_runs: u64,
    gaps: u64,
    gaps_within_1s: u64,
    gaps_within_15s: u64,
}

impl AgencyTimepoints {
    fn survey(
        &self,
        agency_id: String,
        routes: u64,
        trips: u64,
        trips_with_shape: u64,
        variation: &Variation,
        verdict: Verdict,
    ) -> AgencySurvey {
        let markings = &self.markings;
        let stop_times = markings.timed + markings.untimed;
        AgencySurvey {
            agency_id,
            routes,
            trips,
            trips_with_shape,
            stop_times,
            timepoint_mode: self.mode,
            timepoint_share: share(self.timepoints, stop_times),
            whole_minute_share: share(markings.whole_minute, markings.timed),
            half_minute_share: share(markings.half_minute, markings.timed),
            five_seconds_share: share(markings.five_seconds, markings.timed),
            approximate_share: share(markings.approximate, stop_times),
            untimed_share: share(markings.untimed, stop_times),
            interpolated_share: share(self.in_runs, self.looked_at),
            seconds_in_runs_share: share(self.seconds_in_runs, self.seconds),
            minutes_in_runs_share: share(self.minutes_in_runs, self.minutes),
            minute_gaps: self.gaps,
            minute_gaps_within_1s_share: share(self.gaps_within_1s, self.gaps),
            minute_gaps_within_15s_share: share(self.gaps_within_15s, self.gaps),
            patterns: variation.patterns,
            testable: variation.testable,
            varying: variation.varying,
            varying_share: variation.varying_share,
            null_varying_share: variation.null_varying_share,
            night_varying_share: variation.night_varying_share,
            testable_km: variation.testable_km,
            varying_km_share: variation.varying_km_share,
            null_varying_km_share: variation.null_varying_km_share,
            varying_km_at: variation.varying_km_at.clone(),
            null_testable_km: variation.null_testable_km,
            null_varying_km_at: variation.null_varying_km_at.clone(),
            weekly_km: variation.weekly_km,
            verdict,
        }
    }
}

/// Finds timepoints agency by agency ("Finding timepoints" in the design, applied to each
/// agency of a feed rather than the feed as a whole, since national feeds merge agencies
/// with different conventions).
fn find_timepoints(feed: &FeedData) -> Timepoints {
    let count = feed.agencies.len().max(1);
    let mut agencies = vec![AgencyTimepoints::default(); count];
    for agency in &mut agencies {
        agency.markings.has_timepoint_column = feed.markings.has_timepoint_column;
    }
    for stop in &feed.stop_times {
        count_markings(
            &mut agencies[agency_index(feed, stop.trip, count)].markings,
            stop,
        );
    }
    let declared: Vec<Option<TimepointMode>> = agencies
        .iter()
        .map(|agency| declared_mode(&agency.markings))
        .collect();

    // Agencies that mark nothing: look for interpolation, trip by trip.
    let mut runs = vec![false; feed.stop_times.len()];
    let (mut looked_at, mut in_runs) = (0_u64, 0_u64);
    let ranges = trip_ranges(&feed.stop_times);
    for (trip, range) in &ranges {
        let agency = agency_index(feed, *trip, count);
        if declared[agency].is_some() {
            continue;
        }
        let stops = &feed.stop_times[range.clone()];
        let places = trip_positions(stops, &feed.stops);
        let (trip_mask, _) = interpolated_timepoints(stops, places.as_deref());
        let found = &mut agencies[agency];
        for (stop, &timepoint) in stops.iter().zip(&trip_mask) {
            if !stop.is_timed() {
                continue;
            }
            let inside = u64::from(!timepoint && places.is_some());
            found.looked_at += 1;
            found.in_runs += inside;
            if stop.is_whole_minute() {
                found.minutes += 1;
                found.minutes_in_runs += inside;
            } else {
                found.seconds += 1;
                found.seconds_in_runs += inside;
            }
        }
        if let Some(places) = &places {
            for residual in minute_anchored_residuals(stops, places) {
                found.gaps += 1;
                if let Some(residual) = residual {
                    found.gaps_within_1s += u64::from(residual <= INTERPOLATION_TOLERANCE_S);
                    found.gaps_within_15s += u64::from(residual <= 15.0);
                }
            }
        }
        runs[range.clone()].copy_from_slice(&trip_mask);
    }
    for (agency, declared) in agencies.iter_mut().zip(&declared) {
        if agency.markings.timed + agency.markings.untimed == 0 {
            continue;
        }
        looked_at += agency.looked_at;
        in_runs += agency.in_runs;
        agency.mode = Some(declared.unwrap_or_else(|| {
            undeclared_mode(
                &agency.markings,
                share(agency.in_runs, agency.looked_at).unwrap_or(0.0),
            )
        }));
    }

    // The mask, by each trip's agency's mode.
    let mut mask = Vec::with_capacity(feed.stop_times.len());
    for (trip, range) in &ranges {
        let agency = agency_index(feed, *trip, count);
        let stops = &feed.stop_times[range.clone()];
        match (declared[agency], agencies[agency].mode) {
            (Some(mode), _) => mask.extend(marked_timepoints(stops, mode)),
            // Marks nothing: the runs found pick the timepoints, whatever the label.
            (None, Some(_)) => mask.extend_from_slice(&runs[range.clone()]),
            (None, None) => mask.extend(stops.iter().map(StopTime::is_timed)),
        }
    }
    drop(runs);
    unite_by_stop_sequence(feed, &mut mask, |trip| {
        declared[agency_index(feed, trip, count)].is_none()
    });
    for (trip, range) in &ranges {
        let agency = agency_index(feed, *trip, count);
        agencies[agency].timepoints += mask[range.clone()].iter().filter(|&&m| m).count() as u64;
    }
    Timepoints {
        mask,
        agencies,
        interpolated_share: share(in_runs, looked_at),
    }
}

/// How many merged patterns a timepoint mask gives: the stretches of each trip, merged once per
/// trip pattern as the survey merges them, counted by agency and stops.
///
/// As in the survey, agencies that run the same stops and timepoints share the merge, and each
/// has its own patterns.
fn count_merged_patterns(feed: &FeedData, mask: &[bool], units: &[Option<DistanceUnit>]) -> u64 {
    /// A trip pattern's fastest seconds and first trip's metres per stretch, and its agencies.
    type Group = (Vec<i64>, Vec<f64>, Vec<u32>);
    let trips = trip_ranges(&feed.stop_times);
    let mut groups: HashMap<TripPatternKey, Group> = HashMap::new();
    for (index, (trip, range)) in trips.iter().enumerate() {
        let stops = &feed.stop_times[range.clone()];
        let unit = units.get(index).copied().flatten();
        let Some(stretches) = stretches_of(stops, &mask[range.clone()], &feed.stops, unit) else {
            continue;
        };
        if stretches.is_empty() {
            continue;
        }
        let key = (
            stops.iter().map(|s| s.stop).collect::<Box<[u32]>>(),
            Box::<[bool]>::from(&mask[range.clone()]),
        );
        let agency = feed.trips.get(*trip as usize).map_or(0, |t| t.agency);
        let entry = groups.entry(key).or_insert_with(|| {
            (
                stretches.iter().map(|s| s.seconds).collect(),
                stretches.iter().map(|s| s.metres).collect(),
                Vec::new(),
            )
        });
        for (fastest, stretch) in entry.0.iter_mut().zip(&stretches) {
            *fastest = (*fastest).min(stretch.seconds);
        }
        if !entry.2.contains(&agency) {
            entry.2.push(agency);
        }
    }
    let mut patterns: HashSet<Box<[u32]>> = HashSet::new();
    for ((stops, mask), (seconds, metres, agencies)) in &groups {
        let timepoints: Vec<usize> = (0..stops.len()).filter(|&i| mask[i]).collect();
        let starts = merge_starts(seconds, metres);
        let mut ends = starts.iter().skip(1).copied().chain([seconds.len()]);
        for &start in &starts {
            let end = ends.next().unwrap_or(seconds.len());
            let (Some(&from), Some(&to)) = (timepoints.get(start), timepoints.get(end)) else {
                continue;
            };
            for &agency in agencies {
                let key: Box<[u32]> = core::iter::once(agency)
                    .chain(stops[from..=to].iter().copied())
                    .collect();
                patterns.insert(key);
            }
        }
    }
    patterns.len() as u64
}

/// Makes a stop a timepoint in every trip of an agency's stop sequence where it is one in any
/// trip, for the trips `unite` selects.
///
/// A real timepoint breaks the constant pace in nearly every trip, but where two stretches
/// happen to share a pace in one trip, that trip's run passes through it; the other trips
/// put it back. Interpolated stops are inside a run in every trip, so they stay out.
fn unite_by_stop_sequence(feed: &FeedData, mask: &mut [bool], unite: impl Fn(u32) -> bool) {
    let ranges = trip_ranges(&feed.stop_times);
    let mut sequences: HashMap<Box<[u32]>, usize> = HashMap::new();
    let mut unions: Vec<Vec<bool>> = Vec::new();
    let mut union_of = Vec::with_capacity(ranges.len());
    for (trip, range) in &ranges {
        if !unite(*trip) {
            union_of.push(None);
            continue;
        }
        let agency = feed.trips.get(*trip as usize).map_or(0, |t| t.agency);
        let key: Box<[u32]> = core::iter::once(agency)
            .chain(feed.stop_times[range.clone()].iter().map(|s| s.stop))
            .collect();
        let index = *sequences.entry(key).or_insert_with(|| {
            unions.push(vec![false; range.len()]);
            unions.len() - 1
        });
        for (u, &m) in unions[index].iter_mut().zip(&mask[range.clone()]) {
            *u |= m;
        }
        union_of.push(Some(index));
    }
    for ((_, range), index) in ranges.iter().zip(&union_of) {
        let Some(index) = *index else {
            continue;
        };
        let stops = &feed.stop_times[range.clone()];
        for ((m, &u), stop) in mask[range.clone()]
            .iter_mut()
            .zip(&unions[index])
            .zip(stops)
        {
            // Only a timed stop can be a timepoint.
            *m = u && stop.is_timed();
        }
    }
}

/// The seconds a merged stretch gives back for the hold at a timepoint merged away inside it:
/// the hold (leaving minus reaching), at most [`ASSUMED_DWELL_S`], and none for a stop whose
/// departure is before its arrival.
///
/// Each part's seconds run from leaving its first timepoint to reaching its last, so a sum of
/// parts leaves out any hold scheduled at the timepoints between them. Stage 3 then takes
/// [`ASSUMED_DWELL_S`] out for every stop strictly inside the merged stretch, those timepoints
/// included. Giving back `min(hold, ASSUMED_DWELL_S)` makes the net removal at such a stop
/// `max(hold, ASSUMED_DWELL_S)`, never the hold and the assumed dwell both.
///
/// The give-back is at the survey's [`ASSUMED_DWELL_S`], fixed in stage 3's stored seconds; a
/// stage 4 fit that takes out another dwell a stop (its dwell check) moves every interior stop
/// by the difference, these included.
fn hold_given_back_s(stop: &StopTime) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "ASSUMED_DWELL_S is a whole number of seconds, far below i64::MAX"
    )]
    const ASSUMED_DWELL: i64 = ASSUMED_DWELL_S as i64;
    match (stop.reaches(), stop.leaves()) {
        (Some(reaches), Some(leaves)) => {
            (i64::from(leaves) - i64::from(reaches)).clamp(0, ASSUMED_DWELL)
        }
        _ => 0,
    }
}

/// Merges a trip's stretches at a trip pattern's merge starts.
///
/// A merged stretch's seconds are its parts' summed, with the hold at each timepoint merged
/// away given back up to [`ASSUMED_DWELL_S`] ([`hold_given_back_s`]). This is the one place a
/// merged stretch's seconds are made: the survey's patterns and stage 3's times both read them.
///
/// A merged stretch's length source is its least-trusted part's: unknown, then
/// `shape_dist_traveled` rejected, then great-circle; from `shape_dist_traveled` only when every
/// part is.
fn merge(stops: &[StopTime], stretches: &[Stretch], starts: &[usize]) -> Vec<Stretch> {
    let mut merged = Vec::with_capacity(starts.len());
    for (k, &start) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(stretches.len());
        let parts = &stretches[start.min(stretches.len())..end.min(stretches.len())];
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
            continue;
        };
        // The timepoints between parts: each part's end but the last's.
        let given_back: i64 = parts[..parts.len() - 1]
            .iter()
            .filter_map(|part| stops.get(part.to))
            .map(hold_given_back_s)
            .sum();
        let metres: f64 = parts.iter().map(|s| s.metres).sum();
        let any = |source| parts.iter().any(|s| s.source == source);
        let source = if any(LengthSource::Unknown) {
            LengthSource::Unknown
        } else if any(LengthSource::ShapeDistRejected) {
            LengthSource::ShapeDistRejected
        } else if any(LengthSource::GreatCircle) {
            LengthSource::GreatCircle
        } else {
            LengthSource::ShapeDist
        };
        merged.push(Stretch {
            from: first.from,
            to: last.to,
            seconds: parts.iter().map(|s| s.seconds).sum::<i64>() + given_back,
            metres,
            source,
        });
    }
    merged
}

/// What a verdict is drawn from, for a feed or one agency.
struct Evidence<'a> {
    stretches: u64,
    trips: u64,
    trips_with_shape: u64,
    variation: &'a Variation,
}

/// Whether a feed (or an agency) passes, and every reason it doesn't.
fn judge(evidence: &Evidence<'_>) -> Verdict {
    let mut reasons = Vec::new();
    if evidence.stretches == 0 {
        reasons.push(FailReason::NoBusTrips);
    }
    let shaped = share(evidence.trips_with_shape, evidence.trips).unwrap_or(0.0);
    if shaped < PASS_MIN_SHAPED_TRIP_SHARE {
        reasons.push(FailReason::NoShapes);
    }
    let variation = evidence.variation;
    if evidence.stretches > 0 && variation.patterns == 0 {
        reasons.push(FailReason::NoServiceDates);
    }
    // Patterns of unknown length weigh nothing, so testable patterns with no known length
    // are no evidence either way.
    let testable = usize::try_from(variation.testable).unwrap_or(usize::MAX);
    match variation.varying_km_share {
        _ if variation.patterns == 0 => {}
        Some(share) if testable >= PASS_MIN_TESTABLE_PATTERNS => {
            if share < PASS_MIN_VARYING_KM_SHARE {
                reasons.push(FailReason::Flat);
            }
        }
        _ => reasons.push(FailReason::NoPeakAndLight),
    }
    Verdict {
        passes: reasons.is_empty(),
        passes_without_shapes: reasons.iter().all(|&r| r == FailReason::NoShapes),
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date;
    use valinor_gtfs::InMemorySource;

    /// Five stops 0.01° apart on a meridian (about 1,112 m), a weekday calendar for
    /// December 2026, and a shape.
    fn base() -> InMemorySource {
        InMemorySource::new()
            .with(
                "agency.txt",
                "agency_name,agency_timezone\nA,America/Los_Angeles\n",
            )
            .with("routes.txt", "route_id,route_type\nr,3\n")
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s\nr,wk,midday,s\n",
            )
            .with(
                "calendar.txt",
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
                 wk,1,1,1,1,1,0,0,20261201,20261231\n",
            )
            .with(
                "shapes.txt",
                "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence\ns,47.0,-122.0,1\ns,47.04,-122.0,2\n",
            )
            .with(
                "stops.txt",
                "stop_id,stop_lat,stop_lon\na,47.00,-122.0\nb,47.01,-122.0\nc,47.02,-122.0\n\
                 d,47.03,-122.0\ne,47.04,-122.0\n",
            )
    }

    /// The first day of [`base`]'s calendar, so the survey window is all of December 2026.
    fn options() -> SurveyOptions {
        SurveyOptions {
            reference: parse_date("20261201").expect("a date"),
        }
    }

    #[test]
    fn visited_trips_are_the_surveys_merged_stretches() {
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n\
             peak,08:00:00,08:00:00,a,1,1\npeak,08:03:00,08:03:00,b,2,0\n\
             peak,08:06:00,08:06:00,c,3,1\npeak,08:09:00,08:09:00,d,4,0\n\
             peak,08:12:00,08:12:00,e,5,1\n\
             midday,10:00:00,10:00:00,a,1,1\nmidday,10:02:30,10:02:30,b,2,0\n\
             midday,10:05:00,10:05:00,c,3,1\nmidday,10:07:30,10:07:30,d,4,0\n\
             midday,10:10:00,10:10:00,e,5,1\n",
        );
        let feed = read_feed(&mut source).expect("reads");
        let mut visits = Vec::new();
        let analysis = analyse_with(&feed, options(), |trip| {
            visits.push((
                trip.trip,
                trip.first_stop_time,
                trip.stops.len(),
                trip.merged
                    .iter()
                    .map(|(s, p)| (s.from, s.to, *p))
                    .collect::<Vec<_>>(),
                trip.weekly_runs,
            ));
        });
        // The same survey as without a visitor.
        assert_eq!(
            serde_json::to_string(&analysis.survey).expect("encodes"),
            serde_json::to_string(&analyse(&feed, options())).expect("encodes")
        );
        assert_eq!(analysis.patterns.len(), 2);
        assert_eq!(analysis.times.len(), 2);
        let weekly = 23.0 / (31.0 / 7.0);
        assert_eq!(visits.len(), 2);
        for (index, visit) in visits.iter().enumerate() {
            let (trip, first, stops, merged, runs) = visit;
            assert_eq!(*trip as usize, index);
            assert_eq!((*first, *stops), (index * 5, 5));
            // Two merged stretches, a→c and c→e, each its own pattern, the same for both trips.
            assert_eq!(merged, &[(0, 2, 0), (2, 4, 1)]);
            assert!((runs - weekly).abs() < 1e-9);
        }
        let merged: usize = visits.iter().map(|v| v.3.len()).sum();
        assert_eq!(merged as u64, analysis.survey.merged.count);
    }

    #[test]
    fn a_hold_at_a_merged_away_timepoint_is_given_back_up_to_the_assumed_dwell() {
        // Timepoints a, c, and e; a→c and c→e are 2 minutes each, so they merge into a→e.
        // The peak trip holds 60 s at c, the midday trip 5 s, the evening trip none, and the
        // late trip's c has its departure before its arrival.
        let mut source = base()
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s\nr,wk,midday,s\n\
                 r,wk,evening,s\nr,wk,late,s\n",
            )
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n\
                 peak,08:00:00,08:00:00,a,1,1\npeak,08:01:00,08:01:00,b,2,0\n\
                 peak,08:02:00,08:03:00,c,3,1\npeak,08:04:00,08:04:00,d,4,0\n\
                 peak,08:05:00,08:05:00,e,5,1\n\
                 midday,10:00:00,10:00:00,a,1,1\nmidday,10:01:00,10:01:00,b,2,0\n\
                 midday,10:02:00,10:02:05,c,3,1\nmidday,10:03:05,10:03:05,d,4,0\n\
                 midday,10:04:05,10:04:05,e,5,1\n\
                 evening,19:00:00,19:00:00,a,1,1\nevening,19:01:00,19:01:00,b,2,0\n\
                 evening,19:02:00,19:02:00,c,3,1\nevening,19:03:00,19:03:00,d,4,0\n\
                 evening,19:04:00,19:04:00,e,5,1\n\
                 late,22:00:00,22:00:00,a,1,1\nlate,22:01:00,22:01:00,b,2,0\n\
                 late,22:02:10,22:02:00,c,3,1\nlate,22:03:00,22:03:00,d,4,0\n\
                 late,22:04:00,22:04:00,e,5,1\n",
            );
        let (feed, shapes) = crate::feed::read_feed_with_shapes(&mut source).expect("reads");
        let mut seconds = Vec::new();
        let analysis = analyse_with(&feed, options(), |trip| {
            seconds.extend(
                trip.merged
                    .iter()
                    .map(|(s, p)| (s.from, s.to, s.seconds, *p)),
            );
        });
        // One merged stretch a→e a trip, one pattern with 3 stops inside it.
        // Its parts sum to 240 s in the first three trips, and each gets back its hold at c,
        // at most 15 s: the peak 15 of its 60, the midday its 5, the evening nothing. The late
        // trip's parts overlap by the 10 s its c runs backwards (250 s), and get nothing back.
        assert_eq!(
            seconds,
            [
                (0, 4, 255, 0),
                (0, 4, 245, 0),
                (0, 4, 240, 0),
                (0, 4, 250, 0)
            ]
        );
        assert_eq!(analysis.patterns[0].interior_stops, 3);
        // Stage 3 on the pattern takes 15 s out at each of the 3 stops inside: 45 s, under the
        // cap of half its fastest time (the evening trip's 240 s).
        let mut placed = crate::times::tests::placed(0, "s");
        placed.interior_stops = 3;
        let times = crate::times::time_feed(&feed, &shapes, options(), &[placed]);
        let p = &times.placements[0];
        assert_eq!((p.fastest_seconds, p.dwell_capped), (240, false), "{p:?}");
        // On every weekday: the peak trip's 300 s from leaving a to reaching e lose 15 s at b
        // and d and its 60 s hold at c, never the hold and 15 s. The midday trip's 5 s hold is
        // under the assumed dwell: its 245 s from leaving a to reaching e lose 15 s at c as at b
        // and d. The evening trip loses 45 of its 240 s, and the late trip 45 of its 250.
        assert_eq!(p.hours.len(), 5 * 4);
        for h in &p.hours {
            let expected = match h.hour % 24 {
                8 => 300.0 - 15.0 - 60.0 - 15.0,
                10 => 245.0 - 3.0 * 15.0,
                19 => 240.0 - 3.0 * 15.0,
                22 => 250.0 - 3.0 * 15.0,
                other => panic!("no trip leaves a at {other}:00"),
            };
            assert!((h.seconds_without_dwell - expected).abs() < 1e-12, "{h:?}");
        }
    }

    /// Each pattern's hours of the week (Monday 00:00 first) with their trip-dates.
    fn pattern_hours(analysis: &Analysis) -> Vec<Vec<(u8, u64)>> {
        analysis
            .times
            .iter()
            .map(|t| {
                t.hourly
                    .iter()
                    .zip(&t.hourly_dates)
                    .map(|(&(hour, _), &dates)| (hour.0, dates))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_run_slower_than_a_walk_is_left_out_and_counted() {
        // Timepoints a, c, and e (a→c and c→e each 2.2 km). The midday trip's times jump by most
        // of a day between b and c, as `ro-Oradea`'s do: its run a→c is left out, and its run
        // c→e still counts.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n\
             peak,08:00:00,08:00:00,a,1,1\npeak,08:03:00,08:03:00,b,2,0\n\
             peak,08:06:00,08:06:00,c,3,1\npeak,08:09:00,08:09:00,d,4,0\n\
             peak,08:12:00,08:12:00,e,5,1\n\
             midday,06:45:00,06:45:00,a,1,1\nmidday,06:48:00,06:48:00,b,2,0\n\
             midday,29:15:00,29:15:00,c,3,1\nmidday,29:18:00,29:18:00,d,4,0\n\
             midday,29:21:00,29:21:00,e,5,1\n",
        );
        let feed = read_feed(&mut source).expect("reads");
        let mut visits = Vec::new();
        let analysis = analyse_with(&feed, options(), |trip| {
            let ends = |runs: &[(Stretch, u32)]| {
                runs.iter()
                    .map(|(s, p)| (s.from, s.to, *p))
                    .collect::<Vec<_>>()
            };
            visits.push((ends(trip.merged), ends(trip.too_slow)));
        });
        assert_eq!(
            visits,
            [
                (vec![(0, 2, 0), (2, 4, 1)], vec![]),
                (vec![(2, 4, 1)], vec![(0, 2, 0)]),
            ]
        );
        let s = &analysis.survey;
        assert_eq!((s.slow_runs, s.slow_trips), (1, 1));
        // 2.2 km, 23 runs in the 31 days' window.
        let weekly = 23.0 / (31.0 / 7.0);
        assert!(
            (s.slow_weekly_km - 2.224 * weekly).abs() < 0.01,
            "{}",
            s.slow_weekly_km
        );
        // Pattern a→c keeps its number and has the peak trip alone: Monday to Friday at 08:00;
        // c→e has both trips, the midday one at 05:15 on the next day.
        let hours = pattern_hours(&analysis);
        assert_eq!(
            hours[0],
            (0..5)
                .map(|d| (d * 24 + 8, december_dates(d)))
                .collect::<Vec<_>>()
        );
        assert_eq!(analysis.patterns[0].trips, 1);
        assert_eq!(analysis.patterns[1].trips, 2);
        assert!(hours[1].contains(&(24 + 5, december_dates(0))));
    }

    /// The base feed with an agency in `agency_zone`, the stops in `stops` (a `stops.txt`), and
    /// one trip leaving a at `time` on weekdays: its pattern a→e's hours of the week.
    fn hours_of_one_trip(
        agency_zone: &str,
        stops: &str,
        time: &str,
    ) -> (Vec<(u8, u64)>, FeedSurvey) {
        let (h, m) = time.split_once(':').expect("HH:MM");
        let at = |minutes: u32| {
            let total = h.parse::<u32>().expect("hours") * 60 + m.parse::<u32>().expect("minutes");
            let t = total + minutes;
            format!("{:02}:{:02}:00", t / 60, t % 60)
        };
        let stop_times = format!(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n\
             peak,{},{},a,1,1\npeak,{},{},e,2,1\n",
            at(0),
            at(0),
            at(10),
            at(10),
        );
        let mut source = base()
            .with(
                "agency.txt",
                &format!("agency_name,agency_timezone\nA,{agency_zone}\n"),
            )
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s\n",
            )
            .with("stops.txt", stops)
            .with("stop_times.txt", &stop_times);
        let feed = read_feed(&mut source).expect("reads");
        let analysis = analyse_with(&feed, options(), |_| {});
        (pattern_hours(&analysis).swap_remove(0), analysis.survey)
    }

    /// Weekdays of December 2026 (Tuesday the 1st to Thursday the 31st): 4 Mondays and Fridays,
    /// 5 of the rest.
    fn december_dates(weekday: u8) -> u64 {
        if matches!(weekday, 0 | 4) { 4 } else { 5 }
    }

    #[test]
    fn hours_are_local_at_a_stop_in_another_zone() {
        // A UTC agency (as FlixBus's feeds declare), with New York's zone on the station a's
        // platform belongs to, and on e itself.
        let stops = "stop_id,stop_lat,stop_lon,stop_timezone,parent_station\n\
                     station,40.75,-73.99,America/New_York,\n\
                     a,47.00,-122.0,,station\ne,47.04,-122.0,America/New_York,\n";
        // 23:30 UTC is 18:30 in New York (EST in December), the same day.
        let (hours, survey) = hours_of_one_trip("UTC", stops, "23:30");
        assert_eq!(
            hours,
            (0..5)
                .map(|d| (d * 24 + 18, december_dates(d)))
                .collect::<Vec<_>>()
        );
        assert_eq!(survey.zone_converted_trip_dates, 23);
        assert_eq!(survey.zone_moved_trip_dates, 23);
        assert!((survey.zone_moved_weekly_km - 4.448 * 23.0 / (31.0 / 7.0)).abs() < 0.01);
        // 02:00 UTC is 21:00 the day before: a Monday's trip is on Sunday.
        let (hours, _) = hours_of_one_trip("UTC", stops, "02:00");
        let mut expected: Vec<(u8, u64)> = (0..5)
            .map(|d| ((d + 6) % 7 * 24 + 21, december_dates(d)))
            .collect();
        expected.sort_unstable();
        assert_eq!(hours, expected);
    }

    #[test]
    fn hours_without_stop_zones_are_the_agencys() {
        // No stop_timezone column: unchanged, nothing converted.
        let plain = "stop_id,stop_lat,stop_lon\na,47.00,-122.0\ne,47.04,-122.0\n";
        let (hours, survey) = hours_of_one_trip("America/Los_Angeles", plain, "08:10");
        assert_eq!(
            hours,
            (0..5)
                .map(|d| (d * 24 + 8, december_dates(d)))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            (
                survey.zone_converted_trip_dates,
                survey.zone_moved_trip_dates
            ),
            (0, 0)
        );
        // Stop zones that are the agency's, or blank: the same.
        let same = "stop_id,stop_lat,stop_lon,stop_timezone\n\
                    a,47.00,-122.0,America/Los_Angeles\ne,47.04,-122.0,\n";
        assert_eq!(
            hours_of_one_trip("America/Los_Angeles", same, "08:10").0,
            hours
        );
        // A zone the database doesn't know is reported, and leaves the hours as given.
        let unknown = "stop_id,stop_lat,stop_lon,stop_timezone\n\
                       a,47.00,-122.0,Mars/Olympus\ne,47.04,-122.0,\n";
        let (unknown_hours, survey) = hours_of_one_trip("America/Los_Angeles", unknown, "08:10");
        assert_eq!(unknown_hours, hours);
        assert_eq!(survey.unknown_zones, ["Mars/Olympus"]);
    }

    #[test]
    fn a_feed_with_a_timepoint_column_passes() {
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint\n\
             peak,08:00:00,08:00:00,a,1,1\npeak,08:03:00,08:03:00,b,2,0\n\
             peak,08:06:00,08:06:00,c,3,1\npeak,08:09:00,08:09:00,d,4,0\n\
             peak,08:12:00,08:12:00,e,5,1\n\
             midday,10:00:00,10:00:00,a,1,1\nmidday,10:02:30,10:02:30,b,2,0\n\
             midday,10:05:00,10:05:00,c,3,1\nmidday,10:07:30,10:07:30,d,4,0\n\
             midday,10:10:00,10:10:00,e,5,1\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(
            (survey.bus_routes, survey.bus_trips, survey.trips_with_shape),
            (1, 2, 2)
        );
        assert_eq!(survey.timepoint_mode, Some(TimepointMode::Column));
        assert_eq!(survey.timepoint_share, Some(0.6));
        assert_eq!(survey.stretches.count, 4);
        // Each stretch is 2 stops, over 1 km and at least 4 minutes: nothing merges.
        assert_eq!(survey.merged.count, 4);
        assert_eq!(survey.merged.stops_quantiles.median(), Some(2.0));
        assert_eq!(survey.merged.length_great_circle, 4);
        assert_eq!(survey.variation.patterns, 2);
        assert_eq!(survey.variation.testable, 2);
        assert_eq!(survey.variation.varying, 2);
        assert!(survey.verdict.passes, "{:?}", survey.verdict);
        assert_eq!(survey.regions.len(), 1);
        assert_eq!(
            survey.regions[0].region,
            Region {
                south: 46,
                west: -124
            }
        );
        // 23 weekdays in December 2026, over 31/7 weeks; two trips over two 2.2 km stretches.
        let weekly_runs = 23.0 / (31.0 / 7.0);
        let expected_km = 2.0 * weekly_runs * 4.0 * 1.112;
        assert!((survey.variation.weekly_km - expected_km).abs() < 0.05);
    }

    #[test]
    fn interpolation_is_found_and_united_across_trips() {
        // Every stop timed to the second; b and d interpolated at constant pace.
        // The midday trip's two stretches share a pace, so its run passes through c,
        // and the peak trip puts c back.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
             peak,08:00:00,08:00:00,a,1\npeak,08:03:05,08:03:05,b,2\n\
             peak,08:06:10,08:06:10,c,3\npeak,08:09:20,08:09:20,d,4\n\
             peak,08:12:30,08:12:30,e,5\n\
             midday,10:00:00,10:00:00,a,1\nmidday,10:02:30,10:02:30,b,2\n\
             midday,10:05:00,10:05:00,c,3\nmidday,10:07:30,10:07:30,d,4\n\
             midday,10:10:00,10:10:00,e,5\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.timepoint_mode, Some(TimepointMode::Interpolated));
        assert_eq!(survey.timepoint_share, Some(0.6));
        assert!(!survey.whole_minutes);
        assert_eq!(survey.stretches.count, 4);
        assert_eq!(survey.variation.patterns, 2);
        assert!(survey.verdict.passes, "{:?}", survey.verdict);
    }

    #[test]
    fn blank_times_short_stretches_merge_and_flat_feeds_fail() {
        // Timepoints at a, b, c, e (d blank); a-b and b-c are 2 minutes, so they merge.
        // Both trips take the same time: flat.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
             peak,08:00:00,08:00:00,a,1\npeak,08:02:00,08:02:00,b,2\n\
             peak,08:04:00,08:04:00,c,3\npeak,,,d,4\npeak,08:10:00,08:10:00,e,5\n\
             midday,10:00:00,10:00:00,a,1\nmidday,10:02:00,10:02:00,b,2\n\
             midday,10:04:00,10:04:00,c,3\nmidday,,,d,4\nmidday,10:10:00,10:10:00,e,5\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.timepoint_mode, Some(TimepointMode::BlankTimes));
        assert_eq!(survey.timepoint_share, Some(0.8));
        assert_eq!(survey.stretches.count, 6);
        assert_eq!(survey.merged.count, 4);
        assert_eq!(survey.merged.seconds_quantiles.median(), Some(240.0));
        assert_eq!(survey.verdict.reasons, [FailReason::Flat]);
        assert!(!survey.verdict.passes_without_shapes);
    }

    #[test]
    fn frequencies_count_each_trip_they_stand_for() {
        // The off-peak trip is given by frequency: every 30 minutes from 21:00 to 23:00, so
        // four trips at 21:00, 21:30, 22:00, and 22:30, all off peak.
        let mut source = base()
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 peak,08:00:00,08:00:00,a,1\npeak,08:10:00,08:10:00,e,2\n\
                 midday,00:00:00,00:00:00,a,1\nmidday,00:08:00,00:08:00,e,2\n",
            )
            .with(
                "frequencies.txt",
                "trip_id,start_time,end_time,headway_secs\nmidday,21:00:00,23:00:00,1800\n",
            );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.frequency_trips, 1);
        assert_eq!(survey.variation.testable, 1);
        assert!(survey.verdict.passes, "{:?}", survey.verdict);
        // Peak-only share: none, since the one pattern runs at night too.
        assert_eq!(survey.variation.no_night_km_share, Some(0.0));
    }

    #[test]
    fn each_trip_has_its_own_distance_unit() {
        // The peak trip's distances are in metres, the midday trip's in feet, as in a regional
        // feed merging two agencies. Both measure about 1,112 m a stop, 5% over great-circle.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,shape_dist_traveled\n\
             peak,08:00:00,08:00:00,a,1,0\npeak,08:05:00,08:05:00,c,2,2335\n\
             peak,08:12:00,08:12:00,e,3,4670\n\
             midday,10:00:00,10:00:00,a,1,0\nmidday,10:06:00,10:06:00,c,2,7661\n\
             midday,10:10:00,10:10:00,e,3,15322\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(
            survey.trip_units.into_iter().collect::<Vec<_>>(),
            [("feet".to_owned(), 1), ("metres".to_owned(), 1)]
        );
        assert_eq!(survey.merged.length_shape_dist, 4);
        let median = survey.merged.metres_quantiles.median().expect("stretches");
        assert!((median - 2_335.0).abs() < 10.0, "{median}");
    }

    #[test]
    fn a_trip_whose_distances_are_all_zero_is_measured_by_great_circle() {
        // The peak trip's distances are in metres; the midday trip gives every stop 0, as some
        // agencies do. Its stops are 1,112 m apart, its stretches at least 4 minutes: they must
        // not merge as 0 m long, nor take the feed's unit.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,shape_dist_traveled\n\
             peak,08:00:00,08:00:00,a,1,0\npeak,08:04:00,08:04:00,b,2,1167\n\
             peak,08:10:00,08:10:00,c,3,2335\n\
             midday,10:00:00,10:00:00,a,1,0\nmidday,10:05:00,10:05:00,b,2,0\n\
             midday,10:09:00,10:09:00,c,3,0\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(
            survey.trip_units.into_iter().collect::<Vec<_>>(),
            [("metres".to_owned(), 1), ("unknown".to_owned(), 1)]
        );
        assert_eq!(
            (
                survey.merged.length_shape_dist,
                survey.merged.length_great_circle
            ),
            (2, 2)
        );
        assert_eq!(survey.merged.metres.share_at_least(1_000.0), Some(1.0));
    }

    #[test]
    fn each_agency_finds_its_own_timepoints() {
        // Agency X leaves stop d blank; agency Y times every stop to the whole minute. As one
        // feed, d's blanks would make every trip blank_times; per agency, Y's stops all count.
        let mut source = base()
            .with(
                "routes.txt",
                "route_id,agency_id,route_type\nr,X,3\nq,Y,3\n",
            )
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s\nr,wk,midday,s\n\
                 q,wk,peak_y,s\nq,wk,night_y,s\nq,wk,late_y,s\n",
            )
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 peak,08:00:00,08:00:00,a,1\npeak,08:04:00,08:04:00,c,2\n\
                 peak,,,d,3\npeak,08:12:00,08:12:00,e,4\n\
                 midday,10:00:00,10:00:00,a,1\nmidday,10:03:00,10:03:00,c,2\n\
                 midday,,,d,3\nmidday,10:08:00,10:08:00,e,4\n\
                 peak_y,08:00:00,08:00:00,a,1\npeak_y,08:04:00,08:04:00,c,2\n\
                 peak_y,08:09:00,08:09:00,d,3\npeak_y,08:12:00,08:12:00,e,4\n\
                 night_y,22:00:00,22:00:00,a,1\nnight_y,22:03:00,22:03:00,c,2\n\
                 night_y,22:05:00,22:05:00,d,3\nnight_y,22:08:00,22:08:00,e,4\n\
                 late_y,23:00:00,23:00:00,a,1\nlate_y,23:03:00,23:03:00,c,2\n\
                 late_y,23:05:00,23:05:00,d,3\nlate_y,23:08:00,23:08:00,e,4\n",
            );
        let survey = survey_feed(&mut source, options()).expect("reads");
        let modes: Vec<(&str, Option<TimepointMode>, u64)> = survey
            .agencies
            .iter()
            .map(|a| (a.agency_id.as_str(), a.timepoint_mode, a.trips))
            .collect();
        assert_eq!(
            modes,
            [
                ("X", Some(TimepointMode::BlankTimes), 2),
                ("Y", Some(TimepointMode::WholeMinutes), 3)
            ]
        );
        assert_eq!(
            survey.trips_by_mode,
            BTreeMap::from([
                ("blank_times".to_owned(), 2),
                ("whole_minutes".to_owned(), 3)
            ])
        );
        // The mode of most trips stands for the feed.
        assert_eq!(survey.timepoint_mode, Some(TimepointMode::WholeMinutes));
        // Both agencies' short stretches merge into a-e over the same four stops, but patterns
        // never cross agencies: one each.
        assert_eq!(survey.variation.patterns, 2);
        let patterns: Vec<u64> = survey.agencies.iter().map(|a| a.patterns).collect();
        assert_eq!(patterns, [1, 1]);
        assert_eq!(survey.stretches.count, 2 * 2 + 3 * 3);
    }

    #[test]
    fn agencies_on_the_same_stops_and_timepoints_count_their_own_merged_patterns() {
        // X and Y each run a, c, e with every stop a timepoint: one merge for both (a-c and c-e
        // stay apart), and two merged patterns for each agency.
        let mut source = base()
            .with(
                "routes.txt",
                "route_id,agency_id,route_type\nr,X,3\nq,Y,3\n",
            )
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s\nq,wk,midday,s\n",
            )
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 peak,08:00:00,08:00:00,a,1\npeak,08:05:00,08:05:00,c,2\n\
                 peak,08:12:00,08:12:00,e,3\n\
                 midday,10:00:00,10:00:00,a,1\nmidday,10:06:00,10:06:00,c,2\n\
                 midday,10:10:00,10:10:00,e,3\n",
            );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.variation.patterns, 4);
        assert_eq!(
            (survey.merged_patterns, survey.merged_patterns_without_runs),
            (4, 4)
        );
    }

    #[test]
    fn a_merged_stretch_takes_its_least_trusted_parts_source() {
        use LengthSource as L;
        let source = |sources: &[LengthSource]| {
            let parts: Vec<Stretch> = sources
                .iter()
                .enumerate()
                .map(|(from, &source)| Stretch {
                    from,
                    to: from + 1,
                    seconds: 60,
                    metres: 300.0,
                    source,
                })
                .collect();
            merge(&[], &parts, &[0])[0].source
        };
        assert_eq!(source(&[L::ShapeDist, L::ShapeDist]), L::ShapeDist);
        // Four parts from shape_dist_traveled and one rejected: rejected, not great-circle.
        let one_rejected = [L::ShapeDist, L::ShapeDist, L::ShapeDist, L::ShapeDist];
        let one_rejected = [&one_rejected[..], &[L::ShapeDistRejected]].concat();
        assert_eq!(source(&one_rejected), L::ShapeDistRejected);
        assert_eq!(source(&[L::ShapeDist, L::GreatCircle]), L::GreatCircle);
        assert_eq!(
            source(&[L::GreatCircle, L::ShapeDistRejected]),
            L::ShapeDistRejected
        );
        assert_eq!(source(&[L::ShapeDistRejected, L::Unknown]), L::Unknown);
    }

    #[test]
    fn runs_keep_one_stretch_one_pattern() {
        // Both trips run a to e at one constant pace: one real stretch. Taken stop by stop, its
        // 2.5- and 3-minute stretches would merge into two patterns that move together.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
             peak,08:00:00,08:00:00,a,1\npeak,08:03:00,08:03:00,b,2\n\
             peak,08:06:00,08:06:00,c,3\npeak,08:09:00,08:09:00,d,4\n\
             peak,08:12:00,08:12:00,e,5\n\
             midday,10:00:00,10:00:00,a,1\nmidday,10:02:30,10:02:30,b,2\n\
             midday,10:05:00,10:05:00,c,3\nmidday,10:07:30,10:07:30,d,4\n\
             midday,10:10:00,10:10:00,e,5\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.timepoint_mode, Some(TimepointMode::Interpolated));
        assert_eq!(survey.variation.patterns, 1);
        assert_eq!(
            (survey.merged_patterns, survey.merged_patterns_without_runs),
            (1, 2)
        );
    }

    #[test]
    fn second_precise_times_without_runs_still_pass() {
        // Times to the second that follow no constant pace: labelled not_found, every stop a
        // timepoint, and the feed is judged on its variation like any other.
        let mut source = base().with(
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
             peak,08:00:00,08:00:00,a,1\npeak,08:03:07,08:03:07,b,2\n\
             peak,08:06:41,08:06:41,c,3\npeak,08:09:13,08:09:13,d,4\n\
             peak,08:12:59,08:12:59,e,5\n\
             midday,10:00:00,10:00:00,a,1\nmidday,10:02:11,10:02:11,b,2\n\
             midday,10:05:23,10:05:23,c,3\nmidday,10:07:02,10:07:02,d,4\n\
             midday,10:10:17,10:10:17,e,5\n",
        );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.timepoint_mode, Some(TimepointMode::NotFound));
        assert_eq!(survey.timepoint_share, Some(1.0));
        assert!(survey.verdict.passes, "{:?}", survey.verdict);
    }

    #[test]
    fn the_verdict_is_per_agency_and_evidence_is_the_passing_agencies() {
        // Agency X is slower at the peak (12 min against 10); agency Y takes 10 min all day.
        let mut source = base()
            .with(
                "routes.txt",
                "route_id,agency_id,route_type\nr,X,3\nq,Y,3\n",
            )
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\nr,wk,peak,s\nr,wk,midday,s\n\
                 q,wk,peak_y,s\nq,wk,midday_y,s\n",
            )
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 peak,08:00:00,08:00:00,a,1\npeak,08:12:00,08:12:00,e,2\n\
                 midday,10:00:00,10:00:00,a,1\nmidday,10:10:00,10:10:00,e,2\n\
                 peak_y,08:00:00,08:00:00,b,1\npeak_y,08:10:00,08:10:00,e,2\n\
                 midday_y,10:00:00,10:00:00,b,1\nmidday_y,10:10:00,10:10:00,e,2\n",
            );
        let survey = survey_feed(&mut source, options()).expect("reads");
        let verdicts: Vec<(&str, bool)> = survey
            .agencies
            .iter()
            .map(|a| (a.agency_id.as_str(), a.verdict.passes))
            .collect();
        assert_eq!(verdicts, [("X", true), ("Y", false)]);
        assert_eq!(survey.agencies[0].varying_km_share, Some(1.0));
        assert_eq!(survey.agencies[1].verdict.reasons, [FailReason::Flat]);
        assert_eq!(survey.agencies[0].routes, 1);
        assert!(survey.verdict.passes);
        assert!(!survey.all_agencies_pass);
        let passing = &survey.passing;
        assert_eq!((passing.agencies, passing.agencies_with_trips), (1, 2));
        assert_eq!(passing.trips, 2);
        assert_eq!(passing.stretches.count, 2);
        assert_eq!(passing.variation.patterns, 1);
        assert_eq!(survey.regions.len(), 1);
        assert_eq!(
            (
                survey.regions[0].patterns,
                survey.regions[0].passing_patterns
            ),
            (2, 1)
        );
    }

    #[test]
    fn a_feed_without_buses_fails_plainly() {
        let mut source = base()
            .with("routes.txt", "route_id,route_type\nr,2\n")
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n",
            );
        let survey = survey_feed(&mut source, options()).expect("reads");
        assert_eq!(survey.bus_trips, 0);
        assert_eq!(
            survey.verdict.reasons,
            [FailReason::NoBusTrips, FailReason::NoShapes]
        );
    }
}
