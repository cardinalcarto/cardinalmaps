//! Stations placed on their carriageway lines ([`crate::carriageway`]) by milepost,
//! and what each then governs.
//!
//! # Calibration
//!
//! Each piece of a line is calibrated on its own, from its **anchors**: stations whose
//! coordinates lie within [`PlacementSettings::anchor_radius_m`] of the piece, placed at their
//! nearest point on it. Consecutive anchors **agree** when the line's length between them is
//! within [`PlacementSettings::calibration_tolerance_m`] plus
//! [`PlacementSettings::calibration_tolerance_fraction`] of what their mileposts imply,
//! and the second is no more than [`PlacementSettings::order_slack_m`] behind the first.
//!
//! - An anchor that disagrees with both its neighbors, while they agree with each other
//!   (skipping it), is an **outlier**: one station whose coordinates or milepost are wrong.
//!   Outliers are not anchors. At either end of a piece there is no second neighbor to tell
//!   an outlier from a step, so an end anchor is never an outlier: it is a step.
//! - Wherever two consecutive anchors (outliers aside) still disagree, the mileposts **step**
//!   (a milepost equation, or a bad pair of stations): calibration breaks there.
//!   It also breaks at a piece's seams ([`crate::carriageway::LinePiece::seams`]).
//!
//! What is left is a piece's **stretches**: runs of consecutive anchors that agree.
//!
//! # Placement
//!
//! An anchor is placed at its nearest point on the piece. Any other station is placed by
//! interpolating its milepost between the anchors before and after it in the same stretch.
//! Nothing is extrapolated: a station before a piece's first anchor or after its last,
//! or between two stretches, is dropped. A station placed by milepost whose coordinates are
//! farther than [`MatchSettings::milepost_max_offset_m`] from where it was placed is refused,
//! and so is one the provider's own words cast doubt on placing by milepost
//! ([`crate::knowledge::RoadKnowledge::milepost_doubt`]).
//!
//! A station placed on a bridge edge, or on an edge that takes no claims, is dropped.
//! Edges take no claims where they aren't a carriageway of the road (bridges),
//! along a parallel stretch (where nothing says which roadway a station measures),
//! and where the line of the same road in the opposite direction uses the same edge
//! (an undivided junction or a roundabout).
//!
//! # Governing
//!
//! A placed station up to [`PlacementSettings::order_slack_m`] behind the one before it
//! is taken to be at the same place; two farther out of order are both dropped.
//!
//! Placed stations govern their piece by [`chain_extents`], with each piece as a path piece
//! and the station's position on the line as its milepost: the line was built and calibrated
//! from the mileposts already, so every two consecutive placed stations of a piece are joined.
//! Edges claimed by more than one line, or by overlapping claims, go to no one,
//! as in the static match.

use std::collections::{BTreeMap, HashMap, HashSet};
use valhalla_graphtile::GraphId;
use valhalla_graphtile::midgard::PointLL;
use valinor_live_traffic::Direction;

use crate::carriageway::{CarriagewayLine, LineGraph, LinePiece, StationOnLine, stations_on};
use crate::chain::{Chain, DropReason};
use crate::extent::{ChainExtents, Claim, PathEdge, PlacedStation, chain_extents};
use crate::graph::{GraphError, opposite};
use crate::knowledge::MilepostDoubt;
use crate::settings::MatchSettings;
use crate::static_match::{Conflict, EdgePlan, PlanClaim};

/// How stations are calibrated and placed on lines.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlacementSettings {
    /// A station within this distance of its piece is an anchor candidate, in meters.
    /// The same as [`crate::carriageway::LineSettings::candidate_radius_m`].
    pub anchor_radius_m: f64,
    /// See the module documentation. Meters.
    pub calibration_tolerance_m: f64,
    /// See the module documentation. A share of the milepost distance.
    pub calibration_tolerance_fraction: f64,
    /// How far a station may be behind the one before it along the line and still be taken
    /// to be at the same place, in meters: projection noise between two stations a few
    /// meters apart by milepost.
    pub order_slack_m: f64,
}

impl Default for PlacementSettings {
    fn default() -> Self {
        Self {
            anchor_radius_m: 100.0,
            // Two mileposts rounded to 0.01 mile, and the projection of a station up to the
            // anchor radius off the line, at a slant: well under this.
            calibration_tolerance_m: 150.0,
            // Lines and mileposts disagree by a few percent over long gaps
            // (SR 99 by 6 % over 6 km); a station 500 m off disagrees with neighbors
            // up to 3.5 km away.
            calibration_tolerance_fraction: 0.1,
            order_slack_m: 25.0,
        }
    }
}

