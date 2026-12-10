//! Matches road closures, and ramp closures, to edges, along carriageway lines.
//!
//! Only events that close something are matched: those whose effect is a closure,
//! of which there are two kinds ([`RoadEffect`]), and those that close ramps
//! ([`Event::closed_ramps`]). An event may do both, and each closure is placed on its own
//! ([`match_closures`]).
//!
//! # Lines
//!
//! A closure is placed on a carriageway line ([`crate::carriageway`]): a run of the road's
//! directed edges in one direction of travel, with the distance along it. Which direction a
//! closure closes is the direction of the line it is placed on, by construction.
//!
//! - **A feed's line.** Where a readings feed of the same provider has a line of the road in
//!   the direction wanted, and the event's point lies within
//!   [`MatchSettings::closure_search_radius_m`] of it, that line is used
//!   ([`crate::closure_lines`]).
//! - **A line between the event's two points.** Otherwise, for a stretch, or a point whose
//!   event gives an end and mileposts that say which way the road runs: the line is built
//!   from the event alone, as a line is built between two stations, with the event's start
//!   and end as the stations and its mileposts (or the length of its own line) as theirs.
//! - **A line through the event's point.** Otherwise, for a point: every road edge within the
//!   search radius, extended each way along the road ([`pieces_through`]). In one signed
//!   direction, the one that carries that direction is taken: one whose edge at the point the
//!   map signs for it (`I 5 South`), or else whose course over
//!   [`COURSE_SPAN_M`] each way of the point runs that way
//!   ([`MatchSettings::min_direction_cosine`]). None, or more than one (a collector-distributor
//!   road beside the carriageway), and nothing is closed. This is the one place a heading
//!   decides anything: an event at a point, on a road without a feed's line, gives nothing
//!   else to tell the direction by.
//!
//! Lines bridge short gaps in the road's route number as for stations, and the same edges
//! take no claims ([`NoClaim`]): a closure that lands on a bridge edge, on a parallel stretch
//! (where two roadways carry the road and nothing says which is closed), or, in one
//! direction, on an edge the other direction's line uses too, closes nothing.
//! (Closing both directions, an edge both use is closed.)
//!
//! # What is closed
//!
//! - [`RoadEffect::Closed`] with an end: in each closed direction, every edge of the line from
//!   the start's edge to the end's. The line's length between the two points must agree
//!   with the mileposts (or with the event's own line), and must not be wildly longer than
//!   the straight line.
//! - [`RoadEffect::ClosedAtStart`], or [`RoadEffect::Closed`] without an end: in each closed
//!   direction, the line's edge at the start point. In both directions, that is the edge at
//!   the point on a line through it, and the edge at the point on the nearest line through it
//!   that runs the other way.
//! - A closed off-ramp ([`Ramp`]): the first edge of the one exit ramp leaving the line, in
//!   the ramp's signed direction, whose exit number the map signs is the exit at the event's
//!   milepost (`choose_exit`), and never the road itself. The line is followed each way from
//!   the point, as long as it is the only way on along the road (`exits_along`).
//!   The ramp nearest the point is never taken for want of a number: a provider gives a closed
//!   exit its interchange's milepost, which may be nearer another interchange's ramp.
//!   Closed on-ramps aren't placed: they have no exit number to check the place by.
//!
//! An edge is closed whole: edges end at junctions, so a whole edge is the road from one
//! junction to the next, which is what a gate or a washout closes to through traffic.
//! Whatever can't be placed confidently closes nothing, and says why in its record.
//!
//! On a feed's line, the feed's stations also say where the event's milepost falls
//! ([`crate::closure_lines::KnownLine::along_of_milepost`]); the record gives the distance
//! from there to the event's point (`milepost_offset_m`), for checking by hand. It decides
//! nothing.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use valhalla_graphtile::GraphId;
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::{GraphTileProvider, GraphTileProviderError};
use valinor_live_traffic::{Direction, Event, Ramp, RampKind, RoadEffect, RoadLocation};

use crate::carriageway::{
    CarriagewayLine, LineGraph, LinePiece, LineSettings, StartFailure, TileGraph, build_line,
    pieces_through, project, signed_for,
};
use crate::chain::{Chain, Station, direction_heading_deg};
use crate::closure_lines::{KnownLines, sorted};
use crate::graph::{EdgeFacts, GraphError, heading_difference_deg, opposite, shape_length_m};
use crate::knowledge::{RoadKnowledge, RoadSpec};
use crate::line_placement::{NoClaim, no_claim_edges};
use crate::settings::MatchSettings;

/// Two lines through a point whose courses differ by at least this run opposite ways,
/// in degrees: for a closure in both directions, the line the other way.
const OPPOSITE_HEADING_DEG: f64 = 135.0;

/// A line's course at a point is taken from this far before the point along the line to this
/// far after it (less where the line ends sooner), in meters: far enough to smooth out the
/// kinks of a mapped shape, and near enough that the road's bends elsewhere don't count.
pub const COURSE_SPAN_M: f64 = 100.0;

/// Why a closure closes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The event has no road designation or no position for its start.
    Incomplete,
    /// The provider's rules don't cover the road designation.
    UnknownRoad,
    /// The event's direction is unknown.
    NoDirection,
    /// A stretch in one signed direction, with no feed's line of the road in that direction
    /// covering it, needs mileposts at both ends to tell which way that is.
    DirectionNeedsMileposts,
    /// No edge of the road within the search distance of the start (or the end).
    NoEdgeNearby,
    /// At a point in one signed direction, no line of the road through the point runs that
    /// way: none is signed for it in the map, and none whose signing gives no direction
    /// heads that way.
    NoCarriagewayInDirection,
    /// At a point in one signed direction, several lines of the road through the point run
    /// that way (two carriageways, or a fork), so which one is closed can't be told.
    SeveralCarriageways,
    /// At a point closed in both directions, no line through it runs the other way.
    OtherCarriagewayNotFound,
    /// No line along the road between the start and the end.
    NoPath,
    /// The line's length between the points contradicts the mileposts.
    LengthContradictsMileposts,
    /// The line's length between the points doesn't agree with the length of the event's
    /// own line.
    LengthContradictsGeometry,
    /// The line between the points strays from the event's own line.
    OffGeometry,
    /// The line between the points is far longer than the straight line between them.
    Detour,
    /// The closure lands on a bridge edge of its line, which isn't the road.
    OnBridge,
    /// The closure lands on a parallel stretch, where two roadways carry the road.
    OnParallel,
    /// A closure in one direction lands on an edge the other direction's line uses too.
    OnSharedEdge,
    /// A closed on-ramp: these aren't placed.
    OnRampNotPlaced,
    /// For an off-ramp: the event has no milepost to find its exit number by.
    NoMilepost,
    /// For an off-ramp: no ramp leaving the carriageway within
    /// [`MatchSettings::closure_exit_search_m`] of the point is signed with an exit number.
    NoExitSigns,
    /// For an off-ramp: ramps leaving the carriageway near the point are signed with exit
    /// numbers, and none is the exit at the event's milepost (`exit_matches_milepost`).
    NoExitMatches,
    /// For an off-ramp: several ramps leaving the carriageway near the point are signed with
    /// an exit number of the event's milepost (`9A` and `9B` for milepost 9, say).
    SeveralExitsMatch,
    /// A tile the closure needs couldn't be read: it is corrupt, or its storage failed.
    /// (A tile missing from the set is a dead end, not an error.) The error is logged.
    TilesUnreadable,
}

impl SkipReason {
    /// The reason in a few words, for reports.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Incomplete => "no road or no start position",
            Self::UnknownRoad => "unknown road designation",
            Self::NoDirection => "unknown direction",
            Self::DirectionNeedsMileposts => {
                "one signed direction, and nothing to tell which way it runs"
            }
            Self::NoEdgeNearby => "no edge of the road near the point",
            Self::NoCarriagewayInDirection => {
                "no line of the road through the point runs in the signed direction"
            }
            Self::SeveralCarriageways => {
                "several lines of the road through the point run in the signed direction"
            }
            Self::OtherCarriagewayNotFound => "the other carriageway was not found",
            Self::NoPath => "no line along the road between start and end",
            Self::LengthContradictsMileposts => "line length contradicts the mileposts",
            Self::LengthContradictsGeometry => "line length contradicts the event's line",
            Self::OffGeometry => "line strays from the event's line",
            Self::Detour => "line far longer than the straight line",
            Self::OnBridge => "lands on a bridge edge of its line, not the road",
            Self::OnParallel => "lands on a parallel stretch (two roadways carry the road)",
            Self::OnSharedEdge => "lands on an edge the other direction's line uses too",
            Self::OnRampNotPlaced => "on-ramp closures aren't placed",
            Self::NoMilepost => "no milepost to find the exit by",
            Self::NoExitSigns => "no exit near the point is signed with an exit number",
            Self::NoExitMatches => "no exit near the point is signed with the milepost's number",
            Self::SeveralExitsMatch => {
                "several exits near the point are signed with the milepost's number"
            }
            Self::TilesUnreadable => "a tile could not be read",
        }
    }

    /// Why a closure can't land on an edge that takes no claims.
    const fn landing_on(why: NoClaim) -> Self {
        match why {
            NoClaim::Bridge => Self::OnBridge,
            NoClaim::Parallel => Self::OnParallel,
            NoClaim::SharedWithOpposite => Self::OnSharedEdge,
        }
    }
}

/// How a closure was placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureKind {
    /// From the start to the end.
    Stretch,
    /// At the start point.
    Point,
    /// An off-ramp at the start point, alone.
    OffRamp,
    /// An on-ramp at the start point, alone.
    OnRamp,
}

/// Where the line a closure was placed on came from (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSource {
    /// A readings feed's line of the road and direction.
    Feed,
    /// A line built from the event's own points.
    Event,
}

/// The edges closed in one direction of travel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClosedPath {
    /// The edges, in order of travel.
    pub edges: Vec<u64>,
    /// Their total length, in meters.
    pub length_m: f64,
    /// For a stretch: the length of the line between the two points, in meters.
    pub path_m: Option<f64>,
    /// Where the line came from.
    #[serde(default)]
    pub line: Option<LineSource>,
}

