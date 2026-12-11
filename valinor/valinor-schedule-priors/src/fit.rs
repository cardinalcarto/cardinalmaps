//! Stage 4: the priors fitted from every feed's timed placements ("Stage 4: fit the priors" in
//! the design).
//!
//! The file's model is the traces design's, with the level fixed at [`FIT_LEVEL`]:
//!
//! ```text
//! travel time = default travel time × level × (1 + depth for t's period × curve at t)
//! ```
//!
//! A schedule's seconds are bus seconds, not comparable with default travel times, so each
//! pattern (a survey pattern on one shape, stage 3's unit) gets a baseline of its own that the
//! file never holds, and only the shape of its week is used:
//!
//! ```text
//! pattern's time at t = baseline × (1 + depth × curve at t)
//! ```
//!
//! on its seconds with dwell taken out ([`crate::times::dwell_s`], at
//! [`FitOptions::dwell_per_stop_s`]).
//!
//! # Which patterns count
//!
//! Each placement is [`prepare`]d, or left out with a reason ([`LeftOutReason`]): no timed trip,
//! no length, no default time on edges that take priors, a stretch mixing motorway and other
//! roads ([`MOTORWAY_SIDE_MIN_SHARE`]), no scheduled time, or (only with [`FlatRule::NoWeight`],
//! for the check of flat routes) a pattern the survey found flat. A pattern that gives the fit
//! no observation at all is left out too (`no_evidence`). One pattern in [`HOLDOUT_ONE_IN`] is
//! held out ([`held_out_patterns`]), chosen by where it runs and not by its feed
//! ([`HoldoutKey`]), so that a timetable two feeds both hold (an agency's own feed and a
//! national one) is held out of both. A pattern belongs to the curve region and
//! class group holding most of its prior-taking default time: that is where it counts toward
//! the design's minimums of patterns, and which curve and depth give it a baseline. Its
//! evidence, though, is credited to every cell and class it runs on.
//!
//! The minimums ([`CURVE_MIN_PATTERNS`], [`REGION_MIN_PATTERNS`]) count distinct survey
//! patterns (a feed's agency and stop sequence, however many shapes it is placed on) that give
//! the curve, or the fit, observations: a pattern on four shapes is one timetable, and a pattern
//! whose baseline fails gives nothing.
//!
//! # Pass 1: curves and baselines
//!
//! Per class group over the whole run, and per curve region and group, the curve is the nightly
//! job's rank-1 fit ([`shape_fit`], [`curve_of`]) of the patterns that run most of the day
//! ([`ALL_DAY_MIN_WEEKDAY_HOURS`], and a light-traffic time), each hour's ratio its time over its
//! own light-traffic time (the survey's rule, on times without dwell). A region's curve shrinks
//! toward the run's curve for its group hour by hour, with [`FIT_K_CURVE_HOUR_KM`] (by default;
//! [`FitOptions::k_curve_hour_km`] sets it for a check). A curve needs
//! [`CURVE_MIN_PATTERNS`] such patterns: a region with fewer
//! takes the run's curve, and a group with fewer in the whole run has none (its patterns are left
//! out, `no_curve`). Hours with almost no service ([`MIN_HOUR_SERVICE_SHARE`]) take 0; where one
//! of them was its period's worst hour, the period is scaled back to a worst hour of 1, as every
//! curve's is.
//!
//! With the curve, the patterns that run most of the day give the region's pooled depth for the
//! group (one fit, level fixed, each pattern's ratios taken to its light time as it is).
//!
//! A pattern's baseline is its time where the curve is 0. A pattern with a light-traffic time
//! of its own, whether or not it runs most of the day (that only decides which patterns a curve
//! is fitted from), takes the light time divided by the congestion the curve and the pooled
//! depths give the hours it was taken from ([`BaselineRule::LightOverCurve`]): a light time is
//! a pattern's fastest off-peak hours, and the curve at those hours is rarely near 0. This is
//! one step of correction, not a fixed point: the pooled depths are fitted before it, from
//! uncorrected light times, and the depths pass 2 then fits come out larger than they are (a
//! median 1.36 times, over the planet's regions), so the correction is smaller than a
//! self-consistent one would be. A pattern without a light time gets the baseline that makes
//! its times agree with the region's curve and depth: least squares, `Σ e x m / Σ e m²` over
//! its hours, `m = 1 + depth × curve`, `x` its seconds and `e` its evidence. So a peak-only
//! route still says how its hours compare with each other. A pattern with a light time is
//! never fitted that way: fitting a flat pattern that runs a few hours to the curve would
//! make it agree with the region whatever it schedules.
//!
//! # Pass 2: depths
//!
//! Each pattern's seconds over its baseline are observations of `1 + depth × curve` at their
//! hours, credited to each district and road class in proportion to the default travel time
//! stage 2 says the stretch spends there (edges that take no priors get none, and their time is
//! set aside). The observations are the nightly job's [`Units`], and the nightly job's own
//! hierarchy fits them ([`fit_all_with`]: region, then tile, then district; class group, then
//! class; robust weights across hours), with the level fixed and depths capped at
//! [`FIT_MAX_DEPTH`], `k` at the nightly job's fallbacks (30 km a tile, 10 km a district), and no
//! seed. Each pattern-hour is its own observation, so the robust weights work across patterns.
//!
//! # Evidence
//!
//! An observation's weight, which the shrinkage's `k` is measured in, is its [`EvidenceUnit`]:
//! by default and in the design, pattern-kilometres ([`EvidenceUnit::PatternKm`]). The
//! borrowing constants keep the nightly job's values (30 km for a tile, 10 km for a district),
//! read in pattern-kilometres.
//!
//! A survey pattern's length counts once however many shapes it is placed on: spread evenly over
//! the hours any of its placements runs, and at an hour several run, split between them by their
//! trips then ([`PreparedHour::evidence`], [`Prepared::pattern_km`]). The length is split between
//! the placements [`prepare`] keeps; one left out after that (no curve, no baseline, or no
//! observation) takes its part with it.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sha2::{Digest, Sha256};
use valinor_sif::speed_profile::TIME_FACTOR_RANGE;
use valinor_trace_priors::constants::{K_DISTRICT_FALLBACK_KM, K_TILE_FALLBACK_KM};
use valinor_trace_priors::model::{
    HOURS, HourObs, Level, PERIODS, Prior, curve_of, fit_unit_with, period_index, shape_fit,
};
use valinor_trace_priors::observe::Units;
use valinor_trace_priors::score::ErrorSum;
use valinor_trace_priors::seed::Seed;
use valinor_trace_priors::shrink::{Curves, FitRules, Fits, KEstimate, fit_all_with};
use valinor_trace_report::{ClassGroup, CurveRegion, DistrictIndex, RoadClass, TileId};