/// An anchor candidate, for [`calibrate`]: a station near its piece.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorCandidate {
    /// The station (an index into the chain).
    pub station: usize,
    /// Its milepost in meters, signed so that it rises in the order of travel.
    pub milepost_m: f64,
    /// Its nearest point along the piece, in meters.
    pub along_m: f64,
}

/// How two consecutive anchor candidates disagree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Disagreement {
    /// The stations (indexes into the chain), in order of travel.
    pub stations: [usize; 2],
    /// The line's length between them, in meters (negative where they are out of order).
    pub line_m: f64,
    /// What their mileposts imply, in meters.
    pub milepost_m: f64,
}

impl Disagreement {
    /// The disagreement in a few words, for reports.
    pub fn describe(&self) -> String {
        format!(
            "{:.0} m along the line, {:.0} m by milepost ({:+.0} m)",
            self.line_m,
            self.milepost_m,
            self.line_m - self.milepost_m
        )
    }
}

/// Why calibration breaks between two consecutive anchors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakKind {
    /// They disagree.
    Step,
    /// A seam of the piece lies between them.
    Seam,
}

/// Where calibration breaks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Break {
    pub kind: BreakKind,
    pub between: Disagreement,
}

/// A piece's calibration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Calibration {
    /// Runs of consecutive anchors that agree (indexes into the candidates), in order.
    pub stretches: Vec<Vec<usize>>,
    /// Outliers (indexes into the candidates), with the disagreements that made them so.
    pub outliers: Vec<(usize, Vec<Disagreement>)>,
    pub breaks: Vec<Break>,
}

/// Calibrates a piece from its anchor candidates, in order of travel
/// (see the module documentation). `seams` are the stations either side of each seam.
pub fn calibrate(
    candidates: &[AnchorCandidate],
    seams: &[[usize; 2]],
    settings: &PlacementSettings,
) -> Calibration {
    let between = |a: usize, b: usize| Disagreement {
        stations: [candidates[a].station, candidates[b].station],
        line_m: candidates[b].along_m - candidates[a].along_m,
        milepost_m: candidates[b].milepost_m - candidates[a].milepost_m,
    };
    let agree = |a: usize, b: usize| {
        let d = between(a, b);
        d.line_m > -settings.order_slack_m
            && (d.line_m - d.milepost_m).abs()
                <= settings.calibration_tolerance_m
                    + settings.calibration_tolerance_fraction * d.milepost_m.abs()
    };
    let n = candidates.len();
    let mut calibration = Calibration::default();
    let mut outlier = vec![false; n];
    for (i, flag) in outlier.iter_mut().enumerate() {
        let is_outlier =
            i > 0 && i + 1 < n && !agree(i - 1, i) && !agree(i, i + 1) && agree(i - 1, i + 1);
        if is_outlier {
            *flag = true;
            let mut against = Vec::new();
            if i > 0 {
                against.push(between(i - 1, i));
            }
            if i + 1 < n {
                against.push(between(i, i + 1));
            }
            calibration.outliers.push((i, against));
        }
    }
    let anchors: Vec<usize> = (0..n).filter(|&i| !outlier[i]).collect();
    let mut stretch: Vec<usize> = Vec::new();
    for &i in &anchors {
        if let Some(&previous) = stretch.last() {
            let (a, b) = (candidates[previous].station, candidates[i].station);
            let kind = if !agree(previous, i) {
                Some(BreakKind::Step)
            } else if seams.iter().any(|&[s, t]| a <= s && t <= b) {
                Some(BreakKind::Seam)
            } else {
                None
            };
            if let Some(kind) = kind {
                calibration.breaks.push(Break {
                    kind,
                    between: between(previous, i),
                });
                calibration.stretches.push(core::mem::take(&mut stretch));
            }
        }
        stretch.push(i);
    }
    if !stretch.is_empty() {
        calibration.stretches.push(stretch);
    }
    calibration
}

/// How a station was placed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlacedBy {
    /// At its nearest point on the piece: it is an anchor.
    Anchor,
    /// By its milepost, between two anchors of its stretch (indexes into the chain).
    Milepost { between: [usize; 2] },
}

/// Where a station was placed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinePosition {
    /// The piece (an index into the line's pieces).
    pub piece: usize,
    pub along_m: f64,
    /// The edge it is on (an index into the piece's edges).
    pub edge_index: usize,
    /// Meters from its coordinates to its position.
    pub offset_m: f64,
    pub by: PlacedBy,
}

/// Why an edge of a line takes no claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NoClaim {
    /// It is part of a bridge.
    Bridge,
    /// It is along a parallel stretch.
    Parallel,
    /// The line of the same road in the opposite direction uses it too.
    SharedWithOpposite,
}

