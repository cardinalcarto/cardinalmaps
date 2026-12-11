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

/// The dwell assumed at each stop inside a stretch, in seconds: what stage 3 takes out of a
/// stretch's time for each ([`crate::times::dwell_s`]), what a merged stretch gives back at
/// most for a hold at a timepoint merged away inside it, and what the survey's dwell-cap figures
/// count.
///
/// The give-back is in the survey's merged seconds, which its verdicts and light times, and so
/// stage 2's placements, rest on: a change to this changes what the survey computes, and must
/// raise [`SURVEY_VERSION`], which every later stage's results are kept by too.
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

// Stage 2: matching shapes to roads, and placing patterns on them.

/// The version of stage 2's output (`match`).
///
/// It is part of each per-feed result's path, with [`SURVEY_VERSION`] (stage 2 places the
/// survey's patterns), so a change to what either computes reruns every feed. The matcher's
/// settings and costing have a key of their own, but what the code makes of a matched edge
/// (whether it takes priors, its road class), here or in the crates it reads edges with, does
/// not: a change to it must raise this.
///
/// Version 2: trunk roads moved from the motorway class group to the arterial one, so a placed
/// stretch's motorway time is on motorways alone.
///
/// Version 3: placed stretches no longer store a motorway split (stage 4 derives it from their
/// cells, which carry the class), stop methods count the stretches then placed, shapes with more
/// than [`MAX_SHAPE_POINTS`] are left out, and results are kept by the reference date as well.
///
/// Version 4: carpool-only edges take no priors (`no_car_access`), as a car's default route
/// never drives them; a trip without stretches is not counted; an edge part of no length takes
/// no time; a failed shape records its kind of failure; and the settings key covers the bus
/// costing.
pub const MATCH_VERSION: u32 = 4;

/// How far, in metres, a stop placed by `shape_dist_traveled` may be from its own position for
/// the trip's distances to be trusted.
///
/// A trip is placed by `shape_dist_traveled` only when every stop has a distance and lands within
/// this of where the feed puts the stop; otherwise all its stops are projected onto the shape in
/// order. 50 m is what `valinor-traffic` used for the same check (`ProjectSettings`): further than
/// a stop sits from its street, nearer than a wrong distance puts it.
pub const SHAPE_DIST_MAX_STOP_OFFSET_M: f64 = 50.0;

/// The farthest a stretch's end stop may be from its place on the shape, in metres, for the
/// stretch to be placed; beyond, the stretch is left out (`stop_off_shape`).
///
/// A stop sits beside its street, across a wide road or in a transit centre's bay, so tens of
/// metres is normal. A stop hundreds of metres away is on another street than the shape, or the
/// shape is not the trip's, and its place on the shape says little about where the stretch ends.
pub const STOP_MAX_OFFSET_M: f64 = 100.0;

/// The range of a placed stretch's length along its shape over its survey length (stage 1's,
/// from `shape_dist_traveled` or the great-circle path through its stops) for it to be placed;
/// outside, the stretch is left out (`placed_length`).
///
/// The two measure the same road two ways, so they agree to within the detour the great-circle
/// path cuts (a tenth or so, more where roads wind). A placed stretch half or twice as long has
/// a stop placed on the wrong pass of a loop, or a shape that isn't the trip's path.
pub const PLACED_LENGTH_RANGE: (f64, f64) = (0.5, 2.0);

/// The longest part of a stretch, in metres along the shape, that no matched edge may cover for
/// the stretch to count as matched cleanly; more is a `gap`.
///
/// Edge ends are placed on the shape by interpolation, so neighbouring edges can leave a few
/// metres between them; a gap longer than a densified point spacing or so is road the matcher
/// skipped.
pub const STRETCH_MAX_GAP_M: f64 = 30.0;