use crate::constants::{
    ALL_DAY_MIN_WEEKDAY_HOURS, CURVE_MIN_PATTERNS, FIT_K_CURVE_HOUR_KM, FIT_LEVEL, FIT_MAX_DEPTH,
    HOLDOUT_ONE_IN, MIN_HOUR_SERVICE_SHARE, MOTORWAY_SIDE_MIN_SHARE, REGION_MIN_PATTERNS,
};
use crate::matching::PlacedPattern;
use crate::times::{PlacedTimes, dwell_s};

/// What an observation's weight counts.
///
/// The design counts evidence in pattern-kilometres ([`EvidenceUnit::PatternKm`], the default).
/// A timetable is a plan: forty trips an hour on one pattern are one planned time written forty
/// times, not forty measurements, so trips are not separate evidence. (Measured positions would
/// be different: there each trip is its own measurement.) The borrowing constants keep the
/// nightly job's values, 30 km for a tile and 10 km for a district
/// ([`K_TILE_FALLBACK_KM`], [`K_DISTRICT_FALLBACK_KM`]), read in pattern-kilometres.
/// The other units stay selectable for checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceUnit {
    /// Scheduled trip-kilometres a week at the hour: for checks, not the design's unit.
    ///
    /// The nightly job's `k` (30 km for a tile, 10 for a district) is kilometres of independent
    /// driving; a timetable repeats one planned time hundreds of times a week, so in this unit a
    /// tile's own data overwhelms its parent at once.
    TripKm,
    /// The survey pattern's length once, spread evenly over the hours it runs (split between its
    /// placements as the module documentation says): the design's unit, and the default. A
    /// pattern is one planned time per hour, however many trips run it and on however many
    /// shapes.
    #[default]
    PatternKm,
    /// The survey pattern's length times its number of distinct scheduled times (hourly medians,
    /// over all its placements, at most one an hour), spread and split as
    /// [`EvidenceUnit::PatternKm`]: a pattern with one time all day says one thing; one with a
    /// time for each part of the day says several.
    PatternTimes,
}

impl EvidenceUnit {
    /// Every unit, for the binary's choices.
    pub const ALL: [Self; 3] = [Self::TripKm, Self::PatternKm, Self::PatternTimes];

    /// The unit's name, as the report and the binary spell it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TripKm => "trip_km",
            Self::PatternKm => "pattern_km",
            Self::PatternTimes => "pattern_times",
        }
    }
}

/// What happens to patterns the survey found flat (peak under its bar over light).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlatRule {
    /// They count like any other: the design ("inside an agency that passes, every stretch
    /// counts, flat ones included").
    Count,
    /// They get no weight: for the check of flat routes only, never the design's rule.
    NoWeight,
}

/// What a pattern with a light-traffic time of its own takes as its baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineRule {
    /// Its light time as it is (for checks): right only if the hours the light time was taken
    /// from are free flow.
    Light,
    /// Its light time over `1 + D × c̄`, where `c̄` is its region's curve over the hours the light
    /// time was taken from (weighted by their trip-dates, as the light time was) and `D` the
    /// pooled depth of the curve's period at each of those hours (the depths that give patterns
    /// with no light time their baselines): `light / (1 + mean of D × curve)`. The design's
    /// rule, and the default.
    ///
    /// A baseline is a pattern's time where the curve is 0. A light time is taken from the
    /// pattern's fastest off-peak hours, and on the planet the curve at those hours is 0.72 for
    /// the median pattern, so a light time already holds congestion and, used as it is, gives
    /// depths that are too small. Patterns with no light time keep the fitted baseline, and the
    /// curves and pooled depths are fitted from light times as they are.
    #[default]
    LightOverCurve,
}

impl BaselineRule {
    /// Every rule, for the binary's choices.
    pub const ALL: [Self; 2] = [Self::Light, Self::LightOverCurve];

    /// The rule's name, as the report and the binary spell it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::LightOverCurve => "light_over_curve",
        }
    }
}

/// What a fit depends on besides its patterns.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct FitOptions {
    /// Dwell taken out per stop strictly inside a stretch, in seconds (capped as stage 3 caps it).
    pub dwell_per_stop_s: f64,
    pub evidence: EvidenceUnit,
    pub flat: FlatRule,
    /// What a pattern with a light time of its own takes as its baseline.
    pub baseline: BaselineRule,
    /// Evidence at an hour before a region's own curve counts as much as the run's curve there
    /// ([`curve_of`]'s `k`): by default [`FIT_K_CURVE_HOUR_KM`]; other values for checks.
    pub k_curve_hour_km: f64,
}

impl FitOptions {
    /// The design's options with dwell at `dwell_per_stop_s` seconds a stop: evidence in
    /// pattern-kilometres, flat patterns counted, light times corrected for their hours' curve as
    /// baselines, and this job's curve `k`.
    #[must_use]
    pub const fn design(dwell_per_stop_s: f64) -> Self {
        Self {
            dwell_per_stop_s,
            evidence: EvidenceUnit::PatternKm,
            flat: FlatRule::Count,
            baseline: BaselineRule::LightOverCurve,
            k_curve_hour_km: FIT_K_CURVE_HOUR_KM,
        }
    }
}

/// One placement with its times: what [`prepare`] reads.
#[derive(Clone, Copy, Debug)]
pub struct PatternInput<'a> {
    /// The feed's index in the run, and its SHA-256 (for the hold-out of a pattern that runs on
    /// no cell, [`HoldoutKey::Pattern`]).
    pub feed: usize,
    pub feed_sha256: &'a str,
    /// The feed's survey window, in weeks.
    pub window_weeks: f64,
    pub placed: &'a PlacedPattern,
    pub times: &'a PlacedTimes,
}

/// Why a pattern is left out of the fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftOutReason {
    /// No trip was timed on it.
    NotTimed,
    /// Neither its survey length nor its matched length is known.
    NoLength,
    /// A cell stage 2 wrote doesn't read as a tile, district, and class.
    BadCell,
    /// None of its default time is on edges that take priors.
    NoPriorTime,
    /// Under [`MOTORWAY_SIDE_MIN_SHARE`] of its prior-taking time on either side.
    MixedMotorway,
    /// Its fastest scheduled time, or its baseline, is no time at all.
    ZeroTime,
    /// Flat, with [`FlatRule::NoWeight`].
    Flat,
    /// Its class group has no curve in the run.
    NoCurve,
    /// It has no evidence to fit its baseline with, or no hour with any weight, so it would
    /// give the fit no observation.
    NoEvidence,
}

