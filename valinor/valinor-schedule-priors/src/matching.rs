//! Stage 2 for one feed: match its bus shapes to roads, and place its patterns on them
//! ("Stage 2: match shapes to roads" in the design).
//!
//! [`match_feed`] reads a feed with its shapes, surveys it exactly as stage 1 does
//! ([`analyse_with`]), and keeps the trips of the agencies that pass. Then:
//!
//! 1. **Evidence per pattern and shape.** A pattern (the survey's: one merged stretch of one
//!    agency's stop sequence) can be run by trips on different shapes, which may take different
//!    roads. So the unit placed is a pattern on one shape, weighted by its trips: how many run
//!    it, how many times a week, and their trip-kilometres. Trips without a shape are counted
//!    and left out (`no_shape`).
//! 2. **Matching.** Each shape the evidence uses is matched once, with bus costing
//!    ([`valinor_shape_match`]), on many threads; the match's quality is kept per shape, and its
//!    breaks are where the matched path splits into pieces. A shape with more points than
//!    [`MAX_SHAPE_POINTS`] is not matched, and its evidence is left out
//!    (`shape_too_many_points`).
//! 3. **Placing.** A pattern on a shape is placed by its first trip in feed order: the trip's
//!    stops are placed along the shape ([`place_stops`]), and the stretch runs between its two
//!    timepoints' places. Trips of one pattern and shape share its stops, so their places differ
//!    only where their `shape_dist_traveled` does.
//! 4. **Dividing.** The placed stretch is divided among the matched edges ([`apportion`]):
//!    its default travel time and metres by district, tile, and road class, with the edges that
//!    take no priors apart; or it is left out, with why, if its part of the shape didn't match
//!    cleanly. The rest of the shape still counts.
//!
//! The motorway rule of stage 4 (a stretch is left out unless 90% of its default time is on one
//! side) is not applied here, and no motorway split is stored: stage 4 derives it from each
//! placed stretch's cells, which carry their road class
//! ([`crate::apportion::Split::motorway_and_other_seconds`] is the rule). A split stored here
//! would follow another crate's class grouping silently, and a change there would reach stored
//! results only if someone remembered to raise [`crate::constants::MATCH_VERSION`].

use core::num::NonZeroUsize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use enumset::EnumSet;
use serde::{Deserialize, Serialize};
use valhalla_graphtile::graph_tile::handles::GraphTileHandle;
use valhalla_graphtile::graph_tile::{GraphTile, GraphTileView};
use valhalla_graphtile::tile_provider::{
    CachingTileProvider, GraphTileProvider, GraphTileProviderError, GraphTileProviderErrorKind,
};
use valhalla_graphtile::{Access, GraphId, RoadUse};
use valinor_gtfs::GtfsSource;
use valinor_meili::{MapMatcher, Workspace};
use valinor_shape_match::polyline::{Polyline, distance_m};
use valinor_shape_match::shape_match::{MatchSettings, ShapeMatch, match_shape};
use valinor_sif::SpeedProfile;
use valinor_sif::speed_profile::{Row, class_name};
use valinor_trace_report::{Cell, CellSize, DistrictIndex, TileId};

use crate::apportion::{EdgeFacts, EdgeOnShape, NoPriors, PointOnShape, Split, apportion};
use crate::constants::{
    MAX_SHAPE_POINTS, PLACED_LENGTH_RANGE, STOP_MAX_OFFSET_M, SUMMARY_WORST, TILE_CACHE_TILES,
};
use crate::error::FeedError;
use crate::feed::{FeedData, ShapeRef, ShapeTable, StopTime, read_feed_with_shapes};
use crate::placement::{PlacedStops, StopMethod, StopToPlace, place_stops};
use crate::run::in_parallel;
use crate::survey::{Analysis, SurveyOptions, analyse_with};

/// What stage 2 needs besides the feed, the matcher, and the tiles.
#[derive(Clone, Copy, Debug)]
pub struct MatchOptions {
    pub survey: SurveyOptions,
    pub settings: MatchSettings,
    /// How many shapes to match at once.
    pub threads: usize,
}

/// How a shape's match went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShapeStatus {
    /// Matched, and the whole-shape tests found nothing wrong.
    Clean,
    /// Matched, with problems somewhere (`problems`); its clean stretches still count.
    Flagged,
    /// Not matched at all (`error`).
    Failed,
}

/// One shape the evidence uses: how it matched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShapeRecord {
    pub shape_id: String,
    /// Passing agencies' trips on it (with stretches), and how many times a week they run.
    pub trips: u64,
    pub weekly_runs: f64,
    pub status: ShapeStatus,
    /// The whole-shape tests that failed (`discontinuous`, `length`, `unmatched`, `offset`).
    pub problems: Vec<String>,
    /// Why it failed, for a failed shape.
    pub error: Option<String>,
    /// The kind of failure, for a failed shape: `too_many_points`, `match` (no match, bad tile
    /// data, or no points), `tile_read` (a tile's storage couldn't be read), or `internal_error`
    /// (a panic).
    pub error_kind: Option<String>,
    pub points: u64,
    pub matched: u64,
    pub interpolated: u64,
    pub unmatched: u64,
    pub discontinuities: u64,
    pub shape_length_m: f64,
    pub path_length_m: f64,
    pub offset_p50_m: f64,
    pub offset_p95_m: f64,
    pub offset_max_m: f64,
}

/// A placed stretch's default time and metres in one district and road class.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellRecord {
    /// The 0.25° tile (Valhalla's level 2 tile ID) and its district (0–15).
    pub tile: u32,
    pub district: u8,
    pub class: String,
    pub seconds: f64,
    pub metres: f64,
}

/// A placed stretch's default time and metres on edges that take no priors.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoPriorsRecord {
    /// Why: the edge's `use` (`ramp`, `turn_channel`, `ferry`, ...), `own_speeds`, ...
    pub reason: String,
    pub class: String,
    pub seconds: f64,
    pub metres: f64,
}

/// A pattern placed on one of its shapes: what stages 3 and 4 need.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacedPattern {
    /// The survey's pattern number in the feed (patterns are numbered in the order first seen,
    /// so the same feed gives the same numbers), and what it is.
    pub pattern: u32,
    pub agency_id: String,
    pub from_stop_id: String,
    pub to_stop_id: String,
    pub interior_stops: u32,
    pub shape_id: String,
    /// The pattern's trips on this shape, their weekly runs, and their weekly trip-kilometres
    /// (by the survey's length).
    pub trips: u64,
    pub weekly_runs: f64,
    pub weekly_km: f64,
    /// How its first trip's stops were placed, where its two timepoints sit along the shape,
    /// and how far each is from its place.
    pub stop_method: StopMethod,
    pub from_m: f64,
    pub to_m: f64,
    pub from_offset_m: Option<f64>,
    pub to_offset_m: Option<f64>,
    /// The stretch's length in the survey, and the pattern's light-traffic time there
    /// (scheduled seconds, before any dwell is taken out).
    pub survey_metres: Option<f64>,
    pub light_seconds: Option<u32>,
    /// Its length on the matched path, and its default travel time over every edge.
    pub matched_metres: f64,
    pub default_seconds: f64,
    /// Its default time on edges taking no priors (the sum of `no_priors`).
    pub no_priors_seconds: f64,
    /// Its default time and metres by district and class, on edges taking priors.
    pub cells: Vec<CellRecord>,
    /// The same on edges taking none, by reason and class.
    pub no_priors: Vec<NoPriorsRecord>,
}

/// A pattern on one shape (or on none) that was left out, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeftOutPattern {
    pub pattern: u32,
    pub agency_id: String,
    pub from_stop_id: String,
    pub to_stop_id: String,
    /// `None` for trips without a shape.
    pub shape_id: Option<String>,
    pub trips: u64,
    pub weekly_runs: f64,
    pub weekly_km: f64,
    pub survey_metres: Option<f64>,
    /// `no_shape`, `shape_too_many_points`, `shape_failed`, `stop_unplaced`, `stop_off_shape`,
    /// `stops_coincide`, `placed_length`, or a reason the stretch didn't match cleanly
    /// ([`crate::apportion::Unclean::name`]).
    pub reason: String,
    /// The number behind the reason, if there is one (metres, a share, or a ratio).
    pub detail: Option<f64>,
    pub stop_method: Option<StopMethod>,
    pub from_m: Option<f64>,
    pub to_m: Option<f64>,
}

/// Exact quantiles of a set of values: `(q, value)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Distribution {
    pub count: u64,
    pub quantiles: Vec<(f64, f64)>,
}

/// The quantiles every [`Distribution`] reports.
const DISTRIBUTION_QUANTILES: [f64; 7] = [0.05, 0.10, 0.25, 0.50, 0.75, 0.90, 0.95];

impl Distribution {
    fn of(mut values: Vec<f64>) -> Self {
        values.retain(|v| v.is_finite());
        values.sort_by(f64::total_cmp);
        let count = values.len() as u64;
        let quantiles = if values.is_empty() {
            Vec::new()
        } else {
            DISTRIBUTION_QUANTILES
                .iter()
                .map(|&q| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss,
                        reason = "an index into the values"
                    )]
                    let index = ((values.len() - 1) as f64 * q).round() as usize;
                    (q, values[index.min(values.len() - 1)])
                })
                .collect()
        };
        Self { count, quantiles }
    }
}

/// How one stop-placement method was used.
///
/// Counted over the patterns on shapes whose two end stops the method placed, whether or not the
/// stretch was then placed: a stretch left out after its stops were placed (`stop_off_shape`,
/// `stops_coincide`, `placed_length`, or a match that wasn't clean) still says how the method
/// did, and its end stops' offsets are where a bad placement shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MethodUse {
    /// Patterns on shapes whose end stops were placed this way, and their trips.
    pub pattern_shapes: u64,
    pub trips: u64,
    /// Of those patterns on shapes, the ones then placed.
    pub pattern_shapes_placed: u64,
    /// Metres from each of their end stops to its place on the shape.
    pub stop_offsets_m: Distribution,
}

/// A placed stretch named in a summary for an extreme ratio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Extreme {
    pub ratio: f64,
    pub pattern: u32,
    pub agency_id: String,
    pub from_stop_id: String,
    pub to_stop_id: String,
    pub shape_id: String,
    pub trips: u64,
    pub light_seconds: Option<u32>,
    pub default_seconds: f64,
    pub survey_metres: Option<f64>,
    pub matched_metres: f64,
    pub stop_method: StopMethod,
    pub from_offset_m: Option<f64>,
    pub to_offset_m: Option<f64>,
    /// The share of its default time on edges taking no priors.
    pub no_priors_share: f64,
}

