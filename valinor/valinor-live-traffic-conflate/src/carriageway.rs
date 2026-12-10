//! Carriageway lines: each road and signed direction that a provider's stations name,
//! as one ordered line of directed edges with the distance along it.
//!
//! This is the first stage of placing stations by linear referencing.
//! A line is built from the graph alone, once per carriageway;
//! later stages calibrate mileposts to distance along it and place every station by milepost
//! ([`crate::line_placement`]).
//!
//! # The construction rule
//!
//! The *road graph* of a carriageway is every directed edge that is a general carriageway of
//! the road for travel in its signed direction ([`EdgeFacts::is_carriageway_of`], the same
//! test that decides [`PathEdge::claimable`](crate::extent::PathEdge::claimable)):
//! it carries one of the road's route numbers, not signed for the opposite direction,
//! and is drivable, no ramp, no shortcut, and not HOV-only.
//! Moving from one road edge to the next never takes the edge's own opposing edge
//! and never turns more than [`LineSettings::max_turn_deg`]
//! (at the end of a divided stretch, the other carriageway leaves the same node as the
//! undivided road, and only the angle tells the two apart).
//!
//! Where a road edge leads to no other road edge, a *bridge* is looked for:
//! the shortest drivable path over edges that aren't road edges
//! (ramps and ordinary streets included; never a shortcut, an HOV-only roadway,
//! or an edge signed for the opposite direction),
//! at most [`LineSettings::max_bridge_m`] long, to the first road edge it meets.
//! A bridge is refused if the road edge it reaches heads more than
//! [`LineSettings::max_bridge_turn_deg`] away from the one it leaves (a U-turn onto the other
//! carriageway), or if it is longer than [`LineSettings::max_bridge_detour`] times the
//! straight line across the gap (plus [`LineSettings::bridge_detour_allowance_m`]).
//! Bridge edges are in the line but never claimable: they get no speeds.
//!
//! A *piece* of line joins two stations: from the edges near the first station
//! (within [`LineSettings::candidate_radius_m`], on either carriageway) to those near a later
//! station, the cheapest path through the road graph and its bridges
//! (bridges cost [`LineSettings::bridge_cost_factor`] times their length, plus
//! [`LineSettings::bridge_cost_m`]), whose length agrees with the two stations' mileposts
//! (within [`LineSettings::join_tolerance_fraction`] or [`LineSettings::join_tolerance_m`]).
//! The piece joins the first station with the *latest* station it can so join.
//! Stations in between have no say in the path:
//! a station whose coordinates are wrong can't bend the line,
//! and at worst can't start a piece (its candidates join nothing) or end one.
//! The direction comes from the order of travel, which the mileposts and the provider's rule
//! for which way they rise give
//! ([`RoadKnowledge::mileposts_rise`](crate::knowledge::RoadKnowledge::mileposts_rise)),
//! checked against the stations' positions when the chains are built
//! ([`crate::chain::build_chains`]):
//! only the right carriageway, or on an undivided road the right directed edges,
//! lead from an earlier station to a later one without a U-turn.
//! Where the map signs a carriageway's direction (`I 5 North`),
//! edges signed for the other direction aren't road edges at all.
//!
//! The next piece starts at the station after the last one joined, and so on.
//! A station that joins no later station starts nothing, and is reported.
//! Consecutive pieces are then *stitched* into one where the road graph leads from the end of
//! one to the start of the next (see [`LineSettings::max_stitch_slack_m`]):
//! they were apart only because the path between them disagrees with the mileposts
//! (a milepost equation, or a station's wrong milepost or coordinates),
//! and the seam is kept for calibration.
//! Each piece is then extended at its ends along the road graph (never over a bridge,
//! a fork, or a dead end), far enough to reach, by milepost,
//! the stations before its first and after its last joined station that no piece joined,
//! plus [`LineSettings::extension_margin_m`],
//! and never more than [`LineSettings::max_extension_m`].
//! A piece that uses an edge twice, or an edge and its opposing edge, is refused.
//!
//! Where the road splits into two roadways in its direction that both carry its number and
//! rejoin (a collector-distributor road, say), the cheapest path takes one of them,
//! and the stretch is reported ([`ParallelStretch`]): nothing in the graph says which of the
//! two a station measures.

use core::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::rc::Rc;

use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valhalla_graphtile::{Access, GraphId};
use valinor_live_traffic::Direction;

use crate::chain::{Chain, direction_name};
use crate::graph::{
    EdgeFacts, GraphError, edge_facts, edges_leaving, exit_numbers, heading_difference_deg,
    opposing_edge, route_number_matches, shape_length_m,
};

/// The rules for building lines. Provisional: see the module documentation for each one's role.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LineSettings {
    /// How far from a station edges of its road are taken as its candidates, in meters.
    /// Generous, as only the path between candidates decides the line:
    /// WSDOT's stations in the SR 99 tunnel sit on the surface streets above it.
    pub candidate_radius_m: f64,
    /// The sharpest turn from one road edge to the next, in degrees.
    pub max_turn_deg: f64,
    /// The longest bridge, in meters.
    pub max_bridge_m: f64,
    /// The sharpest turn between the road edges a bridge joins, in degrees.
    pub max_bridge_turn_deg: f64,
    /// A bridge may be at most this many times the straight line across its gap...
    pub max_bridge_detour: f64,
    /// ...plus this many meters.
    pub bridge_detour_allowance_m: f64,
    /// What a meter of bridge costs, against a meter of road.
    pub bridge_cost_factor: f64,
    /// What each bridge costs on top of its length, in meters of road.
    pub bridge_cost_m: f64,
    /// A path joins two stations if its length is within this share of what their mileposts
    /// imply...
    pub join_tolerance_fraction: f64,
    /// ...or within this many meters.
    pub join_tolerance_m: f64,
    /// How far beyond what the mileposts call for a piece is extended at either end, in meters.
    pub extension_margin_m: f64,
    /// The farthest a piece is extended at either end, in meters.
    pub max_extension_m: f64,
    /// How far along an edge from its end (or start) its heading there is taken, in meters,
    /// for turns between road edges.
    pub turn_span_m: f64,
    /// How far along an edge its heading is taken, in meters, for the turn across a bridge.
    pub bridge_heading_span_m: f64,
    /// How much longer than twice what the mileposts imply the path between two joins may be
    /// for them to be stitched into one piece, in meters (see the module documentation).
    pub max_stitch_slack_m: f64,
    /// How long the other branch of a fork may be and still count as a parallel roadway
    /// if it rejoins the line, in meters.
    pub max_parallel_m: f64,
}

impl Default for LineSettings {
    fn default() -> Self {
        Self {
            candidate_radius_m: 100.0,
            max_turn_deg: 135.0,
            max_bridge_m: 2_000.0,
            max_bridge_turn_deg: 110.0,
            max_bridge_detour: 2.5,
            bridge_detour_allowance_m: 200.0,
            bridge_cost_factor: 3.0,
            bridge_cost_m: 300.0,
            join_tolerance_fraction: 0.2,
            join_tolerance_m: 1_000.0,
            extension_margin_m: 500.0,
            max_extension_m: 5_000.0,
            turn_span_m: 30.0,
            bridge_heading_span_m: 200.0,
            max_parallel_m: 5_000.0,
            max_stitch_slack_m: 5_000.0,
        }
    }
}

/// An edge of a line.
#[derive(Clone, Debug, PartialEq)]
pub struct LineEdge {
    pub edge: GraphId,
    /// Where the edge starts along its piece, in meters (the sum of the lengths before it).
    pub start_m: f64,
    /// The edge's length in the graph, in meters.
    pub length_m: f64,
    /// Whether the edge is a general carriageway of the road (and may get speeds);
    /// bridge edges never are.
    pub claimable: bool,
    /// The bridge the edge is part of (an index into [`LinePiece::bridges`]).
    pub bridge: Option<usize>,
}

/// A stretch of a piece where the road's number is missing, bridged over other edges.
#[derive(Clone, Debug, PartialEq)]
pub struct Bridge {
    /// Where the bridge starts along its piece, in meters.
    pub start_m: f64,
    pub length_m: f64,
    /// Its edges (indexes into [`LinePiece::edges`]).
    pub edges: core::ops::Range<usize>,
    /// What its edges are, in order and without repeats:
    /// their names (or route numbers), and `ramp` for ramps.
    pub names: Vec<String>,
}

/// A stretch where the road splits into two roadways in its direction that both carry its
/// number (and are road edges), which rejoin: the line runs along one of them,
/// and nothing in the graph says which of the two a station measures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParallelStretch {
    /// Where the line leaves the fork, along its piece, in meters.
    pub start_m: f64,
    /// The line's length from the fork to where the roadways rejoin, in meters.
    pub length_m: f64,
    /// The other roadway's length, in meters.
    pub other_length_m: f64,
}

/// How far a piece reaches at one end, against how far it was meant to be extended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionStop {
    /// As far as was needed.
    Reached,
    /// The road forks: more than one road edge goes on.
    Fork,
    /// No road edge goes on (the road's number ends, or the tile set does).
    DeadEnd,
    /// [`LineSettings::max_extension_m`].
    Cap,
    /// The road edge that goes on is already in the piece (a loop).
    Loop,
}

impl ExtensionStop {
    /// The stop in a few words, for reports.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Reached => "reached",
            Self::Fork => "stopped at a fork",
            Self::DeadEnd => "stopped where the road's number ends",
            Self::Cap => "stopped at the extension limit",
            Self::Loop => "stopped at a loop",
        }
    }
}

/// One end of a piece.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PieceEnd {
    /// How far beyond the joined station the piece was meant to reach, in meters.
    pub wanted_m: f64,
    /// How far beyond it the piece reaches, in meters.
    pub reached_m: f64,
    pub stop: ExtensionStop,
}

/// Where a station lies on a piece.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StationOnLine {
    /// The station (an index into the chain).
    pub station: usize,
    /// Its nearest point along the piece, in meters.
    pub along_m: f64,
    /// Meters from the station to that point.
    pub offset_m: f64,
    /// The edge that point is on (an index into [`LinePiece::edges`]).
    pub edge_index: usize,
}