impl LeftOutReason {
    /// Every reason, for the feed report's columns.
    pub const ALL: [Self; 9] = [
        Self::NotTimed,
        Self::NoLength,
        Self::BadCell,
        Self::NoPriorTime,
        Self::MixedMotorway,
        Self::ZeroTime,
        Self::Flat,
        Self::NoCurve,
        Self::NoEvidence,
    ];

    /// The reason's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotTimed => "not_timed",
            Self::NoLength => "no_length",
            Self::BadCell => "bad_cell",
            Self::NoPriorTime => "no_prior_time",
            Self::MixedMotorway => "mixed_motorway",
            Self::ZeroTime => "zero_time",
            Self::Flat => "flat",
            Self::NoCurve => "no_curve",
            Self::NoEvidence => "no_evidence",
        }
    }
}

/// A pattern's hour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedHour {
    /// The hour of the week from Sunday 00:00, as the file and costing count it.
    pub hour: u8,
    /// Scheduled seconds with dwell taken out.
    pub seconds: f64,
    /// Trips a week at the hour.
    pub trips_per_week: f64,
    /// The observation's weight ([`EvidenceUnit`]): from [`prepare`], as if the placement were
    /// its survey pattern's only one; [`fit`] splits a survey pattern's between its placements.
    pub evidence: f64,
}

/// A share of a pattern's prior-taking default time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellShare {
    pub tile: TileId,
    pub district: DistrictIndex,
    pub class: RoadClass,
    pub share: f64,
}

/// A pattern ready for the fit.
#[derive(Clone, Debug, PartialEq)]
pub struct Prepared {
    pub feed: usize,
    pub pattern: u32,
    pub shape_id: String,
    pub held_out: bool,
    /// Where most of its prior-taking default time is.
    pub region: CurveRegion,
    pub group: ClassGroup,
    /// Whether it runs most of the day and has a light-traffic time: whether a curve is fitted
    /// from it.
    pub all_day: bool,
    /// Its light-traffic time, dwell taken out: what its baseline is made from, when it has
    /// one.
    pub light: Option<f64>,
    /// The hours (from Sunday 00:00) its light time was taken from, each with its trip-dates;
    /// empty without a light time.
    pub light_hours: Vec<(u8, f64)>,
    pub hours: Vec<PreparedHour>,
    /// Its prior-taking time on the side that counts ([`MOTORWAY_SIDE_MIN_SHARE`]), shares
    /// adding up to 1.
    pub cells: Vec<CellShare>,
    pub km: f64,
    /// Its part of its survey pattern's length, split between the survey pattern's placements as
    /// [`EvidenceUnit::PatternKm`] is (whatever unit the evidence is in): `km` from [`prepare`],
    /// less in [`fit`] for a pattern on several shapes.
    pub pattern_km: f64,
    pub weekly_trip_km: f64,
    /// Whether the survey's rule finds it varying (dwell included); `None` when untestable.
    pub varies: Option<bool>,
    /// The dwell taken out.
    pub dwell: f64,
}

/// A pattern left out.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LeftOut {
    pub feed: usize,
    pub pattern: u32,
    pub shape_id: String,
    pub reason: LeftOutReason,
    pub weekly_trip_km: f64,
    pub held_out: bool,
}

/// A survey pattern: its feed's index in the run and its number in the feed's survey (an
/// agency's stop sequence), whatever shapes it is placed on.
pub type SurveyPattern = (usize, u32);

/// What a survey pattern is held out by: where it runs, not which feed holds it, so that the
/// same timetable in two feeds (an agency's own feed and a national one) is held out of both.
///
/// Stop and agency ids can't say that: each feed has its own. Two copies of one timetable run
/// the same stops on the same roads, so they share the cell holding most of their time and their
/// number of stops; unrelated patterns that share them too are held out together, which costs
/// the check nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldoutKey<'a> {
    /// The cell (tile, district, and class) holding most of the prior-taking default time of
    /// the survey pattern's placement with the most trip-dates (on ties, the first by shape id),
    /// and its stops strictly between its timepoints.
    Place {
        tile: TileId,
        district: DistrictIndex,
        class: RoadClass,
        interior_stops: u32,
    },
    /// Its feed and survey number, for a placement on no readable cell (which the fit leaves
    /// out anyway).
    Pattern { feed_sha256: &'a str, pattern: u32 },
}

impl HoldoutKey<'_> {
    /// The key of a placement (see [`held_out_patterns`] for which of a survey pattern's
    /// placements gives its key).
    #[must_use]
    pub fn of<'a>(input: &PatternInput<'a>) -> HoldoutKey<'a> {
        let mut seconds: BTreeMap<(TileId, DistrictIndex, RoadClass), f64> = BTreeMap::new();
        for record in &input.placed.cells {
            if !(record.seconds.is_finite() && record.seconds > 0.0) {
                continue;
            }
            if let (Ok(tile), Ok(district), Some(class)) = (
                TileId::try_new(record.tile),
                DistrictIndex::try_new(record.district),
                RoadClass::by_name(&record.class),
            ) {
                *seconds.entry((tile, district, class)).or_default() += record.seconds;
            }
        }
        // The largest, the first in key order of equals.
        let mut main: Option<((TileId, DistrictIndex, RoadClass), f64)> = None;
        for (&cell, &s) in &seconds {
            if main.is_none_or(|(_, m)| s > m) {
                main = Some((cell, s));
            }
        }
        match main {
            Some(((tile, district, class), _)) => HoldoutKey::Place {
                tile,
                district,
                class,
                interior_stops: input.placed.interior_stops,
            },
            None => HoldoutKey::Pattern {
                feed_sha256: input.feed_sha256,
                pattern: input.placed.pattern,
            },
        }
    }

    /// Whether the key is held out: one in [`HOLDOUT_ONE_IN`], by a hash.
    #[must_use]
    pub fn is_held_out(&self) -> bool {
        let text = match self {
            Self::Place {
                tile,
                district,
                class,
                interior_stops,
            } => format!(
                "place:{}:{}:{}:{interior_stops}",
                tile.into_inner(),
                district.into_inner(),
                class.name()
            ),
            Self::Pattern {
                feed_sha256,
                pattern,
            } => format!("pattern:{feed_sha256}:{pattern}"),
        };
        let digest = Sha256::digest(text.as_bytes());
        let mut first = [0_u8; 8];
        first.copy_from_slice(&digest[..8]);
        u64::from_be_bytes(first) % HOLDOUT_ONE_IN == 0
    }
}