/// What stage 2 found in one feed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MatchSummary {
    /// Agencies with bus trips, and those passing the survey.
    pub agencies: u64,
    pub agencies_passing: u64,
    /// Passing agencies' trips with stretches, and those without a usable shape.
    pub trips: u64,
    pub trips_without_shape: u64,
    /// Shapes matched (those the passing agencies' trips use), by how it went.
    pub shapes: u64,
    pub shapes_clean: u64,
    pub shapes_flagged: u64,
    pub shapes_failed: u64,
    /// Flagged shapes by problem (a shape can have several).
    pub shape_problems: BTreeMap<String, u64>,
    /// Patterns on shapes (and on no shape, one per pattern), placed and left out by reason.
    pub pattern_shapes: u64,
    pub pattern_shapes_placed: u64,
    pub pattern_shapes_left_out: BTreeMap<String, u64>,
    /// Patterns (of passing agencies), placed on at least one shape, and those left out by the
    /// reason of their shape with the most trips.
    pub patterns: u64,
    pub patterns_placed: u64,
    pub patterns_left_out: BTreeMap<String, u64>,
    /// Weekly trip-kilometres of passing agencies' patterns (by the survey's lengths), on trips
    /// with a shape, placed, and left out by reason.
    pub weekly_km: f64,
    pub weekly_km_with_shape: f64,
    pub weekly_km_placed: f64,
    pub weekly_km_left_out: BTreeMap<String, f64>,
    /// How stops were placed, by method (see [`MethodUse`] for what is counted).
    pub stop_methods: BTreeMap<String, MethodUse>,
    /// Placed default time, weighted by weekly runs, in hours a week: by road class on edges
    /// taking priors (`motorway`, ...), and by reason on edges taking none (`no_priors:ramp`).
    pub default_hours: BTreeMap<String, f64>,
    /// Districts and tiles with placed default time.
    pub districts: u64,
    pub tiles: u64,
    /// Placed stretches' scheduled light-traffic time over their default time, and their
    /// matched length over their survey length.
    pub light_over_default: Distribution,
    pub matched_over_survey: Distribution,
    /// The placed stretches with the lowest and highest of each ratio.
    pub lowest_light_over_default: Vec<Extreme>,
    pub highest_light_over_default: Vec<Extreme>,
    pub lowest_matched_over_survey: Vec<Extreme>,
    pub highest_matched_over_survey: Vec<Extreme>,
    /// `shapes.txt` rows of bus shapes left out (no position or sequence), and repeated points.
    pub bad_shape_points: u64,
    pub duplicate_shape_points: u64,
}

/// Stage 2's result for one feed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FeedMatch {
    pub summary: MatchSummary,
    /// The shapes matched, in the order the feed first names them in `trips.txt`.
    pub shapes: Vec<ShapeRecord>,
    /// Placed patterns, by pattern and shape.
    pub placed: Vec<PlacedPattern>,
    /// Patterns on shapes left out, by pattern and shape (no shape first).
    pub left_out: Vec<LeftOutPattern>,
}

impl FeedMatch {
    /// Whether matching the same feed, tiles, and settings again would give the same result:
    /// false if a shape failed in a way that may not happen again (its `error_kind` is
    /// `tile_read` or `internal_error`), so a stored result holding one is matched again rather
    /// than kept.
    pub fn settled(&self) -> bool {
        self.shapes.iter().all(|shape| {
            shape
                .error_kind
                .as_deref()
                .is_none_or(|kind| !ShapeFailure::may_not_recur(kind))
        })
    }
}

/// Reads a feed with its shapes and runs stage 2 on it.
///
/// # Errors
///
/// If the feed can't be read ([`read_feed_with_shapes`]). A feed that reads but has nothing to
/// place is a result with nothing placed, not an error.
pub fn match_feed<P: GraphTileProvider<TileHandle: GraphTileHandle + Send> + Sync>(
    source: &mut dyn GtfsSource,
    options: &MatchOptions,
    matcher: &MapMatcher,
    tiles: &P,
) -> Result<FeedMatch, FeedError> {
    let (feed, shapes) = read_feed_with_shapes(source)?;
    Ok(match_read_feed(&feed, &shapes, options, matcher, tiles))
}

/// A trip the survey visited: what placing its stretches needs.
struct TripRecord {
    agency: u32,
    shape: Option<u32>,
    first_stop_time: usize,
    stop_count: usize,
    weekly_runs: f64,
    /// Its stretches, in [`Collected::stretches`].
    stretches: core::ops::Range<usize>,
}

/// A merged stretch of a visited trip.
struct StretchRef {
    pattern: u32,
    from: usize,
    to: usize,
    /// The survey's length, or NaN.
    metres: f64,
}

/// Every visited trip and its stretches.
#[derive(Default)]
struct Collected {
    trips: Vec<TripRecord>,
    stretches: Vec<StretchRef>,
}

/// One pattern on one shape (or none): its trips, and the trip and stretch it is placed by.
struct Evidence {
    trips: u64,
    weekly_runs: f64,
    weekly_km: f64,
    /// The first trip in feed order: indices into [`Collected::trips`] and
    /// [`Collected::stretches`].
    first_trip: usize,
    first_stretch: usize,
}

/// A shape's match, as stretches are divided along it.
struct MatchedShape {
    line: Polyline,
    shape_match: ShapeMatch,
    edges: Vec<EdgeOnShape>,
    points: Vec<PointOnShape>,
}

/// A pattern on a shape whose two end stops were placed: how, and what came of it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MethodRecord {
    method: StopMethod,
    trips: u64,
    /// The end stops' metres from their places.
    offsets: [Option<f64>; 2],
    /// Whether the stretch was then placed.
    placed: bool,
}

/// What came of one shape and its evidence.
struct ShapeOutcome {
    record: ShapeRecord,
    placed: Vec<PlacedPattern>,
    left_out: Vec<LeftOutPattern>,
    /// For each pattern on the shape whose end stops were placed.
    methods: Vec<MethodRecord>,
}

/// Why a shape wasn't matched.
#[derive(Clone, Debug, PartialEq)]
enum ShapeFailure {
    /// More points (in the feed, or after densifying) than [`MAX_SHAPE_POINTS`].
    TooManyPoints(usize),
    /// The matcher found no match, a tile's data is bad, or the shape's points are missing.
    Failed(String),
    /// A tile's storage couldn't be read, or the tile provider broke (a poisoned lock).
    TileRead(String),
    /// Matching or placing the shape panicked.
    Panic(String),
}

impl ShapeFailure {
    /// A failure with `message`, caused by `error`: [`Self::TileRead`] if anywhere among its
    /// causes a tile's storage couldn't be read or the tile provider broke, else
    /// [`Self::Failed`].
    fn caused_by(message: String, error: &(dyn std::error::Error + 'static)) -> Self {
        let mut cause = Some(error);
        while let Some(error) = cause {
            if error
                .downcast_ref::<GraphTileProviderError>()
                .is_some_and(|tile| {
                    matches!(
                        tile.kind(),
                        GraphTileProviderErrorKind::Io | GraphTileProviderErrorKind::Internal
                    )
                })
            {
                return Self::TileRead(message);
            }
            cause = error.source();
        }
        Self::Failed(message)
    }

    /// The reason its evidence is left out for.
    const fn reason(&self) -> &'static str {
        match self {
            Self::TooManyPoints(_) => "shape_too_many_points",
            Self::Failed(_) | Self::TileRead(_) | Self::Panic(_) => "shape_failed",
        }
    }

    /// A short, stable name for the kind of failure ([`ShapeRecord::error_kind`]).
    const fn kind(&self) -> &'static str {
        match self {
            Self::TooManyPoints(_) => "too_many_points",
            Self::Failed(_) => "match",
            Self::TileRead(_) => "tile_read",
            Self::Panic(_) => "internal_error",
        }
    }

    /// Whether a failure of this [`kind`](Self::kind) may not happen again to the same shape
    /// and tiles: a read error may be the disk's or a network mount's, and a panic is a bug
    /// that may be fixed without a new match version.
    fn may_not_recur(kind: &str) -> bool {
        matches!(kind, "tile_read" | "internal_error")
    }

    fn message(&self) -> String {
        match self {
            Self::TooManyPoints(points) => {
                format!("{points} points, more than the {MAX_SHAPE_POINTS} matched")
            }
            Self::Failed(message) | Self::TileRead(message) => message.clone(),
            Self::Panic(message) => format!("internal error: {message}"),
        }
    }
}

/// A borrowed provider, so each matching thread can keep its own cache in front of one shared
/// set of tiles.
struct SharedTiles<'a, P>(&'a P);

impl<P: GraphTileProvider> GraphTileProvider for SharedTiles<'_, P> {
    type TileHandle = P::TileHandle;

    #[inline]
    fn with_tile_containing<F, T>(
        &self,
        graph_id: GraphId,
        process: F,
    ) -> Result<T, GraphTileProviderError>
    where
        F: FnOnce(&GraphTileView) -> T,
    {
        self.0.with_tile_containing(graph_id, process)
    }

    #[inline]
    fn get_handle_for_tile_containing(
        &self,
        graph_id: GraphId,
    ) -> Result<Self::TileHandle, GraphTileProviderError> {
        self.0.get_handle_for_tile_containing(graph_id)
    }

    #[inline]
    fn contains_tile(&self, graph_id: GraphId) -> Result<bool, GraphTileProviderError> {
        self.0.contains_tile(graph_id)
    }
}

/// What one matching thread keeps between shapes: its search workspace and its own cache of
/// parsed tiles. A cache shared by every thread spends most of the run waiting on its lock.
struct Worker<'a, P: GraphTileProvider<TileHandle: GraphTileHandle>> {
    workspace: Workspace,
    tiles: CachingTileProvider<SharedTiles<'a, P>>,
}

impl<'a, P: GraphTileProvider<TileHandle: GraphTileHandle>> Worker<'a, P> {
    fn new(tiles: &'a P) -> Self {
        let capacity = NonZeroUsize::new(TILE_CACHE_TILES).unwrap_or(NonZeroUsize::MIN);
        Self {
            workspace: Workspace::new(),
            tiles: CachingTileProvider::new(SharedTiles(tiles), capacity),
        }
    }
}

/// Everything the shapes' work reads.
struct Context<'a> {
    feed: &'a FeedData,
    shapes: &'a ShapeTable,
    analysis: &'a Analysis,
    collected: &'a Collected,
    evidence: &'a BTreeMap<(u32, Option<u32>), Evidence>,
    options: &'a MatchOptions,
}