/// An exit ramp leaving a carriageway, signed with exit numbers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExitSeen {
    /// The exit ramp's first edge.
    pub edge: u64,
    pub length_m: u32,
    /// The exit numbers signed on it, as the map spells them.
    pub numbers: Vec<String>,
    /// Meters along the carriageway from the event's point to where the ramp leaves it:
    /// positive in the direction of travel, negative before the point.
    pub along_m: f64,
}

/// What a closure event closes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClosureRecord {
    pub event: String,
    pub road: Option<String>,
    pub direction: Direction,
    pub kind: ClosureKind,
    pub start_milepost: Option<f64>,
    pub end_milepost: Option<f64>,
    /// Meters from the start point (and the end point, for a stretch) to the line it was
    /// placed on.
    pub start_offset_m: Option<f64>,
    pub end_offset_m: Option<f64>,
    /// What the mileposts say the stretch's length is, in meters.
    pub milepost_m: Option<f64>,
    /// The length of the event's own line, in meters, if it has one that is used.
    #[serde(default)]
    pub geometry_m: Option<f64>,
    /// The straight line from start to end, in meters.
    pub straight_m: Option<f64>,
    /// On a feed's line: meters along the line from where the event's milepost falls by the
    /// feed's stations to the event's point. For checking by hand; it decides nothing.
    #[serde(default)]
    pub milepost_offset_m: Option<f64>,
    /// For an off-ramp: the exit numbers signed on the closed exit.
    #[serde(default)]
    pub exit: Option<Vec<String>>,
    /// For an off-ramp: every exit signed with a number that leaves the carriageway within
    /// [`MatchSettings::closure_exit_search_m`] of the point, in the order found.
    #[serde(default)]
    pub exits: Vec<ExitSeen>,
    /// The closed edges, per direction of travel. Empty if the closure was skipped.
    pub paths: Vec<ClosedPath>,
    /// The shortcut edges that run over closed edges, closed with them.
    pub shortcuts: Vec<u64>,
    pub skipped: Option<SkipReason>,
}

impl ClosureRecord {
    /// Every edge the closure closes, shortcuts included.
    pub fn edges(&self) -> impl Iterator<Item = u64> + '_ {
        self.paths
            .iter()
            .flat_map(|path| path.edges.iter().copied())
            .chain(self.shortcuts.iter().copied())
    }

    fn new(event: &Event, direction: Direction, kind: ClosureKind) -> Self {
        Self {
            event: event.id.clone(),
            road: event.start.road.clone(),
            direction,
            kind,
            start_milepost: event.start.milepost,
            end_milepost: None,
            start_offset_m: None,
            end_offset_m: None,
            milepost_m: None,
            geometry_m: None,
            straight_m: None,
            milepost_offset_m: None,
            exit: None,
            exits: Vec::new(),
            paths: Vec::new(),
            shortcuts: Vec::new(),
            skipped: None,
        }
    }
}

/// Whether an event's effect closes its road.
fn closes_road(event: &Event) -> bool {
    matches!(event.effect, RoadEffect::Closed | RoadEffect::ClosedAtStart)
}

/// Whether an event closes something (its road, or a ramp) and is in force at `now`
/// (Unix seconds).
///
/// It is when its effect is a closure or it lists a closed ramp,
/// it has started (`starts_at` unset or not after `now`),
/// and it hasn't ended (`ends_at` unset or after `now`).
pub fn is_active_closure(event: &Event, now: i64) -> bool {
    (closes_road(event) || !event.closed_ramps.is_empty())
        && event.starts_at.is_none_or(|starts_at| starts_at <= now)
        && event.ends_at.is_none_or(|ends_at| ends_at > now)
}

/// What decides how an event is matched: a closure is matched again only when this changes
/// (or the feeds' lines do: see [`crate::conflator`]).
pub fn closure_key(event: &Event) -> String {
    let location = |location: &RoadLocation| {
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}",
            location.road,
            location.direction,
            location.milepost.map(f64::to_bits),
            location.lat.map(f64::to_bits),
            location.lon.map(f64::to_bits)
        )
    };
    let line: Vec<[u64; 2]> = event
        .geometry
        .iter()
        .flatten()
        .map(|point| point.map(f64::to_bits))
        .collect();
    format!(
        "{}|{:?}|{:?}|{}|{}|{line:?}",
        event.id,
        event.effect,
        event.closed_ramps,
        location(&event.start),
        event.end.as_ref().map(location).unwrap_or_default()
    )
}

/// The provider's own line for a closed stretch, if the event has a usable one:
/// two finite points at least, with some length, on an event closed from start to end.
/// The stretch is then placed by the line's two ends and checked against its length and
/// course, in place of the event's start and end locations and mileposts.
fn closed_line(event: &Event) -> Option<Vec<PointLL>> {
    if event.effect != RoadEffect::Closed {
        return None;
    }
    let line: Vec<PointLL> = event
        .geometry
        .as_ref()?
        .iter()
        .map(|&[lon, lat]| PointLL::new(lon, lat))
        .collect();
    let finite = line
        .iter()
        .all(|point| point.lng.is_finite() && point.lat.is_finite());
    (finite && line.len() >= 2 && shape_length_m(&line) > 0.0).then_some(line)
}

fn point_of(location: &RoadLocation) -> Option<PointLL> {
    match (location.lat, location.lon) {
        (Some(lat), Some(lon)) if lat.is_finite() && lon.is_finite() => {
            Some(PointLL::new(lon, lat))
        }
        _ => None,
    }
}

/// Matches every closure of an event: its road's, if its effect is a closure,
/// then each closed ramp's, once each, in the event's order. One record per closure.
/// `known` are the lines of the provider's readings feeds (none, if it has none).
///
/// The caller checks that the event is in force ([`is_active_closure`]).
///
/// A closure that can't be placed is skipped, and its record says why: a closure that needs a
/// tile that can't be read is skipped as [`SkipReason::TilesUnreadable`], and costs no other
/// closure anything.
pub fn match_closures<P: GraphTileProvider>(
    provider: &P,
    event: &Event,
    knowledge: &dyn RoadKnowledge,
    known: &[&KnownLines],
    settings: &MatchSettings,
) -> Vec<ClosureRecord> {
    let mut graph = TileGraph::new(provider);
    let mut placer = Placer {
        graph: &mut graph,
        knowledge,
        known,
        settings,
    };
    let mut records = placer.place_event(event);
    for record in &mut records {
        match shortcuts_over(provider, &record.paths) {
            Ok(shortcuts) => record.shortcuts = shortcuts,
            // Closing the edges without the shortcuts over them would close the road for some
            // routes only.
            Err(error) => unreadable(record, &error),
        }
    }
    records
}

/// Skips a closure that needs a tile that can't be read, and logs why.
fn unreadable(record: &mut ClosureRecord, error: &GraphError) {
    tracing::warn!(
        "skipping a closure of event {}: failed to {error}",
        record.event
    );
    record.paths.clear();
    record.shortcuts.clear();
    record.skipped = Some(SkipReason::TilesUnreadable);
}

/// The shortcut edges that run over the edges of closed paths, each once, in ID order.
fn shortcuts_over<P: GraphTileProvider>(
    provider: &P,
    paths: &[ClosedPath],
) -> Result<Vec<u64>, GraphError> {
    let mut shortcuts = Vec::new();
    for edge in paths.iter().flat_map(|path| &path.edges) {
        let Ok(id) = GraphId::try_from_id(*edge) else {
            continue;
        };
        match provider.get_shortcut(id) {
            Ok(Some(shortcut)) => shortcuts.push(shortcut.value()),
            Ok(None) | Err(GraphTileProviderError::TileNotAvailable(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    shortcuts.sort_unstable();
    shortcuts.dedup();
    Ok(shortcuts)
}

/// A piece of line a closure is placed on, with its edges that take no claims.
#[derive(Clone, Debug)]
struct OnPiece {
    piece: LinePiece,
    no_claim: BTreeMap<usize, NoClaim>,
    source: LineSource,
    /// For a feed's line: where the event's milepost falls along the piece, if known.
    milepost_along_m: Option<f64>,
}

/// A point placed on a piece: the edge it is on (an index into the piece's edges),
/// how far along the piece, and how far the point is from it, in meters.
#[derive(Clone, Copy, Debug, PartialEq)]
struct OnLine {
    index: usize,
    along_m: f64,
    offset_m: f64,
}

/// What a line's course says of a signed direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sense {
    /// It runs that way.
    With,
    /// It runs the opposite way.
    Against,
    /// Neither: across the direction's axis, or with no course to tell.
    Silent,
}

/// What a heading says of a signed direction: [`Sense::With`] if the cosine of the angle
/// between them is at least `min_cosine`, [`Sense::Against`] if it is at most `-min_cosine`,
/// and [`Sense::Silent`] between (a road running across its signed axis there).
fn heading_sense(heading: Option<f64>, direction: Direction, min_cosine: f64) -> Sense {
    let (Some(signed), Some(heading)) = (direction_heading_deg(direction), heading) else {
        return Sense::Silent;
    };
    let cosine = heading_difference_deg(heading, signed).to_radians().cos();
    if cosine >= min_cosine {
        Sense::With
    } else if cosine <= -min_cosine {
        Sense::Against
    } else {
        Sense::Silent
    }
}

/// The nearest point on a piece to a point: its edge, how far along, and the offset.
fn project_on<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    point: PointLL,
) -> Result<Option<OnLine>, GraphError> {
    let mut best: Option<OnLine> = None;
    for (index, edge) in piece.edges.iter().enumerate() {
        let facts = graph.facts(edge.edge)?;
        let Some((offset_m, along)) = project(point, &facts.shape) else {
            continue;
        };
        if best.is_none_or(|known| offset_m < known.offset_m) {
            best = Some(OnLine {
                index,
                along_m: edge.start_m + along * edge.length_m,
                offset_m,
            });
        }
    }
    Ok(best)
}

/// The point `along_m` along a piece (clamped to it).
fn point_along<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    along_m: f64,
) -> Result<Option<PointLL>, GraphError> {
    let Some(edge) = piece
        .edges
        .iter()
        .find(|edge| along_m <= edge.start_m + edge.length_m)
        .or(piece.edges.last())
    else {
        return Ok(None);
    };
    let fraction = if edge.length_m > 0.0 {
        (along_m - edge.start_m) / edge.length_m
    } else {
        0.0
    };
    Ok(graph.facts(edge.edge)?.point_at(fraction))
}

/// A piece's course at a point along it: the compass heading from [`COURSE_SPAN_M`] before
/// it to as far after it (less where the piece ends sooner), in degrees from north.
fn course_at<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    along_m: f64,
) -> Result<Option<f64>, GraphError> {
    let length = piece.length_m();
    let from = point_along(graph, piece, (along_m - COURSE_SPAN_M).max(0.0))?;
    let to = point_along(graph, piece, (along_m + COURSE_SPAN_M).min(length))?;
    Ok(match (from, to) {
        (Some(from), Some(to)) if from != to => Some(from.heading(to)),
        _ => None,
    })
}