/// The range of matched path metres over shape metres a stretch must fall in to count as
/// matched cleanly; outside, it is left out (`length`).
///
/// Looser than a whole shape's ([`valinor_shape_match::shape_match::CLEAN_LENGTH_RATIO`]),
/// since a stretch is short and its ends fall inside edges whose shape positions are
/// interpolated, but tight enough to catch a path that went around a block the shape goes
/// through.
pub const STRETCH_LENGTH_RATIO: (f64, f64) = (0.9, 1.1);

/// The largest share of a stretch's shape points left unmatched for it to count as matched
/// cleanly: the whole-shape bar, applied to the stretch's own points.
pub const STRETCH_MAX_UNMATCHED_SHARE: f64 =
    valinor_shape_match::shape_match::CLEAN_MAX_UNMATCHED_SHARE;

/// The largest 95th percentile of the distance from a stretch's shape points to where they
/// matched, in metres, for it to count as matched cleanly: the whole-shape bar, applied to the
/// stretch's own points.
pub const STRETCH_MAX_OFFSET_P95_M: f64 = valinor_shape_match::shape_match::CLEAN_MAX_OFFSET_P95_M;

/// The most points a shape may have, in the feed or after densifying (whichever is more), to be
/// matched; a shape with more is left out (`shape_too_many_points`), with its evidence.
///
/// A guard against a broken shape, not a filter of real ones: the densified points are the
/// matcher's measurements, and the feed's are what each trip's stops are projected onto. Over the
/// bus shapes of passing agencies in the 2026-12-05 planet (the 50 feeds with the most passing
/// trips and every fourth of the rest: 138,373 shapes in 182 feeds), the most densified points
/// was 120,038, on a 2,385 km `FlixBus` coach route (whose feed matched in 36 s on 24 threads),
/// and the most feed points 15,448 (Strætó's 422 km routes); the 99.9th percentiles were 45,800
/// and 5,089. 250,000 is twice the longest, 5,000 km at the densified spacing: what passes it is
/// a shape with a stray point a continent away, or millions of repeated points.
///
/// Shapes digitised every metre or so are not thinned. They are rare (about 0.1% of shapes have
/// a median spacing under 2 m, besides one feed whose shapes are each a single repeated point),
/// the densest had 273 measurements a km against the 50 a km densifying gives every shape, and
/// the matcher already folds measurements within its interpolation distance (10 m) of the last
/// matched one into the path between matches instead of searching candidates for each. Thinning
/// would also move "metres along the shape", which `valinor-traffic` shares.
pub const MAX_SHAPE_POINTS: usize = 250_000;

/// How many placed stretches with the most extreme ratios each summary lists, for reading.
pub const SUMMARY_WORST: usize = 8;

/// The capacity of each matching thread's cache of parsed tiles.
///
/// A city's shapes touch a few hundred tiles; the cache keeps them parsed so a thread doesn't
/// check the same tile's bytes again for every edge. Tiles are memory-mapped, so a miss is cheap,
/// and a handle is a few pointers, so a full cache on every thread is still small. Each thread
/// has its own: one cache shared by 24 threads spent about 80% of a city's run waiting on its
/// lock.
pub const TILE_CACHE_TILES: usize = 4_096;

// Stage 3: timing placed patterns by hour of the week.

/// The version of stage 3's output (`times`).
///
/// It is part of each per-feed result's path with [`SURVEY_VERSION`] and [`MATCH_VERSION`]
/// (stage 3 times stage 2's placements of the survey's patterns), so a change to what any of
/// them computes reruns every feed.
///
/// Version 2: merged stretches' seconds give back holds at merged-away timepoints (survey
/// version 5).
///
/// Version 3: runs slower than [`MIN_STRETCH_KMH`] are left out and counted
/// (`stretches_too_slow`), and hours are local at the stretch's first timepoint (survey
/// version 6).
///
/// Version 4: each placement records the hours its light time was taken from, with their
/// trip-dates (`light_hours`), for the fit's baseline over the curve.
///
/// Version 5: a trip that runs on no date of the survey window is not counted as timed
/// (`stretches_without_dates`), and results no longer record [`ASSUMED_DWELL_S`], which
/// [`SURVEY_VERSION`] covers.
pub const TIMES_VERSION: u32 = 5;