/// The survey patterns held out of the fit: those whose key ([`HoldoutKey`]) is held out, the key
/// taken from the placement with the most trip-dates (the first by shape id of equals), so that
/// all of a survey pattern's shapes are held out together.
#[must_use]
pub fn held_out_patterns(inputs: &[PatternInput<'_>]) -> BTreeSet<SurveyPattern> {
    let mut main: BTreeMap<SurveyPattern, (u64, &PatternInput<'_>)> = BTreeMap::new();
    for input in inputs {
        let dates = input.times.hours.iter().map(|h| h.trip_dates).sum::<u64>();
        main.entry((input.feed, input.placed.pattern))
            .and_modify(|(most, best)| {
                if dates > *most || (dates == *most && input.placed.shape_id < best.placed.shape_id)
                {
                    *most = dates;
                    *best = input;
                }
            })
            .or_insert((dates, input));
    }
    main.into_iter()
        .filter(|(_, (_, input))| HoldoutKey::of(input).is_held_out())
        .map(|(pattern, _)| pattern)
        .collect()
}

/// The survey's hour of the week (Monday 00:00 first) as the file's (Sunday 00:00 first).
#[inline]
#[must_use]
pub const fn sunday_hour(monday_hour: u8) -> u8 {
    /// Hours in a week and in a day, as the survey counts them.
    const WEEK: u8 = 168;
    const DAY: u8 = 24;
    let h = monday_hour % WEEK;
    if h < WEEK - DAY {
        h + DAY
    } else {
        h - (WEEK - DAY)
    }
}

/// The stretch's length in km: the survey's, else the matched path's.
fn length_km(placed: &PlacedPattern) -> Option<f64> {
    placed
        .survey_metres
        .filter(|m| m.is_finite() && *m > 0.0)
        .or_else(|| Some(placed.matched_metres).filter(|m| m.is_finite() && *m > 0.0))
        .map(|m| m / 1_000.0)
}

/// The cells of the side that counts, with their shares, and the region and group holding most
/// of their time.
///
/// The motorway share ([`MOTORWAY_SIDE_MIN_SHARE`]) is taken over the stretch's default time on
/// edges that take priors (its cells), not over all its default time: time stage 2 set aside on
/// edges that take none (ramps, turn channels, roads no car may use) counts on neither side.
///
/// A cell with no time is skipped before it is read, so only a cell with time that doesn't read
/// leaves the stretch out.
fn side_cells(
    placed: &PlacedPattern,
) -> Result<(Vec<CellShare>, CurveRegion, ClassGroup), LeftOutReason> {
    let mut cells = Vec::with_capacity(placed.cells.len());
    for record in &placed.cells {
        if !(record.seconds.is_finite() && record.seconds > 0.0) {
            continue;
        }
        let (Ok(tile), Ok(district), Some(class)) = (
            TileId::try_new(record.tile),
            DistrictIndex::try_new(record.district),
            RoadClass::by_name(&record.class),
        ) else {
            return Err(LeftOutReason::BadCell);
        };
        cells.push((tile, district, class, record.seconds));
    }
    let total: f64 = cells.iter().map(|c| c.3).sum();
    if total <= 0.0 {
        return Err(LeftOutReason::NoPriorTime);
    }
    let motorway: f64 = cells
        .iter()
        .filter(|c| c.2.group() == ClassGroup::Motorway)
        .map(|c| c.3)
        .sum();
    let share = motorway / total;
    let on_motorway = if share >= MOTORWAY_SIDE_MIN_SHARE {
        true
    } else if share <= 1.0 - MOTORWAY_SIDE_MIN_SHARE {
        false
    } else {
        return Err(LeftOutReason::MixedMotorway);
    };
    cells.retain(|c| (c.2.group() == ClassGroup::Motorway) == on_motorway);
    let kept: f64 = cells.iter().map(|c| c.3).sum();
    let mut by_area: BTreeMap<(CurveRegion, ClassGroup), f64> = BTreeMap::new();
    for c in &cells {
        *by_area
            .entry((c.0.curve_region(), c.2.group()))
            .or_default() += c.3;
    }
    // The largest, the first in key order of equals.
    let mut best: Option<((CurveRegion, ClassGroup), f64)> = None;
    for (&key, &seconds) in &by_area {
        if best.is_none_or(|(_, s)| seconds > s) {
            best = Some((key, seconds));
        }
    }
    let ((region, group), _) = best.ok_or(LeftOutReason::NoPriorTime)?;
    let shares = cells
        .into_iter()
        .map(|(tile, district, class, seconds)| CellShare {
            tile,
            district,
            class,
            share: seconds / kept,
        })
        .collect();
    Ok((shares, region, group))
}

/// A placement's weekly trip-kilometres, from its timed trip-dates.
fn weekly_trip_km(input: &PatternInput<'_>) -> f64 {
    let km = length_km(input.placed).unwrap_or(0.0);
    if input.window_weeks <= 0.0 {
        return 0.0;
    }
    #[expect(clippy::cast_precision_loss, reason = "trip-dates are far below 2^52")]
    let dates = input.times.hours.iter().map(|h| h.trip_dates).sum::<u64>() as f64;
    km * dates / input.window_weeks
}

/// A placement ready for the fit, or why it is left out (see the module documentation), with
/// whether its survey pattern is held out ([`held_out_patterns`]).
///
/// Its evidence and `pattern_km` are as if it were its survey pattern's only placement:
/// [`fit`] splits them between a survey pattern's placements.
///
/// # Errors
///
/// The reason the placement is left out.
pub fn prepare(
    input: &PatternInput<'_>,
    held_out: bool,
    options: &FitOptions,
) -> Result<Prepared, LeftOut> {
    let left_out = |reason| LeftOut {
        feed: input.feed,
        pattern: input.placed.pattern,
        shape_id: input.placed.shape_id.clone(),
        reason,
        weekly_trip_km: weekly_trip_km(input),
        held_out,
    };
    let times = input.times;
    if times.hours.is_empty() {
        return Err(left_out(LeftOutReason::NotTimed));
    }
    let km = length_km(input.placed).ok_or_else(|| left_out(LeftOutReason::NoLength))?;
    let (cells, region, group) = side_cells(input.placed).map_err(left_out)?;
    if times.fastest_seconds == 0 {
        return Err(left_out(LeftOutReason::ZeroTime));
    }
    if options.flat == FlatRule::NoWeight && times.varies == Some(false) {
        return Err(left_out(LeftOutReason::Flat));
    }
    let (dwell, _) = dwell_s(
        times.interior_stops,
        times.fastest_seconds,
        options.dwell_per_stop_s,
    );
    let light = times
        .light_seconds
        .map(|l| f64::from(l) - dwell)
        .filter(|&l| l > 0.0);
    #[expect(clippy::cast_precision_loss, reason = "trip-dates are far below 2^52")]
    let light_hours = if light.is_some() {
        times
            .light_hours
            .iter()
            .map(|&(hour, dates)| (sunday_hour(hour), dates as f64))
            .collect()
    } else {
        Vec::new()
    };
    let weekday_hours: BTreeSet<u8> = times
        .hours
        .iter()
        .filter(|h| h.hour < 5 * 24)
        .map(|h| h.hour % 24)
        .collect();
    let all_day = light.is_some() && weekday_hours.len() >= ALL_DAY_MIN_WEEKDAY_HOURS;
    let distinct: BTreeSet<u32> = times.hours.iter().map(|h| h.seconds).collect();
    #[expect(clippy::cast_precision_loss, reason = "at most 168 hours")]
    let (count, distinct) = (times.hours.len() as f64, distinct.len() as f64);
    let hours = times
        .hours
        .iter()
        .map(|h| {
            #[expect(clippy::cast_precision_loss, reason = "trip-dates are far below 2^52")]
            let trips_per_week = if input.window_weeks > 0.0 {
                h.trip_dates as f64 / input.window_weeks
            } else {
                0.0
            };
            let evidence = match options.evidence {
                EvidenceUnit::TripKm => km * trips_per_week,
                EvidenceUnit::PatternKm => km / count,
                EvidenceUnit::PatternTimes => km * distinct / count,
            };
            PreparedHour {
                hour: sunday_hour(h.hour),
                seconds: f64::from(h.seconds) - dwell,
                trips_per_week,
                evidence,
            }
        })
        .collect();
    Ok(Prepared {
        feed: input.feed,
        pattern: input.placed.pattern,
        shape_id: input.placed.shape_id.clone(),
        held_out,
        region,
        group,
        all_day,
        light,
        light_hours,
        hours,
        cells,
        km,
        pattern_km: km,
        weekly_trip_km: weekly_trip_km(input),
        varies: times.varies,
        dwell,
    })
}

/// Splits each survey pattern placed on several shapes between its placements (see "Evidence"
/// in the module documentation): its length once, spread evenly over the hours any of them runs,
/// and at an hour several run, split between them by their trips then (evenly, if none has any).
///
/// Sets each such placement's `pattern_km`, and its hours' evidence in the units counted by
/// pattern ([`EvidenceUnit::PatternKm`], [`EvidenceUnit::PatternTimes`]). Trip-kilometres need
/// no split: a survey pattern's placements share out its trips. A survey pattern on one shape
/// keeps what [`prepare`] gave it, which is the same.
fn split_survey_patterns(prepared: &mut [Prepared], unit: EvidenceUnit) {
    let mut groups: BTreeMap<SurveyPattern, Vec<usize>> = BTreeMap::new();
    for (i, p) in prepared.iter().enumerate() {
        groups.entry((p.feed, p.pattern)).or_default().push(i);
    }
    for group in groups.values().filter(|g| g.len() > 1) {
        let mut trips = [0.0f64; HOURS];
        let mut running = [0u32; HOURS];
        let mut times = BTreeSet::new();
        for &i in group {
            let p = &prepared[i];
            for h in &p.hours {
                let t = usize::from(h.hour);
                trips[t] += h.trips_per_week;
                running[t] += 1;
                // The scheduled time, dwell included: whole seconds.
                #[expect(clippy::cast_possible_truncation, reason = "whole seconds of a u32")]
                times.insert((h.seconds + p.dwell).round() as i64);
            }
        }
        #[expect(clippy::cast_precision_loss, reason = "at most 168 hours")]
        let hours = running.iter().filter(|&&n| n > 0).count() as f64;
        #[expect(clippy::cast_precision_loss, reason = "far below 2^52")]
        let distinct = (times.len() as f64).min(hours);
        for &i in group {
            let p = &mut prepared[i];
            let mut pattern_km = 0.0;
            for h in &mut p.hours {
                let t = usize::from(h.hour);
                let share = if trips[t] > 0.0 {
                    h.trips_per_week / trips[t]
                } else {
                    1.0 / f64::from(running[t])
                };
                let part = p.km / hours * share;
                pattern_km += part;
                match unit {
                    EvidenceUnit::TripKm => {}
                    EvidenceUnit::PatternKm => h.evidence = part,
                    EvidenceUnit::PatternTimes => h.evidence = part * distinct,
                }
            }
            p.pattern_km = pattern_km;
        }
    }
}

/// A curve and the depths that go with it, for a class group in the run or in a region.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GroupCurve {
    /// 168 hours from Sunday 00:00.
    pub curve: Vec<f64>,
    /// Whether it was fitted from the area's own patterns (else it is the run's).
    pub own: bool,
    /// Distinct survey patterns that belong here and give the fit observations, after patterns
    /// whose baseline failed are left out: what [`REGION_MIN_PATTERNS`] is counted in.
    pub patterns: usize,
    /// Distinct survey patterns running most of the day that give the curve observations: what
    /// [`CURVE_MIN_PATTERNS`] is counted in.
    pub curve_patterns: usize,
    /// The same two counted in placements (a survey pattern on one shape), before baselines:
    /// for the report.
    pub placements: usize,
    pub curve_placements: usize,
    /// Hours set to 0 for almost no service.
    pub zeroed_hours: Vec<u8>,
    /// The pooled depths of the patterns running most of the day (level fixed), which give the
    /// others their baselines.
    pub depths: [f64; PERIODS],
    /// Their evidence.
    pub evidence: f64,
}

impl GroupCurve {
    fn array(&self) -> [f64; HOURS] {
        core::array::from_fn(|t| self.curve.get(t).copied().unwrap_or(0.0))
    }
}

/// A pattern's hours as observations of its ratio to a baseline.
fn observations(p: &Prepared, baseline: f64) -> Vec<HourObs> {
    p.hours
        .iter()
        .filter(|h| h.evidence > 0.0)
        .map(|h| HourObs {
            hour: h.hour,
            ratio: h.seconds / baseline,
            km: h.evidence,
        })
        .collect()
}

/// Trips a week at each hour over some patterns.
fn service(patterns: &[&Prepared]) -> [f64; HOURS] {
    let mut out = [0.0; HOURS];
    for p in patterns {
        for h in &p.hours {
            out[usize::from(h.hour)] += h.trips_per_week;
        }
    }
    out
}

/// Sets a curve to 0 at hours with almost no service, then scales each period back to a worst
/// hour of 1, which is what a curve means (each hour compared with the worst of its period) and
/// where a depth is read.
///
/// Returns the hours set to 0, and each period's worst value between the two steps: 1 where no
/// worst hour was set to 0, and 0 for a period left with nothing above 0 (which stays at 0).
fn zero_quiet_hours(curve: &mut [f64; HOURS], service: &[f64; HOURS]) -> (Vec<u8>, [f64; PERIODS]) {
    #[expect(clippy::cast_precision_loss, reason = "168")]
    let mean = service.iter().sum::<f64>() / HOURS as f64;
    let mut zeroed = Vec::new();
    for (t, value) in curve.iter_mut().enumerate() {
        if service[t] < MIN_HOUR_SERVICE_SHARE * mean {
            *value = 0.0;
            zeroed.push(u8::try_from(t).unwrap_or(u8::MAX));
        }
    }
    let mut top = [0.0f64; PERIODS];
    for (t, &value) in curve.iter().enumerate() {
        let p = period_index(t);
        top[p] = top[p].max(value);
    }
    for (t, value) in curve.iter_mut().enumerate() {
        let m = top[period_index(t)];
        if m > 0.0 {
            *value = (*value / m).min(1.0);
        }
    }
    (zeroed, top)
}

/// The fit's rules: the level fixed, depths capped.
const RULES: FitRules = FitRules::new(Level::Fixed(FIT_LEVEL), FIT_MAX_DEPTH)
    .expect("FIT_LEVEL and FIT_MAX_DEPTH are values a file holds");

/// The pooled depths of some patterns' observations on a curve.
fn pooled_depths(obs: &[HourObs], curve: &[f64; HOURS]) -> [f64; PERIODS] {
    fit_unit_with(obs, curve, &Prior::FREE, 0.0, 0.0, RULES.level())
        .prior
        .clamped(TIME_FACTOR_RANGE.1, FIT_MAX_DEPTH)
        .depths
}

/// The patterns running most of the day among `patterns`, each with its observations of its
/// ratio to its own light time, and how many distinct survey patterns give observations.
fn curve_units<'a>(patterns: &[&'a Prepared]) -> (Vec<(&'a Prepared, Vec<HourObs>)>, usize) {
    let units: Vec<(&Prepared, Vec<HourObs>)> = patterns
        .iter()
        .copied()
        .filter(|p| p.all_day)
        .filter_map(|p| p.light.map(|light| (p, observations(p, light))))
        .collect();
    let distinct = units
        .iter()
        .filter(|(_, obs)| !obs.is_empty())
        .map(|(p, _)| (p.feed, p.pattern))
        .collect::<BTreeSet<SurveyPattern>>()
        .len();
    (units, distinct)
}

/// A group's curve fitted from the patterns running most of the day among `patterns`, shrunk
/// toward `parent` if given, or `None` with fewer than [`CURVE_MIN_PATTERNS`] distinct survey
/// patterns giving it observations.
///
/// Its `patterns` is left at 0: it is counted after baselines (see [`fit`]). `k_curve_hour_km`
/// is [`curve_of`]'s `k` toward the parent.
fn fit_group(
    patterns: &[&Prepared],
    parent: Option<&[f64; HOURS]>,
    k_curve_hour_km: f64,
) -> Option<GroupCurve> {
    let (units, curve_patterns) = curve_units(patterns);
    if curve_patterns < CURVE_MIN_PATTERNS {
        return None;
    }
    let curve_placements = units.len();
    let units: Vec<Vec<HourObs>> = units.into_iter().map(|(_, obs)| obs).collect();
    let refs: Vec<&[HourObs]> = units.iter().map(Vec::as_slice).collect();
    let profile = shape_fit(&refs);
    let mut curve = match parent {
        Some(parent) => curve_of(&profile, Some(parent), k_curve_hour_km),
        None => curve_of(&profile, None, 0.0),
    };
    // The pooled depths are fitted on the curve as it will be, quiet hours at 0.
    let (zeroed_hours, _) = zero_quiet_hours(&mut curve, &service(patterns));
    let pooled: Vec<HourObs> = units.into_iter().flatten().collect();
    Some(GroupCurve {
        curve: curve.to_vec(),
        own: true,
        patterns: 0,
        curve_patterns,
        placements: patterns.len(),
        curve_placements,
        zeroed_hours,
        depths: pooled_depths(&pooled, &curve),
        evidence: pooled.iter().map(|o| o.km).sum::<f64>() + 0.0,
    })
}

/// The run's curve for a region with too few patterns of its own running most of the day, with
/// the region's own quiet hours set to 0 too, and the run's pooled depths.
///
/// Where a period's worst hour is one of the region's quiet hours, the period is scaled back to
/// a worst hour of 1 and its depth down by as much, so that depth × curve stays the run's at
/// every hour the region keeps.
fn borrowed(global: &GroupCurve, patterns: &[&Prepared]) -> GroupCurve {
    let mut curve = global.array();
    let (mut zeroed_hours, top) = zero_quiet_hours(&mut curve, &service(patterns));
    zeroed_hours.extend(&global.zeroed_hours);
    zeroed_hours.sort_unstable();
    zeroed_hours.dedup();
    let (units, curve_patterns) = curve_units(patterns);
    GroupCurve {
        curve: curve.to_vec(),
        own: false,
        patterns: 0,
        curve_patterns,
        placements: patterns.len(),
        curve_placements: units.len(),
        zeroed_hours,
        depths: core::array::from_fn(|p| global.depths[p] * top[p]),
        evidence: 0.0,
    }
}

/// The mean of `value` at the hours a pattern's light time was taken from, weighted by their
/// trip-dates; `None` without a light time.
fn over_light_hours(p: &Prepared, value: impl Fn(usize) -> f64) -> Option<f64> {
    let (mut sum, mut weight) = (0.0, 0.0);
    for &(hour, dates) in &p.light_hours {
        sum += dates * value(usize::from(hour));
        weight += dates;
    }
    (p.light.is_some() && weight > 0.0).then(|| sum / weight)
}

/// A curve's mean over the hours a pattern's light time was taken from (weighted by their
/// trip-dates, as the light time was): how congested, by the curve, the hours were that its
/// light time came from. `None` without a light time.
#[must_use]
pub fn light_curve_mean(p: &Prepared, curve: &[f64]) -> Option<f64> {
    over_light_hours(p, |t| curve.get(t).copied().unwrap_or(0.0))
}

/// A pattern's baseline: from its own light time whenever it has one (divided by `1 + D × c̄`
/// over the hours it was taken from, or with [`BaselineRule::Light`] as it is), else the one
/// that fits its times to the curve and depths (see the module documentation).
///
/// Whether it runs most of the day doesn't matter here: that only decides which patterns a
/// curve is fitted from.
fn baseline(p: &Prepared, curve: &GroupCurve, rule: BaselineRule) -> Option<f64> {
    if let Some(light) = p.light {
        return Some(match rule {
            BaselineRule::Light => light,
            BaselineRule::LightOverCurve => {
                let c = curve.array();
                let congestion =
                    over_light_hours(p, |t| curve.depths[period_index(t)] * c[t]).unwrap_or(0.0);
                light / (1.0 + congestion)
            }
        });
    }
    let c = curve.array();
    let (mut num, mut den) = (0.0, 0.0);
    for h in &p.hours {
        let t = usize::from(h.hour);
        let m = 1.0 + curve.depths[period_index(t)] * c[t];
        num += h.evidence * h.seconds * m;
        den += h.evidence * m * m;
    }
    (den > 0.0).then(|| num / den)
}

/// A unit's evidence: its weight, and its weight times the curve squared per period (the nightly
/// job's "peak-equivalent" kilometres, what a depth rests on).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct UnitEvidence {
    pub evidence: f64,
    pub depth_evidence: [f64; PERIODS],
    /// Distinct survey patterns giving it observations (however many shapes each is placed on),
    /// as the minimums count them.
    pub patterns: usize,
}