/// Why the edge at a point of a piece can't be closed, if it can't. An edge shared with the
/// other direction's line is closed when both directions are (`both_ways`).
fn landing(on_piece: &OnPiece, index: usize, both_ways: bool) -> Option<SkipReason> {
    on_piece
        .no_claim
        .get(&index)
        .filter(|&&why| !(both_ways && why == NoClaim::SharedWithOpposite))
        .map(|&why| SkipReason::landing_on(why))
}

/// One edge of a piece, closed alone.
fn single(on_piece: &OnPiece, index: usize) -> ClosedPath {
    let edge = &on_piece.piece.edges[index];
    ClosedPath {
        edges: vec![edge.edge.value()],
        length_m: edge.length_m,
        path_m: None,
        line: Some(on_piece.source),
    }
}

/// The two ends of a stretch, as stations of a line built between them:
/// each point, with its distance from the first along the road in meters as its "milepost".
type Ends = [(PointLL, f64); 2];

/// What places closures: the graph, the provider's rules, the feeds' lines, and the settings.
struct Placer<'a, G> {
    graph: &'a mut G,
    knowledge: &'a dyn RoadKnowledge,
    known: &'a [&'a KnownLines],
    settings: &'a MatchSettings,
}

impl<G: LineGraph> Placer<'_, G> {
    /// Every closure of an event, as [`match_closures`] says, without the shortcuts.
    fn place_event(&mut self, event: &Event) -> Vec<ClosureRecord> {
        let mut records = Vec::with_capacity(1 + event.closed_ramps.len());
        if closes_road(event) {
            records.push(self.place_road(event));
        }
        let mut seen = HashSet::with_capacity(event.closed_ramps.len());
        for &ramp in &event.closed_ramps {
            if seen.insert(ramp) {
                records.push(self.place_ramp(event, ramp));
            }
        }
        records
    }

    /// The settings for building a line for a closure: road edges are looked for within the
    /// closure search radius, and two points are joined by a line whose length is within
    /// `join_tolerance_m` or `join_tolerance_fraction` of what they imply.
    fn line_settings(&self, join_tolerance_m: f64, join_tolerance_fraction: f64) -> LineSettings {
        LineSettings {
            candidate_radius_m: self.settings.closure_search_radius_m,
            join_tolerance_m,
            join_tolerance_fraction,
            ..self.settings.lines
        }
    }

    /// The closure of an event's road. The caller checks that its effect is a closure.
    fn place_road(&mut self, event: &Event) -> ClosureRecord {
        let end = event
            .end
            .as_ref()
            .filter(|_| event.effect == RoadEffect::Closed);
        let line = closed_line(event);
        let end_point = line
            .as_ref()
            .and_then(|line| line.last().copied())
            .or_else(|| end.and_then(point_of));
        let kind = if end_point.is_some() {
            ClosureKind::Stretch
        } else {
            ClosureKind::Point
        };
        let mut record = ClosureRecord::new(event, event.start.direction, kind);
        record.end_milepost = event.end.as_ref().and_then(|end| end.milepost);
        record.geometry_m = line.as_deref().map(shape_length_m);
        match self.close_road(event, line.as_deref(), end_point, &mut record) {
            Ok(Ok(paths)) => record.paths = paths,
            Ok(Err(reason)) => record.skipped = Some(reason),
            Err(error) => unreadable(&mut record, &error),
        }
        record
    }

    /// The closed edges of an event's road per direction of travel, or why there are none.
    fn close_road(
        &mut self,
        event: &Event,
        line: Option<&[PointLL]>,
        end_point: Option<PointLL>,
        record: &mut ClosureRecord,
    ) -> Result<Result<Vec<ClosedPath>, SkipReason>, GraphError> {
        let start_point = line
            .and_then(|line| line.first().copied())
            .or_else(|| point_of(&event.start));
        let (Some(road), Some(start)) = (event.start.road.as_deref(), start_point) else {
            return Ok(Err(SkipReason::Incomplete));
        };
        let Ok(spec) = self.knowledge.road(road) else {
            return Ok(Err(SkipReason::UnknownRoad));
        };
        let direction = event.start.direction;
        if direction == Direction::Unknown {
            return Ok(Err(SkipReason::NoDirection));
        }
        // The event's other end, if it has a position: where a stretch ends,
        // or (for a point closed in one direction) what may show the direction of travel.
        let other = end_point.or_else(|| {
            (direction != Direction::Both)
                .then(|| event.end.as_ref().and_then(point_of))
                .flatten()
        });
        let mileposts = event
            .start
            .milepost
            .zip(event.end.as_ref().and_then(|end| end.milepost))
            .filter(|(a, b)| a.is_finite() && b.is_finite() && a.to_bits() != b.to_bits());
        record.milepost_m =
            mileposts.map(|(a, b)| (a - b).abs() * self.knowledge.milepost_unit_m());
        record.straight_m = other.map(|other| start.distance(other));
        let at = Endpoints {
            road,
            spec: &spec,
            direction,
            start,
            milepost: event.start.milepost,
            other,
            mileposts,
        };
        match (record.kind, other) {
            (ClosureKind::Stretch, Some(other)) => self.close_stretch(&at, other, line, record),
            _ if direction == Direction::Both => self.close_point_both_ways(&at, record),
            _ => self.close_point_one_way(&at, record),
        }
    }

    /// A point closed in both directions: the edge at the point on a line through it, and on
    /// the line through it that runs the other way.
    fn close_point_both_ways(
        &mut self,
        at: &Endpoints<'_>,
        record: &mut ClosureRecord,
    ) -> Result<Result<Vec<ClosedPath>, SkipReason>, GraphError> {
        let pair = if let Some(pair) = self.feed_pair_at(at.spec, at.start, at.milepost)? {
            pair
        } else {
            match self.event_both_at(at.road, at.spec, at.start)? {
                Ok(pair) => pair,
                Err(reason) => return Ok(Err(reason)),
            }
        };
        record.start_offset_m = Some(pair[0].1.offset_m);
        record.milepost_offset_m = milepost_offset(&pair[0].0, pair[0].1);
        for (on_piece, on) in &pair {
            if let Some(reason) = landing(on_piece, on.index, true) {
                return Ok(Err(reason));
            }
        }
        Ok(Ok(pair
            .iter()
            .map(|(on_piece, on)| single(on_piece, on.index))
            .collect()))
    }

    /// A point closed in one signed direction: the edge at the point on the line of that
    /// direction (a feed's, one between the event's two points, or one through the point).
    fn close_point_one_way(
        &mut self,
        at: &Endpoints<'_>,
        record: &mut ClosureRecord,
    ) -> Result<Result<Vec<ClosedPath>, SkipReason>, GraphError> {
        let rising = self.knowledge.mileposts_rise(at.road, at.direction);
        let (on_piece, on) = if let Some(found) =
            self.feed_at(at.spec, at.direction, at.start, at.milepost)?
        {
            found
        } else if let (Some(other), Some((start_mp, other_mp)), Some(rising), Some(expected_m)) =
            (at.other, at.mileposts, rising, record.milepost_m)
        {
            // The mileposts say which way the road runs from the start to the other end.
            let forward = (other_mp > start_mp) == rising;
            let ends = if forward {
                [(at.start, 0.0), (other, expected_m)]
            } else {
                [(other, 0.0), (at.start, expected_m)]
            };
            let expected = (expected_m, SkipReason::LengthContradictsMileposts);
            let budget_m = self.budget_m(at.start.distance(other));
            let (on_piece, first, last) = match self.event_between(
                at.road,
                at.spec,
                at.direction,
                ends,
                Some(expected),
                budget_m,
            )? {
                Ok(found) => found,
                Err(reason) => return Ok(Err(reason)),
            };
            if let Err(reason) =
                self.check_stretch(&on_piece, first, last, Some(expected), None, budget_m)?
            {
                return Ok(Err(reason));
            }
            let (start_on, other_on) = if forward {
                (first, last)
            } else {
                (last, first)
            };
            record.end_offset_m = Some(other_on.offset_m);
            (on_piece, start_on)
        } else {
            match self.event_at(at.road, at.spec, at.direction, at.start)? {
                Ok(found) => found,
                Err(reason) => return Ok(Err(reason)),
            }
        };
        record.start_offset_m = Some(on.offset_m);
        record.milepost_offset_m = milepost_offset(&on_piece, on);
        if let Some(reason) = landing(&on_piece, on.index, false) {
            return Ok(Err(reason));
        }
        Ok(Ok(vec![single(&on_piece, on.index)]))
    }

    /// The longest a stretch's line may be, for points `straight_m` apart, in meters.
    fn budget_m(&self, straight_m: f64) -> f64 {
        (straight_m * self.settings.closure_max_detour_factor)
            .max(straight_m + 2.0 * self.settings.gap_length_tolerance_m)
    }

    /// A stretch closed from the start to the other end: in each closed direction, the edges
    /// of the line from the one's edge to the other's.
    fn close_stretch(
        &mut self,
        at: &Endpoints<'_>,
        other: PointLL,
        line: Option<&[PointLL]>,
        record: &mut ClosureRecord,
    ) -> Result<Result<Vec<ClosedPath>, SkipReason>, GraphError> {
        // The line's length against the event's own line, or else its mileposts.
        let expected = record
            .geometry_m
            .map(|length| (length, SkipReason::LengthContradictsGeometry))
            .or(record
                .milepost_m
                .map(|length| (length, SkipReason::LengthContradictsMileposts)));
        let budget_m = self.budget_m(at.start.distance(other));
        let expected_m = expected.map_or(0.0, |(length, _)| length);
        // Each sense of travel to close: from the start to the other end, or back.
        let mut senses: Vec<(PointLL, PointLL)> = Vec::with_capacity(2);
        let mut found = Vec::with_capacity(2);
        if at.direction == Direction::Both {
            senses.extend([(at.start, other), (other, at.start)]);
        } else if let Some(on_feed) =
            self.feed_between(at.spec, Some(at.direction), at.start, other)?
        {
            found.push((on_feed, true));
        } else if let Some(on_feed) =
            self.feed_between(at.spec, Some(at.direction), other, at.start)?
        {
            found.push((on_feed, false));
        } else {
            // Without a feed's line, the mileposts say which way the direction runs.
            let (Some((start_mp, other_mp)), Some(rising)) = (
                at.mileposts,
                self.knowledge.mileposts_rise(at.road, at.direction),
            ) else {
                return Ok(Err(SkipReason::DirectionNeedsMileposts));
            };
            if (other_mp > start_mp) == rising {
                senses.push((at.start, other));
            } else {
                senses.push((other, at.start));
            }
        }
        for (from, to) in senses {
            let on_feed = if at.direction == Direction::Both {
                self.feed_between(at.spec, None, from, to)?
            } else {
                None
            };
            let on_line = if let Some(on_feed) = on_feed {
                on_feed
            } else {
                match self.event_between(
                    at.road,
                    at.spec,
                    at.direction,
                    [(from, 0.0), (to, expected_m)],
                    expected,
                    budget_m,
                )? {
                    Ok(on_line) => on_line,
                    Err(reason) => return Ok(Err(reason)),
                }
            };
            found.push((on_line, from == at.start));
        }
        let mut paths = Vec::with_capacity(found.len());
        for ((on_piece, first, last), from_start) in found {
            let (start_on, other_on) = if from_start {
                (first, last)
            } else {
                (last, first)
            };
            record.start_offset_m.get_or_insert(start_on.offset_m);
            record.end_offset_m.get_or_insert(other_on.offset_m);
            match self.check_stretch(&on_piece, first, last, expected, line, budget_m)? {
                Ok(()) => {}
                Err(reason) => return Ok(Err(reason)),
            }
            let both_ways = at.direction == Direction::Both;
            if let Some(reason) =
                (first.index..=last.index).find_map(|index| landing(&on_piece, index, both_ways))
            {
                return Ok(Err(reason));
            }
            let edges = &on_piece.piece.edges[first.index..=last.index];
            paths.push(ClosedPath {
                edges: edges.iter().map(|edge| edge.edge.value()).collect(),
                length_m: edges.iter().map(|edge| edge.length_m).sum(),
                path_m: Some(last.along_m - first.along_m),
                line: Some(on_piece.source),
            });
        }
        Ok(Ok(paths))
    }

    /// Whether a stretch of line from `first` to `last` is one to close: forward along the
    /// line, as long as the event's own line or mileposts say (`expected`), along the event's
    /// line if it has one, and not wildly longer than the straight line (`budget_m`).
    fn check_stretch(
        &mut self,
        on_piece: &OnPiece,
        first: OnLine,
        last: OnLine,
        expected: Option<(f64, SkipReason)>,
        line: Option<&[PointLL]>,
        budget_m: f64,
    ) -> Result<Result<(), SkipReason>, GraphError> {
        let path_m = last.along_m - first.along_m;
        if path_m <= 0.0 {
            return Ok(Err(SkipReason::NoPath));
        }
        if let Some((expected_m, reason)) = expected {
            let difference = (path_m - expected_m).abs();
            if difference > self.settings.gap_length_tolerance_m
                && difference > self.settings.closure_length_tolerance_fraction * expected_m
            {
                return Ok(Err(reason));
            }
        }
        // Every edge of the stretch lies along the event's line.
        if let Some(line) = line {
            for edge in &on_piece.piece.edges[first.index..=last.index] {
                let middle = self.graph.facts(edge.edge)?.point_at(0.5);
                let strays = middle
                    .and_then(|middle| middle.closest_point(line))
                    .is_none_or(|(_, distance_m, _)| {
                        distance_m > self.settings.gap_length_tolerance_m
                    });
                if strays {
                    return Ok(Err(SkipReason::OffGeometry));
                }
            }
        }
        if path_m > budget_m {
            return Ok(Err(SkipReason::Detour));
        }
        Ok(Ok(()))
    }

    /// The closure of one of an event's ramps.
    fn place_ramp(&mut self, event: &Event, ramp: Ramp) -> ClosureRecord {
        let kind = match ramp.kind {
            RampKind::OffRamp => ClosureKind::OffRamp,
            RampKind::OnRamp => ClosureKind::OnRamp,
        };
        let mut record = ClosureRecord::new(event, ramp.direction, kind);
        let outcome = match ramp.kind {
            RampKind::OffRamp => self.close_exit(event, ramp, &mut record),
            RampKind::OnRamp => Ok(Err(SkipReason::OnRampNotPlaced)),
        };
        match outcome {
            Ok(Ok(path)) => record.paths = vec![path],
            Ok(Err(reason)) => record.skipped = Some(reason),
            Err(error) => unreadable(&mut record, &error),
        }
        record
    }

    /// Closes an off-ramp of the event's road: the first edge of the one exit ramp that leaves
    /// the road's line in the ramp's signed direction, within
    /// [`MatchSettings::closure_exit_search_m`] of the event's point along it,
    /// and whose exit number the map signs is the exit at the event's milepost.
    ///
    /// The line is that of the ramp's direction at the point (a feed's, or one through the
    /// point); it is followed each way from there ([`exits_along`]), and the exit is then
    /// chosen by [`choose_exit`]. The edge closed is the ramp's first, which is enough to keep
    /// traffic off the ramp, whatever lies beyond (a fork to both directions of a cross
    /// street, say).
    fn close_exit(
        &mut self,
        event: &Event,
        ramp: Ramp,
        record: &mut ClosureRecord,
    ) -> Result<Result<ClosedPath, SkipReason>, GraphError> {
        let (Some(road), Some(point)) = (event.start.road.as_deref(), point_of(&event.start))
        else {
            return Ok(Err(SkipReason::Incomplete));
        };
        let Ok(spec) = self.knowledge.road(road) else {
            return Ok(Err(SkipReason::UnknownRoad));
        };
        if matches!(ramp.direction, Direction::Both | Direction::Unknown) {
            return Ok(Err(SkipReason::NoDirection));
        }
        let Some(milepost) = event
            .start
            .milepost
            .filter(|milepost| milepost.is_finite() && *milepost >= 0.0)
        else {
            return Ok(Err(SkipReason::NoMilepost));
        };
        let (on_piece, on) =
            if let Some(found) = self.feed_at(&spec, ramp.direction, point, Some(milepost))? {
                found
            } else {
                match self.event_at(road, &spec, ramp.direction, point)? {
                    Ok(found) => found,
                    Err(reason) => return Ok(Err(reason)),
                }
            };
        record.start_offset_m = Some(on.offset_m);
        record.milepost_offset_m = milepost_offset(&on_piece, on);
        // The ramp, not the road, is closed: an edge the other direction uses too is no matter.
        if let Some(reason) = landing(&on_piece, on.index, true) {
            return Ok(Err(reason));
        }
        record.exits = exits_along(
            self.graph,
            &on_piece.piece,
            on,
            &spec,
            ramp.direction,
            self.settings.closure_exit_search_m,
        )?;
        let chosen = match choose_exit(&record.exits, milepost) {
            Ok(chosen) => chosen.clone(),
            Err(reason) => return Ok(Err(reason)),
        };
        record.exit = Some(chosen.numbers);
        Ok(Ok(ClosedPath {
            edges: vec![chosen.edge],
            length_m: f64::from(chosen.length_m),
            path_m: None,
            line: Some(on_piece.source),
        }))
    }

    /// The nearest piece of a feed's line of the road in a direction to a point, within the
    /// search radius, and the point on it.
    fn feed_at(
        &mut self,
        spec: &RoadSpec,
        direction: Direction,
        point: PointLL,
        milepost: Option<f64>,
    ) -> Result<Option<(OnPiece, OnLine)>, GraphError> {
        let numbers = sorted(&spec.route_numbers);
        let radius_m = self.settings.closure_search_radius_m;
        let known = self.known;
        let mut best = None;
        for line in known.iter().flat_map(|known| known.lines()) {
            if line.route_numbers != numbers || line.direction != direction {
                continue;
            }
            for (k, piece) in line.pieces.iter().enumerate() {
                let Some(on) = project_on(self.graph, piece, point)? else {
                    continue;
                };
                let nearer = best
                    .as_ref()
                    .is_none_or(|(_, _, known): &(_, _, OnLine)| on.offset_m < known.offset_m);
                if on.offset_m <= radius_m && nearer {
                    best = Some((line, k, on));
                }
            }
        }
        Ok(best.map(|(line, k, on)| {
            (
                OnPiece {
                    piece: line.pieces[k].clone(),
                    no_claim: line.no_claim.get(k).cloned().unwrap_or_default(),
                    source: LineSource::Feed,
                    milepost_along_m: milepost
                        .filter(|milepost| milepost.is_finite())
                        .and_then(|milepost| line.along_of_milepost(k, milepost)),
                },
                on,
            )
        }))
    }

    /// Feed lines of the road in two opposite directions that both cover a point.
    fn feed_pair_at(
        &mut self,
        spec: &RoadSpec,
        point: PointLL,
        milepost: Option<f64>,
    ) -> Result<Option<[(OnPiece, OnLine); 2]>, GraphError> {
        for (one, other) in [
            (Direction::Northbound, Direction::Southbound),
            (Direction::Eastbound, Direction::Westbound),
        ] {
            if let Some(one) = self.feed_at(spec, one, point, milepost)?
                && let Some(other) = self.feed_at(spec, other, point, milepost)?
            {
                return Ok(Some([one, other]));
            }
        }
        Ok(None)
    }

    /// A piece of a feed's line of the road (in `direction`, or any) on which both points lie
    /// within the search radius, `from` before `to`, and the points on it.
    ///
    /// A point within the search radius of a junction at the stretch's outer side is put at
    /// the junction, on the stretch's side ([`tighten`]): as a line built between the two
    /// points would end, so that a point a few meters past the junction where an edge many
    /// kilometers long starts doesn't close that edge.
    fn feed_between(
        &mut self,
        spec: &RoadSpec,
        direction: Option<Direction>,
        from: PointLL,
        to: PointLL,
    ) -> Result<Option<(OnPiece, OnLine, OnLine)>, GraphError> {
        let numbers = sorted(&spec.route_numbers);
        let radius_m = self.settings.closure_search_radius_m;
        let known = self.known;
        let mut best = None;
        for line in known.iter().flat_map(|known| known.lines()) {
            if line.route_numbers != numbers || direction.is_some_and(|d| d != line.direction) {
                continue;
            }
            for (k, piece) in line.pieces.iter().enumerate() {
                let (Some(first), Some(last)) = (
                    project_on(self.graph, piece, from)?,
                    project_on(self.graph, piece, to)?,
                ) else {
                    continue;
                };
                let offset_m = first.offset_m + last.offset_m;
                let better = best
                    .as_ref()
                    .is_none_or(|&(known_m, _, _, _, _): &(f64, _, _, _, _)| offset_m < known_m);
                if first.offset_m <= radius_m
                    && last.offset_m <= radius_m
                    && first.along_m < last.along_m
                    && better
                {
                    best = Some((offset_m, line, k, first, last));
                }
            }
        }
        let Some((_, line, k, first, last)) = best else {
            return Ok(None);
        };
        let (first, last) = tighten(
            self.graph,
            &line.pieces[k],
            first,
            last,
            [from, to],
            radius_m,
        )?;
        Ok(Some((
            OnPiece {
                piece: line.pieces[k].clone(),
                no_claim: line.no_claim.get(k).cloned().unwrap_or_default(),
                source: LineSource::Feed,
                milepost_along_m: None,
            },
            first,
            last,
        )))
    }

    /// The pieces of the road through a point, extended each way along the road
    /// ([`pieces_through`]), with the point on each, and those that carry `direction`:
    /// signed for it in the map at the point, or else running that way there.
    fn carrying_at(
        &mut self,
        road: &str,
        spec: &RoadSpec,
        direction: Direction,
        point: PointLL,
    ) -> Result<(bool, Vec<(LinePiece, OnLine)>), GraphError> {
        let chain = chain(road, spec, direction, &[(point, 0.0)]);
        let settings = self.line_settings(
            self.settings.lines.join_tolerance_m,
            self.settings.lines.join_tolerance_fraction,
        );
        let pieces = pieces_through(
            self.graph,
            &chain,
            self.settings.closure_exit_search_m,
            &settings,
        )?;
        let any = !pieces.is_empty();
        let mut carrying = Vec::new();
        for piece in pieces {
            let on = on_line(&piece.joined[0]);
            let facts = self.graph.facts(piece.edges[on.index].edge)?;
            let sense = if signed_for(&facts, &spec.route_numbers, direction) {
                Sense::With
            } else {
                let course = course_at(self.graph, &piece, on.along_m)?;
                heading_sense(course, direction, self.settings.min_direction_cosine)
            };
            if sense == Sense::With {
                carrying.push((piece, on));
            }
        }
        Ok((any, carrying))
    }

    /// Whether any edge of the road, in whichever direction it is signed, lies within the
    /// search radius of a point.
    fn any_road_at(
        &mut self,
        road: &str,
        spec: &RoadSpec,
        point: PointLL,
    ) -> Result<bool, GraphError> {
        let chain = chain(road, spec, Direction::Both, &[(point, 0.0)]);
        let settings = self.line_settings(
            self.settings.lines.join_tolerance_m,
            self.settings.lines.join_tolerance_fraction,
        );
        Ok(!pieces_through(self.graph, &chain, 0.0, &settings)?.is_empty())
    }

    /// The one line through a point that carries a signed direction there, and the point on
    /// it, with the edges the other direction's lines through the point use too.
    fn event_at(
        &mut self,
        road: &str,
        spec: &RoadSpec,
        direction: Direction,
        point: PointLL,
    ) -> Result<Result<(OnPiece, OnLine), SkipReason>, GraphError> {
        let (any, mut carrying) = self.carrying_at(road, spec, direction, point)?;
        let (piece, on) = match carrying.len() {
            0 if any || self.any_road_at(road, spec, point)? => {
                return Ok(Err(SkipReason::NoCarriagewayInDirection));
            }
            0 => return Ok(Err(SkipReason::NoEdgeNearby)),
            1 => carrying.remove(0),
            _ => return Ok(Err(SkipReason::SeveralCarriageways)),
        };
        let (_, against) = self.carrying_at(road, spec, opposite(direction), point)?;
        let opposite_edges: HashSet<GraphId> = against
            .iter()
            .flat_map(|(piece, _)| piece.edges.iter().map(|edge| edge.edge))
            .collect();
        Ok(Ok((
            event_piece(road, spec, direction, piece, Some(&opposite_edges)),
            on,
        )))
    }

    /// For a point closed in both directions: the line through the point nearest it, and the
    /// nearest line through it whose course runs the other way, with the point on each.
    fn event_both_at(
        &mut self,
        road: &str,
        spec: &RoadSpec,
        point: PointLL,
    ) -> Result<Result<[(OnPiece, OnLine); 2], SkipReason>, GraphError> {
        let chain = chain(road, spec, Direction::Both, &[(point, 0.0)]);
        let settings = self.line_settings(
            self.settings.lines.join_tolerance_m,
            self.settings.lines.join_tolerance_fraction,
        );
        let mut pieces = pieces_through(
            self.graph,
            &chain,
            self.settings.closure_exit_search_m,
            &settings,
        )?
        .into_iter();
        let Some(nearest) = pieces.next() else {
            return Ok(Err(SkipReason::NoEdgeNearby));
        };
        let nearest_on = on_line(&nearest.joined[0]);
        let course = course_at(self.graph, &nearest, nearest_on.along_m)?;
        let mut other = None;
        for piece in pieces {
            let on = on_line(&piece.joined[0]);
            let other_course = course_at(self.graph, &piece, on.along_m)?;
            if let (Some(a), Some(b)) = (course, other_course)
                && heading_difference_deg(a, b) >= OPPOSITE_HEADING_DEG
            {
                other = Some((piece, on));
                break;
            }
        }
        let Some((other, other_on)) = other else {
            return Ok(Err(SkipReason::OtherCarriagewayNotFound));
        };
        Ok(Ok([
            (
                event_piece(road, spec, Direction::Both, nearest, None),
                nearest_on,
            ),
            (
                event_piece(road, spec, Direction::Both, other, None),
                other_on,
            ),
        ]))
    }

    /// A line built between an event's two points in order of travel (`ends`), as between two
    /// stations, and the two points on it.
    ///
    /// The line's length must agree with `expected` (the event's own line or its mileposts,
    /// within [`MatchSettings::gap_length_tolerance_m`] or
    /// [`MatchSettings::closure_length_tolerance_fraction`]); without either, it must be no
    /// longer than `budget_m`. In one direction, the edges the line of the other direction
    /// between the same points uses too take no claims.
    fn event_between(
        &mut self,
        road: &str,
        spec: &RoadSpec,
        direction: Direction,
        ends: Ends,
        expected: Option<(f64, SkipReason)>,
        budget_m: f64,
    ) -> Result<Result<(OnPiece, OnLine, OnLine), SkipReason>, GraphError> {
        // Distances along the road in meters stand for mileposts (a unit of one meter).
        let (ends, settings) = if expected.is_some() {
            (
                ends,
                self.line_settings(
                    self.settings.gap_length_tolerance_m,
                    self.settings.closure_length_tolerance_fraction,
                ),
            )
        } else {
            (
                [(ends[0].0, 0.0), (ends[1].0, budget_m / 2.0)],
                self.line_settings(budget_m / 2.0, 0.0),
            )
        };
        let built = build_line(
            self.graph,
            &chain(road, spec, direction, &ends),
            1.0,
            &settings,
        )?;
        let Some(piece) = built
            .pieces
            .into_iter()
            .find(|piece| piece.joined[0].station == 0 && piece.joined[1].station == 1)
        else {
            if built
                .start_failures
                .iter()
                .any(|(_, failure)| *failure == StartFailure::NoEdgeNear)
            {
                return Ok(Err(SkipReason::NoEdgeNearby));
            }
            // Is there a line at all, whatever its length?
            let Some((_, reason)) = expected else {
                return Ok(Err(SkipReason::NoPath));
            };
            let loose = build_line(
                self.graph,
                &chain(road, spec, direction, &[(ends[0].0, 0.0), (ends[1].0, 0.0)]),
                1.0,
                &self.line_settings(budget_m, 0.0),
            )?;
            return Ok(Err(if loose.pieces.is_empty() {
                SkipReason::NoPath
            } else {
                reason
            }));
        };
        let opposite_edges: Option<HashSet<GraphId>> = if direction == Direction::Both {
            None
        } else {
            let against = build_line(
                self.graph,
                &chain(
                    road,
                    spec,
                    opposite(direction),
                    &[(ends[1].0, 0.0), (ends[0].0, ends[1].1)],
                ),
                1.0,
                &settings,
            )?;
            Some(
                against
                    .pieces
                    .iter()
                    .flat_map(|piece| piece.edges.iter().map(|edge| edge.edge))
                    .collect(),
            )
        };
        let (first, last) = (on_line(&piece.joined[0]), on_line(&piece.joined[1]));
        Ok(Ok((
            event_piece(road, spec, direction, piece, opposite_edges.as_ref()),
            first,
            last,
        )))
    }
}