// Stage 4: fitting the priors.

/// The version of stage 4's fit, written in each file's source.
///
/// The fit keeps nothing per feed (it combines every feed's stage 3 result in seconds), so this
/// keys no stored result; it says which fit made a file.
///
/// Version 2: a pattern with a light-traffic time of its own always takes it as its baseline
/// (the fitted baseline is only for patterns with none); the minimums of patterns count
/// distinct survey patterns that give the fit observations, not placements; evidence is in
/// pattern-kilometres by default; a held-out check that can score nothing refuses the file.
///
/// Version 3: a light time is corrected for the congestion of the hours it was taken from
/// before it is a baseline, a region's curve borrows with [`FIT_K_CURVE_HOUR_KM`], and the file
/// holds region values only by default.
///
/// Version 4: a survey pattern on several shapes counts its length once, split between its
/// placements; patterns are held out by where they run, not by feed, so one timetable in two
/// feeds is held out of both; a period whose worst hour is quiet is scaled back to a worst hour
/// of 1; a pattern giving no observation is left out (`no_evidence`); the check compares errors
/// before rounding and counts only the patterns it scores.
pub const FIT_VERSION: u32 = 4;

/// Evidence at an hour, in pattern-kilometres, before a region's own curve counts as much as
/// the run's curve there.
///
/// The nightly job's value (50) is sized for kilometres of real driving. A region's evidence
/// here is about 16 pattern-kilometres an hour, so with 50 every region's curve was the run's.
/// On the planet's held-out patterns the error falls steadily as this falls (0.1374 at 50,
/// 0.1352 at 5, 0.1344 at 1.5, 0.1340 at 0.5); 1.5 takes nearly all of the gain and moves fewer
/// regions' peak hours than 0.5 does (43 of 131 by more than an hour, against 62).
pub const FIT_K_CURVE_HOUR_KM: f64 = 1.5;

/// The level every file holds: light traffic at the default speed.
///
/// Decided ("The level is 1" in the design): a schedule's seconds include stops and dwell, so
/// they can't say how a car's free-flow speed compares with the default speed.
pub const FIT_LEVEL: f64 = 1.0;

/// The largest depth a file holds: four times the light-traffic time at the worst hour.
///
/// From the design. A larger fitted depth is set to this, not left out: traffic gets that bad in
/// many places, and a very deep value still says the road is badly congested.
pub const FIT_MAX_DEPTH: f64 = 3.0;

/// The share of a stretch's prior-taking default time that must be on motorways, or off them,
/// for the stretch to count; between, it is left out (`mixed_motorway`).
///
/// The share is over the time on edges that take priors (stage 2's cells), not over all the
/// stretch's default time: time on ramps, turn channels, and roads no car may use is set aside
/// before the share is taken, and counts on neither side.
///
/// From the design: a bus stops on one side and can't on the other, and their depths don't move
/// together. A stretch that counts is credited to its larger side's cells only, so its few
/// minutes on the other side don't carry one side's pattern into the other's depths.
pub const MOTORWAY_SIDE_MIN_SHARE: f64 = 0.9;

/// The fewest distinct hours of the weekday (0–23, any of Monday to Friday) a pattern must run in,
/// besides having a light-traffic time, to "run most of the day" and fit its region's curve with
/// its own light time as its baseline. Provisional.
///
/// Half the day: a route from 06:00 to 18:00 runs through both peaks and the midday between, so
/// its quiet hours are its own; a peak-only route (06:00–09:00 and 15:00–18:00, seven hours) is
/// not, and takes the baseline that fits it to its region's curve.
pub const ALL_DAY_MIN_WEEKDAY_HOURS: usize = 12;