/// A continuous stretch of line.
#[derive(Clone, Debug, PartialEq)]
pub struct LinePiece {
    pub edges: Vec<LineEdge>,
    pub bridges: Vec<Bridge>,
    /// The two stations the piece joins (indexes into the chain), and where on it they are.
    pub joined: [StationOnLine; 2],
    /// The stations the piece is meant to cover (indexes into the chain):
    /// those it joins, those between, and those before or after that no piece joined.
    pub stations: core::ops::RangeInclusive<usize>,
    /// Its ends: before the first joined station, and after the last.
    pub ends: [PieceEnd; 2],
    /// The covered stations that lie within [`LineSettings::candidate_radius_m`] of the piece.
    pub on_line: Vec<StationOnLine>,
    /// Where two joins were stitched into this piece, in order along it:
    /// the stations on either side of each seam, where the line's length between them
    /// disagrees with their mileposts.
    pub seams: Vec<[StationOnLine; 2]>,
    /// Where the road splits into parallel roadways that rejoin within
    /// [`LineSettings::max_parallel_m`], in order along the piece.
    pub parallels: Vec<ParallelStretch>,
}

impl LinePiece {
    /// The piece's length, in meters.
    pub fn length_m(&self) -> f64 {
        self.edges
            .last()
            .map_or(0.0, |edge| edge.start_m + edge.length_m)
    }

    /// The length of its bridges, in meters.
    pub fn bridged_m(&self) -> f64 {
        self.bridges.iter().map(|bridge| bridge.length_m).sum()
    }
}

/// Why a station couldn't start a piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartFailure {
    /// No edge of the road lies within [`LineSettings::candidate_radius_m`] of it.
    NoEdgeNear,
    /// No later station is joined to it by a path whose length agrees with their mileposts.
    JoinsNothing,
}

impl StartFailure {
    /// The reason in a few words, for reports.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::NoEdgeNear => "no edge of the road near it",
            Self::JoinsNothing => "no path along the road to a later station agrees with mileposts",
        }
    }
}

/// Why a piece found between two stations was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceFailure {
    /// It uses an edge twice.
    RevisitsEdge,
    /// It uses an edge and the edge's opposing edge: both directions of one segment.
    UsesBothDirections,
}

impl PieceFailure {
    /// The reason in a few words, for reports.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::RevisitsEdge => "it uses an edge twice",
            Self::UsesBothDirections => "it uses both directions of a segment",
        }
    }
}

/// The line of one road in one signed direction.
#[derive(Clone, Debug)]
pub struct CarriagewayLine {
    /// The chain of stations the line was built for.
    pub chain: Chain,
    pub pieces: Vec<LinePiece>,
    /// Stations that couldn't start a piece, and why.
    pub start_failures: Vec<(usize, StartFailure)>,
    /// Pieces that were found and refused: the stations they joined, and why.
    pub refused: Vec<([usize; 2], PieceFailure)>,
}

impl CarriagewayLine {
    /// The line's name in reports (`099 southbound`).
    pub fn label(&self) -> String {
        self.chain.label()
    }

    /// Why no line could be built, if none could.
    pub fn failure(&self) -> Option<String> {
        if !self.pieces.is_empty() {
            return None;
        }
        if self
            .start_failures
            .iter()
            .all(|(_, failure)| *failure == StartFailure::NoEdgeNear)
        {
            return Some(format!(
                "no station lies within reach of an edge of {} that may be driven {}",
                self.chain.spec.route_numbers.join(" or "),
                direction_name(self.chain.direction)
            ));
        }
        if let Some((_, failure)) = self.refused.first() {
            return Some(format!(
                "the only path found was refused: {}",
                failure.describe()
            ));
        }
        Some(
            "no two stations are joined by a path along the road that agrees with their \
             mileposts"
                .to_owned(),
        )
    }
}

/// What line building needs from the graph. Implemented over a tile provider
/// ([`TileGraph`]), and over hand-made graphs in tests.
pub trait LineGraph {
    /// The facts of a directed edge.
    ///
    /// # Errors
    ///
    /// Fails if the edge's tile can't be read or is corrupt.
    fn facts(&mut self, edge: GraphId) -> Result<Rc<EdgeFacts>, GraphError>;

    /// The directed edges leaving a node, on every hierarchy level.
    ///
    /// # Errors
    ///
    /// Fails if a tile can't be read or is corrupt.
    fn leaving(&mut self, node: GraphId) -> Result<Rc<[GraphId]>, GraphError>;

    /// The edge running the other way along the same segment, if its tile is in the set.
    ///
    /// # Errors
    ///
    /// Fails if a tile can't be read or is corrupt.
    fn opposing(&mut self, edge: GraphId) -> Result<Option<GraphId>, GraphError>;

    /// Directed edges, possibly among others, that are drivable, no ramp, and no shortcut,
    /// within `radius_m` of a point by [`PointLL::closest_point`].
    ///
    /// The others may be a little farther, so callers keep the edges within the radius
    /// by that distance.
    ///
    /// # Errors
    ///
    /// Fails if a tile can't be read or is corrupt.
    fn edges_near(&mut self, point: PointLL, radius_m: f64) -> Result<Vec<GraphId>, GraphError>;

    /// The exit numbers the map signs on an edge (an exit ramp's first edge), if any.
    /// None unless an implementation says so.
    ///
    /// # Errors
    ///
    /// Fails if a tile can't be read or is corrupt.
    fn exit_numbers(&mut self, _edge: GraphId) -> Result<Vec<String>, GraphError> {
        Ok(Vec::new())
    }
}

/// A [`LineGraph`] over a tile provider, with what it has read kept for reuse.
pub struct TileGraph<'p, P> {
    provider: &'p P,
    facts: HashMap<GraphId, Rc<EdgeFacts>>,
    leaving: HashMap<GraphId, Rc<[GraphId]>>,
    opposing: HashMap<GraphId, Option<GraphId>>,
}

impl<'p, P: GraphTileProvider> TileGraph<'p, P> {
    pub fn new(provider: &'p P) -> Self {
        Self {
            provider,
            facts: HashMap::new(),
            leaving: HashMap::new(),
            opposing: HashMap::new(),
        }
    }
}

impl<P: GraphTileProvider> LineGraph for TileGraph<'_, P> {
    fn facts(&mut self, edge: GraphId) -> Result<Rc<EdgeFacts>, GraphError> {
        match self.facts.entry(edge) {
            Entry::Occupied(entry) => Ok(Rc::clone(entry.get())),
            Entry::Vacant(entry) => Ok(Rc::clone(
                entry.insert(Rc::new(edge_facts(self.provider, edge)?)),
            )),
        }
    }

    fn leaving(&mut self, node: GraphId) -> Result<Rc<[GraphId]>, GraphError> {
        match self.leaving.entry(node) {
            Entry::Occupied(entry) => Ok(Rc::clone(entry.get())),
            Entry::Vacant(entry) => Ok(Rc::clone(
                entry.insert(edges_leaving(self.provider, node)?.into()),
            )),
        }
    }

    fn opposing(&mut self, edge: GraphId) -> Result<Option<GraphId>, GraphError> {
        match self.opposing.entry(edge) {
            Entry::Occupied(entry) => Ok(*entry.get()),
            Entry::Vacant(entry) => Ok(*entry.insert(opposing_edge(self.provider, edge)?)),
        }
    }

    fn edges_near(&mut self, point: PointLL, radius_m: f64) -> Result<Vec<GraphId>, GraphError> {
        let found = self.provider.edges_within_radius(
            |edge| {
                !edge.is_shortcut()
                    && !edge.is_link()
                    && edge.forward_access().contains(Access::Auto)
            },
            (point.lng, point.lat).into(),
            radius_m,
        )?;
        let mut edges = Vec::new();
        for item in found {
            edges.push(item?.graph_id());
        }
        edges.sort_unstable_by_key(GraphId::value);
        edges.dedup();
        Ok(edges)
    }

    fn exit_numbers(&mut self, edge: GraphId) -> Result<Vec<String>, GraphError> {
        exit_numbers(self.provider, edge)
    }
}

/// Builds the line of each chain.
///
/// # Performance
///
/// Each chain reads only the tiles around its stations and along its road,
/// and chains are built on `threads` threads.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn build_lines<P: GraphTileProvider + Sync>(
    provider: &P,
    chains: &[Chain],
    milepost_unit_m: f64,
    settings: &LineSettings,
    threads: usize,
) -> Result<Vec<CarriagewayLine>, GraphError> {
    let next = core::sync::atomic::AtomicUsize::new(0);
    let outcomes: std::sync::Mutex<Vec<Option<Result<CarriagewayLine, GraphError>>>> =
        std::sync::Mutex::new((0..chains.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads.clamp(1, chains.len().max(1)) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    let Some(chain) = chains.get(i) else { break };
                    let mut graph = TileGraph::new(provider);
                    let outcome = build_line(&mut graph, chain, milepost_unit_m, settings);
                    if let Ok(mut outcomes) = outcomes.lock()
                        && let Some(slot) = outcomes.get_mut(i)
                    {
                        *slot = Some(outcome);
                    }
                }
            });
        }
    });
    let outcomes = outcomes
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut lines = Vec::with_capacity(chains.len());
    // Every slot is filled unless a worker panicked, which `scope` would have re-raised.
    for outcome in outcomes.into_iter().flatten() {
        lines.push(outcome?);
    }
    Ok(lines)
}

/// An edge near a station that may start or end a piece.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    edge: GraphId,
    /// How far along the edge the station's nearest point is, from 0 to 1.
    along: f64,
    offset_m: f64,
}

/// A move from a road edge to the next: directly, or over a bridge.
#[derive(Clone, Copy, Debug)]
struct Step {
    to: GraphId,
    /// The bridge crossed on the way (an index into [`Builder::bridges`]).
    bridge: Option<usize>,
}

/// A bridge found from a road edge to another.
#[derive(Clone, Debug)]
struct BridgePath {
    /// The bridge's edges, in order.
    edges: Vec<GraphId>,
    length_m: f64,
}

/// The best way found to the end of a bridge edge.
#[derive(Clone, Copy, Debug)]
struct BridgeLabel {
    /// The distance from the gap's start to the edge's end, in meters.
    end_m: f64,
    /// The bridge edge before it (`None`: the first edge from the gap).
    pred: Option<GraphId>,
    settled: bool,
}