/// The two ends of a stretch on a piece, each moved inward to the nearest junction within
/// `radius_m` of its point, edge by edge, as long as it is: the stretch's first edge is then
/// the first whose start is farther than that from the start point, or the start point's own
/// edge, and its last likewise.
fn tighten<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    mut first: OnLine,
    mut last: OnLine,
    [from, to]: [PointLL; 2],
    radius_m: f64,
) -> Result<(OnLine, OnLine), GraphError> {
    while first.index < last.index {
        let along_m = piece.edges[first.index + 1].start_m;
        let Some(junction) = point_along(graph, piece, along_m)? else {
            break;
        };
        let offset_m = junction.distance(from);
        if offset_m > radius_m {
            break;
        }
        first = OnLine {
            index: first.index + 1,
            along_m,
            offset_m,
        };
    }
    while last.index > first.index {
        let before = &piece.edges[last.index - 1];
        let along_m = before.start_m + before.length_m;
        let Some(junction) = point_along(graph, piece, along_m)? else {
            break;
        };
        let offset_m = junction.distance(to);
        if offset_m > radius_m {
            break;
        }
        last = OnLine {
            index: last.index - 1,
            along_m,
            offset_m,
        };
    }
    Ok((first, last))
}

/// What places a road's closure: the road, its direction, and the event's points.
struct Endpoints<'a> {
    road: &'a str,
    spec: &'a RoadSpec,
    direction: Direction,
    start: PointLL,
    milepost: Option<f64>,
    other: Option<PointLL>,
    /// The start's and the other end's mileposts, where both are given and differ.
    mileposts: Option<(f64, f64)>,
}