impl NoClaim {
    /// The reason in a few words, for reports.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Bridge => "a bridge edge (not the road)",
            Self::Parallel => "along a parallel stretch (two roadways carry the road)",
            Self::SharedWithOpposite => "shared with the opposite direction's line",
        }
    }
}

/// Why a station of a line governs nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineDrop {
    /// Its road and direction have no line.
    NoLine,
    /// No piece of the line covers it.
    NotCovered,
    /// It isn't an anchor, and lies before its piece's first anchor or after its last.
    BeyondEndAnchors,
    /// It isn't an anchor, and lies between two stretches of its piece.
    BetweenStretches(Break),
    /// Placed by milepost, its coordinates are this far from its position.
    FarFromMilepostPosition { offset_m: f64 },
    /// It isn't an anchor, and its provider's words cast doubt on placing it by milepost.
    MilepostDoubted(MilepostDoubt),
    /// Its position is on an edge that takes no claims.
    OnNoClaimEdge(NoClaim),
    /// Placed this far behind (or ahead of) the station before (or after) it along the line.
    OutOfOrder { other: usize, by_m: f64 },
    /// Placed, but no other station of its piece is placed (so nothing joins it).
    Isolated,
}

impl LineDrop {
    /// The reason in a few words, for reports. `chain` is the station's chain.
    pub fn describe(&self, chain: &Chain) -> String {
        let id = |station: usize| {
            chain
                .stations
                .get(station)
                .map_or("?", |station| station.id.as_str())
        };
        match self {
            Self::NoLine => "its road and direction have no line".to_owned(),
            Self::NotCovered => "no piece of the line covers it".to_owned(),
            Self::BeyondEndAnchors => {
                "not an anchor, and beyond its piece's end anchors (no extrapolation)".to_owned()
            }
            Self::BetweenStretches(step) => format!(
                "not an anchor, and between two calibration stretches ({:?} between {} and {}: \
                 {})",
                step.kind,
                id(step.between.stations[0]),
                id(step.between.stations[1]),
                step.between.describe()
            ),
            Self::FarFromMilepostPosition { offset_m } => format!(
                "its coordinates are {offset_m:.0} m from where its milepost places it on the line"
            ),
            Self::MilepostDoubted(doubt) => format!(
                "not an anchor, and not placed by milepost: {}",
                match doubt {
                    MilepostDoubt::NamesRampMeter => "its name names a ramp meter",
                    MilepostDoubt::CallsItselfARamp => "its name calls it a ramp",
                }
            ),
            Self::OnNoClaimEdge(why) => format!("placed on an edge that takes no claims: {}", {
                why.describe()
            }),
            Self::OutOfOrder { other, by_m } => format!(
                "placed {by_m:.0} m out of order along the line with station {}",
                id(*other)
            ),
            Self::Isolated => "the only station placed on its piece".to_owned(),
        }
    }

    /// The reason's kind, for grouping in reports.
    pub const fn kind(&self) -> &'static str {
        self.reason().describe()
    }

    /// The reason, as the static match records it.
    pub const fn reason(&self) -> DropReason {
        match self {
            Self::NoLine => DropReason::NoLine,
            Self::NotCovered => DropReason::NotCovered,
            Self::BeyondEndAnchors => DropReason::BeyondEndAnchors,
            Self::BetweenStretches(_) => DropReason::BetweenStretches,
            Self::FarFromMilepostPosition { .. } => DropReason::FarFromMilepostPosition,
            Self::MilepostDoubted(_) => DropReason::MilepostDoubted,
            Self::OnNoClaimEdge(NoClaim::Bridge) => DropReason::OnBridge,
            Self::OnNoClaimEdge(NoClaim::Parallel) => DropReason::OnParallel,
            Self::OnNoClaimEdge(NoClaim::SharedWithOpposite) => DropReason::OnSharedEdge,
            Self::OutOfOrder { .. } => DropReason::OutOfOrder,
            Self::Isolated => DropReason::Isolated,
        }
    }
}

/// What became of one station of a line.
#[derive(Clone, Debug, PartialEq)]
pub struct StationOutcome {
    /// The station (an index into the chain).
    pub station: usize,
    /// Its nearest point on the piece that covers it, if one does.
    pub nearest: Option<(usize, StationOnLine)>,
    /// Why it isn't an anchor though it is near its piece: the disagreements that made it an
    /// outlier.
    pub outlier: Option<Vec<Disagreement>>,
    /// Where it was placed, if anywhere (even if it was dropped afterwards).
    pub position: Option<LinePosition>,
    /// Why it governs nothing, if it doesn't.
    pub dropped: Option<LineDrop>,
}