/// The state of a search for bridges from one gap.
#[derive(Debug, Default)]
struct BridgeSearch {
    reached: HashMap<GraphId, BridgeLabel>,
    queue: BinaryHeap<Queued>,
    /// The road edges reached, with the last bridge edge before each and the bridge's length.
    targets: HashMap<GraphId, (GraphId, f64)>,
}

/// The best way found to the start of a road edge.
#[derive(Clone, Copy, Debug)]
struct Label {
    /// The cost to the edge's start (negative for a candidate edge a piece starts on).
    cost: f64,
    /// The distance to the edge's start, in meters.
    length_m: f64,
    /// The road edge before it, and the bridge between, if any.
    pred: Option<(GraphId, Option<usize>)>,
    settled: bool,
}

/// An edge waiting in the search queue, cheapest first.
#[derive(Clone, Copy, Debug)]
struct Queued {
    cost: f64,
    edge: GraphId,
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Queued {}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Queued {
    // Reversed, for a min-heap; ties by edge ID, so that results never depend on hashing.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.edge.value().cmp(&self.edge.value()))
    }
}

/// The state of building one chain's line.
struct Builder<'g, 'c, G> {
    graph: &'g mut G,
    chain: &'c Chain,
    settings: &'c LineSettings,
    /// Where each road edge may go next, as found.
    steps: HashMap<GraphId, Rc<[Step]>>,
    bridges: Vec<BridgePath>,
}

impl<G: LineGraph> Builder<'_, '_, G> {
    /// Whether an edge is a road edge: a general carriageway of the road for travel in its
    /// signed direction.
    fn is_road(&self, facts: &EdgeFacts) -> bool {
        facts.is_carriageway_of(&self.chain.spec.route_numbers, Some(self.chain.direction))
    }

    /// Whether an edge carries the road's number signed for the opposite direction,
    /// and none for this one: the other carriageway, which a bridge must never use.
    fn is_wrong_way(&self, facts: &EdgeFacts) -> bool {
        let carries = |direction| {
            facts.route_numbers.iter().any(|carried| {
                self.chain
                    .spec
                    .route_numbers
                    .iter()
                    .any(|wanted| route_number_matches(carried, wanted, direction))
            })
        };
        carries(None) && !carries(Some(self.chain.direction))
    }

    /// Whether a turn from one edge onto the next is gentle enough to stay on the road.
    fn turn_allowed(&self, from: &EdgeFacts, to: &EdgeFacts) -> bool {
        let span = self.settings.turn_span_m;
        match (
            heading_into_end(&from.shape, span),
            heading_out_of_start(&to.shape, span),
        ) {
            (Some(a), Some(b)) => heading_difference_deg(a, b) <= self.settings.max_turn_deg,
            // A degenerate shape has no heading, and so no turn to refuse.
            _ => true,
        }
    }

    /// The road edges near a station, nearest first.
    fn candidates(&mut self, point: PointLL) -> Result<Vec<Candidate>, GraphError> {
        let radius = self.settings.candidate_radius_m;
        let mut found = Vec::new();
        for edge in self.graph.edges_near(point, radius)? {
            let facts = self.graph.facts(edge)?;
            if !self.is_road(&facts) {
                continue;
            }
            let Some((offset_m, along)) = project(point, &facts.shape) else {
                continue;
            };
            if offset_m <= radius {
                found.push(Candidate {
                    edge,
                    along,
                    offset_m,
                });
            }
        }
        found.sort_by(|a, b| {
            a.offset_m
                .total_cmp(&b.offset_m)
                .then(a.edge.value().cmp(&b.edge.value()))
        });
        Ok(found)
    }

    /// Where a road edge may go next: the road edges leaving its end, or, if there are none,
    /// the bridges from its end.
    fn steps(&mut self, edge: GraphId) -> Result<Rc<[Step]>, GraphError> {
        if let Some(steps) = self.steps.get(&edge) {
            return Ok(Rc::clone(steps));
        }
        let facts = self.graph.facts(edge)?;
        let back = self.graph.opposing(edge)?;
        let mut steps = Vec::new();
        for &next in self.graph.leaving(facts.end_node)?.iter() {
            if Some(next) == back || next == edge {
                continue;
            }
            let next_facts = self.graph.facts(next)?;
            if self.is_road(&next_facts) && self.turn_allowed(&facts, &next_facts) {
                steps.push(Step {
                    to: next,
                    bridge: None,
                });
            }
        }
        if steps.is_empty() {
            steps = self.bridges_from(edge, &facts, back)?;
        }
        let steps: Rc<[Step]> = steps.into();
        self.steps.insert(edge, Rc::clone(&steps));
        Ok(steps)
    }

    /// The bridges from the end of a road edge that leads to no other road edge.
    fn bridges_from(
        &mut self,
        from: GraphId,
        from_facts: &EdgeFacts,
        back: Option<GraphId>,
    ) -> Result<Vec<Step>, GraphError> {
        let mut search = BridgeSearch::default();
        for &edge in self.graph.leaving(from_facts.end_node)?.iter() {
            if Some(edge) != back && edge != from {
                self.reach_bridge_edge(&mut search, edge, 0.0, None)?;
            }
        }
        while let Some(Queued { cost, edge }) = search.queue.pop() {
            let Some(entry) = search.reached.get_mut(&edge) else {
                continue;
            };
            if entry.settled || cost > entry.end_m {
                continue;
            }
            entry.settled = true;
            let facts = self.graph.facts(edge)?;
            let edge_back = self.graph.opposing(edge)?;
            for &next in self.graph.leaving(facts.end_node)?.iter() {
                if Some(next) != edge_back && next != edge {
                    self.reach_bridge_edge(&mut search, next, cost, Some(edge))?;
                }
            }
        }

        let mut targets: Vec<(GraphId, (GraphId, f64))> = search.targets.into_iter().collect();
        targets.sort_unstable_by_key(|(edge, _)| edge.value());
        let span = self.settings.bridge_heading_span_m;
        let (Some(gap_start), Some(approach)) = (
            from_facts.shape.last().copied(),
            heading_into_end(&from_facts.shape, span),
        ) else {
            return Ok(Vec::new());
        };
        let mut steps = Vec::new();
        for (target, (last, length_m)) in targets {
            let target_facts = self.graph.facts(target)?;
            let (Some(gap_end), Some(leave)) = (
                target_facts.shape.first().copied(),
                heading_out_of_start(&target_facts.shape, span),
            ) else {
                continue;
            };
            // A U-turn onto the other carriageway.
            let turn = heading_difference_deg(approach, leave);
            if turn > self.settings.max_bridge_turn_deg {
                tracing::debug!(
                    "{}: bridge from {} to {} ({length_m:.0} m) refused: turns {turn:.0} deg",
                    self.chain.label(),
                    from.value(),
                    target.value()
                );
                continue;
            }
            let straight_m = gap_start.distance(gap_end);
            if length_m
                > self.settings.max_bridge_detour * straight_m
                    + self.settings.bridge_detour_allowance_m
            {
                tracing::debug!(
                    "{}: bridge from {} to {} ({length_m:.0} m) refused: {straight_m:.0} m \
                     straight across",
                    self.chain.label(),
                    from.value(),
                    target.value()
                );
                continue;
            }
            tracing::debug!(
                "{}: bridge from {} to {}: {length_m:.0} m, turns {turn:.0} deg",
                self.chain.label(),
                from.value(),
                target.value()
            );
            let mut edges = vec![last];
            let mut cursor = last;
            while let Some(pred) = search.reached.get(&cursor).and_then(|reached| reached.pred) {
                edges.push(pred);
                cursor = pred;
            }
            edges.reverse();
            self.bridges.push(BridgePath { edges, length_m });
            steps.push(Step {
                to: target,
                bridge: Some(self.bridges.len() - 1),
            });
        }
        Ok(steps)
    }

    /// Takes an edge reached by a bridge search, `before_m` from the gap's start,
    /// after the bridge edge `pred` (`None`: the first edge from the gap).
    fn reach_bridge_edge(
        &mut self,
        search: &mut BridgeSearch,
        edge: GraphId,
        before_m: f64,
        pred: Option<GraphId>,
    ) -> Result<(), GraphError> {
        let facts = self.graph.facts(edge)?;
        if !facts.drivable || facts.shortcut || facts.hov_only || self.is_wrong_way(&facts) {
            return Ok(());
        }
        if self.is_road(&facts) {
            // A road edge right at the gap was refused for its turn already:
            // a bridge has at least one edge.
            if let Some(pred) = pred {
                let shorter = search
                    .targets
                    .get(&edge)
                    .is_none_or(|&(_, known)| before_m < known);
                if shorter {
                    search.targets.insert(edge, (pred, before_m));
                }
            }
            return Ok(());
        }
        let end_m = before_m + f64::from(facts.length_m);
        if end_m > self.settings.max_bridge_m {
            return Ok(());
        }
        let better = search
            .reached
            .get(&edge)
            .is_none_or(|known| !known.settled && end_m < known.end_m);
        if better {
            search.reached.insert(
                edge,
                BridgeLabel {
                    end_m,
                    pred,
                    settled: false,
                },
            );
            search.queue.push(Queued { cost: end_m, edge });
        }
        Ok(())
    }