/// What a fit made.
#[derive(Clone, Debug)]
pub struct FitOutput {
    pub options: FitOptions,
    /// The file's curves (every region with observations has one, so the hierarchy can fit it).
    pub curves: Curves,
    pub fits: Fits,
    /// The run's curve per group, and each region's.
    pub group_curves: BTreeMap<ClassGroup, GroupCurve>,
    pub region_curves: BTreeMap<(CurveRegion, ClassGroup), GroupCurve>,
    /// The regions and groups the file covers: [`REGION_MIN_PATTERNS`] distinct survey patterns
    /// giving the fit observations, or more.
    pub covered: BTreeMap<(CurveRegion, ClassGroup), [f64; HOURS]>,
    /// Evidence behind each unit's values, by area level.
    pub region_evidence: BTreeMap<(CurveRegion, RoadClass), UnitEvidence>,
    pub tile_evidence: BTreeMap<(TileId, RoadClass), UnitEvidence>,
    pub district_evidence: BTreeMap<((TileId, DistrictIndex), RoadClass), UnitEvidence>,
    /// The patterns fitted, with their baselines.
    pub used: Vec<(Prepared, f64)>,
    /// The patterns held out that would otherwise have been fitted.
    pub held_out: Vec<Prepared>,
    pub left_out: Vec<LeftOut>,
}