/// The evidence for each (pattern, shape), and each shape's trips and weekly runs.
type Weighed = (
    BTreeMap<(u32, Option<u32>), Evidence>,
    BTreeMap<u32, (u64, f64)>,
);

/// Surveys a feed, keeping every visited trip and its merged stretches.
fn collect_trips(
    feed: &FeedData,
    shapes: &ShapeTable,
    options: &MatchOptions,
) -> (Analysis, Collected) {
    let mut collected = Collected::default();
    let analysis = analyse_with(feed, options.survey, |visit| {
        let Some(trip) = feed.trips.get(visit.trip as usize) else {
            return;
        };
        let shape = match trip.shape {
            ShapeRef::Named(shape)
                if shapes
                    .shapes
                    .get(shape as usize)
                    .is_some_and(Option::is_some) =>
            {
                Some(shape)
            }
            _ => None,
        };
        let start = collected.stretches.len();
        collected
            .stretches
            .extend(visit.merged.iter().map(|&(stretch, pattern)| StretchRef {
                pattern,
                from: stretch.from,
                to: stretch.to,
                metres: stretch.metres,
            }));
        collected.trips.push(TripRecord {
            agency: trip.agency,
            shape,
            first_stop_time: visit.first_stop_time,
            stop_count: visit.stops.len(),
            weekly_runs: visit.weekly_runs,
            stretches: start..collected.stretches.len(),
        });
    });
    (analysis, collected)
}

/// Weighs the passing agencies' trips into evidence for each (pattern, shape), counting them
/// in the summary. A trip without stretches (every merged run of it too slow) is evidence of
/// nothing, and is not counted.
fn weigh_evidence(
    collected: &Collected,
    passes: impl Fn(u32) -> bool,
    summary: &mut MatchSummary,
) -> Weighed {
    let mut evidence: BTreeMap<(u32, Option<u32>), Evidence> = BTreeMap::new();
    let mut shape_trips: BTreeMap<u32, (u64, f64)> = BTreeMap::new();
    for (index, record) in collected.trips.iter().enumerate() {
        if !passes(record.agency) || record.stretches.is_empty() {
            continue;
        }
        summary.trips += 1;
        match record.shape {
            Some(shape) => {
                let entry = shape_trips.entry(shape).or_default();
                entry.0 += 1;
                entry.1 += record.weekly_runs;
            }
            None => summary.trips_without_shape += 1,
        }
        for stretch_index in record.stretches.clone() {
            let stretch = &collected.stretches[stretch_index];
            let km = if stretch.metres.is_finite() {
                stretch.metres / 1_000.0 * record.weekly_runs
            } else {
                0.0
            };
            summary.weekly_km += km;
            if record.shape.is_some() {
                summary.weekly_km_with_shape += km;
            }
            let entry = evidence
                .entry((stretch.pattern, record.shape))
                .or_insert(Evidence {
                    trips: 0,
                    weekly_runs: 0.0,
                    weekly_km: 0.0,
                    first_trip: index,
                    first_stretch: stretch_index,
                });
            entry.trips += 1;
            entry.weekly_runs += record.weekly_runs;
            entry.weekly_km += km;
        }
    }
    (evidence, shape_trips)
}

/// Matches every shape with evidence, on `threads` threads, each with its own workspace and
/// tile cache. A shape that panics fails alone.
fn match_shapes<P: GraphTileProvider<TileHandle: GraphTileHandle + Send> + Sync>(
    context: &Context<'_>,
    shape_trips: &BTreeMap<u32, (u64, f64)>,
    matcher: &MapMatcher,
    tiles: &P,
) -> Vec<Option<ShapeOutcome>> {
    let mut by_shape: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &(pattern, shape) in context.evidence.keys() {
        if let Some(shape) = shape {
            by_shape.entry(shape).or_default().push(pattern);
        }
    }
    let shape_list: Vec<(u32, Vec<u32>)> = by_shape.into_iter().collect();
    // The longest shapes first, so the slow matches overlap the many quick ones.
    let mut order: Vec<usize> = (0..shape_list.len()).collect();
    let points = |index: usize| {
        context
            .shapes
            .shapes
            .get(shape_list[index].0 as usize)
            .and_then(Option::as_ref)
            .map_or(0, |g| g.points.len())
    };
    order.sort_by_key(|&index| (core::cmp::Reverse(points(index)), index));
    let workers: Mutex<Vec<Worker<'_, P>>> = Mutex::new(Vec::new());
    in_parallel(shape_list.len(), order, context.options.threads, |index| {
        let (shape, patterns) = &shape_list[index];
        let (trips, weekly_runs) = shape_trips.get(shape).copied().unwrap_or_default();
        on_a_worker(
            &workers,
            tiles,
            |worker| context.shape_outcome(*shape, patterns, trips, weekly_runs, matcher, worker),
            |message| {
                context.failed_shape(
                    *shape,
                    patterns,
                    trips,
                    weekly_runs,
                    &ShapeFailure::Panic(message),
                )
            },
        )
    })
}

/// Runs `work` on a worker from the pool (a new one if the pool is empty), and returns the
/// worker to the pool. A panic in `work` is caught and its message handed to `on_panic`, and the
/// worker goes back new: a panic may leave any of its state half-written, its tile cache as well
/// as its search workspace.
fn on_a_worker<'a, P: GraphTileProvider<TileHandle: GraphTileHandle>, T>(
    workers: &Mutex<Vec<Worker<'a, P>>>,
    tiles: &'a P,
    work: impl FnOnce(&mut Worker<'a, P>) -> T,
    on_panic: impl FnOnce(String) -> T,
) -> T {
    let mut worker = workers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop()
        .unwrap_or_else(|| Worker::new(tiles));
    let outcome = catch_unwind(AssertUnwindSafe(|| work(&mut worker))).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".to_owned());
        worker = Worker::new(tiles);
        on_panic(message)
    });
    workers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(worker);
    outcome
}

/// Runs stage 2 on a feed already read.
pub fn match_read_feed<P: GraphTileProvider<TileHandle: GraphTileHandle + Send> + Sync>(
    feed: &FeedData,
    shapes: &ShapeTable,
    options: &MatchOptions,
    matcher: &MapMatcher,
    tiles: &P,
) -> FeedMatch {
    let (analysis, collected) = collect_trips(feed, shapes, options);
    let passing: Vec<bool> = analysis
        .survey
        .agencies
        .iter()
        .map(|a| a.verdict.passes)
        .collect();
    // As the survey indexes agencies.
    let passes = |agency: u32| {
        let index = (agency as usize).min(passing.len().saturating_sub(1));
        passing.get(index).copied().unwrap_or(false)
    };

    let mut summary = MatchSummary {
        agencies: analysis
            .survey
            .agencies
            .iter()
            .filter(|a| a.trips > 0)
            .count() as u64,
        agencies_passing: passing.iter().filter(|&&p| p).count() as u64,
        bad_shape_points: shapes.bad_points,
        duplicate_shape_points: shapes.duplicate_points,
        ..MatchSummary::default()
    };
    let (evidence, shape_trips) = weigh_evidence(&collected, passes, &mut summary);

    let context = Context {
        feed,
        shapes,
        analysis: &analysis,
        collected: &collected,
        evidence: &evidence,
        options,
    };
    let outcomes = match_shapes(&context, &shape_trips, matcher, tiles);
    context.combine(summary, outcomes.into_iter().flatten())
}

/// A stop method's name, as the summary keys it.
pub(crate) const fn method_name(method: StopMethod) -> &'static str {
    match method {
        StopMethod::ShapeDist => "shape_dist",
        StopMethod::Projected => "projected",
    }
}