    /// The cheapest paths from a station's candidates through the road graph,
    /// no longer than `max_length_m`.
    fn search(
        &mut self,
        sources: &[Candidate],
        max_length_m: f64,
    ) -> Result<HashMap<GraphId, Label>, GraphError> {
        let mut labels: HashMap<GraphId, Label> = HashMap::new();
        let mut queue = BinaryHeap::new();
        for source in sources {
            let length = f64::from(self.graph.facts(source.edge)?.length_m);
            let start = -source.along * length;
            let better = labels
                .get(&source.edge)
                .is_none_or(|label| start < label.cost);
            if better {
                labels.insert(
                    source.edge,
                    Label {
                        cost: start,
                        length_m: start,
                        pred: None,
                        settled: false,
                    },
                );
                queue.push(Queued {
                    cost: start,
                    edge: source.edge,
                });
            }
        }
        while let Some(Queued { cost, edge }) = queue.pop() {
            let Some(label) = labels.get_mut(&edge) else {
                continue;
            };
            if label.settled || cost > label.cost {
                continue;
            }
            label.settled = true;
            let label = *label;
            if label.length_m > max_length_m {
                // Nothing beyond can join a station.
                continue;
            }
            let length = f64::from(self.graph.facts(edge)?.length_m);
            for step in self.steps(edge)?.iter() {
                let (extra_m, extra_cost) = step.bridge.map_or((0.0, 0.0), |bridge| {
                    let length_m = self.bridges[bridge].length_m;
                    (
                        length_m,
                        length_m * self.settings.bridge_cost_factor + self.settings.bridge_cost_m,
                    )
                });
                let next = Label {
                    cost: label.cost + length + extra_cost,
                    length_m: label.length_m + length + extra_m,
                    pred: Some((edge, step.bridge)),
                    settled: false,
                };
                let better = labels
                    .get(&step.to)
                    .is_none_or(|known| !known.settled && next.cost < known.cost);
                if better {
                    labels.insert(step.to, next);
                    queue.push(Queued {
                        cost: next.cost,
                        edge: step.to,
                    });
                }
            }
        }
        Ok(labels)
    }

    /// Whether a path's length agrees with the distance two mileposts imply.
    fn agrees(&self, path_m: f64, milepost_m: f64) -> bool {
        (path_m - milepost_m).abs()
            <= (self.settings.join_tolerance_fraction * milepost_m)
                .max(self.settings.join_tolerance_m)
    }

    /// The road edges leading into a road edge's start that may precede it.
    fn road_edges_into(&mut self, edge: GraphId) -> Result<Vec<GraphId>, GraphError> {
        let Some(back) = self.graph.opposing(edge)? else {
            return Ok(Vec::new());
        };
        let start_node = self.graph.facts(back)?.end_node;
        let facts = self.graph.facts(edge)?;
        let mut found = Vec::new();
        for &leaving in self.graph.leaving(start_node)?.iter() {
            let Some(into) = self.graph.opposing(leaving)? else {
                continue;
            };
            if into == back || into == edge {
                continue;
            }
            let into_facts = self.graph.facts(into)?;
            if self.is_road(&into_facts) && self.turn_allowed(&into_facts, &facts) {
                found.push(into);
            }
        }
        found.sort_unstable_by_key(GraphId::value);
        found.dedup();
        Ok(found)
    }

    /// The road edges leaving a road edge's end that may follow it (never a bridge).
    fn road_edges_out_of(&mut self, edge: GraphId) -> Result<Vec<GraphId>, GraphError> {
        Ok(self
            .steps(edge)?
            .iter()
            .filter(|step| step.bridge.is_none())
            .map(|step| step.to)
            .collect())
    }
}

/// One road edge of a raw piece, with the bridge crossed to reach it.
type RawStep = (GraphId, Option<usize>);

/// Two stations joined by a path, before the path is made a piece.
struct Join {
    /// The path's road edges, in order, each with the bridge crossed to reach it.
    steps: Vec<RawStep>,
    /// The stations (indexes into the chain), with the candidates the path starts and ends on.
    from: (usize, Candidate),
    to: (usize, Candidate),
    /// Where joins were stitched together ([`stitch`]): the two stations on either side,
    /// with their candidates.
    seams: Vec<[(usize, Candidate); 2]>,
}

/// Builds the line of one chain.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn build_line<G: LineGraph>(
    graph: &mut G,
    chain: &Chain,
    milepost_unit_m: f64,
    settings: &LineSettings,
) -> Result<CarriagewayLine, GraphError> {
    let mut builder = Builder {
        graph,
        chain,
        settings,
        steps: HashMap::new(),
        bridges: Vec::new(),
    };
    let stations = &chain.stations;
    let mut candidates = Vec::with_capacity(stations.len());
    for station in stations {
        candidates.push(builder.candidates(station.position)?);
    }
    let milepost_m: Vec<f64> = stations
        .iter()
        .map(|station| station.milepost * milepost_unit_m)
        .collect();

    let mut start_failures = Vec::new();
    let mut joins: Vec<Join> = Vec::new();
    let mut i = 0;
    while i < stations.len() {
        if candidates[i].is_empty() {
            start_failures.push((i, StartFailure::NoEdgeNear));
            i += 1;
            continue;
        }
        if let Some(join) = join_from(&mut builder, &candidates, &milepost_m, i)? {
            i = join.to.0 + 1;
            joins.push(join);
        } else {
            start_failures.push((i, StartFailure::JoinsNothing));
            i += 1;
        }
    }

    let joins = stitch(&mut builder, joins, &milepost_m)?;
    let mut pieces = Vec::new();
    let mut refused = Vec::new();
    let count = joins.len();
    let mut previous_last: Option<usize> = None;
    let stretch = 1.0 + settings.join_tolerance_fraction;
    for (k, join) in joins.into_iter().enumerate() {
        let (i, j) = (join.from.0, join.to.0);
        // The stations the piece covers: those after the last one the join before joined,
        // up to the last one it joins itself, or to the end for the last join.
        let first_covered = previous_last.map_or(0, |last| last + 1);
        previous_last = Some(j);
        let last_covered = if k + 1 == count {
            stations.len() - 1
        } else {
            j
        };
        let wanted_m = [
            (milepost_m[i] - milepost_m[first_covered]).abs() * stretch
                + settings.extension_margin_m,
            (milepost_m[last_covered] - milepost_m[j]).abs() * stretch
                + settings.extension_margin_m,
        ];
        match assemble(&mut builder, &join, wanted_m, first_covered..=last_covered)? {
            Ok(piece) => pieces.push(piece),
            Err(failure) => refused.push(([i, j], failure)),
        }
    }
    Ok(CarriagewayLine {
        chain: chain.clone(),
        pieces,
        start_failures,
        refused,
    })
}

/// Pieces of a road through one point, for a closure at a point with no stations to join:
/// for each road edge within [`LineSettings::candidate_radius_m`] of the chain's one station
/// (nearest first, and none already in a piece found before), the edge extended each way
/// along the road graph by up to `reach_m`, as a piece is extended past its stations
/// (never over a bridge, a fork, or a dead end, and never more than
/// [`LineSettings::max_extension_m`]). Each piece's one joined station is the point.
///
/// The road edges are those of the chain's road for travel in its signed direction, as for a
/// line; with [`Direction::Both`], those of either direction. Nothing here says which
/// direction a piece runs in: that is for the caller.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn pieces_through<G: LineGraph>(
    graph: &mut G,
    chain: &Chain,
    reach_m: f64,
    settings: &LineSettings,
) -> Result<Vec<LinePiece>, GraphError> {
    let Some(station) = chain.stations.first() else {
        return Ok(Vec::new());
    };
    let mut builder = Builder {
        graph,
        chain,
        settings,
        steps: HashMap::new(),
        bridges: Vec::new(),
    };
    let mut pieces: Vec<LinePiece> = Vec::new();
    for candidate in builder.candidates(station.position)? {
        let known = pieces
            .iter()
            .any(|piece| piece.edges.iter().any(|edge| edge.edge == candidate.edge));
        if known {
            continue;
        }
        let mut road = vec![(candidate.edge, None)];
        let length = f64::from(builder.graph.facts(candidate.edge)?.length_m);
        let (after_m, after_stop) = extend_after(
            &mut builder,
            &mut road,
            (1.0 - candidate.along) * length,
            reach_m,
        )?;
        let (before_m, before_stop) =
            extend_before(&mut builder, &mut road, candidate.along * length, reach_m)?;
        let (edges, bridges) = lay_out(&mut builder, &road)?;
        if check_edges(builder.graph, &edges)?.is_some() {
            continue;
        }
        let Some(index) = edges.iter().position(|edge| edge.edge == candidate.edge) else {
            continue;
        };
        let at = StationOnLine {
            station: 0,
            along_m: edges[index].start_m + candidate.along * edges[index].length_m,
            offset_m: candidate.offset_m,
            edge_index: index,
        };
        let parallels = find_parallels(&mut builder, &edges)?;
        pieces.push(LinePiece {
            edges,
            bridges,
            joined: [at, at],
            stations: 0..=0,
            ends: [
                PieceEnd {
                    wanted_m: reach_m,
                    reached_m: before_m,
                    stop: before_stop,
                },
                PieceEnd {
                    wanted_m: reach_m,
                    reached_m: after_m,
                    stop: after_stop,
                },
            ],
            on_line: vec![at],
            seams: Vec::new(),
            parallels,
        });
    }
    Ok(pieces)
}

/// Joins station `i` to the latest later station that a path through the road graph reaches
/// with a length that agrees with their mileposts, if any.
fn join_from<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    candidates: &[Vec<Candidate>],
    milepost_m: &[f64],
    i: usize,
) -> Result<Option<Join>, GraphError> {
    let settings = *builder.settings;
    let last_m = milepost_m.last().copied().unwrap_or(milepost_m[i]);
    // Nothing longer than this can join station `i` to any station.
    let max_length_m = (last_m - milepost_m[i]).abs() * (1.0 + settings.join_tolerance_fraction)
        + settings.join_tolerance_m;
    let labels = builder.search(&candidates[i], max_length_m)?;
    for j in (i + 1..milepost_m.len()).rev() {
        let gap_m = (milepost_m[j] - milepost_m[i]).abs();
        let mut best: Option<(f64, Candidate)> = None;
        for candidate in &candidates[j] {
            let Some(label) = labels.get(&candidate.edge).filter(|label| label.settled) else {
                continue;
            };
            let length = f64::from(builder.graph.facts(candidate.edge)?.length_m);
            let path_m = label.length_m + candidate.along * length;
            // Not behind the start on the start's own edge, and as long as the mileposts say.
            if path_m <= 0.0 {
                continue;
            }
            if !builder.agrees(path_m, gap_m) {
                tracing::debug!(
                    "{}: {} reaches {} at {path_m:.0} m, but their mileposts say {gap_m:.0} m",
                    builder.chain.label(),
                    builder.chain.stations[i].id,
                    builder.chain.stations[j].id,
                );
                continue;
            }
            let cost = label.cost + candidate.along * length;
            if best.is_none_or(|(known, _)| cost < known) {
                best = Some((cost, *candidate));
            }
        }
        let Some((_, end)) = best else {
            continue;
        };
        let steps = trace_back(&labels, end.edge);
        // The path starts on one of station `i`'s candidates, the search's only sources.
        let start = steps
            .first()
            .and_then(|&(first, _)| candidates[i].iter().find(|c| c.edge == first).copied());
        let Some(start) = start else {
            continue;
        };
        return Ok(Some(Join {
            steps,
            from: (i, start),
            to: (j, end),
            seams: Vec::new(),
        }));
    }
    Ok(None)
}