/// A chain of an event's points, to build a line by.
fn chain(road: &str, spec: &RoadSpec, direction: Direction, ends: &[(PointLL, f64)]) -> Chain {
    Chain {
        road: road.to_owned(),
        direction,
        spec: spec.clone(),
        stations: ends
            .iter()
            .zip(["start", "end"])
            .map(|(&(position, milepost), id)| Station {
                id: id.to_owned(),
                milepost,
                position,
                description: None,
                milepost_doubt: None,
            })
            .collect(),
    }
}

/// A point on a line, as placed by the line's builder.
const fn on_line(at: &crate::carriageway::StationOnLine) -> OnLine {
    OnLine {
        index: at.edge_index,
        along_m: at.along_m,
        offset_m: at.offset_m,
    }
}

/// A piece built from an event, with the edges that take no claims on it
/// (those of `opposite_edges` among them).
fn event_piece(
    road: &str,
    spec: &RoadSpec,
    direction: Direction,
    piece: LinePiece,
    opposite_edges: Option<&HashSet<GraphId>>,
) -> OnPiece {
    let line = CarriagewayLine {
        chain: chain(road, spec, direction, &[]),
        pieces: vec![piece],
        start_failures: Vec::new(),
        refused: Vec::new(),
    };
    let no_claim = no_claim_edges(&line, opposite_edges)
        .into_iter()
        .next()
        .unwrap_or_default();
    OnPiece {
        piece: line
            .pieces
            .into_iter()
            .next()
            .unwrap_or_else(|| unreachable!("the line was made with one piece")),
        no_claim,
        source: LineSource::Event,
        milepost_along_m: None,
    }
}