/// One line's stations, placed, and what they govern.
#[derive(Clone, Debug, PartialEq)]
pub struct LinePlacement {
    /// In chain order.
    pub stations: Vec<StationOutcome>,
    /// Per piece.
    pub calibrations: Vec<Calibration>,
    /// Per piece, the anchor candidates its calibration indexes.
    pub candidates: Vec<Vec<AnchorCandidate>>,
    /// Per piece, the edges that take no claims (indexes into the piece's edges) and why.
    pub no_claim: Vec<BTreeMap<usize, NoClaim>>,
    /// The line's pieces as one path, piece by piece.
    pub path: Vec<PathEdge>,
    /// With chain-local station indexes.
    pub extents: ChainExtents,
}

/// A feed's lines, placed, with the edges their stations govern.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedPlacement {
    /// Per line, in the order of the lines.
    pub lines: Vec<LinePlacement>,
    /// As the static match has them, with `chain` the index of the line,
    /// and stations as indexes into the feed.
    pub edges: Vec<EdgePlan>,
    pub conflicts: Vec<Conflict>,
}

/// The edges of each piece that take no claims.
pub(crate) fn no_claim_edges<S: core::hash::BuildHasher>(
    line: &CarriagewayLine,
    opposite_edges: Option<&HashSet<GraphId, S>>,
) -> Vec<BTreeMap<usize, NoClaim>> {
    line.pieces
        .iter()
        .map(|piece| {
            let mut found = BTreeMap::new();
            for (index, edge) in piece.edges.iter().enumerate() {
                let (start, end) = (edge.start_m, edge.start_m + edge.length_m);
                let why = if !edge.claimable || edge.bridge.is_some() {
                    Some(NoClaim::Bridge)
                } else if opposite_edges.is_some_and(|edges| edges.contains(&edge.edge)) {
                    Some(NoClaim::SharedWithOpposite)
                } else if piece.parallels.iter().any(|stretch| {
                    start.max(stretch.start_m) + 0.5 < end.min(stretch.start_m + stretch.length_m)
                }) {
                    Some(NoClaim::Parallel)
                } else {
                    None
                };
                if let Some(why) = why {
                    found.insert(index, why);
                }
            }
            found
        })
        .collect()
}

/// The anchors either side of a station that isn't one, in the same stretch
/// (indexes into the chain). `anchor_of` gives each anchor's stretch (and place in it).
///
/// Fails with `None` where the station is before the first anchor or after the last,
/// and with the stretch before it where the anchors either side are in different stretches
/// (so the break after that stretch lies between them).
fn anchors_around(
    anchor_of: &BTreeMap<usize, (usize, usize)>,
    station: usize,
) -> Result<[usize; 2], Option<usize>> {
    let before = anchor_of.range(..station).next_back();
    let after = anchor_of.range(station + 1..).next();
    let (Some((&a, &(sa, _))), Some((&b, &(sb, _)))) = (before, after) else {
        return Err(None);
    };
    if sa == sb { Ok([a, b]) } else { Err(Some(sa)) }
}

/// Where a milepost falls along the line, by its share of the way between two anchors'
/// mileposts: `a` and `b` are each an anchor's milepost and distance along the line, in meters.
fn interpolate(milepost_m: f64, a: [f64; 2], b: [f64; 2]) -> f64 {
    let share = (milepost_m - a[0]) / (b[0] - a[0]);
    a[1] + share * (b[1] - a[1])
}

/// The edge of a piece a distance along it is on.
fn edge_at(piece: &LinePiece, along_m: f64) -> usize {
    piece
        .edges
        .partition_point(|edge| edge.start_m <= along_m)
        .saturating_sub(1)
}

/// The point a distance along a piece.
fn point_at<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    along_m: f64,
) -> Result<Option<PointLL>, GraphError> {
    let Some(edge) = piece.edges.get(edge_at(piece, along_m)) else {
        return Ok(None);
    };
    let facts = graph.facts(edge.edge)?;
    let fraction = if edge.length_m > 0.0 {
        (along_m - edge.start_m) / edge.length_m
    } else {
        0.0
    };
    Ok(facts.point_at(fraction))
}