/// Stitches consecutive joins into one where the road graph (bridges included) leads from
/// the end of one to the start of the next within twice the distance their stations'
/// mileposts imply, plus [`LineSettings::max_stitch_slack_m`].
///
/// Each join's stations agree with their mileposts, and so vouch for its path.
/// Two joins are apart because the path between them disagrees with the mileposts:
/// a milepost equation (a realigned road keeps its old mileposts, SR 16 and I-84 have steps of
/// over 3 km), or stations whose coordinates or mileposts are wrong.
/// Either way, if the road leads on from one to the next, it is one carriageway,
/// and the seam is kept for calibrating mileposts to the line.
/// Where it doesn't (a physical gap, a bridge refused), the pieces stay apart.
fn stitch<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    joins: Vec<Join>,
    milepost_m: &[f64],
) -> Result<Vec<Join>, GraphError> {
    let mut stitched: Vec<Join> = Vec::with_capacity(joins.len());
    for join in joins {
        let Some(previous) = stitched.last_mut() else {
            stitched.push(join);
            continue;
        };
        let (a, end) = previous.to;
        let (b, start) = join.from;
        let gap_m = (milepost_m[b] - milepost_m[a]).abs();
        let max_length_m = 2.0 * gap_m + builder.settings.max_stitch_slack_m;
        let labels = builder.search(&[end], max_length_m)?;
        let reached = labels
            .get(&start.edge)
            .filter(|label| label.settled)
            .map(|label| label.length_m);
        let start_length = f64::from(builder.graph.facts(start.edge)?.length_m);
        let joined = reached.is_some_and(|length_m| {
            let path_m = length_m + start.along * start_length;
            path_m > 0.0 && path_m <= max_length_m
        });
        if !joined {
            stitched.push(join);
            continue;
        }
        let path = trace_back(&labels, start.edge);
        // The path runs from the previous join's last edge to this join's first.
        let mut steps = previous.steps.clone();
        steps.extend(path.into_iter().skip(1));
        steps.extend(join.steps.iter().skip(1).copied());
        // A path that runs back over either join would make a piece that is refused,
        // and lose both: they stay apart instead.
        let distinct: HashSet<GraphId> = steps.iter().map(|(edge, _)| *edge).collect();
        if distinct.len() != steps.len() {
            stitched.push(join);
            continue;
        }
        tracing::debug!(
            "{}: stitched {} to {}",
            builder.chain.label(),
            builder.chain.stations[a].id,
            builder.chain.stations[b].id
        );
        previous.steps = steps;
        previous.seams.push([(a, end), (b, start)]);
        previous.seams.extend(join.seams);
        previous.to = join.to;
    }
    Ok(stitched)
}

/// The road edges of the cheapest path to an edge, from the search's start, in order.
fn trace_back(labels: &HashMap<GraphId, Label>, end: GraphId) -> Vec<RawStep> {
    let mut steps = Vec::new();
    let mut cursor = Some(end);
    while let Some(edge) = cursor {
        // The bridge that led to `edge` is the one recorded with its predecessor.
        let pred = labels.get(&edge).and_then(|label| label.pred);
        steps.push((edge, pred.and_then(|(_, bridge)| bridge)));
        cursor = pred.map(|(edge, _)| edge);
        // Searches never revisit an edge, but a corrupt pred chain must not loop forever.
        if steps.len() > labels.len() {
            break;
        }
    }
    steps.reverse();
    steps
}

/// Extends a run of road edges forward from its last edge, by up to `wanted_m` beyond
/// `reached_m` (how far beyond the joined station the run already reaches).
/// Returns how far it then reaches, and why it stopped.
fn extend_after<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    road: &mut Vec<RawStep>,
    mut reached_m: f64,
    wanted_m: f64,
) -> Result<(f64, ExtensionStop), GraphError> {
    let limit = builder.settings.max_extension_m;
    loop {
        if reached_m >= wanted_m {
            return Ok((reached_m, ExtensionStop::Reached));
        }
        if reached_m >= limit {
            return Ok((reached_m, ExtensionStop::Cap));
        }
        let Some(&(last, _)) = road.last() else {
            return Ok((reached_m, ExtensionStop::DeadEnd));
        };
        match builder.road_edges_out_of(last)?.as_slice() {
            [] => return Ok((reached_m, ExtensionStop::DeadEnd)),
            [next] if road.iter().any(|(edge, _)| edge == next) => {
                return Ok((reached_m, ExtensionStop::Loop));
            }
            [next] => {
                reached_m += f64::from(builder.graph.facts(*next)?.length_m);
                road.push((*next, None));
            }
            _ => return Ok((reached_m, ExtensionStop::Fork)),
        }
    }
}

/// Extends a run of road edges backward from its first edge, as [`extend_after`] does forward.
fn extend_before<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    road: &mut Vec<RawStep>,
    mut reached_m: f64,
    wanted_m: f64,
) -> Result<(f64, ExtensionStop), GraphError> {
    let limit = builder.settings.max_extension_m;
    let mut prepended: Vec<GraphId> = Vec::new();
    let stop = loop {
        if reached_m >= wanted_m {
            break ExtensionStop::Reached;
        }
        if reached_m >= limit {
            break ExtensionStop::Cap;
        }
        let first = prepended
            .last()
            .copied()
            .or_else(|| road.first().map(|(edge, _)| *edge));
        let Some(first) = first else {
            break ExtensionStop::DeadEnd;
        };
        match builder.road_edges_into(first)?.as_slice() {
            [] => break ExtensionStop::DeadEnd,
            [into] if prepended.contains(into) || road.iter().any(|(edge, _)| edge == into) => {
                break ExtensionStop::Loop;
            }
            [into] => {
                reached_m += f64::from(builder.graph.facts(*into)?.length_m);
                prepended.push(*into);
            }
            _ => break ExtensionStop::Fork,
        }
    };
    road.splice(0..0, prepended.into_iter().rev().map(|edge| (edge, None)));
    Ok((reached_m, stop))
}

/// Lays out a run of road edges and the bridges between them as a piece's edges,
/// with their distances.
fn lay_out<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    road: &[RawStep],
) -> Result<(Vec<LineEdge>, Vec<Bridge>), GraphError> {
    let mut edges: Vec<LineEdge> = Vec::new();
    let mut bridges: Vec<Bridge> = Vec::new();
    let mut cursor_m = 0.0;
    for &(edge, bridge) in road {
        if let Some(bridge) = bridge {
            let path = builder.bridges[bridge].edges.clone();
            let first_edge = edges.len();
            let start_m = cursor_m;
            let mut names: Vec<String> = Vec::new();
            for bridge_edge in path {
                let facts = builder.graph.facts(bridge_edge)?;
                for name in describe(&facts) {
                    if names.last() != Some(&name) {
                        names.push(name);
                    }
                }
                let length_m = f64::from(facts.length_m);
                edges.push(LineEdge {
                    edge: bridge_edge,
                    start_m: cursor_m,
                    length_m,
                    claimable: false,
                    bridge: Some(bridges.len()),
                });
                cursor_m += length_m;
            }
            bridges.push(Bridge {
                start_m,
                length_m: cursor_m - start_m,
                edges: first_edge..edges.len(),
                names,
            });
        }
        let facts = builder.graph.facts(edge)?;
        let length_m = f64::from(facts.length_m);
        edges.push(LineEdge {
            edge,
            start_m: cursor_m,
            length_m,
            claimable: builder.is_road(&facts),
            bridge: None,
        });
        cursor_m += length_m;
    }
    Ok((edges, bridges))
}

/// What a bridge edge is, for reports: `ramp` for a ramp, and its names
/// (its route numbers, if it has no names, or its class, if it has neither).
fn describe(facts: &EdgeFacts) -> Vec<String> {
    let mut described = Vec::new();
    if facts.link {
        described.push("ramp".to_owned());
    }
    if facts.names.is_empty() {
        described.extend(facts.route_numbers.iter().cloned());
    } else {
        described.extend(facts.names.iter().cloned());
    }
    if described.is_empty() {
        described.push(format!("unnamed {:?}", facts.class));
    }
    described
}

/// Why a piece's edges can't be a line, if they can't:
/// an edge twice, or an edge and its opposing edge.
fn check_edges<G: LineGraph>(
    graph: &mut G,
    edges: &[LineEdge],
) -> Result<Option<PieceFailure>, GraphError> {
    let ids: HashSet<GraphId> = edges.iter().map(|edge| edge.edge).collect();
    if ids.len() != edges.len() {
        return Ok(Some(PieceFailure::RevisitsEdge));
    }
    for edge in edges {
        if let Some(back) = graph.opposing(edge.edge)?
            && ids.contains(&back)
        {
            return Ok(Some(PieceFailure::UsesBothDirections));
        }
    }
    Ok(None)
}

/// The nearest point on a piece's edges to each of some stations, for those within `radius_m`.
pub(crate) fn stations_on<G: LineGraph>(
    graph: &mut G,
    chain: &Chain,
    edges: &[LineEdge],
    stations: core::ops::RangeInclusive<usize>,
    radius_m: f64,
) -> Result<Vec<StationOnLine>, GraphError> {
    let mut shapes = Vec::with_capacity(edges.len());
    for edge in edges {
        shapes.push(graph.facts(edge.edge)?);
    }
    let mut on_line = Vec::new();
    for station in stations {
        let point = chain.stations[station].position;
        let mut best: Option<StationOnLine> = None;
        for (index, (edge, facts)) in edges.iter().zip(&shapes).enumerate() {
            let Some((offset_m, along)) = project(point, &facts.shape) else {
                continue;
            };
            if best.is_none_or(|known| offset_m < known.offset_m) {
                best = Some(StationOnLine {
                    station,
                    along_m: edge.start_m + along * edge.length_m,
                    offset_m,
                    edge_index: index,
                });
            }
        }
        if let Some(best) = best.filter(|best| best.offset_m <= radius_m) {
            on_line.push(best);
        }
    }
    Ok(on_line)
}