/// Meters along a feed's line between where the event's milepost falls and its point.
fn milepost_offset(on_piece: &OnPiece, on: OnLine) -> Option<f64> {
    on_piece
        .milepost_along_m
        .map(|along_m| (on.along_m - along_m).abs())
}

/// Notes a ramp leaving the carriageway `along_m` from the point, if it is signed with an
/// exit number.
fn note_exit<G: LineGraph>(
    graph: &mut G,
    ramp: &EdgeFacts,
    along_m: f64,
    exits: &mut Vec<ExitSeen>,
) -> Result<(), GraphError> {
    let numbers = graph.exit_numbers(ramp.id)?;
    if !numbers.is_empty() && exits.iter().all(|exit| exit.edge != ramp.id.value()) {
        exits.push(ExitSeen {
            edge: ramp.id.value(),
            length_m: ramp.length_m,
            numbers,
            along_m,
        });
    }
    Ok(())
}

/// The exits signed with a number that leave a line within `reach_m` of a point on it,
/// each way: downstream from the end of the point's edge, then upstream from its start.
///
/// The walk goes from edge to edge as long as there is one way on along the road's general
/// carriageway in the signed direction ([`EdgeFacts::is_carriageway_of`]), and, while on the
/// line, that way is the line's next edge. It stops where the carriageway forks or merges
/// (two ways on, a junction with another branch of the road), where it crosses a bridge of
/// the line (no way on along the road), and where the line goes on along another edge, so an
/// exit beyond is never seen. Where the line ends first (a feed's line ends a little past its
/// last station, at a state line, say), the walk goes on along the carriageway alone.
/// An exit is any drivable link (a `*_link` way in the map) that leaves a node of the walk.
fn exits_along<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    on: OnLine,
    spec: &RoadSpec,
    direction: Direction,
    reach_m: f64,
) -> Result<Vec<ExitSeen>, GraphError> {
    let on_carriageway = |facts: &EdgeFacts| {
        !facts.shortcut
            && facts.drivable
            && facts.is_carriageway_of(&spec.route_numbers, Some(direction))
    };
    let is_exit = |facts: &EdgeFacts| facts.link && facts.drivable && !facts.shortcut;
    let mut exits = Vec::new();
    let first = piece.edges[on.index].edge;

    // Downstream: the end node of each edge.
    let mut walked: HashSet<GraphId> = HashSet::from([first]);
    let mut edge = first;
    let mut k = Some(on.index);
    let mut along_m = piece.edges[on.index].start_m + piece.edges[on.index].length_m - on.along_m;
    while along_m <= reach_m {
        let end_node = graph.facts(edge)?.end_node;
        let back = graph.opposing(edge)?;
        let mut next = Vec::new();
        for &id in graph.leaving(end_node)?.iter() {
            if Some(id) == back || id == edge {
                continue;
            }
            let facts = graph.facts(id)?;
            if is_exit(&facts) {
                note_exit(graph, &facts, along_m, &mut exits)?;
            } else if on_carriageway(&facts) {
                next.push(id);
            }
        }
        let [only] = next.as_slice() else {
            break;
        };
        if let Some(index) = k {
            k = match piece.edges.get(index + 1) {
                Some(after) if after.edge == *only => Some(index + 1),
                Some(_) => break,
                None => None,
            };
        }
        if !walked.insert(*only) {
            break;
        }
        edge = *only;
        along_m += f64::from(graph.facts(edge)?.length_m);
    }

    // Upstream: the start node of each edge, where the edge before it ends.
    let mut walked: HashSet<GraphId> = HashSet::from([first]);
    let mut edge = first;
    let mut k = Some(on.index);
    let mut along_m = on.along_m - piece.edges[on.index].start_m;
    while along_m <= reach_m {
        let Some(back) = graph.opposing(edge)? else {
            break;
        };
        let start_node = graph.facts(back)?.end_node;
        let mut previous = Vec::new();
        for &id in graph.leaving(start_node)?.iter() {
            if id == edge {
                continue;
            }
            let facts = graph.facts(id)?;
            if is_exit(&facts) {
                note_exit(graph, &facts, -along_m, &mut exits)?;
            }
            // The edges ending here run the other way along the edges leaving it.
            let Some(into) = graph.opposing(id)? else {
                continue;
            };
            if on_carriageway(&*graph.facts(into)?) {
                previous.push(into);
            }
        }
        let [only] = previous.as_slice() else {
            break;
        };
        if let Some(index) = k {
            k = match index.checked_sub(1).map(|j| &piece.edges[j]) {
                Some(before) if before.edge == *only => Some(index - 1),
                Some(_) => break,
                None => None,
            };
        }
        if !walked.insert(*only) {
            break;
        }
        edge = *only;
        along_m += f64::from(graph.facts(edge)?.length_m);
    }
    Ok(exits)
}

/// The whole numbers of an exit number on a sign: `9` of `9`, `9A`, or `Exit 9b`, and both of
/// `9A;10` (a sign the map gives two numbers). A part that isn't a whole number of up to four
/// digits, followed by at most one letter, has none (`9-10`, `A`, `9AB`).
fn exit_whole_numbers(exit: &str) -> impl Iterator<Item = u32> + '_ {
    exit.split(';').filter_map(|part| {
        let part = part.trim();
        let part = part
            .get(..4)
            .filter(|word| word.eq_ignore_ascii_case("exit"))
            .and_then(|word| part.get(word.len()..))
            .map_or(part, str::trim_start);
        let digits = part
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(part.len());
        let (number, suffix) = part.split_at(digits);
        let suffix_fits = suffix.is_empty()
            || (suffix.len() == 1 && suffix.chars().all(|c| c.is_ascii_alphabetic()));
        (!number.is_empty() && number.len() <= 4 && suffix_fits)
            .then(|| number.parse().ok())
            .flatten()
    })
}

/// Whether an exit number on a sign is the exit at a milepost.
///
/// US states, Oregon among them, number an exit by the milepost of its interchange,
/// but whether a fractional milepost is rounded or cut to the exit number varies,
/// and a provider's milepost for the interchange may be on either side of it.
/// So an exit number matches a milepost when its whole number (without a letter suffix,
/// see [`exit_whole_numbers`]) is within one of it, strictly: milepost 9.00 matches exits `9`,
/// `9A`, and `9B`, and not `8` or `10`; milepost 8.6 matches `8` and `9`.
/// A milepost that matches two exits near the point is refused ([`choose_exit`]),
/// which is what keeps this loose rule from closing the wrong one.
fn exit_matches_milepost(exit: &str, milepost: f64) -> bool {
    exit_whole_numbers(exit).any(|number| (f64::from(number) - milepost).abs() < 1.0)
}

