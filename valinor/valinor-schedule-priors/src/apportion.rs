//! Dividing a placed stretch among the edges its shape matched: its default travel time and its
//! metres, by cell and road class, with the edges that take no priors kept apart.
//!
//! A stretch is a span of metres along its shape's densified line, between where its two
//! timepoints are placed ([`crate::placement`]). Each matched edge (or the part of it the shape
//! uses) also spans metres along the shape, from the match. An edge's part inside the stretch is
//! the share of its shape span inside the stretch, times its length on the matched path; its
//! default time is that length at the edge's default speed (`DirectedEdge::speed`), the time
//! priors multiply.
//!
//! # Which edges take priors
//!
//! Exactly those costing gives the grid's priors to and a car can drive: an ordinary road (`use`
//! road or service road, [`valinor_sif::speed_profile::Row::Class`]) a car's default route may
//! drive (car access in its direction; auto costing takes carpool-only edges only when a request
//! asks for them), with a default speed and no predicted speeds of its own in its tile,
//! credited to the district of its start node (where costing places it,
//! [`valinor_sif::SpeedProfile::start_node_position`]) under its road class. Every other edge
//! (ramps, turn channels, ferries, and the rest; bus-only roads and carpool lanes; edges with
//! their own speeds) is recorded apart by why ([`NoPriors`]), with its time, so a stretch's time
//! can be divided honestly: the bus spent part of its scheduled time on road no prior describes.
//!
//! Bus-only roads and carpool lanes have a class row, but no car is routed along them by
//! default, so no prior learned there reaches a car's route, and the phones of the traces design
//! never report them; a bus running freely on a busway or in a carpool lane beside a jam says
//! nothing about the jam.
//!
//! # When a stretch is left out
//!
//! A stretch whose part of the shape did not match cleanly is left out ([`Unclean`]), while the
//! rest of its shape still counts. The tests are the whole shape's ([`MatchQuality::problems`]),
//! applied to the stretch's own points and edges, plus two a stretch needs: one continuous
//! piece of path, and no part of it without an edge.
//!
//! [`MatchQuality::problems`]: valinor_shape_match::shape_match::MatchQuality::problems

use std::collections::BTreeMap;

use valhalla_graphtile::{RoadClass as TileRoadClass, RoadUse};
use valinor_trace_report::{ClassGroup, DistrictIndex, RoadClass, TileId};

use crate::constants::{
    STRETCH_LENGTH_RATIO, STRETCH_MAX_GAP_M, STRETCH_MAX_OFFSET_P95_M, STRETCH_MAX_UNMATCHED_SHARE,
};

/// Why an edge takes no priors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPriors {
    /// Its `use` is not road or service road: ramps, turn channels, ferries, and the rest,
    /// which costing gives no class row.
    Use(RoadUse),
    /// Its `use` is a value the tiles' format doesn't define.
    UnknownUse,
    /// An ordinary road a car's default route may not drive (no car access in its direction): a
    /// busway, a bus-only street, or a carpool lane.
    NoCarAccess,
    /// An ordinary road with predicted speeds of its own in its tile, which win over priors.
    OwnSpeeds,
    /// An ordinary road whose start node its tile doesn't hold, so it has no cell.
    NoStartNode,
}

impl NoPriors {
    /// A short, stable name: the `use` in snake case (`ramp`, `turn_channel`, `ferry`), or
    /// `unknown_use`, `no_car_access`, `own_speeds`, or `no_start_node`.
    pub fn name(self) -> String {
        match self {
            Self::Use(road_use) => snake_case(&format!("{road_use:?}")),
            Self::UnknownUse => "unknown_use".to_owned(),
            Self::NoCarAccess => "no_car_access".to_owned(),
            Self::OwnSpeeds => "own_speeds".to_owned(),
            Self::NoStartNode => "no_start_node".to_owned(),
        }
    }

    /// A total order: by kind, then by `use`'s value in the tiles.
    fn key(self) -> (u8, u8) {
        match self {
            Self::Use(road_use) => (0, road_use as u8),
            Self::UnknownUse => (1, 0),
            Self::NoCarAccess => (2, 0),
            Self::OwnSpeeds => (3, 0),
            Self::NoStartNode => (4, 0),
        }
    }
}