impl Context<'_> {
    /// Puts the shapes' outcomes (in the order the shapes were listed) together with the trips
    /// without a shape, and fills in the summary.
    fn combine(
        &self,
        mut summary: MatchSummary,
        outcomes: impl IntoIterator<Item = ShapeOutcome>,
    ) -> FeedMatch {
        let mut result = FeedMatch::default();
        let mut methods: BTreeMap<StopMethod, (MethodUse, Vec<f64>)> = BTreeMap::new();
        for outcome in outcomes {
            result.shapes.push(outcome.record);
            result.placed.extend(outcome.placed);
            result.left_out.extend(outcome.left_out);
            for record in outcome.methods {
                let entry = methods.entry(record.method).or_default();
                entry.0.pattern_shapes += 1;
                entry.0.trips += record.trips;
                entry.0.pattern_shapes_placed += u64::from(record.placed);
                entry.1.extend(record.offsets.into_iter().flatten());
            }
        }
        // Trips without a shape: one entry per pattern.
        for (&(pattern, shape), evidence) in self.evidence {
            if shape.is_none() {
                result
                    .left_out
                    .push(self.left_out(pattern, None, evidence, "no_shape", None, None));
            }
        }
        result
            .placed
            .sort_by(|a, b| (a.pattern, &a.shape_id).cmp(&(b.pattern, &b.shape_id)));
        result
            .left_out
            .sort_by(|a, b| (a.pattern, &a.shape_id).cmp(&(b.pattern, &b.shape_id)));
        summary.stop_methods = methods
            .into_iter()
            .map(|(method, (mut use_, offsets))| {
                use_.stop_offsets_m = Distribution::of(offsets);
                (method_name(method).to_owned(), use_)
            })
            .collect();
        summarise(&mut summary, &result, self.evidence);
        result.summary = summary;
        result
    }

    fn shape_id(&self, shape: u32) -> String {
        self.shapes
            .shape_ids
            .get(shape as usize)
            .cloned()
            .unwrap_or_default()
    }

    fn stop_id(&self, stop: u32) -> String {
        self.shapes
            .stop_ids
            .get(stop as usize)
            .cloned()
            .unwrap_or_default()
    }

    /// The first trip's stop times and the stretch of a piece of evidence.
    fn first_of(&self, evidence: &Evidence) -> (&[StopTime], &StretchRef) {
        let record = &self.collected.trips[evidence.first_trip];
        let stops = &self.feed.stop_times
            [record.first_stop_time..record.first_stop_time + record.stop_count];
        (stops, &self.collected.stretches[evidence.first_stretch])
    }

    /// A pattern's agency and end stops.
    fn names(&self, pattern: u32, evidence: &Evidence) -> (String, String, String) {
        let (stops, stretch) = self.first_of(evidence);
        let agency = self
            .analysis
            .patterns
            .get(pattern as usize)
            .and_then(|info| self.feed.agencies.get(info.agency as usize))
            .cloned()
            .unwrap_or_default();
        (
            agency,
            self.stop_id(stops[stretch.from].stop),
            self.stop_id(stops[stretch.to].stop),
        )
    }

    fn left_out(
        &self,
        pattern: u32,
        shape: Option<u32>,
        evidence: &Evidence,
        reason: &str,
        detail: Option<f64>,
        placed: Option<(StopMethod, Option<f64>, Option<f64>)>,
    ) -> LeftOutPattern {
        let (agency_id, from_stop_id, to_stop_id) = self.names(pattern, evidence);
        let (_, stretch) = self.first_of(evidence);
        LeftOutPattern {
            pattern,
            agency_id,
            from_stop_id,
            to_stop_id,
            shape_id: shape.map(|s| self.shape_id(s)),
            trips: evidence.trips,
            weekly_runs: evidence.weekly_runs,
            weekly_km: evidence.weekly_km,
            survey_metres: stretch.metres.is_finite().then_some(stretch.metres),
            reason: reason.to_owned(),
            detail: detail.filter(|d| d.is_finite()),
            stop_method: placed.map(|(method, _, _)| method),
            from_m: placed.and_then(|(_, from, _)| from),
            to_m: placed.and_then(|(_, _, to)| to),
        }
    }

    /// A shape that wasn't matched, and its evidence left out.
    fn failed_shape(
        &self,
        shape: u32,
        patterns: &[u32],
        trips: u64,
        weekly_runs: f64,
        failure: &ShapeFailure,
    ) -> ShapeOutcome {
        let detail = match failure {
            #[expect(
                clippy::cast_precision_loss,
                reason = "point counts are far below 2^52"
            )]
            ShapeFailure::TooManyPoints(points) => Some(*points as f64),
            ShapeFailure::Failed(_) | ShapeFailure::TileRead(_) | ShapeFailure::Panic(_) => None,
        };
        let left_out = patterns
            .iter()
            .filter_map(|&pattern| {
                let evidence = self.evidence.get(&(pattern, Some(shape)))?;
                Some(self.left_out(
                    pattern,
                    Some(shape),
                    evidence,
                    failure.reason(),
                    detail,
                    None,
                ))
            })
            .collect();
        ShapeOutcome {
            record: ShapeRecord {
                shape_id: self.shape_id(shape),
                trips,
                weekly_runs,
                status: ShapeStatus::Failed,
                problems: Vec::new(),
                error: Some(failure.message()),
                error_kind: Some(failure.kind().to_owned()),
                points: 0,
                matched: 0,
                interpolated: 0,
                unmatched: 0,
                discontinuities: 0,
                shape_length_m: 0.0,
                path_length_m: 0.0,
                offset_p50_m: 0.0,
                offset_p95_m: 0.0,
                offset_max_m: 0.0,
            },
            placed: Vec::new(),
            left_out,
            methods: Vec::new(),
        }
    }

    /// Matches a shape and turns its match into edges and points along it.
    fn match_one<P: GraphTileProvider<TileHandle: GraphTileHandle>>(
        &self,
        shape: u32,
        matcher: &MapMatcher,
        worker: &mut Worker<'_, P>,
    ) -> Result<MatchedShape, ShapeFailure> {
        let geometry = self
            .shapes
            .shapes
            .get(shape as usize)
            .and_then(Option::as_ref)
            .ok_or_else(|| ShapeFailure::Failed("find the shape's points".to_owned()))?;
        let settings = &self.options.settings;
        // The feed's points bound the work of projecting stops onto the shape; the densified
        // ones are the matcher's measurements. They are counted before the line is made, so a
        // broken shape (a stray point a continent away) is refused before it takes the memory.
        let points = geometry
            .points
            .len()
            .max(settings.polyline_len(&geometry.points));
        if points > MAX_SHAPE_POINTS {
            return Err(ShapeFailure::TooManyPoints(points));
        }
        let line = settings.polyline(&geometry.points);
        let shape_match = match_shape(
            matcher,
            &worker.tiles,
            &mut worker.workspace,
            &line,
            settings,
        )
        .map_err(|error| ShapeFailure::caused_by(error.to_string(), &error))?;
        let mut facts: HashMap<GraphId, EdgeFacts> = HashMap::new();
        let mut edges = Vec::with_capacity(shape_match.edges.len());
        for edge in &shape_match.edges {
            let edge_facts = if let Some(&known) = facts.get(&edge.edge_id) {
                known
            } else {
                let found = edge_facts(&worker.tiles, edge.edge_id)?;
                facts.insert(edge.edge_id, found);
                found
            };
            edges.push(EdgeOnShape {
                shape_start_m: edge.shape_start_m,
                shape_end_m: edge.shape_end_m,
                metres: edge.path_end_m - edge.path_start_m,
                piece: edge.piece,
                facts: edge_facts,
            });
        }
        let points = line
            .points()
            .iter()
            .zip(line.along())
            .zip(&shape_match.snapped)
            .map(|((&point, &along_m), snapped)| PointOnShape {
                along_m,
                offset_m: snapped.map(|s| distance_m(point, s)),
            })
            .collect();
        Ok(MatchedShape {
            line,
            shape_match,
            edges,
            points,
        })
    }

    /// Matches one shape and places every pattern on it.
    fn shape_outcome<P: GraphTileProvider<TileHandle: GraphTileHandle>>(
        &self,
        shape: u32,
        patterns: &[u32],
        trips: u64,
        weekly_runs: f64,
        matcher: &MapMatcher,
        worker: &mut Worker<'_, P>,
    ) -> ShapeOutcome {
        match self.match_one(shape, matcher, worker) {
            Ok(shape_match) => self.place_on(shape, patterns, trips, weekly_runs, &shape_match),
            Err(failure) => self.failed_shape(shape, patterns, trips, weekly_runs, &failure),
        }
    }

    /// Places every pattern on a matched shape.
    #[expect(
        clippy::too_many_lines,
        reason = "a shape's checks, in the order they are reported"
    )]
    fn place_on(
        &self,
        shape: u32,
        patterns: &[u32],
        trips: u64,
        weekly_runs: f64,
        matched: &MatchedShape,
    ) -> ShapeOutcome {
        let quality = &matched.shape_match.quality;
        let problems: Vec<String> = quality.problems().into_iter().map(str::to_owned).collect();
        let record = ShapeRecord {
            shape_id: self.shape_id(shape),
            trips,
            weekly_runs,
            status: if problems.is_empty() {
                ShapeStatus::Clean
            } else {
                ShapeStatus::Flagged
            },
            problems,
            error: None,
            error_kind: None,
            points: quality.points as u64,
            matched: quality.matched as u64,
            interpolated: quality.interpolated as u64,
            unmatched: quality.unmatched as u64,
            discontinuities: quality.discontinuities as u64,
            shape_length_m: quality.shape_length_m,
            path_length_m: quality.path_length_m,
            offset_p50_m: quality.offset_p50_m,
            offset_p95_m: quality.offset_p95_m,
            offset_max_m: quality.offset_max_m,
        };
        let mut outcome = ShapeOutcome {
            record,
            placed: Vec::new(),
            left_out: Vec::new(),
            methods: Vec::new(),
        };
        let Some(geometry) = self
            .shapes
            .shapes
            .get(shape as usize)
            .and_then(Option::as_ref)
        else {
            return outcome;
        };
        // Trips place their stops once, whichever of their stretches is placed by them.
        let mut placements: HashMap<usize, PlacedStops> = HashMap::new();
        for &pattern in patterns {
            let Some(evidence) = self.evidence.get(&(pattern, Some(shape))) else {
                continue;
            };
            let (stops, stretch) = self.first_of(evidence);
            let placed = placements.entry(evidence.first_trip).or_insert_with(|| {
                let to_place: Vec<StopToPlace> = stops
                    .iter()
                    .map(|stop| StopToPlace {
                        position: self.feed.stops.get(stop.stop as usize).copied().flatten(),
                        dist: stop.dist(),
                    })
                    .collect();
                place_stops(&matched.line, geometry, &to_place)
            });
            let method = placed.method;
            let offsets = [placed.offsets[stretch.from], placed.offsets[stretch.to]];
            let (from_m, to_m) = (placed.along[stretch.from], placed.along[stretch.to]);
            let at = Some((method, from_m, to_m));
            let leave = |reason: &str, detail: Option<f64>| {
                self.left_out(pattern, Some(shape), evidence, reason, detail, at)
            };
            let (Some(from_m), Some(to_m)) = (from_m, to_m) else {
                outcome.left_out.push(leave("stop_unplaced", None));
                continue;
            };
            let farthest = offsets.into_iter().flatten().fold(0.0_f64, f64::max);
            let ratio = (stretch.metres.is_finite() && stretch.metres > 0.0)
                .then(|| (to_m - from_m) / stretch.metres);
            let decided = if farthest > STOP_MAX_OFFSET_M {
                Err(leave("stop_off_shape", Some(farthest)))
            } else if to_m <= from_m {
                Err(leave("stops_coincide", None))
            } else if let Some(ratio) = ratio
                && !(PLACED_LENGTH_RANGE.0..=PLACED_LENGTH_RANGE.1).contains(&ratio)
            {
                Err(leave("placed_length", Some(ratio)))
            } else {
                apportion(&matched.edges, &matched.points, from_m, to_m)
                    .map(|split| {
                        self.placed(
                            pattern,
                            shape,
                            evidence,
                            method,
                            (from_m, to_m),
                            offsets,
                            &split,
                        )
                    })
                    .map_err(|unclean| leave(unclean.name(), unclean.detail()))
            };
            outcome.methods.push(MethodRecord {
                method,
                trips: evidence.trips,
                offsets,
                placed: decided.is_ok(),
            });
            match decided {
                Ok(placed) => outcome.placed.push(placed),
                Err(left_out) => outcome.left_out.push(left_out),
            }
        }
        outcome
    }

    #[expect(clippy::too_many_arguments, reason = "one record from its parts")]
    fn placed(
        &self,
        pattern: u32,
        shape: u32,
        evidence: &Evidence,
        method: StopMethod,
        (from_m, to_m): (f64, f64),
        [from_offset_m, to_offset_m]: [Option<f64>; 2],
        split: &Split,
    ) -> PlacedPattern {
        let (agency_id, from_stop_id, to_stop_id) = self.names(pattern, evidence);
        let (_, stretch) = self.first_of(evidence);
        PlacedPattern {
            pattern,
            agency_id,
            from_stop_id,
            to_stop_id,
            interior_stops: self
                .analysis
                .patterns
                .get(pattern as usize)
                .map_or(0, |info| info.interior_stops),
            shape_id: self.shape_id(shape),
            trips: evidence.trips,
            weekly_runs: evidence.weekly_runs,
            weekly_km: evidence.weekly_km,
            stop_method: method,
            from_m,
            to_m,
            from_offset_m,
            to_offset_m,
            survey_metres: stretch.metres.is_finite().then_some(stretch.metres),
            light_seconds: self
                .analysis
                .times
                .get(pattern as usize)
                .and_then(|times| times.light),
            matched_metres: split.matched_metres,
            default_seconds: split.default_seconds,
            // Folded from 0, since an empty sum of floats is -0.
            no_priors_seconds: split.no_priors.iter().fold(0.0, |sum, n| sum + n.seconds),
            cells: split
                .cells
                .iter()
                .map(|cell| CellRecord {
                    tile: cell.tile.into_inner(),
                    district: cell.district.into_inner(),
                    class: cell.class.name().to_owned(),
                    seconds: cell.seconds,
                    metres: cell.metres,
                })
                .collect(),
            no_priors: split
                .no_priors
                .iter()
                .map(|share| NoPriorsRecord {
                    reason: share.reason.name(),
                    class: class_name(share.class).to_owned(),
                    seconds: share.seconds,
                    metres: share.metres,
                })
                .collect(),
        }
    }
}