/// A district and class.
type DistrictClass = ((TileId, DistrictIndex), RoadClass);

/// The observations of every level, and the survey patterns giving each district and class
/// observations.
struct UnitsBuilder {
    units: Units,
    patterns: BTreeMap<DistrictClass, BTreeSet<SurveyPattern>>,
}

impl UnitsBuilder {
    /// Adds a pattern's observations to the units of every level, with their evidence, returning
    /// whether there were any.
    fn add(&mut self, p: &Prepared, baseline: f64) -> bool {
        let mut any = false;
        for cell in &p.cells {
            let region = cell.tile.curve_region();
            let mut observed = false;
            for h in &p.hours {
                let km = h.evidence * cell.share;
                if km <= 0.0 {
                    continue;
                }
                observed = true;
                let o = HourObs {
                    hour: h.hour,
                    ratio: h.seconds / baseline,
                    km,
                };
                let units = &mut self.units;
                units.global.entry(cell.class).or_default().push(o);
                units
                    .regions
                    .entry((region, cell.class))
                    .or_default()
                    .push(o);
                units
                    .tiles
                    .entry((cell.tile, cell.class))
                    .or_default()
                    .push(o);
                units
                    .districts
                    .entry(((cell.tile, cell.district), cell.class))
                    .or_default()
                    .push(o);
            }
            if observed {
                any = true;
                self.patterns
                    .entry(((cell.tile, cell.district), cell.class))
                    .or_default()
                    .insert((p.feed, p.pattern));
            }
        }
        any
    }
}