/// Places a line's stations (see the module documentation) and works out what they govern.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
#[expect(clippy::too_many_lines, reason = "the placement rules, in order")]
pub fn place_line<G: LineGraph, S: core::hash::BuildHasher>(
    graph: &mut G,
    line: &CarriagewayLine,
    opposite_edges: Option<&HashSet<GraphId, S>>,
    milepost_unit_m: f64,
    settings: &PlacementSettings,
    matching: &MatchSettings,
) -> Result<LinePlacement, GraphError> {
    let chain = &line.chain;
    let rising = chain
        .stations
        .last()
        .zip(chain.stations.first())
        .is_none_or(|(last, first)| last.milepost >= first.milepost);
    let travel_m = |station: usize| {
        let m = chain.stations[station].milepost * milepost_unit_m;
        if rising { m } else { -m }
    };
    let no_claim = no_claim_edges(line, opposite_edges);
    let mut stations: Vec<StationOutcome> = (0..chain.stations.len())
        .map(|station| StationOutcome {
            station,
            nearest: None,
            outlier: None,
            position: None,
            dropped: Some(if line.pieces.is_empty() {
                LineDrop::NoLine
            } else {
                LineDrop::NotCovered
            }),
        })
        .collect();
    let mut calibrations = Vec::with_capacity(line.pieces.len());
    let mut all_candidates = Vec::with_capacity(line.pieces.len());
    for (k, piece) in line.pieces.iter().enumerate() {
        let nearest = stations_on(
            graph,
            chain,
            &piece.edges,
            piece.stations.clone(),
            f64::INFINITY,
        )?;
        let candidates: Vec<AnchorCandidate> = nearest
            .iter()
            .filter(|on| on.offset_m <= settings.anchor_radius_m)
            .map(|on| AnchorCandidate {
                station: on.station,
                milepost_m: travel_m(on.station),
                along_m: on.along_m,
            })
            .collect();
        let seams: Vec<[usize; 2]> = piece
            .seams
            .iter()
            .map(|[a, b]| [a.station, b.station])
            .collect();
        let calibration = calibrate(&candidates, &seams, settings);
        for (i, against) in &calibration.outliers {
            stations[candidates[*i].station].outlier = Some(against.clone());
        }
        let nearest_of: HashMap<usize, StationOnLine> =
            nearest.iter().map(|on| (on.station, *on)).collect();
        // The stretch and place in it of each anchor, by station.
        let mut anchor_of: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
        for (s, stretch) in calibration.stretches.iter().enumerate() {
            for (place, &i) in stretch.iter().enumerate() {
                anchor_of.insert(candidates[i].station, (s, place));
            }
        }
        for station in piece.stations.clone() {
            let outcome = &mut stations[station];
            outcome.nearest = nearest_of.get(&station).map(|on| (k, *on));
            outcome.dropped = None;
            let position = if anchor_of.contains_key(&station) {
                let on = nearest_of[&station];
                LinePosition {
                    piece: k,
                    along_m: on.along_m,
                    edge_index: on.edge_index,
                    offset_m: on.offset_m,
                    by: PlacedBy::Anchor,
                }
            } else {
                let [a, b] = match anchors_around(&anchor_of, station) {
                    Ok(pair) => pair,
                    Err(None) => {
                        outcome.dropped = Some(LineDrop::BeyondEndAnchors);
                        continue;
                    }
                    Err(Some(stretch)) => {
                        let step = calibration.breaks[stretch];
                        outcome.dropped = Some(LineDrop::BetweenStretches(step));
                        continue;
                    }
                };
                let along_m = interpolate(
                    travel_m(station),
                    [travel_m(a), nearest_of[&a].along_m],
                    [travel_m(b), nearest_of[&b].along_m],
                );
                let offset_m = point_at(graph, piece, along_m)?.map_or(f64::INFINITY, |point| {
                    point.distance(chain.stations[station].position)
                });
                LinePosition {
                    piece: k,
                    along_m,
                    edge_index: edge_at(piece, along_m),
                    offset_m,
                    by: PlacedBy::Milepost { between: [a, b] },
                }
            };
            outcome.position = Some(position);
            let by_milepost = matches!(position.by, PlacedBy::Milepost { .. });
            if let (true, Some(doubt)) = (by_milepost, chain.stations[station].milepost_doubt) {
                outcome.dropped = Some(LineDrop::MilepostDoubted(doubt));
            } else if by_milepost && position.offset_m > matching.milepost_max_offset_m {
                outcome.dropped = Some(LineDrop::FarFromMilepostPosition {
                    offset_m: position.offset_m,
                });
            } else if let Some(why) = no_claim[k].get(&position.edge_index) {
                outcome.dropped = Some(LineDrop::OnNoClaimEdge(*why));
            }
        }
        calibrations.push(calibration);
        all_candidates.push(candidates);
    }

    // The pieces as one path, and the placed stations on it.
    let mut path = Vec::new();
    let mut first_index = Vec::with_capacity(line.pieces.len());
    for (k, piece) in line.pieces.iter().enumerate() {
        first_index.push(path.len());
        for (index, edge) in piece.edges.iter().enumerate() {
            path.push(PathEdge {
                edge: edge.edge.value(),
                length_m: edge.length_m,
                start_m: edge.start_m,
                piece: k,
                claimable: !no_claim[k].contains_key(&index),
            });
        }
    }
    let mut placed: Vec<PlacedStation> = stations
        .iter()
        .filter(|outcome| outcome.dropped.is_none())
        .filter_map(|outcome| {
            let position = outcome.position?;
            Some(PlacedStation {
                station: u32::try_from(outcome.station).ok()?,
                path_index: first_index[position.piece] + position.edge_index,
                along_m: position.along_m,
                milepost_m: position.along_m,
            })
        })
        .collect();
    // Stations in order along each piece: a little out of order is the same place,
    // more is a contradiction neither side of which can be trusted.
    let piece_of = |station: &PlacedStation| path[station.path_index].piece;
    let mut out_of_order = Vec::new();
    for i in 1..placed.len() {
        let (before, here) = (placed[i - 1], placed[i]);
        if piece_of(&before) != piece_of(&here) || here.along_m > before.along_m {
            continue;
        }
        let by_m = before.along_m - here.along_m;
        if by_m <= settings.order_slack_m {
            placed[i].along_m = before.along_m + 0.01;
            placed[i].milepost_m = placed[i].along_m;
        } else {
            out_of_order.push((before.station as usize, here.station as usize, by_m));
        }
    }
    for &(a, b, by_m) in &out_of_order {
        stations[a].dropped = Some(LineDrop::OutOfOrder { other: b, by_m });
        stations[b].dropped = Some(LineDrop::OutOfOrder { other: a, by_m });
    }
    placed.retain(|station| stations[station.station as usize].dropped.is_none());
    let extents = chain_extents(&path, &placed, matching);
    for (station, reason) in &extents.dropped {
        if let Some(outcome) = stations.get_mut(*station as usize) {
            outcome.dropped = Some(match reason {
                DropReason::Isolated => LineDrop::Isolated,
                // chain_extents drops for nothing else, given a placed station's edge.
                _ => LineDrop::NotCovered,
            });
        }
    }
    Ok(LinePlacement {
        stations,
        calibrations,
        candidates: all_candidates,
        no_claim,
        path,
        extents,
    })
}