/// Makes a piece of a join: extends it at both ends by up to `wanted_m` (before and after its
/// joined stations), lays out the edges with their distances, checks them,
/// and finds where the covered stations lie on it.
fn assemble<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    join: &Join,
    wanted_m: [f64; 2],
    covered: core::ops::RangeInclusive<usize>,
) -> Result<Result<LinePiece, PieceFailure>, GraphError> {
    let (first_station, start) = join.from;
    let (last_station, end) = join.to;
    let mut road = join.steps.clone();
    let end_length = f64::from(builder.graph.facts(end.edge)?.length_m);
    let (after_m, after_stop) = extend_after(
        builder,
        &mut road,
        (1.0 - end.along) * end_length,
        wanted_m[1],
    )?;
    let start_length = f64::from(builder.graph.facts(start.edge)?.length_m);
    let (before_m, before_stop) =
        extend_before(builder, &mut road, start.along * start_length, wanted_m[0])?;
    let (edges, bridges) = lay_out(builder, &road)?;
    if let Some(failure) = check_edges(builder.graph, &edges)? {
        return Ok(Err(failure));
    }
    // The joined stations' edges are road edges of the piece, each there once.
    let on = |station: usize, candidate: &Candidate| {
        edges
            .iter()
            .position(|edge| edge.edge == candidate.edge && edge.bridge.is_none())
            .map(|index| StationOnLine {
                station,
                along_m: edges[index].start_m + candidate.along * edges[index].length_m,
                offset_m: candidate.offset_m,
                edge_index: index,
            })
    };
    let (Some(first_on), Some(last_on)) = (on(first_station, &start), on(last_station, &end))
    else {
        return Ok(Err(PieceFailure::RevisitsEdge));
    };
    let mut seams = Vec::with_capacity(join.seams.len());
    for [(a, at_a), (b, at_b)] in &join.seams {
        let (Some(on_a), Some(on_b)) = (on(*a, at_a), on(*b, at_b)) else {
            return Ok(Err(PieceFailure::RevisitsEdge));
        };
        seams.push([on_a, on_b]);
    }
    let parallels = find_parallels(builder, &edges)?;
    let on_line = stations_on(
        builder.graph,
        builder.chain,
        &edges,
        covered.clone(),
        builder.settings.candidate_radius_m,
    )?;
    Ok(Ok(LinePiece {
        edges,
        bridges,
        joined: [first_on, last_on],
        stations: covered,
        ends: [
            PieceEnd {
                wanted_m: wanted_m[0],
                reached_m: before_m,
                stop: before_stop,
            },
            PieceEnd {
                wanted_m: wanted_m[1],
                reached_m: after_m,
                stop: after_stop,
            },
        ],
        on_line,
        seams,
        parallels,
    }))
}

/// The stretches of a piece's edges where another road edge leaves a fork
/// and leads back to a later edge of the piece over road edges alone,
/// within [`LineSettings::max_parallel_m`].
fn find_parallels<G: LineGraph>(
    builder: &mut Builder<'_, '_, G>,
    edges: &[LineEdge],
) -> Result<Vec<ParallelStretch>, GraphError> {
    let index_of: HashMap<GraphId, usize> = edges
        .iter()
        .enumerate()
        .filter(|(_, edge)| edge.bridge.is_none())
        .map(|(index, edge)| (edge.edge, index))
        .collect();
    let limit = builder.settings.max_parallel_m;
    let mut found = Vec::new();
    let mut k = 0;
    while k + 1 < edges.len() {
        let (here, next) = (&edges[k], &edges[k + 1]);
        if here.bridge.is_some() || next.bridge.is_some() {
            k += 1;
            continue;
        }
        let mut rejoin: Option<(usize, f64)> = None;
        for other in builder.road_edges_out_of(here.edge)? {
            if other == next.edge || index_of.contains_key(&other) {
                continue;
            }
            // The shortest way along road edges from the other branch back to the piece.
            let mut queue = BinaryHeap::new();
            let mut seen: HashMap<GraphId, f64> = HashMap::new();
            queue.push(Queued {
                cost: 0.0,
                edge: other,
            });
            seen.insert(other, 0.0);
            while let Some(Queued { cost, edge }) = queue.pop() {
                if seen.get(&edge).is_some_and(|&known| cost > known) {
                    continue;
                }
                if let Some(&index) = index_of.get(&edge) {
                    if index > k + 1 && rejoin.is_none_or(|(known, _)| index < known) {
                        rejoin = Some((index, cost));
                    }
                    continue;
                }
                let end_m = cost + f64::from(builder.graph.facts(edge)?.length_m);
                if end_m > limit {
                    continue;
                }
                for after in builder.road_edges_out_of(edge)? {
                    if seen.get(&after).is_none_or(|&known| end_m < known) {
                        seen.insert(after, end_m);
                        queue.push(Queued {
                            cost: end_m,
                            edge: after,
                        });
                    }
                }
            }
        }
        if let Some((index, other_length_m)) = rejoin {
            found.push(ParallelStretch {
                start_m: next.start_m,
                length_m: edges[index].start_m - next.start_m,
                other_length_m,
            });
            k = index;
        } else {
            k += 1;
        }
    }
    Ok(found)
}