/// A unit's evidence on its curve.
fn evidence_of(obs: &[HourObs], curve: Option<&[f64; HOURS]>, patterns: usize) -> UnitEvidence {
    let mut e = UnitEvidence {
        patterns,
        ..UnitEvidence::default()
    };
    for o in obs {
        e.evidence += o.km;
        if let Some(c) = curve {
            let t = usize::from(o.hour);
            e.depth_evidence[period_index(t)] += o.km * c[t] * c[t];
        }
    }
    e
}

/// Fits the priors from every placement (see the module documentation).
#[must_use]
#[expect(clippy::too_many_lines, reason = "the passes in order, each short")]
pub fn fit(inputs: &[PatternInput<'_>], options: &FitOptions) -> FitOutput {
    let held = held_out_patterns(inputs);
    let mut left_out = Vec::new();
    let mut prepared = Vec::new();
    for input in inputs {
        let held_out = held.contains(&(input.feed, input.placed.pattern));
        match prepare(input, held_out, options) {
            Ok(p) => prepared.push(p),
            Err(l) => left_out.push(l),
        }
    }
    split_survey_patterns(&mut prepared, options.evidence);
    let fitted: Vec<&Prepared> = prepared.iter().filter(|p| !p.held_out).collect();

    // Pass 1: curves.
    let mut by_group: BTreeMap<ClassGroup, Vec<&Prepared>> = BTreeMap::new();
    let mut by_region: BTreeMap<(CurveRegion, ClassGroup), Vec<&Prepared>> = BTreeMap::new();
    for &p in &fitted {
        by_group.entry(p.group).or_default().push(p);
        by_region.entry((p.region, p.group)).or_default().push(p);
    }
    let mut group_curves: BTreeMap<ClassGroup, GroupCurve> = by_group
        .iter()
        .filter_map(|(&group, patterns)| {
            Some((group, fit_group(patterns, None, options.k_curve_hour_km)?))
        })
        .collect();
    let mut region_curves: BTreeMap<(CurveRegion, ClassGroup), GroupCurve> = by_region
        .iter()
        .filter_map(|(&(region, group), patterns)| {
            let global = group_curves.get(&group)?;
            let curve = fit_group(patterns, Some(&global.array()), options.k_curve_hour_km)
                .unwrap_or_else(|| borrowed(global, patterns));
            Some(((region, group), curve))
        })
        .collect();

    // Baselines, and pass 2's observations.
    let mut builder = UnitsBuilder {
        units: Units::default(),
        patterns: BTreeMap::new(),
    };
    let mut used = Vec::new();
    let mut held_out = Vec::new();
    // The distinct survey patterns giving the fit observations, by the region and group they
    // belong to: what the region minimum counts.
    let mut contributing: BTreeMap<(CurveRegion, ClassGroup), BTreeSet<SurveyPattern>> =
        BTreeMap::new();
    for p in prepared {
        let fitted_baseline = match region_curves.get(&(p.region, p.group)) {
            None => Err(LeftOutReason::NoCurve),
            Some(curve) => match baseline(&p, curve, options.baseline) {
                None => Err(LeftOutReason::NoEvidence),
                Some(b) if !(b.is_finite() && b > 0.0) => Err(LeftOutReason::ZeroTime),
                Some(b) => Ok(b),
            },
        };
        // A pattern is used only if it gives the fit observations.
        let fitted_baseline = match fitted_baseline {
            Ok(b) if !p.held_out => {
                if builder.add(&p, b) {
                    Ok(b)
                } else {
                    Err(LeftOutReason::NoEvidence)
                }
            }
            other => other,
        };
        match fitted_baseline {
            Ok(_) if p.held_out => held_out.push(p),
            Ok(b) => {
                contributing
                    .entry((p.region, p.group))
                    .or_default()
                    .insert((p.feed, p.pattern));
                used.push((p, b));
            }
            Err(reason) => left_out.push(LeftOut {
                feed: p.feed,
                pattern: p.pattern,
                shape_id: p.shape_id,
                reason,
                weekly_trip_km: p.weekly_trip_km,
                held_out: p.held_out,
            }),
        }
    }
    let UnitsBuilder {
        units,
        patterns: unit_patterns,
    } = builder;
    for (key, curve) in &mut region_curves {
        curve.patterns = contributing.get(key).map_or(0, BTreeSet::len);
    }
    for (&group, curve) in &mut group_curves {
        curve.patterns = contributing
            .iter()
            .filter(|((_, g), _)| *g == group)
            .flat_map(|(_, set)| set.iter())
            .collect::<BTreeSet<_>>()
            .len();
    }

    // The file's curves: each region's own or borrowed, and the run's for a region that only
    // holds cells of patterns belonging elsewhere.
    let mut curves = Curves {
        global: group_curves.iter().map(|(&g, c)| (g, c.array())).collect(),
        regions: region_curves.iter().map(|(&k, c)| (k, c.array())).collect(),
    };
    for &(region, class) in units.regions.keys() {
        if let Some(global) = curves.global.get(&class.group()).copied() {
            curves
                .regions
                .entry((region, class.group()))
                .or_insert(global);
        }
    }
    let fits = fit_all_with(
        RULES,
        &units,
        &curves,
        &Seed::default(),
        &KEstimate::fixed(K_TILE_FALLBACK_KM, K_DISTRICT_FALLBACK_KM),
    );
    let covered = region_curves
        .iter()
        .filter(|(_, c)| c.patterns as u64 >= REGION_MIN_PATTERNS)
        .map(|(&k, c)| (k, c.array()))
        .collect();

    // Evidence behind each unit.
    let count = |tile: Option<TileId>, district: Option<(TileId, DistrictIndex)>, class| {
        unit_patterns
            .iter()
            .filter(|(((t, d), c), _)| {
                *c == class
                    && tile.is_none_or(|x| x == *t)
                    && district.is_none_or(|x| x == (*t, *d))
            })
            .flat_map(|(_, set)| set.iter())
            .collect::<BTreeSet<_>>()
            .len()
    };
    let curve_of_region =
        |region: CurveRegion, class: RoadClass| curves.regions.get(&(region, class.group()));
    let tile_evidence = units
        .tiles
        .iter()
        .map(|(&(tile, class), obs)| {
            let e = evidence_of(
                obs,
                curve_of_region(tile.curve_region(), class),
                count(Some(tile), None, class),
            );
            ((tile, class), e)
        })
        .collect();
    let district_evidence = units
        .districts
        .iter()
        .map(|(&((tile, district), class), obs)| {
            let e = evidence_of(
                obs,
                curve_of_region(tile.curve_region(), class),
                count(None, Some((tile, district)), class),
            );
            (((tile, district), class), e)
        })
        .collect();
    let region_evidence = units
        .regions
        .iter()
        .map(|(&(region, class), obs)| {
            let patterns = unit_patterns
                .iter()
                .filter(|(((t, _), c), _)| *c == class && t.curve_region() == region)
                .flat_map(|(_, set)| set.iter())
                .collect::<BTreeSet<_>>()
                .len();
            let e = evidence_of(obs, curve_of_region(region, class), patterns);
            ((region, class), e)
        })
        .collect();
    left_out
        .sort_by(|a, b| (a.feed, a.pattern, &a.shape_id).cmp(&(b.feed, b.pattern, &b.shape_id)));
    FitOutput {
        options: *options,
        curves,
        fits,
        group_curves,
        region_curves,
        covered,
        region_evidence,
        tile_evidence,
        district_evidence,
        used,
        held_out,
        left_out,
    }
}

/// How well a ratio predictor gives a pattern's week shape: its seconds at each hour against
/// `scale × Σ share × predict(cell, hour)`, the scale fitted to the pattern itself (least
/// squares), so only the shape is tested. Weighted by trip-kilometres a week at each hour,
/// whatever the fit's evidence unit, so that fits are scored alike.
pub fn week_shape_error(p: &Prepared, predict: impl Fn(&CellShare, u8) -> f64) -> ErrorSum {
    let predicted: Vec<f64> = p
        .hours
        .iter()
        .map(|h| p.cells.iter().map(|c| c.share * predict(c, h.hour)).sum())
        .collect();
    let (mut num, mut den) = (0.0, 0.0);
    for (h, r) in p.hours.iter().zip(&predicted) {
        let w = h.trips_per_week * p.km;
        num += w * h.seconds * r;
        den += w * r * r;
    }
    let mut sum = ErrorSum::default();
    if den <= 0.0 {
        return sum;
    }
    let scale = num / den;
    for (h, r) in p.hours.iter().zip(&predicted) {
        sum.add(scale * r, h.seconds, h.trips_per_week * p.km);
    }
    sum
}

#[cfg(test)]
mod tests;