impl PartialOrd for NoPriors {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NoPriors {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// `TurnChannel` as `turn_channel`.
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// What costing makes of an edge, as far as priors go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeFacts {
    /// The edge's road class in its tile.
    pub class: TileRoadClass,
    /// Its default speed in its tile (`DirectedEdge::speed`), in km/h; 0 for none.
    pub default_kph: u8,
    /// The district it is credited to (its start node's), if it takes priors.
    pub priors: Result<(TileId, DistrictIndex), NoPriors>,
}

/// A matched edge (or the part of it the shape uses), placed along the shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeOnShape {
    /// Where the part starts and ends along the shape, in metres (NaN where the match couldn't
    /// place it).
    pub shape_start_m: f64,
    pub shape_end_m: f64,
    /// The part's length on the matched path, in metres.
    pub metres: f64,
    /// The continuous piece of matched path it is on.
    pub piece: usize,
    pub facts: EdgeFacts,
}

/// A point of the shape's densified line, and how it matched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointOnShape {
    /// Metres along the line.
    pub along_m: f64,
    /// Metres from the point to where it matched; `None` if it didn't.
    pub offset_m: Option<f64>,
}

/// Why a stretch's part of the shape did not match cleanly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unclean {
    /// No matched edge reaches any of it.
    NoEdges,
    /// Its edges are on more than one continuous piece of path: the match breaks inside it.
    PathBreak,
    /// This many metres of it have no matched edge (more than [`STRETCH_MAX_GAP_M`]).
    Gap { metres: f64 },
    /// This share of its points matched nothing (more than [`STRETCH_MAX_UNMATCHED_SHARE`]).
    Unmatched { share: f64 },
    /// Its points matched this far from the shape, at the 95th percentile (more than
    /// [`STRETCH_MAX_OFFSET_P95_M`]).
    Offset { p95_m: f64 },
    /// Its matched path is this many times its length along the shape (outside
    /// [`STRETCH_LENGTH_RATIO`]).
    Length { ratio: f64 },
    /// This many metres of it are on edges with no default speed, so its default travel time
    /// can't be known.
    NoDefaultSpeed { metres: f64 },
}

impl Unclean {
    /// A short, stable name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoEdges => "no_edges",
            Self::PathBreak => "path_break",
            Self::Gap { .. } => "gap",
            Self::Unmatched { .. } => "unmatched",
            Self::Offset { .. } => "offset",
            Self::Length { .. } => "length",
            Self::NoDefaultSpeed { .. } => "no_default_speed",
        }
    }

    /// The number behind the reason, if there is one.
    pub const fn detail(self) -> Option<f64> {
        match self {
            Self::NoEdges | Self::PathBreak => None,
            Self::Gap { metres } | Self::NoDefaultSpeed { metres } => Some(metres),
            Self::Unmatched { share } => Some(share),
            Self::Offset { p95_m } => Some(p95_m),
            Self::Length { ratio } => Some(ratio),
        }
    }
}

/// A stretch's default time and metres in one district and road class.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellShare {
    pub tile: TileId,
    pub district: DistrictIndex,
    pub class: RoadClass,
    pub seconds: f64,
    pub metres: f64,
}

/// A stretch's default time and metres on edges that take no priors, for one reason and class.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoPriorsShare {
    pub reason: NoPriors,
    pub class: TileRoadClass,
    pub seconds: f64,
    pub metres: f64,
}

/// How a cleanly matched stretch divides.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Split {
    /// Its length on the matched path.
    pub matched_metres: f64,
    /// Its default travel time: every edge part at its default speed, priors or not.
    pub default_seconds: f64,
    /// Its parts on edges that take priors, by district and class, in that order.
    pub cells: Vec<CellShare>,
    /// Its parts on edges that don't, by reason and class, in that order.
    pub no_priors: Vec<NoPriorsShare>,
}

impl Split {
    /// Its default time on edges taking priors in the motorway class group, and in the others:
    /// what stage 4's motorway rule weighs.
    ///
    /// The motorway group is motorways alone, since a bus cannot stop on one;
    /// trunk roads are arterials.
    #[must_use]
    pub fn motorway_and_other_seconds(&self) -> (f64, f64) {
        // Folded from 0, since an empty sum of floats is -0.
        self.cells
            .iter()
            .fold((0.0, 0.0), |(motorway, other), cell| {
                if cell.class.group() == ClassGroup::Motorway {
                    (motorway + cell.seconds, other)
                } else {
                    (motorway, other + cell.seconds)
                }
            })
    }
}