/// The distance from a point to a polyline, in meters, and how far along the polyline
/// (from 0 to 1) its nearest point is.
pub(crate) fn project(point: PointLL, shape: &[PointLL]) -> Option<(f64, f64)> {
    let (closest, distance_m, segment) = point.closest_point(shape)?;
    let total = shape_length_m(shape);
    let before = shape_length_m(&shape[..=segment]) + shape[segment].distance(closest);
    let along = if total > 0.0 {
        (before / total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((distance_m, along))
}

/// The heading into a polyline's end, from the vertex about `span_m` before it.
fn heading_into_end(shape: &[PointLL], span_m: f64) -> Option<f64> {
    let end = *shape.last()?;
    let mut walked = 0.0;
    let mut from = end;
    for pair in shape.windows(2).rev() {
        walked += pair[0].distance(pair[1]);
        from = pair[0];
        if walked >= span_m {
            break;
        }
    }
    (from != end).then(|| from.heading(end))
}

/// The heading out of a polyline's start, to the vertex about `span_m` after it.
fn heading_out_of_start(shape: &[PointLL], span_m: f64) -> Option<f64> {
    let start = *shape.first()?;
    let mut walked = 0.0;
    let mut to = start;
    for pair in shape.windows(2) {
        walked += pair[0].distance(pair[1]);
        to = pair[1];
        if walked >= span_m {
            break;
        }
    }
    (to != start).then(|| start.heading(to))
}

/// Whether a direction word (`North`) on a route number an edge carries signs it for a
/// direction: for reports, the length of a line signed for its own direction.
pub fn signed_for(facts: &EdgeFacts, route_numbers: &[String], direction: Direction) -> bool {
    let word = match direction {
        Direction::Northbound => "North",
        Direction::Southbound => "South",
        Direction::Eastbound => "East",
        Direction::Westbound => "West",
        Direction::Both | Direction::Unknown => return false,
    };
    facts.route_numbers.iter().any(|carried| {
        route_numbers.iter().any(|wanted| {
            carried
                .strip_prefix(wanted.as_str())
                .and_then(|rest| rest.strip_prefix(' '))
                == Some(word)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::Station;
    use crate::knowledge::RoadSpec;
    use crate::test_graph::{Kind, SR_99, STREET, TestGraph, at};

    /// A chain of SR 99 stations in order of travel: (id, milepost in km, x, y).
    fn chain(direction: Direction, stations: &[(&str, f64, f64, f64)]) -> Chain {
        Chain {
            road: "099".to_owned(),
            direction,
            spec: RoadSpec {
                route_numbers: vec!["SR 99".to_owned(), "WA 99".to_owned()],
            },
            stations: stations
                .iter()
                .map(|&(id, milepost, x, y)| Station {
                    id: id.to_owned(),
                    milepost,
                    position: at(x, y),
                    description: None,
                    milepost_doubt: None,
                })
                .collect(),
        }
    }

    fn line(graph: &mut TestGraph, chain: &Chain) -> CarriagewayLine {
        build_line(graph, chain, 1000.0, &LineSettings::default()).unwrap()
    }

    fn edges(piece: &LinePiece) -> Vec<GraphId> {
        piece.edges.iter().map(|edge| edge.edge).collect()
    }

    /// Nodes `first..first + count` at `x_m`, every `step_m` north from `y0_m`.
    fn column(graph: &mut TestGraph, first: u64, count: u64, x_m: f64, y0_m: f64, step_m: f64) {
        for k in 0..count {
            #[expect(clippy::cast_precision_loss, reason = "small test counts")]
            graph.node(first + k, x_m, y0_m + step_m * k as f64);
        }
    }

    /// A divided road 5 km long: a northbound carriageway 15 m east of the axis and a
    /// southbound one 15 m west, in 500 m edges, signed `SR 99` with no direction.
    /// Returns the northbound edges, south to north, and the southbound ones, north to south.
    fn divided(graph: &mut TestGraph) -> (Vec<GraphId>, Vec<GraphId>) {
        column(graph, 100, 11, 15.0, 0.0, 500.0);
        column(graph, 200, 11, -15.0, 0.0, 500.0);
        let north: Vec<u64> = (100..111).collect();
        let south: Vec<u64> = (200..211).rev().collect();
        (graph.run(&north, SR_99), graph.run(&south, SR_99))
    }

    #[test]
    fn each_carriageway_of_a_divided_road_gets_its_own_line() {
        let mut graph = TestGraph::default();
        let (north, south) = divided(&mut graph);
        // Stations a little west of the axis: nearer the southbound carriageway.
        let northbound = chain(
            Direction::Northbound,
            &[
                ("n1", 0.75, -5.0, 750.0),
                ("n2", 2.25, -5.0, 2250.0),
                ("n3", 4.25, -5.0, 4250.0),
            ],
        );
        let built = line(&mut graph, &northbound);
        assert_eq!(built.pieces.len(), 1, "{:?}", built.failure());
        let piece = &built.pieces[0];
        // From the edge before the first station (extended 500 m back) to the end.
        assert_eq!(edges(piece), north);
        assert!(piece.edges.iter().all(|edge| edge.claimable));
        assert!(piece.bridges.is_empty());
        assert_eq!(piece.ends.map(|end| end.stop), [ExtensionStop::Reached; 2]);
        // The stations lie along it in order, 20 m off.
        assert_eq!(piece.on_line.len(), 3);
        assert!(
            piece
                .on_line
                .windows(2)
                .all(|w| w[0].along_m < w[1].along_m)
        );
        assert!((piece.joined[0].along_m - 750.0).abs() < 2.0);
        assert!((piece.joined[1].along_m - 4250.0).abs() < 2.0);

        let southbound = chain(
            Direction::Southbound,
            &[
                ("s3", 4.25, 5.0, 4250.0),
                ("s2", 2.25, 5.0, 2250.0),
                ("s1", 0.75, 5.0, 750.0),
            ],
        );
        let built = line(&mut graph, &southbound);
        assert_eq!(built.pieces.len(), 1);
        assert_eq!(edges(&built.pieces[0]), south);
    }

    #[test]
    fn an_undivided_road_gives_each_direction_its_own_directed_edges() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 11, 0.0, 0.0, 500.0);
        let nodes: Vec<u64> = (100..111).collect();
        let (forward, backward) = graph.run_two_way(&nodes, SR_99);
        let northbound = chain(
            Direction::Northbound,
            &[("n1", 0.25, 3.0, 250.0), ("n2", 4.75, 3.0, 4750.0)],
        );
        let built = line(&mut graph, &northbound);
        assert_eq!(edges(&built.pieces[0]), forward);
        let southbound = chain(
            Direction::Southbound,
            &[("s2", 4.75, -3.0, 4750.0), ("s1", 0.25, -3.0, 250.0)],
        );
        let built = line(&mut graph, &southbound);
        assert_eq!(edges(&built.pieces[0]), backward);
    }

    #[test]
    fn a_short_stretch_without_the_number_is_bridged_and_not_claimable() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 11, 0.0, 0.0, 500.0);
        let mut north = graph.run(&[100, 101, 102, 103, 104], SR_99);
        let gap = graph.one_way(&[104, 105], STREET);
        north.push(gap);
        north.extend(graph.run(&(105..111).collect::<Vec<_>>(), SR_99));
        let northbound = chain(
            Direction::Northbound,
            &[("n1", 0.75, 0.0, 750.0), ("n2", 4.25, 0.0, 4250.0)],
        );
        let built = line(&mut graph, &northbound);
        assert_eq!(built.pieces.len(), 1);
        let piece = &built.pieces[0];
        assert_eq!(edges(piece), north);
        let bridged: Vec<&LineEdge> = piece.edges.iter().filter(|e| !e.claimable).collect();
        assert_eq!(bridged.len(), 1);
        assert_eq!(bridged[0].edge, gap);
        assert_eq!(bridged[0].bridge, Some(0));
        assert_eq!(piece.bridges.len(), 1);
        assert_eq!(piece.bridges[0].names, ["Gap Street"]);
        assert!((piece.bridges[0].start_m - 2000.0).abs() < 2.0);
        assert!((piece.bridged_m() - 500.0).abs() < 2.0);
    }

    #[test]
    fn a_long_stretch_without_the_number_splits_the_line() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 11, 0.0, 0.0, 500.0);
        graph.run(&[100, 101, 102, 103], SR_99);
        // 2.5 km unsigned: longer than the longest bridge.
        graph.run(&[103, 104, 105, 106, 107, 108], STREET);
        graph.run(&[108, 109, 110], SR_99);
        let northbound = chain(
            Direction::Northbound,
            &[
                ("n1", 0.25, 0.0, 250.0),
                ("n2", 1.25, 0.0, 1250.0),
                ("n3", 4.25, 0.0, 4250.0),
                ("n4", 4.75, 0.0, 4750.0),
            ],
        );
        let built = line(&mut graph, &northbound);
        assert_eq!(built.pieces.len(), 2);
        assert_eq!(built.pieces[0].joined.map(|s| s.station), [0, 1]);
        assert_eq!(built.pieces[1].joined.map(|s| s.station), [2, 3]);
        assert!(built.pieces.iter().all(|piece| piece.bridges.is_empty()));
        // Each piece stops where the number does.
        assert_eq!(built.pieces[0].ends[1].stop, ExtensionStop::DeadEnd);
        assert_eq!(built.pieces[1].ends[0].stop, ExtensionStop::DeadEnd);
    }

    #[test]
    fn a_bridge_that_loops_far_around_a_short_gap_is_refused() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 5, 0.0, 0.0, 500.0);
        column(&mut graph, 120, 3, 0.0, 2050.0, 500.0);
        graph.run(&[100, 101, 102, 103, 104], SR_99);
        graph.run(&[120, 121, 122], SR_99);
        // Out 300 m east and back: 650 m of street across a 50 m gap.
        graph.node(150, 300.0, 2000.0);
        graph.node(151, 300.0, 2050.0);
        graph.run(&[104, 150, 151, 120], STREET);
        let northbound = chain(
            Direction::Northbound,
            &[
                ("n1", 0.25, 0.0, 250.0),
                ("n2", 1.75, 0.0, 1750.0),
                ("n3", 2.30, 0.0, 2300.0),
                ("n4", 2.80, 0.0, 2800.0),
            ],
        );
        let built = line(&mut graph, &northbound);
        assert_eq!(built.pieces.len(), 2);
        assert!(built.pieces.iter().all(|piece| piece.bridges.is_empty()));
    }

    #[test]
    fn a_bridge_never_makes_a_u_turn_onto_the_other_carriageway() {
        let mut graph = TestGraph::default();
        let (north, south) = divided(&mut graph);
        // The northbound carriageway loses its number past 2 km, for good,
        // and a street from there crosses to the southbound carriageway.
        for edge in &north[4..] {
            let mut unsigned = graph.facts[edge].as_ref().clone();
            unsigned.route_numbers.clear();
            graph.facts.insert(*edge, Rc::new(unsigned));
        }
        graph.node(160, 0.0, 2100.0);
        graph.run(&[104, 160, 206], STREET);
        let northbound = chain(
            Direction::Northbound,
            &[
                ("n1", 0.25, 0.0, 250.0),
                ("n2", 1.75, 0.0, 1750.0),
                ("n3", 4.75, 0.0, 4750.0),
            ],
        );
        let built = line(&mut graph, &northbound);
        let used: HashSet<GraphId> = built.pieces.iter().flat_map(edges).collect();
        assert!(south.iter().all(|edge| !used.contains(edge)));
        assert_eq!(built.pieces.len(), 1);
        assert_eq!(built.pieces[0].joined.map(|s| s.station), [0, 1]);
        assert_eq!(
            built.start_failures,
            [(2, StartFailure::JoinsNothing)],
            "the last station, alone past the gap"
        );
    }

    #[test]
    fn the_other_carriageway_is_never_entered_at_the_end_of_a_divided_stretch() {
        let mut graph = TestGraph::default();
        // Undivided for 2 km, then divided, from a node where the two carriageways meet.
        column(&mut graph, 300, 5, 0.0, 0.0, 500.0);
        let (_, undivided_south) = graph.run_two_way(&[300, 301, 302, 303, 304], SR_99);
        column(&mut graph, 100, 6, 15.0, 2500.0, 500.0);
        column(&mut graph, 200, 6, -15.0, 2500.0, 500.0);
        let mut north_nodes = vec![304];
        north_nodes.extend(100..106);
        let north = graph.run(&north_nodes, SR_99);
        let mut south_nodes: Vec<u64> = (200..206).rev().collect();
        south_nodes.push(304);
        let south = graph.run(&south_nodes, SR_99);
        let mut builder = Builder {
            graph: &mut graph,
            chain: &chain(Direction::Southbound, &[]),
            settings: &LineSettings::default(),
            steps: HashMap::new(),
            bridges: Vec::new(),
        };
        // From the southbound carriageway: on south, never back north.
        let steps = builder.steps(south[south.len() - 1]).unwrap();
        let next: Vec<GraphId> = steps.iter().map(|step| step.to).collect();
        assert_eq!(next, [undivided_south[0]]);
        assert!(!next.contains(&north[0]));
    }

    #[test]
    fn a_station_with_wrong_coordinates_bends_nothing() {
        let mut graph = TestGraph::default();
        let (north, _) = divided(&mut graph);
        // A street 100 m east of the road, which carries no number.
        column(&mut graph, 400, 11, 115.0, 0.0, 500.0);
        graph.run(&(400..411).collect::<Vec<_>>(), STREET);
        let stations = [
            ("n1", 0.75, 15.0, 750.0),
            // On the street.
            ("n2", 2.25, 115.0, 2250.0),
            ("n3", 4.25, 15.0, 4250.0),
        ];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert_eq!(edges(&built.pieces[0]), north);
        assert_eq!(built.pieces[0].on_line.len(), 3);
        assert!(built.pieces[0].on_line[1].offset_m > 90.0);

        // A first station with no road near it starts nothing, and the line is extended back
        // to where its milepost says it is.
        let stations = [
            ("n0", 1.25, 600.0, 1250.0),
            ("n1", 2.25, 15.0, 2250.0),
            ("n2", 4.25, 15.0, 4250.0),
        ];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert_eq!(built.start_failures, [(0, StartFailure::NoEdgeNear)]);
        let piece = &built.pieces[0];
        assert_eq!(piece.stations, 0..=2);
        assert_eq!(piece.ends[0].stop, ExtensionStop::Reached);
        assert!(piece.ends[0].reached_m >= 1000.0 * 1.2 + 500.0);
    }

    #[test]
    fn a_station_out_of_place_along_the_road_joins_nothing() {
        let mut graph = TestGraph::default();
        let (north, _) = divided(&mut graph);
        // The last station's coordinates are 2.5 km short of where its milepost says.
        let stations = [
            ("n1", 0.25, 15.0, 250.0),
            ("n2", 1.25, 15.0, 1250.0),
            ("n3", 4.75, 15.0, 2250.0),
        ];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert_eq!(built.pieces.len(), 1);
        assert_eq!(built.pieces[0].joined.map(|s| s.station), [0, 1]);
        assert_eq!(built.start_failures, [(2, StartFailure::JoinsNothing)]);
        // The line is meant to reach on to where the last station's milepost says it is,
        // and runs to the road's end, short of that.
        let end = built.pieces[0].ends[1];
        assert!((end.wanted_m - (3500.0 * 1.2 + 500.0)).abs() < 1.0);
        assert_eq!(end.stop, ExtensionStop::DeadEnd);
        assert_eq!(edges(&built.pieces[0]), north);
    }

    #[test]
    fn edges_signed_for_the_other_direction_are_never_candidates() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 6, 15.0, 0.0, 500.0);
        column(&mut graph, 200, 6, -15.0, 0.0, 500.0);
        let north_kind = Kind {
            refs: &["SR 99 North"],
            ..SR_99
        };
        let south_kind = Kind {
            refs: &["SR 99 South"],
            ..SR_99
        };
        // Both carriageways run north, as if the southbound one were drawn the wrong way:
        // only the signing tells them apart.
        let north = graph.run(&(100..106).collect::<Vec<_>>(), north_kind);
        let south = graph.run(&(200..206).collect::<Vec<_>>(), south_kind);
        let stations = [("n1", 0.25, -15.0, 250.0), ("n2", 2.25, -15.0, 2250.0)];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert_eq!(edges(&built.pieces[0]), north);
        let used: HashSet<GraphId> = edges(&built.pieces[0]).into_iter().collect();
        assert!(south.iter().all(|edge| !used.contains(edge)));
    }

    #[test]
    fn edges_that_carry_another_number_too_are_on_the_road() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 5, 0.0, 0.0, 500.0);
        let shared = Kind {
            refs: &["US 2", "SR 99"],
            ..SR_99
        };
        let mut north = graph.run(&[100, 101], SR_99);
        north.extend(graph.run(&[101, 102, 103], shared));
        north.extend(graph.run(&[103, 104], SR_99));
        let stations = [("n1", 0.25, 0.0, 250.0), ("n2", 1.75, 0.0, 1750.0)];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert_eq!(edges(&built.pieces[0]), north);
        assert!(built.pieces[0].edges.iter().all(|edge| edge.claimable));
    }

    #[test]
    fn a_parallel_roadway_is_reported_and_the_shorter_one_taken() {
        let mut graph = TestGraph::default();
        column(&mut graph, 100, 7, 0.0, 0.0, 500.0);
        // A collector-distributor road beside the middle kilometer, signed as the road.
        graph.node(170, 60.0, 1250.0);
        graph.node(171, 60.0, 1750.0);
        let mut north = graph.run(&[100, 101, 102], SR_99);
        north.extend(graph.run(&[102, 103, 104], SR_99));
        north.extend(graph.run(&[104, 105, 106], SR_99));
        let distributor = graph.run(&[102, 170, 171, 104], SR_99);
        let stations = [("n1", 0.25, 0.0, 250.0), ("n2", 2.75, 0.0, 2750.0)];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        let piece = &built.pieces[0];
        assert_eq!(edges(piece), north);
        assert!(distributor.iter().all(|edge| !edges(piece).contains(edge)));
        assert_eq!(piece.parallels.len(), 1);
        let parallel = piece.parallels[0];
        assert!((parallel.start_m - 1000.0).abs() < 2.0);
        assert!((parallel.length_m - 1000.0).abs() < 2.0);
        assert!(parallel.other_length_m > 1000.0);

        // A piece that ends just before the fork stops there when extended.
        let stations = [("n1", 0.25, 0.0, 250.0), ("n2", 0.75, 0.0, 750.0)];
        let mut far = chain(Direction::Northbound, &stations);
        // A third station far beyond, which nothing joins, asks for a long extension.
        far.stations.push(Station {
            id: "n3".to_owned(),
            milepost: 9.0,
            position: at(5000.0, 9000.0),
            description: None,
            milepost_doubt: None,
        });
        let built = line(&mut graph, &far);
        assert_eq!(built.pieces[0].ends[1].stop, ExtensionStop::Fork);
    }

    #[test]
    fn joins_apart_for_a_milepost_equation_are_stitched_with_a_seam() {
        let mut graph = TestGraph::default();
        let (north, _) = divided(&mut graph);
        // A realignment shortened the road by 3 km between n2 and n3: their mileposts say
        // 4 km apart, the road 1 km.
        let stations = [
            ("n1", 0.25, 15.0, 250.0),
            ("n2", 1.25, 15.0, 1250.0),
            ("n3", 5.25, 15.0, 2250.0),
            ("n4", 7.75, 15.0, 4750.0),
        ];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert_eq!(built.pieces.len(), 1);
        let piece = &built.pieces[0];
        assert_eq!(edges(piece), north);
        assert_eq!(piece.joined.map(|s| s.station), [0, 3]);
        assert_eq!(piece.seams.len(), 1);
        assert_eq!(piece.seams[0].map(|s| s.station), [1, 2]);
        assert!((piece.seams[0][1].along_m - piece.seams[0][0].along_m - 1000.0).abs() < 2.0);
    }

    #[test]
    fn two_stations_that_disagree_with_the_road_make_no_line() {
        let mut graph = TestGraph::default();
        divided(&mut graph);
        let stations = [("n1", 0.25, 15.0, 250.0), ("n2", 4.25, 15.0, 1750.0)];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert!(built.pieces.is_empty());
        assert_eq!(
            built.start_failures,
            [
                (0, StartFailure::JoinsNothing),
                (1, StartFailure::JoinsNothing)
            ]
        );
        assert!(
            built
                .failure()
                .unwrap()
                .contains("agrees with their mileposts")
        );

        let stations = [("n1", 0.25, 900.0, 250.0), ("n2", 4.25, 900.0, 4250.0)];
        let built = line(&mut graph, &chain(Direction::Northbound, &stations));
        assert!(
            built
                .failure()
                .unwrap()
                .contains("no station lies within reach")
        );
    }

    #[test]
    fn headings_at_the_ends_of_a_shape() {
        let shape = [at(0.0, 0.0), at(0.0, 100.0), at(100.0, 100.0)];
        // Over 30 m: the last segment only, heading east; the first only, heading north.
        assert!(heading_difference_deg(heading_into_end(&shape, 30.0).unwrap(), 90.0) < 0.5);
        assert!(heading_difference_deg(heading_out_of_start(&shape, 30.0).unwrap(), 0.0) < 0.5);
        // Over the whole shape: north-east, both ways.
        assert!(heading_difference_deg(heading_into_end(&shape, 500.0).unwrap(), 45.0) < 0.5);
        assert!(heading_difference_deg(heading_out_of_start(&shape, 500.0).unwrap(), 45.0) < 0.5);
        assert_eq!(heading_into_end(&[at(0.0, 0.0)], 30.0), None);
        assert_eq!(heading_out_of_start(&[], 30.0), None);
    }

    #[test]
    fn projections_onto_a_shape() {
        let shape = [at(0.0, 0.0), at(0.0, 100.0), at(0.0, 300.0)];
        let (distance, along) = project(at(10.0, 150.0), &shape).unwrap();
        assert!((distance - 10.0).abs() < 0.1);
        assert!((along - 0.5).abs() < 0.01);
        let (_, along) = project(at(0.0, 400.0), &shape).unwrap();
        assert!((along - 1.0).abs() < 1e-9);
        assert_eq!(project(at(0.0, 0.0), &[]), None);
    }

    #[test]
    fn the_queue_takes_the_cheapest_first_and_breaks_ties_by_edge() {
        let edge = |index| GraphId::try_from_components(0, 0, index).unwrap();
        let mut queue = BinaryHeap::new();
        for (cost, index) in [(5.0, 1), (-1.0, 2), (5.0, 0), (f64::INFINITY, 3)] {
            queue.push(Queued {
                cost,
                edge: edge(index),
            });
        }
        let order: Vec<u64> = core::iter::from_fn(|| queue.pop())
            .map(|queued| queued.edge.feature_index())
            .collect();
        assert_eq!(order, [2, 0, 1, 3]);
    }

    #[test]
    fn signing_for_a_direction_is_read_from_route_numbers() {
        let mut graph = TestGraph::default();
        graph.node(1, 0.0, 0.0);
        graph.node(2, 0.0, 100.0);
        let signed = graph.one_way(
            &[1, 2],
            Kind {
                refs: &["SR 99 North"],
                ..SR_99
            },
        );
        let plain = graph.one_way(&[1, 2], SR_99);
        let numbers = ["SR 99".to_owned()];
        let north = Direction::Northbound;
        assert!(signed_for(&graph.facts[&signed], &numbers, north));
        assert!(!signed_for(
            &graph.facts[&signed],
            &numbers,
            Direction::Southbound
        ));
        assert!(!signed_for(&graph.facts[&plain], &numbers, north));
        assert!(!signed_for(
            &graph.facts[&signed],
            &["SR 9".to_owned()],
            north
        ));
        assert!(!signed_for(
            &graph.facts[&signed],
            &numbers,
            Direction::Both
        ));
    }

    #[test]
    fn bridge_edges_are_described_by_name_ramp_or_class() {
        let mut graph = TestGraph::default();
        graph.node(1, 0.0, 0.0);
        graph.node(2, 0.0, 100.0);
        let ramp = graph.one_way(
            &[1, 2],
            Kind {
                refs: &["SR 99"],
                names: &[],
                link: true,
            },
        );
        let street = graph.one_way(&[1, 2], STREET);
        let bare = graph.one_way(
            &[1, 2],
            Kind {
                refs: &[],
                names: &[],
                link: false,
            },
        );
        assert_eq!(describe(&graph.facts[&ramp]), ["ramp", "SR 99"]);
        assert_eq!(describe(&graph.facts[&street]), ["Gap Street"]);
        assert_eq!(describe(&graph.facts[&bare]), ["unnamed Primary"]);
    }
}