/// Whether a car's default route may drive an edge with this access in its direction.
///
/// Auto costing's access is cars and carpools (`valinor_sif::AutoCost::new`), but it leaves an
/// HOV-only edge (carpool access without car access, `DirectedEdge::is_hov_only`) to requests
/// that ask for one (`include_hov2`, `include_hov3`, `include_hot`). With the defaults, that is
/// car access alone.
fn car_may_drive(access: EnumSet<Access>) -> bool {
    access.contains(Access::Auto)
}

/// What costing makes of an edge ([`crate::apportion`], "Which edges take priors").
fn edge_facts<P: GraphTileProvider>(
    tiles: &P,
    edge_id: GraphId,
) -> Result<EdgeFacts, ShapeFailure> {
    let tile = tiles
        .get_handle_for_tile_containing(edge_id)
        .map_err(|error| {
            ShapeFailure::caused_by(format!("load the tile of edge {edge_id}: {error}"), &error)
        })?;
    let edge = tile
        .get_directed_edge(edge_id)
        .map_err(|error| ShapeFailure::Failed(format!("look up edge {edge_id}: {error}")))?;
    let priors = priors_of(
        EdgeTraits {
            row: Row::of_edge(edge),
            car_access: car_may_drive(edge.forward_access()),
            own_speeds: edge.has_predicted_speed(),
            road_use: edge.road_use().ok(),
        },
        || {
            SpeedProfile::start_node_position(&tile, edge_id)
                .and_then(|(lon, lat)| Cell::containing(lon, lat, CellSize::District).ok())
                .and_then(|cell| match cell {
                    Cell::District(tile, district) => Some((tile, district)),
                    Cell::Tile(_) => None,
                })
        },
    );
    Ok(EdgeFacts {
        class: edge.classification(),
        default_kph: edge.speed(),
        priors,
    })
}

/// What [`priors_of`] reads from an edge.
#[derive(Clone, Copy, Debug)]
struct EdgeTraits {
    /// The speed profile row costing would give it.
    row: Option<Row>,
    /// Whether a car's default route may drive it in its direction ([`car_may_drive`]).
    car_access: bool,
    /// Whether its tile gives it predicted speeds of its own.
    own_speeds: bool,
    /// Its `use`, if the tiles' format defines it.
    road_use: Option<RoadUse>,
}

/// Whether an edge takes priors, and the district it is credited to if so; `start_cell` finds
/// the district of its start node, and is called only for an edge that would take priors.
fn priors_of(
    edge: EdgeTraits,
    start_cell: impl FnOnce() -> Option<(TileId, DistrictIndex)>,
) -> Result<(TileId, DistrictIndex), NoPriors> {
    match edge.row {
        Some(Row::Class(_)) if !edge.car_access => Err(NoPriors::NoCarAccess),
        Some(Row::Class(_)) if edge.own_speeds => Err(NoPriors::OwnSpeeds),
        Some(Row::Class(_)) => start_cell().ok_or(NoPriors::NoStartNode),
        // Motorway ramps (which costing profiles apart, never from the grid) and every `use`
        // other than road and service road.
        _ => Err(edge.road_use.map_or(NoPriors::UnknownUse, NoPriors::Use)),
    }
}

/// An extreme for a summary.
fn extreme(placed: &PlacedPattern, ratio: f64) -> Extreme {
    Extreme {
        ratio,
        pattern: placed.pattern,
        agency_id: placed.agency_id.clone(),
        from_stop_id: placed.from_stop_id.clone(),
        to_stop_id: placed.to_stop_id.clone(),
        shape_id: placed.shape_id.clone(),
        trips: placed.trips,
        light_seconds: placed.light_seconds,
        default_seconds: placed.default_seconds,
        survey_metres: placed.survey_metres,
        matched_metres: placed.matched_metres,
        stop_method: placed.stop_method,
        from_offset_m: placed.from_offset_m,
        to_offset_m: placed.to_offset_m,
        no_priors_share: if placed.default_seconds > 0.0 {
            placed.no_priors_seconds / placed.default_seconds
        } else {
            0.0
        },
    }
}

/// The lowest and highest few of `(ratio, placed)`, ties by pattern and shape.
fn extremes(mut ratios: Vec<(f64, &PlacedPattern)>) -> (Vec<Extreme>, Vec<Extreme>) {
    ratios.retain(|(ratio, _)| ratio.is_finite());
    ratios.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then(a.1.pattern.cmp(&b.1.pattern))
            .then(a.1.shape_id.cmp(&b.1.shape_id))
    });
    let lowest = ratios
        .iter()
        .take(SUMMARY_WORST)
        .map(|&(ratio, placed)| extreme(placed, ratio))
        .collect();
    let highest = ratios
        .iter()
        .rev()
        .take(SUMMARY_WORST)
        .map(|&(ratio, placed)| extreme(placed, ratio))
        .collect();
    (lowest, highest)
}

/// Fills in the summary's counts from the result.
fn summarise(
    summary: &mut MatchSummary,
    result: &FeedMatch,
    evidence: &BTreeMap<(u32, Option<u32>), Evidence>,
) {
    summary.shapes = result.shapes.len() as u64;
    for shape in &result.shapes {
        match shape.status {
            ShapeStatus::Clean => summary.shapes_clean += 1,
            ShapeStatus::Flagged => summary.shapes_flagged += 1,
            ShapeStatus::Failed => summary.shapes_failed += 1,
        }
        for problem in &shape.problems {
            *summary.shape_problems.entry(problem.clone()).or_default() += 1;
        }
    }
    summary.pattern_shapes = evidence.len() as u64;
    summary.pattern_shapes_placed = result.placed.len() as u64;
    for left in &result.left_out {
        *summary
            .pattern_shapes_left_out
            .entry(left.reason.clone())
            .or_default() += 1;
        *summary
            .weekly_km_left_out
            .entry(left.reason.clone())
            .or_default() += left.weekly_km;
    }
    summary.weekly_km_placed = result.placed.iter().fold(0.0, |sum, p| sum + p.weekly_km);

    // Patterns: placed on any shape, or left out by the reason of their busiest entry.
    let placed: BTreeSet<u32> = result.placed.iter().map(|p| p.pattern).collect();
    let mut busiest: BTreeMap<u32, (u64, &str)> = BTreeMap::new();
    for left in &result.left_out {
        if placed.contains(&left.pattern) {
            continue;
        }
        let entry = busiest.entry(left.pattern).or_insert((0, ""));
        if left.trips > entry.0 {
            *entry = (left.trips, &left.reason);
        }
    }
    summary.patterns = (placed.len() + busiest.len()) as u64;
    summary.patterns_placed = placed.len() as u64;
    for (_, reason) in busiest.into_values() {
        *summary
            .patterns_left_out
            .entry(reason.to_owned())
            .or_default() += 1;
    }

    let mut districts = BTreeSet::new();
    let mut tiles = BTreeSet::new();
    for p in &result.placed {
        for cell in &p.cells {
            *summary.default_hours.entry(cell.class.clone()).or_default() +=
                cell.seconds * p.weekly_runs / 3_600.0;
            districts.insert((cell.tile, cell.district));
            tiles.insert(cell.tile);
        }
        for share in &p.no_priors {
            *summary
                .default_hours
                .entry(format!("no_priors:{}", share.reason))
                .or_default() += share.seconds * p.weekly_runs / 3_600.0;
        }
    }
    summary.districts = districts.len() as u64;
    summary.tiles = tiles.len() as u64;

    let light: Vec<(f64, &PlacedPattern)> = result
        .placed
        .iter()
        .filter_map(|p| {
            let light = f64::from(p.light_seconds?);
            (p.default_seconds > 0.0).then(|| (light / p.default_seconds, p))
        })
        .collect();
    summary.light_over_default = Distribution::of(light.iter().map(|&(r, _)| r).collect());
    (
        summary.lowest_light_over_default,
        summary.highest_light_over_default,
    ) = extremes(light);
    let length: Vec<(f64, &PlacedPattern)> = result
        .placed
        .iter()
        .filter_map(|p| {
            let survey = p.survey_metres.filter(|&m| m > 0.0)?;
            Some((p.matched_metres / survey, p))
        })
        .collect();
    summary.matched_over_survey = Distribution::of(length.iter().map(|&(r, _)| r).collect());
    (
        summary.lowest_matched_over_survey,
        summary.highest_matched_over_survey,
    ) = extremes(length);
}

#[cfg(test)]
mod tests {
    use valhalla_graphtile::RoadClass as TileRoadClass;
    use valhalla_graphtile::tile_provider::TarballTileProvider;
    use valinor_shape_match::shape_match::MatchQuality;

    use super::*;
    use crate::distance::LatLon;
    use crate::feed::{Marking, ShapeGeometry};
    use crate::patterns::{PatternInfo, PatternTimes};

    /// About 111 m of latitude per 0.001 degree.
    const STEP: f64 = 0.001;
    /// Stops 0–20 are on the shape, one step apart; stop 21 is 300 m east of step 8, and stop 22
    /// has no position.
    const FAR: u32 = 21;
    const NOWHERE: u32 = 22;
    const PASSING: u32 = 0;
    const FAILING: u32 = 1;

    fn on_line(steps: f64) -> (f64, f64) {
        (-122.3, 47.6 + steps * STEP)
    }

    /// One trip of the fixture: its agency, shape, stops, whether its stops carry
    /// `shape_dist_traveled`, weekly runs, and stretches as (pattern, from, to, survey metres).
    struct TripSpec {
        agency: u32,
        shape: Option<u32>,
        stops: Vec<u32>,
        with_dist: bool,
        weekly_runs: f64,
        stretches: Vec<(u32, usize, usize, f64)>,
    }