/// The exit at a milepost among the numbered exits near the point: the one exit with a number
/// that matches it ([`exit_matches_milepost`]), or why there is none.
fn choose_exit(exits: &[ExitSeen], milepost: f64) -> Result<&ExitSeen, SkipReason> {
    if exits.is_empty() {
        return Err(SkipReason::NoExitSigns);
    }
    let matching: Vec<&ExitSeen> = exits
        .iter()
        .filter(|exit| {
            exit.numbers
                .iter()
                .any(|number| exit_matches_milepost(number, milepost))
        })
        .collect();
    match matching.as_slice() {
        [] => Err(SkipReason::NoExitMatches),
        [one] => Ok(one),
        _ => Err(SkipReason::SeveralExitsMatch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closure_lines::KnownLine;
    use crate::knowledge::Wsdot;
    use crate::test_graph::{self, RAMP, SR_99, TestGraph};
    use valinor_live_traffic::EventCategory;

    fn event(effect: RoadEffect, starts_at: Option<i64>, ends_at: Option<i64>) -> Event {
        Event {
            id: "1".to_owned(),
            category: EventCategory::Closure,
            provider_category: None,
            effect,
            closed_ramps: Vec::new(),
            priority: None,
            start: RoadLocation {
                road: Some("020".to_owned()),
                direction: Direction::Both,
                milepost: Some(134.0),
                lat: Some(48.7),
                lon: Some(-121.0),
                description: None,
            },
            end: None,
            starts_at,
            ends_at,
            updated_at: None,
            headline: None,
            description: None,
            geometry: None,
        }
    }

    #[test]
    fn exit_numbers_are_read_with_or_without_a_letter() {
        let numbers = |exit| exit_whole_numbers(exit).collect::<Vec<_>>();
        assert_eq!(numbers("9"), [9]);
        assert_eq!(numbers("302B"), [302]);
        assert_eq!(numbers("9a"), [9]);
        assert_eq!(numbers(" Exit 9 "), [9]);
        assert_eq!(numbers("exit 12B"), [12]);
        assert_eq!(numbers("9A;10"), [9, 10]);
        assert_eq!(numbers("9A; 9B"), [9, 9]);
        // Anything else has no number.
        for unreadable in [
            "", "A", "9AB", "9-10", "9 A", "12345", "Exit", "I-405", "1.5", "-9",
        ] {
            assert!(numbers(unreadable).is_empty(), "{unreadable:?}");
        }
    }

    #[test]
    fn an_exit_matches_a_milepost_within_one() {
        assert!(exit_matches_milepost("9", 9.0));
        assert!(exit_matches_milepost("9A", 9.0));
        assert!(exit_matches_milepost("9B", 9.99));
        assert!(exit_matches_milepost("9", 8.01));
        assert!(exit_matches_milepost("301", 301.99));
        assert!(exit_matches_milepost("302A", 301.99));
        assert!(!exit_matches_milepost("8", 9.0));
        assert!(!exit_matches_milepost("10", 9.0));
        assert!(!exit_matches_milepost("300", 301.99));
        assert!(!exit_matches_milepost("9-10", 9.0));
        assert!(exit_matches_milepost("8;9", 9.0));
    }

    fn exit(edge: u64, numbers: &[&str], along_m: f64) -> ExitSeen {
        ExitSeen {
            edge,
            length_m: 60,
            numbers: numbers.iter().map(|&number| number.to_owned()).collect(),
            along_m,
        }
    }

    #[test]
    fn the_exit_is_the_one_signed_with_the_mileposts_number() {
        let chosen =
            |exits: &[ExitSeen], milepost| choose_exit(exits, milepost).map(|exit| exit.edge);
        // I-205 southbound at ODOT's milepost 9.00: exit 8 leaves 14 m from the point,
        // exit 9 900 m before it. Exit 9 is closed, never the nearer exit 8.
        let i205 = [exit(1, &["8"], 14.0), exit(2, &["9"], -905.0)];
        assert_eq!(chosen(&i205, 9.0), Ok(2));
        assert_eq!(chosen(&i205, 8.0), Ok(1));
        // Between the two numbers, both match: refused, not told apart by distance.
        assert_eq!(chosen(&i205, 8.6), Err(SkipReason::SeveralExitsMatch));
        // Two exits of one number with letters: refused.
        let lettered = [exit(3, &["9A"], -300.0), exit(4, &["9B"], 200.0)];
        assert_eq!(chosen(&lettered, 9.0), Err(SkipReason::SeveralExitsMatch));
        // Numbered exits, none of the milepost's number, and no numbered exit at all.
        assert_eq!(chosen(&i205, 11.0), Err(SkipReason::NoExitMatches));
        assert_eq!(
            chosen(&[exit(5, &["Exit A"], 0.0)], 9.0),
            Err(SkipReason::NoExitMatches)
        );
        assert_eq!(chosen(&[], 9.0), Err(SkipReason::NoExitSigns));
        // An exit given two numbers matches by either.
        assert_eq!(chosen(&[exit(6, &["8", "9"], 10.0)], 9.0), Ok(6));
    }

    #[test]
    fn events_that_close_only_ramps_are_closures_too() {
        let mut ramps_only = event(RoadEffect::None, None, None);
        assert!(!is_active_closure(&ramps_only, 1000));
        ramps_only.closed_ramps = vec![Ramp {
            kind: RampKind::OffRamp,
            direction: Direction::Southbound,
        }];
        assert!(is_active_closure(&ramps_only, 1000));
        assert!(closes_road(&event(RoadEffect::ClosedAtStart, None, None)));
        assert!(!closes_road(&ramps_only));
        // Their times count as for any closure.
        ramps_only.ends_at = Some(1000);
        assert!(!is_active_closure(&ramps_only, 1000));
        ramps_only.ends_at = None;
        ramps_only.starts_at = Some(1001);
        assert!(!is_active_closure(&ramps_only, 1000));
    }

    #[test]
    fn closures_are_active_between_their_start_and_end() {
        let now = 1000;
        let active =
            |effect, starts_at, ends_at| is_active_closure(&event(effect, starts_at, ends_at), now);
        assert!(active(RoadEffect::Closed, None, None));
        assert!(active(RoadEffect::ClosedAtStart, None, None));
        assert!(active(RoadEffect::Closed, Some(1000), None));
        assert!(active(RoadEffect::Closed, Some(999), Some(1001)));
        // Not started yet.
        assert!(!active(RoadEffect::Closed, Some(1001), None));
        // Over: the end itself is no longer closed.
        assert!(!active(RoadEffect::Closed, Some(1), Some(1000)));
        assert!(!active(RoadEffect::Closed, None, Some(999)));
        // Not a closure, whatever its times.
        assert!(!active(RoadEffect::None, None, None));
        assert!(!active(RoadEffect::None, Some(1), Some(2000)));
    }

    #[test]
    fn the_key_follows_what_matching_depends_on() {
        let base = event(RoadEffect::Closed, None, None);
        let mut later = base.clone();
        later.ends_at = Some(5);
        later.headline = Some("still closed".to_owned());
        assert_eq!(closure_key(&base), closure_key(&later));
        let mut moved = base.clone();
        moved.start.milepost = Some(135.0);
        assert_ne!(closure_key(&base), closure_key(&moved));
        let mut point = base.clone();
        point.effect = RoadEffect::ClosedAtStart;
        assert_ne!(closure_key(&base), closure_key(&point));
        // The closed ramps are part of what is matched.
        let mut exit = base.clone();
        exit.closed_ramps = vec![Ramp {
            kind: RampKind::OffRamp,
            direction: Direction::Southbound,
        }];
        assert_ne!(closure_key(&base), closure_key(&exit));
        let mut entrance = exit.clone();
        entrance.closed_ramps[0].kind = RampKind::OnRamp;
        assert_ne!(closure_key(&exit), closure_key(&entrance));
        let mut northbound = exit.clone();
        northbound.closed_ramps[0].direction = Direction::Northbound;
        assert_ne!(closure_key(&exit), closure_key(&northbound));
    }

    // Placement on a hand-made divided road: SR 99's northbound carriageway along x = 0 and
    // its southbound one along x = 30 m, nodes every 200 m from y = 0 to y = 2,000 m.
    // An exit ramp numbered 12 leaves the northbound carriageway at y = 1,400 m.

    struct Divided {
        graph: TestGraph,
        north: Vec<GraphId>,
        south: Vec<GraphId>,
        ramp: GraphId,
    }

    fn divided() -> Divided {
        let mut graph = TestGraph::default();
        graph.column(1, 11, 0.0, 0.0, 200.0);
        graph.column(21, 11, 30.0, 0.0, 200.0);
        let north = graph.run(&(1..=11).collect::<Vec<_>>(), SR_99);
        let south = graph.run(&(21..=31).rev().collect::<Vec<_>>(), SR_99);
        graph.node(40, 60.0, 1_450.0);
        let ramp = graph.one_way(&[8, 40], RAMP);
        graph.exits.insert(ramp, vec!["12".to_owned()]);
        Divided {
            graph,
            north,
            south,
            ramp,
        }
    }

    /// A WSDOT event on SR 99 at `(x_m, y_m)` of the hand-made road.
    fn on_99(effect: RoadEffect, direction: Direction, x_m: f64, y_m: f64, milepost: f64) -> Event {
        let point = test_graph::at(x_m, y_m);
        let mut event = event(effect, None, None);
        event.start = RoadLocation {
            road: Some("099".to_owned()),
            direction,
            milepost: Some(milepost),
            lat: Some(point.lat),
            lon: Some(point.lng),
            description: None,
        };
        event
    }

    fn end_at(event: &mut Event, x_m: f64, y_m: f64, milepost: f64) {
        let point = test_graph::at(x_m, y_m);
        event.end = Some(RoadLocation {
            lat: Some(point.lat),
            lon: Some(point.lng),
            milepost: Some(milepost),
            ..event.start.clone()
        });
    }

    fn place(graph: &mut TestGraph, known: &[&KnownLines], event: &Event) -> Vec<ClosureRecord> {
        let settings = MatchSettings::default();
        Placer {
            graph,
            knowledge: &Wsdot,
            known,
            settings: &settings,
        }
        .place_event(event)
    }

    fn closed(record: &ClosureRecord) -> Vec<Vec<GraphId>> {
        record
            .paths
            .iter()
            .map(|path| {
                path.edges
                    .iter()
                    .map(|&edge| GraphId::try_from_id(edge).unwrap())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_point_closed_in_one_direction_closes_that_carriageways_edge_there() {
        let Divided {
            mut graph,
            north,
            south,
            ..
        } = divided();
        // 5 m from the northbound carriageway and 25 m from the southbound one,
        // on the northbound edge from y = 1,000 to 1,200 m and the southbound one back.
        let northbound = on_99(
            RoadEffect::ClosedAtStart,
            Direction::Northbound,
            5.0,
            1_010.0,
            10.0,
        );
        let [record] = place(&mut graph, &[], &northbound).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(record.kind, ClosureKind::Point);
        assert_eq!(closed(&record), [vec![north[5]]]);
        assert_eq!(record.paths[0].line, Some(LineSource::Event));

        let southbound = Event {
            start: RoadLocation {
                direction: Direction::Southbound,
                ..northbound.start.clone()
            },
            ..northbound
        };
        let [record] = place(&mut graph, &[], &southbound).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [vec![south[4]]]);

        // Eastbound: neither carriageway runs that way.
        let eastbound = Event {
            start: RoadLocation {
                direction: Direction::Eastbound,
                ..southbound.start.clone()
            },
            ..southbound
        };
        let [record] = place(&mut graph, &[], &eastbound).try_into().unwrap();
        assert_eq!(record.skipped, Some(SkipReason::NoCarriagewayInDirection));
        assert!(record.paths.is_empty());
    }

    #[test]
    fn a_point_closed_both_ways_closes_both_carriageways_edges_there() {
        let Divided {
            mut graph,
            north,
            south,
            ..
        } = divided();
        let both = on_99(
            RoadEffect::ClosedAtStart,
            Direction::Both,
            5.0,
            1_010.0,
            10.0,
        );
        let [record] = place(&mut graph, &[], &both).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [vec![north[5]], vec![south[4]]]);

        // Nothing near the point: nothing is closed, and the record says why.
        let away = on_99(
            RoadEffect::ClosedAtStart,
            Direction::Both,
            500.0,
            1_010.0,
            10.0,
        );
        let [record] = place(&mut graph, &[], &away).try_into().unwrap();
        assert_eq!(record.skipped, Some(SkipReason::NoEdgeNearby));
    }

    #[test]
    fn a_stretch_with_an_end_closes_the_line_between_the_points() {
        let Divided {
            mut graph,
            north,
            south,
            ..
        } = divided();
        // From y = 300 to 1,700 m: 1,400 m by the mileposts.
        let mut both = on_99(RoadEffect::Closed, Direction::Both, 5.0, 300.0, 10.0);
        end_at(&mut both, 5.0, 1_700.0, 10.87);
        let [record] = place(&mut graph, &[], &both).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(record.kind, ClosureKind::Stretch);
        assert_eq!(
            closed(&record),
            [north[1..=8].to_vec(), south[1..=8].to_vec()]
        );

        // Northbound only: the mileposts rise northbound, so the start is the stretch's start.
        let mut northbound = on_99(RoadEffect::Closed, Direction::Northbound, 5.0, 300.0, 10.0);
        end_at(&mut northbound, 5.0, 1_700.0, 10.87);
        let [record] = place(&mut graph, &[], &northbound).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [north[1..=8].to_vec()]);

        // Southbound, given in the same order: the mileposts say it runs from the end.
        let mut southbound = on_99(RoadEffect::Closed, Direction::Southbound, 25.0, 300.0, 10.0);
        end_at(&mut southbound, 25.0, 1_700.0, 10.87);
        let [record] = place(&mut graph, &[], &southbound).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [south[1..=8].to_vec()]);

        // Mileposts 2 miles apart, for 1,400 m of road: refused.
        let mut contradicted = on_99(RoadEffect::Closed, Direction::Both, 5.0, 300.0, 10.0);
        end_at(&mut contradicted, 5.0, 1_700.0, 12.0);
        let [record] = place(&mut graph, &[], &contradicted).try_into().unwrap();
        assert_eq!(record.skipped, Some(SkipReason::LengthContradictsMileposts));
        assert!(record.paths.is_empty());
    }

    #[test]
    fn an_off_ramp_is_found_along_the_line_by_its_exit_number() {
        let Divided {
            mut graph, ramp, ..
        } = divided();
        let mut event = on_99(RoadEffect::None, Direction::Northbound, 5.0, 1_010.0, 12.0);
        event.closed_ramps = vec![Ramp {
            kind: RampKind::OffRamp,
            direction: Direction::Northbound,
        }];
        let [record] = place(&mut graph, &[], &event).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(record.kind, ClosureKind::OffRamp);
        assert_eq!(closed(&record), [vec![ramp]]);
        assert_eq!(record.exit, Some(vec!["12".to_owned()]));
        let along_m = record.exits[0].along_m;
        assert!((along_m - 390.0).abs() < 2.0, "{along_m}");
    }

    #[test]
    fn a_closure_whose_tiles_cant_be_read_is_skipped_alone() {
        let Divided {
            mut graph,
            north,
            ramp,
            ..
        } = divided();
        // The road closed northbound at exit 12, and the exit with it.
        let mut event = on_99(
            RoadEffect::ClosedAtStart,
            Direction::Northbound,
            5.0,
            1_010.0,
            12.0,
        );
        event.closed_ramps = vec![Ramp {
            kind: RampKind::OffRamp,
            direction: Direction::Northbound,
        }];
        let [road, exit] = place(&mut graph, &[], &event).try_into().unwrap();
        assert_eq!((road.skipped, exit.skipped), (None, None));
        assert_eq!(closed(&road), [vec![north[5]]]);
        assert_eq!(closed(&exit), [vec![ramp]]);

        // Where the exit numbers can't be read, the exit is skipped, and the road still closed.
        graph.exits_unreadable = true;
        let [road, exit] = place(&mut graph, &[], &event).try_into().unwrap();
        assert_eq!(road.skipped, None);
        assert_eq!(closed(&road), [vec![north[5]]]);
        assert_eq!(exit.skipped, Some(SkipReason::TilesUnreadable));
        assert!(exit.paths.is_empty());
    }

    #[test]
    fn an_off_ramp_whose_number_no_exit_near_carries_is_refused() {
        let Divided { mut graph, .. } = divided();
        let ramp = Ramp {
            kind: RampKind::OffRamp,
            direction: Direction::Northbound,
        };
        // Exit 12 is near, but the milepost is 20's.
        let mut event = on_99(RoadEffect::None, Direction::Northbound, 5.0, 1_010.0, 20.0);
        event.closed_ramps = vec![ramp];
        let [record] = place(&mut graph, &[], &event).try_into().unwrap();
        assert_eq!(record.skipped, Some(SkipReason::NoExitMatches));
        assert!(record.paths.is_empty());
        assert_eq!(record.exits.len(), 1);

        // Southbound, the ramp is on the other carriageway: no exit is seen at all, and the
        // nearest ramp is never taken for want of a number.
        event.closed_ramps = vec![Ramp {
            direction: Direction::Southbound,
            ..ramp
        }];
        event.start.milepost = Some(12.0);
        let [record] = place(&mut graph, &[], &event).try_into().unwrap();
        assert_eq!(record.skipped, Some(SkipReason::NoExitSigns));
        assert!(record.paths.is_empty());
    }

    #[test]
    fn a_feeds_line_places_a_closure_on_its_road_and_direction() {
        let Divided {
            mut graph, north, ..
        } = divided();
        // A feed's stations at y = 100 and 1,900 m northbound, milepost 10 and 11.12.
        // The feed's lines are of the roads its provider's rules name: `099` is SR 99 or WA 99.
        let spec = Wsdot.road("099").unwrap();
        let chain = chain(
            "099",
            &spec,
            Direction::Northbound,
            &[
                (test_graph::at(0.0, 100.0), 10.0),
                (test_graph::at(0.0, 1_900.0), 11.12),
            ],
        );
        let line = build_line(&mut graph, &chain, 1_609.344, &LineSettings::default()).unwrap();
        assert_eq!(line.pieces.len(), 1);
        let anchors = vec![vec![
            (line.pieces[0].joined[0].along_m, 10.0),
            (line.pieces[0].joined[1].along_m, 11.12),
        ]];
        let known = KnownLines::from_lines(vec![KnownLine {
            route_numbers: sorted(&spec.route_numbers),
            direction: Direction::Northbound,
            label: line.label(),
            no_claim: no_claim_edges::<std::hash::RandomState>(&line, None),
            pieces: line.pieces,
            anchors,
        }]);
        // The point is 25 m from the southbound carriageway too, which the feed's line
        // settles: no heading is needed.
        let event = on_99(
            RoadEffect::ClosedAtStart,
            Direction::Northbound,
            5.0,
            1_010.0,
            10.56,
        );
        let [record] = place(&mut graph, &[&known], &event).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [vec![north[5]]]);
        assert_eq!(record.paths[0].line, Some(LineSource::Feed));
        // Milepost 10.56 is halfway between the stations, at y = 1,000 m: 10 m before the point.
        let offset_m = record.milepost_offset_m.unwrap();
        assert!((offset_m - 10.0).abs() < 0.5, "{offset_m}");

        // A stretch on the feed's line from y = 110 m to 10 m past the junction at y = 1,200 m:
        // it ends at the junction, as a line built between the points would, and the edge
        // beyond stays open.
        let mut stretch = on_99(RoadEffect::Closed, Direction::Northbound, 5.0, 110.0, 10.0);
        end_at(&mut stretch, 5.0, 1_210.0, 10.68);
        let [record] = place(&mut graph, &[&known], &stretch).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [north[0..=5].to_vec()]);
        assert_eq!(record.paths[0].line, Some(LineSource::Feed));
    }

    #[test]
    fn a_closure_lands_on_no_edge_the_other_direction_uses_too() {
        // A two-way road: each direction's line uses the segment's two edges, one each.
        // A shared edge would be one directed edge on both lines; here none is, so the
        // one-way closure closes its own edge, and the two-way one both.
        let mut graph = TestGraph::default();
        graph.column(1, 11, 0.0, 0.0, 200.0);
        let (forward, backward) = graph.run_two_way(&(1..=11).collect::<Vec<_>>(), SR_99);
        let both = on_99(
            RoadEffect::ClosedAtStart,
            Direction::Both,
            5.0,
            1_010.0,
            10.0,
        );
        let [record] = place(&mut graph, &[], &both).try_into().unwrap();
        assert_eq!(record.skipped, None);
        assert_eq!(closed(&record), [vec![forward[5]], vec![backward[4]]]);
    }
}