/// The nearest-rank quantile of sorted values, or 0 for none (as the whole-shape figures are).
fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "an index into a short slice"
    )]
    let index = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// The length of the union of intervals.
fn union_length(intervals: &mut [(f64, f64)]) -> f64 {
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut total = 0.0;
    let mut current: Option<(f64, f64)> = None;
    for &(lo, hi) in intervals.iter() {
        current = match current {
            Some((a, b)) if lo <= b => Some((a, b.max(hi))),
            Some((a, b)) => {
                total += b - a;
                Some((lo, hi))
            }
            None => Some((lo, hi)),
        };
    }
    if let Some((a, b)) = current {
        total += b - a;
    }
    total
}

/// Divides the stretch from `from_m` to `to_m` along the shape (`from_m < to_m`) among the
/// shape's matched edges, or says why its part of the shape did not match cleanly.
///
/// `edges` are the match's, in path order; `points` are the densified line's, in order.
/// An edge part whose shape span is a single point (the match tied its two ends to the same
/// place) counts wholly for the stretch holding that point, the start included and the end not,
/// so neighbouring stretches never both count it. A part with no length on the matched path
/// takes no time, and is in no cell, whatever its edge's speed.
///
/// # Errors
///
/// [`Unclean`] if the stretch's part of the shape did not match cleanly; the tests run in the
/// order of its variants, and the first that fails is the one returned.
#[expect(
    clippy::too_many_lines,
    reason = "the cleanness checks, in the order they are reported"
)]
pub fn apportion(
    edges: &[EdgeOnShape],
    points: &[PointOnShape],
    from_m: f64,
    to_m: f64,
) -> Result<Split, Unclean> {
    let span = to_m - from_m;
    let mut covered: Vec<(f64, f64)> = Vec::new();
    let mut parts: Vec<(f64, &EdgeFacts)> = Vec::new();
    let mut piece: Option<usize> = None;
    let mut pieces = 0_usize;
    for edge in edges {
        let (start, end) = (edge.shape_start_m, edge.shape_end_m);
        if !(start.is_finite() && end.is_finite()) {
            continue;
        }
        let share = if end > start {
            let (lo, hi) = (start.max(from_m), end.min(to_m));
            if hi <= lo {
                continue;
            }
            covered.push((lo, hi));
            (hi - lo) / (end - start)
        } else if (from_m..to_m).contains(&start) {
            1.0
        } else {
            continue;
        };
        if piece != Some(edge.piece) {
            piece = Some(edge.piece);
            pieces += 1;
        }
        parts.push((share * edge.metres.max(0.0), &edge.facts));
    }
    if parts.is_empty() {
        return Err(Unclean::NoEdges);
    }
    // Edges are in path order and pieces only increase along it, so a change of piece is a break.
    if pieces > 1 {
        return Err(Unclean::PathBreak);
    }
    let gap = span - union_length(&mut covered);
    if gap > STRETCH_MAX_GAP_M {
        return Err(Unclean::Gap { metres: gap });
    }

    let first = points.partition_point(|p| p.along_m < from_m);
    let last = points.partition_point(|p| p.along_m <= to_m);
    let inside = points.get(first..last).unwrap_or_default();
    if !inside.is_empty() {
        let unmatched = inside.iter().filter(|p| p.offset_m.is_none()).count();
        #[expect(clippy::cast_precision_loss, reason = "point counts are small")]
        let share = unmatched as f64 / inside.len() as f64;
        if share > STRETCH_MAX_UNMATCHED_SHARE {
            return Err(Unclean::Unmatched { share });
        }
        let mut offsets: Vec<f64> = inside.iter().filter_map(|p| p.offset_m).collect();
        offsets.sort_by(f64::total_cmp);
        let p95_m = quantile(&offsets, 0.95);
        if p95_m > STRETCH_MAX_OFFSET_P95_M {
            return Err(Unclean::Offset { p95_m });
        }
    }

    let matched_metres: f64 = parts.iter().map(|(metres, _)| metres).sum();
    let ratio = matched_metres / span;
    if !(STRETCH_LENGTH_RATIO.0..=STRETCH_LENGTH_RATIO.1).contains(&ratio) {
        return Err(Unclean::Length { ratio });
    }
    let no_speed: f64 = parts
        .iter()
        .filter(|(_, facts)| facts.default_kph == 0)
        .map(|(metres, _)| metres)
        .sum();
    if no_speed > 0.0 {
        return Err(Unclean::NoDefaultSpeed { metres: no_speed });
    }

    let mut cells: BTreeMap<(TileId, DistrictIndex, RoadClass), (f64, f64)> = BTreeMap::new();
    let mut no_priors: BTreeMap<(NoPriors, u8), (TileRoadClass, f64, f64)> = BTreeMap::new();
    let mut default_seconds = 0.0;
    for &(metres, facts) in &parts {
        // Nothing to divide; on an edge without a default speed it would be 0 / 0.
        if metres <= 0.0 {
            continue;
        }
        let seconds = metres * 3.6 / f64::from(facts.default_kph);
        default_seconds += seconds;
        match facts.priors {
            Ok((tile, district)) => {
                let entry = cells
                    .entry((tile, district, facts.class.into()))
                    .or_default();
                entry.0 += seconds;
                entry.1 += metres;
            }
            Err(reason) => {
                let entry =
                    no_priors
                        .entry((reason, facts.class as u8))
                        .or_insert((facts.class, 0.0, 0.0));
                entry.1 += seconds;
                entry.2 += metres;
            }
        }
    }
    Ok(Split {
        matched_metres,
        default_seconds,
        cells: cells
            .into_iter()
            .map(|((tile, district, class), (seconds, metres))| CellShare {
                tile,
                district,
                class,
                seconds,
                metres,
            })
            .collect(),
        no_priors: no_priors
            .into_iter()
            .map(|((reason, _), (class, seconds, metres))| NoPriorsShare {
                reason,
                class,
                seconds,
                metres,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn district(tile: u32, district: u8) -> (TileId, DistrictIndex) {
        (
            TileId::try_new(tile).expect("tile"),
            DistrictIndex::try_new(district).expect("district"),
        )
    }

    fn road(class: TileRoadClass, kph: u8, cell: (u32, u8)) -> EdgeFacts {
        EdgeFacts {
            class,
            default_kph: kph,
            priors: Ok(district(cell.0, cell.1)),
        }
    }

    fn edge(start: f64, end: f64, metres: f64, piece: usize, facts: EdgeFacts) -> EdgeOnShape {
        EdgeOnShape {
            shape_start_m: start,
            shape_end_m: end,
            metres,
            piece,
            facts,
        }
    }

    /// Points every 20 m from 0 to `length`, all matched 2 m from the shape.
    fn points(length: f64) -> Vec<PointOnShape> {
        let mut out = Vec::new();
        let mut along = 0.0;
        while along <= length {
            out.push(PointOnShape {
                along_m: along,
                offset_m: Some(2.0),
            });
            along += 20.0;
        }
        out
    }

    /// A primary road in one district, a motorway ramp, and a residential street in another.
    fn three_edges() -> Vec<EdgeOnShape> {
        let ramp = EdgeFacts {
            class: TileRoadClass::Motorway,
            default_kph: 54,
            priors: Err(NoPriors::Use(RoadUse::Ramp)),
        };
        vec![
            edge(
                0.0,
                1_000.0,
                1_000.0,
                0,
                road(TileRoadClass::Primary, 50, (7, 3)),
            ),
            edge(1_000.0, 1_300.0, 300.0, 0, ramp),
            edge(
                1_300.0,
                2_000.0,
                700.0,
                0,
                road(TileRoadClass::Residential, 30, (7, 4)),
            ),
        ]
    }

    #[test]
    fn time_divides_by_cell_and_class_with_other_edges_apart() {
        let edges = three_edges();
        let split = apportion(&edges, &points(2_000.0), 500.0, 1_650.0).expect("clean");
        assert!((split.matched_metres - 1_150.0).abs() < 1e-9);
        // 500 m at 50 km/h, 300 m at 54, 350 m at 30.
        let expected = 500.0 * 3.6 / 50.0 + 300.0 * 3.6 / 54.0 + 350.0 * 3.6 / 30.0;
        assert!((split.default_seconds - expected).abs() < 1e-9);
        assert_eq!(split.cells.len(), 2);
        assert_eq!(split.cells[0].class, RoadClass::Primary);
        assert_eq!(
            (split.cells[0].tile, split.cells[0].district),
            district(7, 3)
        );
        assert!((split.cells[0].metres - 500.0).abs() < 1e-9);
        assert!((split.cells[0].seconds - 36.0).abs() < 1e-9);
        assert_eq!(split.cells[1].class, RoadClass::Residential);
        assert!((split.cells[1].seconds - 42.0).abs() < 1e-9);
        assert_eq!(split.no_priors.len(), 1);
        assert_eq!(split.no_priors[0].reason.name(), "ramp");
        assert_eq!(split.no_priors[0].class, TileRoadClass::Motorway);
        assert!((split.no_priors[0].seconds - 20.0).abs() < 1e-9);
        // The parts add up to the whole.
        let parts: f64 = split.cells.iter().map(|c| c.seconds).sum::<f64>()
            + split.no_priors.iter().map(|n| n.seconds).sum::<f64>();
        assert!((parts - split.default_seconds).abs() < 1e-9);
    }

    #[test]
    fn motorway_time_is_on_motorways_alone() {
        let share = |class, seconds| CellShare {
            tile: TileId::try_new(7).expect("tile"),
            district: DistrictIndex::try_new(3).expect("district"),
            class,
            seconds,
            metres: 0.0,
        };
        let split = Split {
            cells: vec![
                share(RoadClass::Motorway, 60.0),
                // Most trunk roads have stops, signals, and crossings, like a primary road.
                share(RoadClass::Trunk, 30.0),
                share(RoadClass::Primary, 10.0),
                share(RoadClass::Residential, 5.0),
            ],
            ..Split::default()
        };
        assert_eq!(split.motorway_and_other_seconds(), (60.0, 45.0));
        // No time is 0, not -0.
        let (motorway, other) = Split::default().motorway_and_other_seconds();
        assert!(motorway.is_sign_positive() && other.is_sign_positive());
    }

    #[test]
    fn an_edges_shape_span_scales_to_its_path_length() {
        // The path runs 1,100 m where the shape runs 1,000 m (a slightly longer line);
        // half the shape span is half the path length.
        let edges = [edge(
            0.0,
            1_000.0,
            1_050.0,
            0,
            road(TileRoadClass::Primary, 50, (7, 3)),
        )];
        let split = apportion(&edges, &points(1_000.0), 0.0, 500.0).expect("clean");
        assert!((split.matched_metres - 525.0).abs() < 1e-9);
    }

    #[test]
    fn a_point_span_counts_once_for_the_stretch_holding_it() {
        let mut edges = three_edges();
        // A short edge whose two ends matched at the same place, 1,000 m along.
        edges.insert(
            1,
            edge(
                1_000.0,
                1_000.0,
                12.0,
                0,
                road(TileRoadClass::Primary, 50, (7, 3)),
            ),
        );
        let before = apportion(&edges, &points(2_000.0), 0.0, 1_000.0).expect("clean");
        let after = apportion(&edges, &points(2_000.0), 1_000.0, 2_000.0).expect("clean");
        assert!((before.matched_metres - 1_000.0).abs() < 1e-9);
        assert!((after.matched_metres - 1_012.0).abs() < 1e-9);
    }

    #[test]
    fn a_part_of_no_length_takes_no_time_whatever_its_speed() {
        let mut edges = three_edges();
        // An edge of no length on the path, without a default speed, where the match tied
        // both its ends 1,000 m along.
        edges.insert(
            1,
            edge(
                1_000.0,
                1_000.0,
                0.0,
                0,
                road(TileRoadClass::Primary, 0, (7, 9)),
            ),
        );
        let with = apportion(&edges, &points(2_000.0), 1_000.0, 2_000.0).expect("clean");
        edges.remove(1);
        let without = apportion(&edges, &points(2_000.0), 1_000.0, 2_000.0).expect("clean");
        assert!(with.default_seconds.is_finite());
        assert_eq!(with, without);
    }

    #[test]
    fn unclean_stretches_are_left_out_and_the_rest_still_counts() {
        // A break between the first edge and the rest, and a 100 m gap before the third.
        let mut edges = three_edges();
        edges[0].piece = 0;
        edges[1].piece = 1;
        edges[2].piece = 1;
        edges[2].shape_start_m = 1_400.0;
        edges[2].metres = 600.0;
        let points = points(2_000.0);
        assert_eq!(
            apportion(&edges, &points, 900.0, 1_200.0),
            Err(Unclean::PathBreak)
        );
        let Err(Unclean::Gap { metres }) = apportion(&edges, &points, 1_100.0, 1_900.0) else {
            panic!("a gap");
        };
        assert!((metres - 100.0).abs() < 1e-9);
        // The first stretch, on one piece, is clean.
        assert!(apportion(&edges, &points, 0.0, 950.0).is_ok());
        assert_eq!(
            apportion(&edges, &points, 2_500.0, 3_000.0),
            Err(Unclean::NoEdges)
        );
    }

    #[test]
    fn point_and_length_tests_apply_to_the_stretch_alone() {
        let edges = three_edges();
        let mut points = points(2_000.0);
        // Points 1,500–1,600 m unmatched: 6 of the 26 points from 1,500 to 2,000.
        for point in points
            .iter_mut()
            .filter(|p| (1_500.0..=1_600.0).contains(&p.along_m))
        {
            point.offset_m = None;
        }
        let Err(Unclean::Unmatched { share }) = apportion(&edges, &points, 1_500.0, 2_000.0) else {
            panic!("unmatched");
        };
        assert!((share - 6.0 / 26.0).abs() < 1e-9);
        assert!(apportion(&edges, &points, 0.0, 1_000.0).is_ok());
        // Points matched 40 m away.
        for point in points.iter_mut().filter(|p| p.along_m <= 400.0) {
            point.offset_m = Some(40.0);
        }
        assert!(matches!(
            apportion(&edges, &points, 0.0, 400.0),
            Err(Unclean::Offset { p95_m }) if (p95_m - 40.0).abs() < 1e-9
        ));
        // A path far longer than the shape.
        let long = [edge(
            0.0,
            1_000.0,
            1_300.0,
            0,
            road(TileRoadClass::Primary, 50, (7, 3)),
        )];
        assert!(matches!(
            apportion(&long, &[], 0.0, 1_000.0),
            Err(Unclean::Length { ratio }) if (ratio - 1.3).abs() < 1e-9
        ));
        // An edge without a default speed.
        let slow = [edge(
            0.0,
            1_000.0,
            1_000.0,
            0,
            road(TileRoadClass::Primary, 0, (7, 3)),
        )];
        assert!(matches!(
            apportion(&slow, &[], 0.0, 1_000.0),
            Err(Unclean::NoDefaultSpeed { metres }) if (metres - 1_000.0).abs() < 1e-9
        ));
    }

    #[test]
    fn edges_the_match_could_not_place_are_gaps() {
        let mut edges = three_edges();
        edges[1].shape_start_m = f64::NAN;
        edges[1].shape_end_m = f64::NAN;
        let Err(Unclean::Gap { metres }) = apportion(&edges, &points(2_000.0), 500.0, 1_650.0)
        else {
            panic!("a gap");
        };
        assert!((metres - 300.0).abs() < 1e-9);
    }

    #[test]
    fn reasons_have_stable_names() {
        assert_eq!(NoPriors::Use(RoadUse::TurnChannel).name(), "turn_channel");
        assert_eq!(NoPriors::Use(RoadUse::Ferry).name(), "ferry");
        assert_eq!(NoPriors::OwnSpeeds.name(), "own_speeds");
        assert_eq!(NoPriors::NoCarAccess.name(), "no_car_access");
        assert!(NoPriors::Use(RoadUse::Ramp) < NoPriors::Use(RoadUse::TurnChannel));
        assert!(NoPriors::Use(RoadUse::Ferry) < NoPriors::OwnSpeeds);
    }

    #[test]
    fn unions_merge_overlaps() {
        let mut intervals = [(5.0, 10.0), (0.0, 3.0), (2.0, 4.0), (10.0, 11.0)];
        assert!((union_length(&mut intervals) - 10.0).abs() < 1e-12);
        assert!(union_length(&mut []).abs() < 1e-12);
    }
}