/// An hour of the week whose service (trips a week over a region and group's patterns) is below
/// this share of the mean hour's takes a curve value of 0. Provisional.
///
/// "Hours with almost no service (most nights) take a curve value of 0" in the design: a tenth of
/// the mean hour is a handful of owl trips in a city, too few for an hour's own value, and night
/// traffic is light. Measured in trips, not evidence, so the rule is the same whatever evidence
/// is counted in.
pub const MIN_HOUR_SERVICE_SHARE: f64 = 0.1;

/// The fewest patterns that run most of the day a curve is fitted from: a region and group with
/// fewer takes the curve of every region in the run (itself from at least this many), and a group
/// with fewer in the whole run has no curve. From the design.
///
/// Counted in distinct survey patterns (an agency's stop sequence, on however many shapes) that
/// give the curve observations, not in placements: a pattern on four shapes is one timetable.
pub const CURVE_MIN_PATTERNS: usize = 30;

/// The report's bar for a light time taken in congested hours: the share of pattern-km on
/// patterns fitted with their own light time whose region curve averages more than this over the
/// hours the light time was taken from. For reading only; nothing is fitted by it.
pub const CONGESTED_LIGHT_CURVE: f64 = 0.3;

/// One pattern in this many is held out of the fit, for the check that the file predicts held-out
/// patterns' week shape better than no time of day. From the design.
///
/// Chosen by a hash of where a survey pattern runs ([`crate::fit::HoldoutKey`]: the cell
/// holding most of its busiest placement's time, and its number of stops), not of its feed, so a
/// pattern's shapes are held out together, the same timetable in two feeds is held out of both,
/// and the same feeds always hold out the same patterns.
pub const HOLDOUT_ONE_IN: u64 = 10;

// Stage 5: the files by region, the image, and their checks.

/// A change in a region's depth for a class and period, from the previous image to this one,
/// above which the change is flagged for a person to read. From the design.
///
/// A flag does not refuse the image: a schedule change, a feed gained or lost, or a change to
/// the fit can each move a depth this far, and only a person can tell which it was.
pub const PREVIOUS_DEPTH_FLAG: f64 = 0.3;

/// How many of the largest changes in depth from the previous image the checks list, besides
/// every flagged one. For reading.
pub const PREVIOUS_LARGEST_CHANGES: usize = 20;

/// How far in from a region's edge, in districts, the check that each file is enough on its
/// own compares speeds on a fine lattice (half a district apart).
///
/// Two districts: costing blends the four district centres around a point, so only points
/// within half a district of the edge take a centre in the next region, and twice the rim
/// (one district) covers them with room to spare. Further in, a coarser lattice (a point a
/// tile) samples the rest.
pub const SELF_CHECK_EDGE_DISTRICTS: u32 = 2;

/// The times of the week (seconds from Sunday 00:00) at which that check compares speeds:
/// Wednesday at 03:15, 08:15, 12:15, and 17:15, and Saturday at 13:15. A quiet hour, both
/// weekday peaks, midday, and a weekend afternoon, each a quarter past the hour, so between
/// two of the curve's hourly knots.
pub const SELF_CHECK_TIMES: [u32; 5] = [
    3 * 86_400 + 3 * 3_600 + 900,
    3 * 86_400 + 8 * 3_600 + 900,
    3 * 86_400 + 12 * 3_600 + 900,
    3 * 86_400 + 17 * 3_600 + 900,
    6 * 86_400 + 13 * 3_600 + 900,
];

/// How many differing speeds the check that each file is enough on its own lists. For reading.
pub const SELF_CHECK_LISTED: usize = 8;

/// The zstd level the image is compressed at.
///
/// Higher than the routing and transit images' (`data_pipeline/main.go`, `SquashfsImage`): the
/// priors image is a few megabytes, so the slowest levels cost seconds.
pub const IMAGE_ZSTD_LEVEL: u32 = 19;