    struct Fixture {
        feed: FeedData,
        shapes: ShapeTable,
        analysis: Analysis,
        collected: Collected,
        options: MatchOptions,
        line: Polyline,
    }

    impl Fixture {
        /// Metres along the shape of stop `k` (0–20).
        fn along(&self, k: usize) -> f64 {
            self.line.source_along()[k]
        }

        fn context<'a>(
            &'a self,
            evidence: &'a BTreeMap<(u32, Option<u32>), Evidence>,
        ) -> Context<'a> {
            Context {
                feed: &self.feed,
                shapes: &self.shapes,
                analysis: &self.analysis,
                collected: &self.collected,
                evidence,
                options: &self.options,
            }
        }

        fn weigh(&self) -> (Weighed, MatchSummary) {
            let mut summary = MatchSummary::default();
            let weighed = weigh_evidence(&self.collected, |a| a == PASSING, &mut summary);
            (weighed, summary)
        }

        /// The shape's match: four edges (a primary road, a motorway ramp, and a residential
        /// street, then past a break in the path at 2,000 m, the same street), every point
        /// matched 2 m away.
        fn matched(&self) -> MatchedShape {
            let length = self.line.length_m();
            let road = |class, kph, district| EdgeFacts {
                class,
                default_kph: kph,
                priors: Ok((
                    TileId::try_new(7).expect("tile"),
                    DistrictIndex::try_new(district).expect("district"),
                )),
            };
            let ramp = EdgeFacts {
                class: TileRoadClass::Motorway,
                default_kph: 40,
                priors: Err(NoPriors::Use(RoadUse::Ramp)),
            };
            let edge = |start: f64, end: f64, piece, facts| EdgeOnShape {
                shape_start_m: start,
                shape_end_m: end,
                metres: end - start,
                piece,
                facts,
            };
            MatchedShape {
                line: self.line.clone(),
                shape_match: ShapeMatch {
                    edges: Vec::new(),
                    quality: MatchQuality {
                        points: self.line.points().len(),
                        matched: self.line.points().len(),
                        shape_length_m: length,
                        path_length_m: length,
                        offset_p50_m: 2.0,
                        offset_p95_m: 2.0,
                        offset_max_m: 2.0,
                        ..MatchQuality::default()
                    },
                    snapped: Vec::new(),
                },
                edges: vec![
                    edge(0.0, 800.0, 0, road(TileRoadClass::Primary, 50, 3)),
                    edge(800.0, 1_000.0, 0, ramp),
                    edge(1_000.0, 2_000.0, 0, road(TileRoadClass::Residential, 30, 4)),
                    edge(2_000.0, length, 1, road(TileRoadClass::Residential, 30, 4)),
                ],
                points: self
                    .line
                    .along()
                    .iter()
                    .map(|&along_m| PointOnShape {
                        along_m,
                        offset_m: Some(2.0),
                    })
                    .collect(),
            }
        }
    }

    /// Patterns 0–9 on two shapes (0 matches, 1 fails) and on none: every way a pattern on a
    /// shape is placed or left out.
    #[expect(clippy::too_many_lines, reason = "one fixture, trip by trip")]
    fn fixture() -> Fixture {
        let points: Vec<(f64, f64)> = (0..=20).map(|k| on_line(f64::from(k))).collect();
        let options = MatchOptions {
            survey: SurveyOptions {
                reference: crate::time::Day(20_000),
            },
            settings: MatchSettings::default(),
            threads: 1,
        };
        let line = options.settings.polyline(&points);
        #[expect(clippy::cast_possible_truncation, reason = "test distances")]
        let dists: Vec<f32> = line.source_along().iter().map(|&m| m as f32).collect();
        let along = |k: usize| line.source_along()[k];

        let mut stops: Vec<Option<LatLon>> = points
            .iter()
            .map(|&(lon, lat)| LatLon::new(lat, lon))
            .collect();
        let lat = 47.6 + 8.0 * STEP;
        stops.push(LatLon::new(
            lat,
            -122.3 + 300.0 / (111_195.0 * lat.to_radians().cos()),
        ));
        stops.push(None);

        let trip =
            |agency, shape, stops: &[u32], with_dist, weekly_runs, stretches: &[_]| TripSpec {
                agency,
                shape,
                stops: stops.to_vec(),
                with_dist,
                weekly_runs,
                stretches: stretches.to_vec(),
            };
        let trips = [
            // Patterns 0 and 1, placed by shape_dist_traveled, from one placement of the trip.
            trip(
                PASSING,
                Some(0),
                &[0, 10, 17],
                true,
                5.0,
                &[(0, 0, 1, along(10)), (1, 1, 2, along(17) - along(10))],
            ),
            // Pattern 0 again, on a trip whose first stop is far off the shape: the first trip
            // in feed order places the pattern, and this one only adds its weight.
            trip(
                PASSING,
                Some(0),
                &[FAR, 10],
                false,
                2.0,
                &[(0, 0, 1, along(10))],
            ),
            trip(
                PASSING,
                Some(0),
                &[NOWHERE, 15],
                false,
                1.0,
                &[(2, 0, 1, 900.0)],
            ),
            trip(
                PASSING,
                Some(0),
                &[2, FAR],
                false,
                1.0,
                &[(3, 0, 1, along(8) - along(2))],
            ),
            trip(PASSING, Some(0), &[5, 5], true, 1.0, &[(4, 0, 1, 500.0)]),
            trip(
                PASSING,
                Some(0),
                &[3, 6],
                false,
                1.0,
                &[(5, 0, 1, 10_000.0)],
            ),
            trip(
                PASSING,
                Some(0),
                &[16, 20],
                false,
                1.0,
                &[(6, 0, 1, along(20) - along(16))],
            ),
            trip(PASSING, None, &[0, 10], false, 3.0, &[(7, 0, 1, along(10))]),
            trip(
                PASSING,
                Some(1),
                &[0, 10],
                false,
                4.0,
                &[(8, 0, 1, along(10))],
            ),
            // An agency that fails the survey: none of its trips count.
            trip(
                FAILING,
                Some(0),
                &[0, 10],
                false,
                9.0,
                &[(9, 0, 1, along(10))],
            ),
        ];

        let mut feed = FeedData {
            agencies: vec!["metro".to_owned(), "other".to_owned()],
            stops,
            ..FeedData::default()
        };
        let mut collected = Collected::default();
        for (index, spec) in trips.iter().enumerate() {
            let trip = u32::try_from(index).expect("few trips");
            let first_stop_time = feed.stop_times.len();
            for (sequence, &stop) in spec.stops.iter().enumerate() {
                feed.stop_times.push(StopTime {
                    trip,
                    sequence: u32::try_from(sequence).expect("few stops"),
                    stop,
                    arrival: 0,
                    departure: 0,
                    dist: if spec.with_dist {
                        dists[stop as usize]
                    } else {
                        f32::NAN
                    },
                    marking: Marking::Exact,
                });
            }
            let start = collected.stretches.len();
            collected.stretches.extend(spec.stretches.iter().map(
                |&(pattern, from, to, metres)| StretchRef {
                    pattern,
                    from,
                    to,
                    metres,
                },
            ));
            collected.trips.push(TripRecord {
                agency: spec.agency,
                shape: spec.shape,
                first_stop_time,
                stop_count: spec.stops.len(),
                weekly_runs: spec.weekly_runs,
                stretches: start..collected.stretches.len(),
            });
        }
        let geometry = ShapeGeometry { points, dists };
        let shapes = ShapeTable {
            shapes: vec![Some(geometry.clone()), Some(geometry)],
            shape_ids: vec!["shape-a".to_owned(), "shape-b".to_owned()],
            stop_ids: (0..=NOWHERE).map(|k| format!("stop-{k}")).collect(),
            ..ShapeTable::default()
        };
        let analysis = Analysis {
            patterns: (0..10)
                .map(|pattern| PatternInfo {
                    agency: if pattern == 9 { FAILING } else { PASSING },
                    interior_stops: pattern,
                    ..PatternInfo::default()
                })
                .collect(),
            times: (0..10)
                .map(|pattern| PatternTimes {
                    light: Some(100 + pattern),
                    ..PatternTimes::default()
                })
                .collect(),
            ..Analysis::default()
        };
        Fixture {
            feed,
            shapes,
            analysis,
            collected,
            options,
            line,
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6 * b.abs().max(1.0)
    }

    #[test]
    fn evidence_is_weighed_by_pattern_and_shape_and_placed_by_its_first_trip() {
        let f = fixture();
        let ((evidence, shape_trips), summary) = f.weigh();
        let keys: Vec<(u32, Option<u32>)> = evidence.keys().copied().collect();
        assert_eq!(
            keys,
            [
                (0, Some(0)),
                (1, Some(0)),
                (2, Some(0)),
                (3, Some(0)),
                (4, Some(0)),
                (5, Some(0)),
                (6, Some(0)),
                (7, None),
                (8, Some(1)),
            ]
        );
        // Pattern 0 on shape 0: two trips, their runs and trip-km summed, placed by the first.
        let zero = &evidence[&(0, Some(0))];
        assert_eq!(zero.trips, 2);
        assert!(close(zero.weekly_runs, 7.0));
        assert!(close(zero.weekly_km, 7.0 * f.along(10) / 1_000.0));
        assert_eq!((zero.first_trip, zero.first_stretch), (0, 0));
        // Pattern 1 is the first trip's second stretch.
        let one = &evidence[&(1, Some(0))];
        assert_eq!((one.trips, one.first_trip, one.first_stretch), (1, 0, 1));
        assert!(close(
            one.weekly_km,
            5.0 * (f.along(17) - f.along(10)) / 1_000.0
        ));
        // Later trips are placed by themselves.
        assert_eq!(evidence[&(8, Some(1))].first_trip, 8);
        // Each shape's trips and runs, counted once per trip however many stretches it has.
        assert_eq!(shape_trips.len(), 2);
        assert_eq!(shape_trips[&0].0, 7);
        assert!(close(shape_trips[&0].1, 12.0));
        assert_eq!(shape_trips[&1].0, 1);
        assert!(close(shape_trips[&1].1, 4.0));
        // The summary counts passing agencies' trips, and trip-km with and without a shape.
        assert_eq!((summary.trips, summary.trips_without_shape), (9, 1));
        let km: f64 = evidence.values().map(|e| e.weekly_km).sum();
        assert!(close(summary.weekly_km, km));
        assert!(close(
            summary.weekly_km - summary.weekly_km_with_shape,
            3.0 * f.along(10) / 1_000.0
        ));
    }

    #[test]
    fn an_unknown_stretch_length_weighs_trips_but_no_trip_km() {
        let mut f = fixture();
        f.collected.stretches[0].metres = f64::NAN;
        let ((evidence, _), _) = f.weigh();
        let zero = &evidence[&(0, Some(0))];
        assert_eq!(zero.trips, 2);
        // Only the second trip's stretch has a length.
        assert!(close(zero.weekly_km, 2.0 * f.along(10) / 1_000.0));
    }

    #[test]
    fn a_trip_without_stretches_is_not_counted() {
        let mut f = fixture();
        // The first trip, as if every merged run of it were too slow.
        let start = f.collected.trips[0].stretches.start;
        f.collected.trips[0].stretches = start..start;
        let ((evidence, shape_trips), summary) = f.weigh();
        assert_eq!((summary.trips, summary.trips_without_shape), (8, 1));
        assert_eq!(shape_trips[&0].0, 6);
        assert!(close(shape_trips[&0].1, 7.0));
        // Its patterns are placed by the next trip that runs them, or not at all.
        assert_eq!(evidence[&(0, Some(0))].trips, 1);
        assert_eq!(evidence[&(0, Some(0))].first_trip, 1);
        assert!(!evidence.contains_key(&(1, Some(0))));
    }

    #[test]
    fn every_reason_a_pattern_on_a_shape_is_left_out() {
        let f = fixture();
        let ((evidence, shape_trips), _) = f.weigh();
        let context = f.context(&evidence);
        let (trips, runs) = shape_trips[&0];
        let outcome = context.place_on(0, &[0, 1, 2, 3, 4, 5, 6], trips, runs, &f.matched());

        assert_eq!(outcome.record.status, ShapeStatus::Clean);
        assert_eq!(outcome.record.shape_id, "shape-a");
        assert_eq!(
            (outcome.record.trips, outcome.record.weekly_runs),
            (7, 12.0)
        );

        let placed: Vec<u32> = outcome.placed.iter().map(|p| p.pattern).collect();
        assert_eq!(placed, [0, 1]);
        let reasons: Vec<(u32, &str)> = outcome
            .left_out
            .iter()
            .map(|l| (l.pattern, l.reason.as_str()))
            .collect();
        assert_eq!(
            reasons,
            [
                (2, "stop_unplaced"),
                (3, "stop_off_shape"),
                (4, "stops_coincide"),
                (5, "placed_length"),
                (6, "path_break"),
            ]
        );
        let detail = |pattern: u32| {
            outcome
                .left_out
                .iter()
                .find(|l| l.pattern == pattern)
                .and_then(|l| l.detail)
        };
        let off = detail(3).expect("a distance");
        assert!((off - 300.0).abs() < 2.0, "{off}");
        let ratio = detail(5).expect("a ratio");
        // Stops projected onto the shape (to f32's centimetres) over the survey's 10 km.
        let expected = (f.along(6) - f.along(3)) / 10_000.0;
        assert!((ratio - expected).abs() < 1e-5, "{ratio} {expected}");
        assert_eq!(detail(2), None);
        assert_eq!(detail(6), None);
        // A left-out stretch says where its stops went, when they were placed.
        let unplaced = &outcome.left_out[0];
        assert_eq!(unplaced.stop_method, Some(StopMethod::Projected));
        assert_eq!(unplaced.from_m, None);
        assert!(unplaced.to_m.is_some());
        assert_eq!(unplaced.shape_id.as_deref(), Some("shape-a"));
        assert_eq!(unplaced.from_stop_id, "stop-22");

        // Every pattern whose end stops were placed has a method record, placed or not.
        let methods: Vec<(StopMethod, u64, bool)> = outcome
            .methods
            .iter()
            .map(|m| (m.method, m.trips, m.placed))
            .collect();
        assert_eq!(
            methods,
            [
                (StopMethod::ShapeDist, 2, true),
                (StopMethod::ShapeDist, 1, true),
                (StopMethod::Projected, 1, false),
                (StopMethod::ShapeDist, 1, false),
                (StopMethod::Projected, 1, false),
                (StopMethod::Projected, 1, false),
            ]
        );
    }

    #[test]
    fn a_placed_pattern_keeps_its_time_on_edges_without_priors_apart() {
        let f = fixture();
        let ((evidence, shape_trips), _) = f.weigh();
        let context = f.context(&evidence);
        let (trips, runs) = shape_trips[&0];
        let outcome = context.place_on(0, &[0, 1], trips, runs, &f.matched());
        let zero = &outcome.placed[0];
        assert_eq!(
            (
                zero.agency_id.as_str(),
                zero.from_stop_id.as_str(),
                zero.to_stop_id.as_str()
            ),
            ("metro", "stop-0", "stop-10")
        );
        assert_eq!(
            (zero.trips, zero.interior_stops, zero.light_seconds),
            (2, 0, Some(100))
        );
        assert_eq!(zero.stop_method, StopMethod::ShapeDist);
        assert!(zero.from_m.abs() < 1e-6 && close(zero.to_m, f.along(10)));
        // 800 m of primary road at 50 km/h, 200 m of ramp at 40, the rest residential at 30.
        let residential = f.along(10) - 1_000.0;
        let expected = 800.0 * 3.6 / 50.0 + 200.0 * 3.6 / 40.0 + residential * 3.6 / 30.0;
        assert!(close(zero.default_seconds, expected));
        assert!(close(zero.matched_metres, f.along(10)));
        let cells: Vec<(u32, u8, &str)> = zero
            .cells
            .iter()
            .map(|c| (c.tile, c.district, c.class.as_str()))
            .collect();
        assert_eq!(cells, [(7, 3, "primary"), (7, 4, "residential")]);
        // The ramp takes no priors: its time is apart, by reason and class.
        assert_eq!(zero.no_priors.len(), 1);
        assert_eq!(zero.no_priors[0].reason, "ramp");
        assert_eq!(zero.no_priors[0].class, class_name(TileRoadClass::Motorway));
        assert!(close(zero.no_priors[0].seconds, 18.0));
        assert!(close(zero.no_priors[0].metres, 200.0));
        assert!(close(zero.no_priors_seconds, 18.0));
        let cell_seconds: f64 = zero.cells.iter().map(|c| c.seconds).sum();
        assert!(close(
            cell_seconds + zero.no_priors_seconds,
            zero.default_seconds
        ));
        // A stretch on edges that all take priors has none apart, as 0 rather than -0.
        let one = &outcome.placed[1];
        assert!(one.no_priors.is_empty());
        assert!(one.no_priors_seconds == 0.0 && one.no_priors_seconds.is_sign_positive());
    }

    #[test]
    fn a_shape_not_matched_leaves_out_its_evidence_with_why() {
        let f = fixture();
        let ((evidence, _), _) = f.weigh();
        let context = f.context(&evidence);
        let failed = context.failed_shape(
            1,
            &[8],
            1,
            4.0,
            &ShapeFailure::Failed("find any match".to_owned()),
        );
        assert_eq!(failed.record.status, ShapeStatus::Failed);
        assert_eq!(failed.record.error.as_deref(), Some("find any match"));
        assert_eq!(failed.record.error_kind.as_deref(), Some("match"));
        assert_eq!(failed.left_out.len(), 1);
        assert_eq!(failed.left_out[0].reason, "shape_failed");
        assert_eq!(failed.left_out[0].detail, None);
        assert!(failed.methods.is_empty() && failed.placed.is_empty());

        let long = context.failed_shape(1, &[8], 1, 4.0, &ShapeFailure::TooManyPoints(300_000));
        assert_eq!(long.left_out[0].reason, "shape_too_many_points");
        assert_eq!(long.left_out[0].detail, Some(300_000.0));
        assert_eq!(
            long.record.error.as_deref(),
            Some("300000 points, more than the 250000 matched")
        );
        assert_eq!(long.record.error_kind.as_deref(), Some("too_many_points"));

        // A panic and a tile that couldn't be read leave out the evidence the same way.
        let panicked = context.failed_shape(1, &[8], 1, 4.0, &ShapeFailure::Panic("oops".into()));
        assert_eq!(panicked.left_out[0].reason, "shape_failed");
        assert_eq!(
            panicked.record.error.as_deref(),
            Some("internal error: oops")
        );
        assert_eq!(
            panicked.record.error_kind.as_deref(),
            Some("internal_error")
        );
        let unread = context.failed_shape(1, &[8], 1, 4.0, &ShapeFailure::TileRead("read".into()));
        assert_eq!(unread.left_out[0].reason, "shape_failed");
        assert_eq!(unread.record.error_kind.as_deref(), Some("tile_read"));

        // But a feed's result holding either is not settled, and is matched again next run.
        let feed = |outcome: ShapeOutcome| FeedMatch {
            shapes: vec![outcome.record],
            ..FeedMatch::default()
        };
        assert!(feed(failed).settled());
        assert!(feed(long).settled());
        assert!(!feed(panicked).settled());
        assert!(!feed(unread).settled());
    }

    #[test]
    fn a_tile_read_error_anywhere_among_the_causes_may_not_recur() {
        use valinor_shape_match::shape_match::ShapeMatchError;
        let read = || GraphTileProviderError::Io(std::io::Error::other("a bad sector"));
        let kind = |error: &(dyn std::error::Error + 'static)| {
            ShapeFailure::caused_by(error.to_string(), error).kind()
        };
        assert_eq!(kind(&read()), "tile_read");
        assert_eq!(
            kind(&GraphTileProviderError::PoisonedCacheLock),
            "tile_read"
        );
        // Through the matcher's errors, as `match_shape` returns them.
        assert_eq!(
            kind(&ShapeMatchError::Meili(valinor_meili::MeiliError::from(
                read()
            ))),
            "tile_read"
        );
        // Bad data, a missing tile, or no match: the same next time.
        let tile = GraphId::try_from_id(0).expect("a graph ID");
        assert_eq!(kind(&GraphTileProviderError::NoBuildId(tile)), "match");
        assert_eq!(
            kind(&ShapeMatchError::Meili(valinor_meili::MeiliError::from(
                GraphTileProviderError::TileNotAvailable(tile)
            ))),
            "match"
        );
        assert_eq!(kind(&ShapeMatchError::NoMatch), "match");
    }

    #[test]
    fn a_shape_over_the_point_cap_is_not_matched() {
        let mut f = fixture();
        // 2,000 km north in one segment: two points in the feed, about 400,000 at 5 m apart,
        // counted without being made.
        let points = vec![on_line(0.0), (-122.3, 47.6 + 18.0)];
        f.shapes.shapes[1] = Some(ShapeGeometry {
            points: points.clone(),
            dists: vec![f32::NAN; 2],
        });
        f.options.settings.max_spacing_m = 5.0;
        let ((evidence, _), _) = f.weigh();
        let context = f.context(&evidence);
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../valhalla-graphtile/fixtures/andorra-tiles.tar");
        let tiles = TarballTileProvider::<false, false>::new_readonly(fixtures).expect("tiles");
        let matcher =
            valinor_shape_match::shape_match::bus_matcher(valinor_meili::MeiliConfig::default())
                .expect("a matcher");
        let mut worker = Worker::new(&tiles);
        let Err(failure) = context.match_one(1, &matcher, &mut worker) else {
            panic!("matched");
        };
        let ShapeFailure::TooManyPoints(count) = failure else {
            panic!("{failure:?}");
        };
        assert!(count > MAX_SHAPE_POINTS, "{count}");
        assert_eq!(count, f.options.settings.polyline_len(&points));
    }

    #[test]
    fn the_summary_counts_what_was_placed_and_left_out() {
        let f = fixture();
        let ((evidence, shape_trips), summary) = f.weigh();
        let context = f.context(&evidence);
        let (trips, runs) = shape_trips[&0];
        let outcomes = [
            context.place_on(0, &[0, 1, 2, 3, 4, 5, 6], trips, runs, &f.matched()),
            context.failed_shape(1, &[8], 1, 4.0, &ShapeFailure::Failed("no".to_owned())),
        ];
        let result = context.combine(summary, outcomes);
        let s = &result.summary;

        assert_eq!(
            (s.shapes, s.shapes_clean, s.shapes_flagged, s.shapes_failed),
            (2, 1, 0, 1)
        );
        // Nine patterns on shapes (pattern 7 on none), two placed, each other left out once.
        assert_eq!((s.pattern_shapes, s.pattern_shapes_placed), (9, 2));
        let left: Vec<(&str, u64)> = s
            .pattern_shapes_left_out
            .iter()
            .map(|(r, &n)| (r.as_str(), n))
            .collect();
        assert_eq!(
            left,
            [
                ("no_shape", 1),
                ("path_break", 1),
                ("placed_length", 1),
                ("shape_failed", 1),
                ("stop_off_shape", 1),
                ("stop_unplaced", 1),
                ("stops_coincide", 1),
            ]
        );
        assert_eq!((s.patterns, s.patterns_placed), (9, 2));
        assert_eq!(s.patterns_left_out.values().sum::<u64>(), 7);
        // Left-out entries are in pattern order, the trips without a shape among them.
        let order: Vec<u32> = result.left_out.iter().map(|l| l.pattern).collect();
        assert_eq!(order, [2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(result.left_out[5].shape_id, None);
        assert_eq!(result.left_out[5].trips, 1);

        // Trip-km: placed and left out add up to the whole.
        let placed_km = result.placed.iter().map(|p| p.weekly_km).sum::<f64>();
        assert!(close(s.weekly_km_placed, placed_km));
        let left_km: f64 = s.weekly_km_left_out.values().sum();
        assert!(close(s.weekly_km_placed + left_km, s.weekly_km));

        // Stop methods count every pattern on a shape whose end stops they placed, and how many
        // were then placed.
        let shape_dist = &s.stop_methods["shape_dist"];
        assert_eq!(
            (
                shape_dist.pattern_shapes,
                shape_dist.trips,
                shape_dist.pattern_shapes_placed
            ),
            (3, 4, 2)
        );
        assert_eq!(shape_dist.stop_offsets_m.count, 6);
        let projected = &s.stop_methods["projected"];
        assert_eq!(
            (
                projected.pattern_shapes,
                projected.trips,
                projected.pattern_shapes_placed
            ),
            (3, 3, 0)
        );
        let placed_by_methods: u64 = s
            .stop_methods
            .values()
            .map(|m| m.pattern_shapes_placed)
            .sum();
        assert_eq!(placed_by_methods, s.pattern_shapes_placed);

        // Default hours, weighted by runs: pattern 0 runs 7 times a week, pattern 1 five.
        let zero = &result.placed[0];
        let one = &result.placed[1];
        assert!(close(s.default_hours["primary"], 57.6 * 7.0 / 3_600.0));
        assert!(close(
            s.default_hours["no_priors:ramp"],
            18.0 * 7.0 / 3_600.0
        ));
        let residential = (zero.cells[1].seconds * 7.0 + one.cells[0].seconds * 5.0) / 3_600.0;
        assert!(close(s.default_hours["residential"], residential));
        assert_eq!(s.default_hours.len(), 3);
        assert_eq!((s.districts, s.tiles), (2, 1));
        assert_eq!(s.light_over_default.count, 2);
        assert_eq!(s.matched_over_survey.count, 2);
        assert_eq!(s.lowest_light_over_default.len(), 2);
    }

    #[test]
    fn a_panic_on_a_shape_replaces_the_whole_worker() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../valhalla-graphtile/fixtures/andorra-tiles.tar");
        let tiles = TarballTileProvider::<false, false>::new_readonly(fixtures).expect("tiles");
        let tile_id = *tiles.tile_ids().next().expect("a tile");
        let workers = Mutex::new(Vec::new());
        let cached = |workers: &Mutex<Vec<Worker<'_, _>>>| {
            let pool = workers.lock().expect("the pool");
            assert_eq!(pool.len(), 1);
            pool[0].tiles.len().expect("a cache")
        };
        // A shape that loads a tile and finishes: the worker keeps its cache.
        let finished = on_a_worker(
            &workers,
            &tiles,
            |worker| {
                worker
                    .tiles
                    .get_handle_for_tile_containing(tile_id)
                    .expect("a tile");
                "finished".to_owned()
            },
            |message| message,
        );
        assert_eq!(finished, "finished");
        assert_eq!(cached(&workers), 1);
        // A shape that panics: its failure is reported, and the worker goes back new, its
        // cache empty.
        let panicked = on_a_worker(
            &workers,
            &tiles,
            |worker| {
                worker
                    .tiles
                    .get_handle_for_tile_containing(tile_id)
                    .expect("a tile");
                panic!("a half-written worker");
            },
            |message| message,
        );
        assert_eq!(panicked, "a half-written worker");
        assert_eq!(cached(&workers), 0);
    }

    #[test]
    fn a_car_drives_where_it_has_access_but_not_in_a_carpool_lane() {
        use enumset::enum_set;
        assert!(car_may_drive(enum_set!(
            Access::Auto | Access::HOV | Access::Bus
        )));
        assert!(car_may_drive(enum_set!(Access::Auto)));
        // HOV-only: a default car route never drives it, so a bus there says nothing of cars.
        assert!(!car_may_drive(enum_set!(Access::HOV | Access::Bus)));
        assert!(!car_may_drive(enum_set!(Access::Bus)));
    }

    #[test]
    fn which_edges_take_priors() {
        let cell = || {
            Some((
                TileId::try_new(7).expect("tile"),
                DistrictIndex::try_new(3).expect("district"),
            ))
        };
        let road = EdgeTraits {
            row: Some(Row::Class(TileRoadClass::Primary)),
            car_access: true,
            own_speeds: false,
            road_use: Some(RoadUse::Road),
        };
        assert_eq!(priors_of(road, cell), Ok(cell().expect("a cell")));
        // A road no car may drive, before its own speeds.
        let busway = EdgeTraits {
            car_access: false,
            own_speeds: true,
            ..road
        };
        assert_eq!(
            priors_of(busway, || panic!("not asked")),
            Err(NoPriors::NoCarAccess)
        );
        let predicted = EdgeTraits {
            own_speeds: true,
            ..road
        };
        assert_eq!(
            priors_of(predicted, || panic!("not asked")),
            Err(NoPriors::OwnSpeeds)
        );
        assert_eq!(priors_of(road, || None), Err(NoPriors::NoStartNode));
        // Motorway ramps have a row of their own, but never take the grid's priors.
        let ramp = EdgeTraits {
            row: Some(Row::MotorwayRamp),
            road_use: Some(RoadUse::Ramp),
            ..road
        };
        assert_eq!(priors_of(ramp, cell), Err(NoPriors::Use(RoadUse::Ramp)));
        let channel = EdgeTraits {
            row: None,
            road_use: Some(RoadUse::TurnChannel),
            ..road
        };
        assert_eq!(
            priors_of(channel, cell),
            Err(NoPriors::Use(RoadUse::TurnChannel))
        );
        let unknown = EdgeTraits {
            row: None,
            road_use: None,
            ..road
        };
        assert_eq!(priors_of(unknown, cell), Err(NoPriors::UnknownUse));
    }

    #[test]
    fn edge_facts_read_the_tiles() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../valhalla-graphtile/fixtures/andorra-tiles.tar");
        let tiles = TarballTileProvider::<false, false>::new_readonly(fixtures).expect("tiles");
        let ids: Vec<GraphId> = tiles.tile_ids().copied().collect();
        // Through a worker's cache, as stage 2 reads them.
        let worker = Worker::new(&tiles);
        let (mut taking, mut ramps, mut other) = (0, 0, 0);
        for tile_id in ids {
            let handle = tiles
                .get_handle_for_tile_containing(tile_id)
                .expect("a tile");
            for (index, edge) in handle.directed_edges().iter().enumerate() {
                let edge_id = tile_id
                    .with_feature_index(index as u64)
                    .expect("an edge ID");
                let facts = edge_facts(&worker.tiles, edge_id).expect("facts");
                assert_eq!(facts.class, edge.classification());
                assert_eq!(facts.default_kph, edge.speed());
                match facts.priors {
                    Ok((tile, district)) => {
                        taking += 1;
                        assert!(matches!(Row::of_edge(edge), Some(Row::Class(_))));
                        assert!(edge.forward_access().contains(Access::Auto));
                        // Andorra's 0.25° tiles: rows 529–530, columns 725–727.
                        let tile = tile.into_inner();
                        assert!(
                            (529..=530).contains(&(tile / 1_440))
                                && (725..=727).contains(&(tile % 1_440)),
                            "{tile}"
                        );
                        assert!(district.into_inner() < 16);
                    }
                    Err(NoPriors::Use(RoadUse::Ramp)) => {
                        ramps += 1;
                        assert_eq!(edge.road_use(), Ok(RoadUse::Ramp));
                    }
                    Err(_) => other += 1,
                }
            }
        }
        assert!(
            taking > 0 && ramps > 0 && other > 0,
            "{taking} {ramps} {other}"
        );
    }
}