/// Places every line of a feed and gathers what their stations govern into edge plans,
/// as the static match does: an edge claimed by more than one line, or by overlapping
/// unconditional claims, goes to no one.
///
/// `feed_index` gives a station's index in the feed from its ID.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn place_feed<G: LineGraph>(
    graph: &mut G,
    lines: &[CarriagewayLine],
    feed_index: &dyn Fn(&str) -> Option<u32>,
    milepost_unit_m: f64,
    settings: &PlacementSettings,
    matching: &MatchSettings,
) -> Result<FeedPlacement, GraphError> {
    let edge_sets: HashMap<(&str, Direction), HashSet<GraphId>> = lines
        .iter()
        .map(|line| {
            (
                (line.chain.road.as_str(), line.chain.direction),
                line.pieces
                    .iter()
                    .flat_map(|piece| piece.edges.iter().map(|edge| edge.edge))
                    .collect(),
            )
        })
        .collect();
    let mut placements = Vec::with_capacity(lines.len());
    let mut claimed: BTreeMap<u64, Vec<(u32, Claim)>> = BTreeMap::new();
    for (line, line_index) in lines.iter().zip(0u32..) {
        let opposite_edges =
            edge_sets.get(&(line.chain.road.as_str(), opposite(line.chain.direction)));
        let placement = place_line(
            graph,
            line,
            opposite_edges,
            milepost_unit_m,
            settings,
            matching,
        )?;
        let global = |local: u32| {
            line.chain
                .stations
                .get(local as usize)
                .and_then(|station| feed_index(&station.id))
                .unwrap_or(u32::MAX)
        };
        for claim in &placement.extents.claims {
            claimed.entry(claim.edge).or_default().push((
                line_index,
                Claim {
                    station: global(claim.station),
                    partner: claim.partner.map(global),
                    ..*claim
                },
            ));
        }
        placements.push(placement);
    }
    let mut edges = Vec::with_capacity(claimed.len());
    let mut conflicts = Vec::new();
    for (edge, claims) in claimed {
        let mut lines_here: Vec<u32> = claims.iter().map(|(line, _)| *line).collect();
        lines_here.sort_unstable();
        lines_here.dedup();
        let sure: Vec<&Claim> = claims
            .iter()
            .map(|(_, claim)| claim)
            .filter(|claim| claim.partner.is_none())
            .collect();
        let overlapping = sure.iter().enumerate().any(|(i, a)| {
            sure[i + 1..].iter().any(|b| {
                a.station != b.station && a.from_m.max(b.from_m) + 1.0 < a.to_m.min(b.to_m)
            })
        });
        let facts = match GraphId::try_from_id(edge) {
            Ok(id) => Some(graph.facts(id)?),
            Err(_) => None,
        };
        let (&[line], false, Some(facts)) = (lines_here.as_slice(), overlapping, facts) else {
            conflicts.push(Conflict {
                edge,
                chains: lines_here,
            });
            continue;
        };
        edges.push(EdgePlan {
            edge,
            length_m: facts.length_m,
            speed_kph: facts.speed_kph,
            free_flow_kph: facts.free_flow_kph,
            chain: line,
            claims: claims
                .into_iter()
                .map(|(_, claim)| PlanClaim {
                    from_m: claim.from_m,
                    to_m: claim.to_m,
                    station: claim.station,
                    partner: claim.partner,
                })
                .collect(),
        });
    }
    Ok(FeedPlacement {
        lines: placements,
        edges,
        conflicts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Candidates at the given mileposts (meters) and distances along the line.
    fn candidates(points: &[(f64, f64)]) -> Vec<AnchorCandidate> {
        points
            .iter()
            .enumerate()
            .map(|(station, &(milepost_m, along_m))| AnchorCandidate {
                station,
                milepost_m,
                along_m,
            })
            .collect()
    }

    fn settings() -> PlacementSettings {
        PlacementSettings::default()
    }

    #[test]
    fn agreeing_anchors_make_one_stretch() {
        let found = calibrate(
            &candidates(&[
                (0.0, 10.0),
                (1000.0, 1030.0),
                (2000.0, 2010.0),
                (3500.0, 3600.0),
            ]),
            &[],
            &settings(),
        );
        assert_eq!(found.stretches, [vec![0, 1, 2, 3]]);
        assert!(found.outliers.is_empty() && found.breaks.is_empty());
    }

    #[test]
    fn one_station_500_m_off_is_an_outlier_and_its_neighbors_still_join() {
        let found = calibrate(
            &candidates(&[
                (0.0, 0.0),
                (1000.0, 1000.0),
                (2000.0, 2500.0),
                (3000.0, 3000.0),
            ]),
            &[],
            &settings(),
        );
        assert_eq!(found.outliers.len(), 1);
        assert_eq!(found.outliers[0].0, 2);
        assert_eq!(found.outliers[0].1.len(), 2);
        assert_eq!(found.stretches, [vec![0, 1, 3]]);
        assert!(found.breaks.is_empty());
    }

    #[test]
    fn a_milepost_step_breaks_calibration_without_outliers() {
        // The line is 3.6 km longer than the mileposts between the second and third stations.
        let found = calibrate(
            &candidates(&[
                (0.0, 0.0),
                (1000.0, 1000.0),
                (2000.0, 5600.0),
                (3000.0, 6600.0),
            ]),
            &[],
            &settings(),
        );
        assert!(found.outliers.is_empty());
        assert_eq!(found.stretches, [vec![0, 1], vec![2, 3]]);
        assert_eq!(found.breaks.len(), 1);
        assert_eq!(found.breaks[0].kind, BreakKind::Step);
        assert_eq!(found.breaks[0].between.stations, [1, 2]);
        assert!((found.breaks[0].between.line_m - 4600.0).abs() < 1e-9);
    }

    #[test]
    fn stations_out_of_order_never_agree() {
        let found = calibrate(
            &candidates(&[(0.0, 0.0), (100.0, 50.0), (200.0, 20.0), (300.0, 300.0)]),
            &[],
            &settings(),
        );
        // The third is behind the second along the line: an outlier between two that agree.
        assert_eq!(found.outliers.iter().map(|o| o.0).collect::<Vec<_>>(), [2]);
        assert_eq!(found.stretches, [vec![0, 1, 3]]);
    }

    #[test]
    fn an_end_station_that_disagrees_is_a_step_not_an_outlier() {
        let found = calibrate(
            &candidates(&[
                (0.0, 0.0),
                (1000.0, 1700.0),
                (2000.0, 2700.0),
                (3000.0, 3700.0),
            ]),
            &[],
            &settings(),
        );
        assert!(found.outliers.is_empty());
        assert_eq!(found.stretches, [vec![0], vec![1, 2, 3]]);
        assert_eq!(found.breaks[0].kind, BreakKind::Step);
    }

    #[test]
    fn stations_a_few_meters_out_of_order_agree() {
        let found = calibrate(
            &candidates(&[
                (0.0, 0.0),
                (1000.0, 1000.0),
                (1016.0, 996.0),
                (2000.0, 2000.0),
            ]),
            &[],
            &settings(),
        );
        assert_eq!(found.stretches, [vec![0, 1, 2, 3]]);
    }

    #[test]
    fn a_seam_breaks_calibration_even_where_the_anchors_agree() {
        let found = calibrate(
            &candidates(&[(0.0, 0.0), (1000.0, 1000.0), (2000.0, 2000.0)]),
            &[[1, 2]],
            &settings(),
        );
        assert_eq!(found.stretches, [vec![0, 1], vec![2]]);
        assert_eq!(found.breaks[0].kind, BreakKind::Seam);
    }

    #[test]
    fn bridges_shared_edges_and_parallel_stretches_take_no_claims() {
        use crate::carriageway::{
            ExtensionStop, LineEdge, ParallelStretch, PieceEnd, StationOnLine,
        };
        use crate::chain::Chain;
        use crate::knowledge::RoadSpec;
        let id = |n: u64| GraphId::try_from_components(2, 1000, n).unwrap();
        // Six 100 m edges: the second a bridge, the fourth shared with the opposite direction,
        // and a parallel stretch over the fifth and half the sixth.
        let edges: Vec<LineEdge> = (0..6u32)
            .map(|k| LineEdge {
                edge: id(u64::from(k)),
                start_m: f64::from(k) * 100.0,
                length_m: 100.0,
                claimable: k != 1,
                bridge: (k == 1).then_some(0),
            })
            .collect();
        let on = StationOnLine {
            station: 0,
            along_m: 0.0,
            offset_m: 0.0,
            edge_index: 0,
        };
        let end = PieceEnd {
            wanted_m: 0.0,
            reached_m: 0.0,
            stop: ExtensionStop::Reached,
        };
        let line = CarriagewayLine {
            chain: Chain {
                road: "1".to_owned(),
                direction: Direction::Northbound,
                spec: RoadSpec {
                    route_numbers: vec!["1".to_owned()],
                },
                stations: Vec::new(),
            },
            pieces: vec![LinePiece {
                edges,
                bridges: Vec::new(),
                joined: [on, on],
                stations: 0..=0,
                ends: [end, end],
                on_line: Vec::new(),
                seams: Vec::new(),
                parallels: vec![ParallelStretch {
                    start_m: 400.0,
                    length_m: 150.0,
                    other_length_m: 160.0,
                }],
            }],
            start_failures: Vec::new(),
            refused: Vec::new(),
        };
        let opposite: HashSet<GraphId> = [id(3)].into_iter().collect();
        let found = no_claim_edges(&line, Some(&opposite));
        assert_eq!(
            found[0]
                .iter()
                .map(|(&k, &why)| (k, why))
                .collect::<Vec<_>>(),
            [
                (1, NoClaim::Bridge),
                (3, NoClaim::SharedWithOpposite),
                (4, NoClaim::Parallel),
                (5, NoClaim::Parallel),
            ]
        );
    }

    #[test]
    fn a_milepost_takes_its_share_of_the_line_between_its_anchors() {
        // 3 km of line between anchors whose mileposts say 2.9 km (3.4 % short).
        let (a, b) = ([10_000.0, 500.0], [12_900.0, 3500.0]);
        // A fifth of the way by milepost is a fifth of the way along the line.
        assert!((interpolate(10_580.0, a, b) - 1100.0).abs() < 1e-9);
        assert!((interpolate(11_450.0, a, b) - 2000.0).abs() < 1e-9);
        // Mileposts falling in the order of travel work the same way.
        let (a, b) = ([-12_900.0, 500.0], [-10_000.0, 3500.0]);
        assert!((interpolate(-12_320.0, a, b) - 1100.0).abs() < 1e-9);
    }

    #[test]
    fn only_a_station_between_two_anchors_of_one_stretch_has_anchors_around_it() {
        // Anchors 1 and 3 in stretch 0, anchor 6 in stretch 1.
        let anchor_of: BTreeMap<usize, (usize, usize)> = [(1, (0, 0)), (3, (0, 1)), (6, (1, 0))]
            .into_iter()
            .collect();
        assert_eq!(anchors_around(&anchor_of, 2), Ok([1, 3]));
        // Before the first anchor and after the last: never extrapolated.
        assert_eq!(anchors_around(&anchor_of, 0), Err(None));
        assert_eq!(anchors_around(&anchor_of, 7), Err(None));
        // Across the break after stretch 0.
        assert_eq!(anchors_around(&anchor_of, 4), Err(Some(0)));
        assert_eq!(anchors_around(&anchor_of, 5), Err(Some(0)));
    }

    #[test]
    fn the_tolerance_grows_with_the_gap() {
        // 10 km by milepost: 150 m + 1 km of slack.
        let ok = calibrate(
            &candidates(&[(0.0, 0.0), (10_000.0, 11_100.0)]),
            &[],
            &settings(),
        );
        assert_eq!(ok.stretches.len(), 1);
        let step = calibrate(
            &candidates(&[(0.0, 0.0), (10_000.0, 11_200.0)]),
            &[],
            &settings(),
        );
        assert_eq!(step.stretches.len(), 2);
    }
}
