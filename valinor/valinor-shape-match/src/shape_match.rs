//! Matches a transit shape to the routing graph: the ordered edges the shape follows, with where
//! each lies along the shape.
//!
//! The shape is densified (so no gap is longer than a few tens of meters) and matched with
//! Meili's offline matcher and bus costing ([`bus_matcher`]), so bus-only streets and lanes are
//! allowed. Each matched point ties a distance along the matched path to a distance along the
//! shape; edge boundaries get shape distances by interpolating between those ties. Later stages
//! place a stop or a vehicle ping by its distance along the shape, and this mapping turns that
//! into an edge.

use thiserror::Error;
use valhalla_graphtile::graph_tile::{GraphTile, GraphTileDecodingError, LookupError};
use valhalla_graphtile::tile_provider::{GraphTileProvider, GraphTileProviderError};
use valhalla_graphtile::{GraphId, RoadClass, RoadUse};
use valhalla_proto::Costing as CostingProto;
use valhalla_proto::costing::Type as CostingType;
use valhalla_proto::location::Type as LocationType;
use valinor_meili::{
    MapMatcher, MatchResultType, Measurement, MeasurementError, MeiliConfig, MeiliError, Workspace,
};
use valinor_sif::{AnyCosting, AutoCost};

use crate::polyline::{Polyline, distance_m};

/// The range of matched path length over shape length a clean match falls in.
///
/// A path much longer than its shape went around something the shape goes through (a bus-only
/// link the graph lacks, or a detour to turn); a much shorter one cut a corner or skipped a
/// loop. Found on King County Metro's shapes, whose clean matches fall well inside it.
pub const CLEAN_LENGTH_RATIO: (f64, f64) = (0.97, 1.05);

/// The largest share of a shape's points left unmatched in a clean match.
pub const CLEAN_MAX_UNMATCHED_SHARE: f64 = 0.02;

/// The largest 95th percentile of the distance from a shape's points to where they matched, in
/// meters, in a clean match: a few meters of digitising error either way, and lanes' width.
pub const CLEAN_MAX_OFFSET_P95_M: f64 = 15.0;

/// A matcher with bus costing (bus-only streets and lanes allowed), as every shape is matched.
///
/// # Errors
///
/// Fails if the config's turn penalty factor is negative (see [`MapMatcher::new`]).
pub fn bus_matcher(config: MeiliConfig) -> Result<MapMatcher, MeiliError> {
    let costing = AnyCosting::Auto(AutoCost::bus(&CostingProto {
        r#type: CostingType::Bus as i32,
        ..CostingProto::default()
    }));
    MapMatcher::new(config, costing)
}

/// Matching a shape failed.
#[derive(Debug, Error)]
pub enum ShapeMatchError {
    #[error("match a shape with fewer than two distinct points")]
    TooFewPoints,
    #[error("make a measurement: {0}")]
    Measurement(#[from] MeasurementError),
    #[error("match the shape: {0}")]
    Meili(#[from] MeiliError),
    #[error("find any match")]
    NoMatch,
    #[error("load the tile of edge {edge}: {source}")]
    Tile {
        edge: GraphId,
        #[source]
        source: GraphTileProviderError,
    },
    #[error("look up edge {edge}: {source}")]
    Edge {
        edge: GraphId,
        #[source]
        source: LookupError,
    },
    #[error("look up node {node}: {source}")]
    Node {
        node: GraphId,
        #[source]
        source: LookupError,
    },
    #[error("load the tile of node {node}: {source}")]
    NodeTile {
        node: GraphId,
        #[source]
        source: GraphTileProviderError,
    },
    #[error("decode the edge info of {edge}: {source}")]
    EdgeInfo {
        edge: GraphId,
        #[source]
        source: GraphTileDecodingError,
    },
}

/// How shapes are prepared and matched.
#[derive(Clone, Copy, Debug)]
pub struct MatchSettings {
    /// The longest gap between consecutive measurements after densifying, in meters.
    pub max_spacing_m: f64,
    /// Points closer than this to the previous one are dropped, in meters.
    pub min_spacing_m: f64,
    /// GPS accuracy given to every measurement, in meters.
    pub gps_accuracy_m: f32,
    /// Search radius given to every measurement, in meters.
    pub search_radius_m: f32,
}

impl MatchSettings {
    /// The densified line a shape's points (longitude, latitude) are matched and measured
    /// along. Every stage that measures distance along a shape must use this same line.
    #[inline]
    pub fn polyline(&self, points: &[(f64, f64)]) -> Polyline {
        Polyline::densified(points, self.max_spacing_m, self.min_spacing_m)
    }

    /// How many points [`Self::polyline`] makes of a shape's points, counted without making
    /// them ([`Polyline::densified_len`]).
    #[inline]
    pub fn polyline_len(&self, points: &[(f64, f64)]) -> usize {
        Polyline::densified_len(points, self.max_spacing_m, self.min_spacing_m)
    }
}

impl Default for MatchSettings {
    fn default() -> Self {
        Self {
            max_spacing_m: 20.0,
            min_spacing_m: 0.5,
            gps_accuracy_m: 5.0,
            search_radius_m: 30.0,
        }
    }
}

/// One edge (or part of one) on a shape's matched path.
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about an edge, as written out"
)]
pub struct MatchedEdge {
    pub edge_id: GraphId,
    pub way_id: u64,
    /// Whether the edge runs in its OSM way's direction (node order).
    pub way_forward: bool,
    pub road_class: RoadClass,
    pub road_use: Option<RoadUse>,
    /// The whole edge's length, in meters.
    pub edge_length_m: f64,
    /// Where the path enters and leaves the edge, as fractions of its length.
    pub source: f64,
    pub target: f64,
    /// Where this part starts and ends along the matched path, in meters.
    pub path_start_m: f64,
    pub path_end_m: f64,
    /// Where it starts and ends along the shape, in meters (interpolated between the points
    /// matched on the same piece of the path, so monotone but approximate where few matched;
    /// NaN if none did).
    pub shape_start_m: f64,
    pub shape_end_m: f64,
    /// Whether the matched path breaks after this edge (no route to the next one).
    pub discontinuity_after: bool,
    /// Which continuous piece of the path this is on (0, then one more after each break).
    pub piece: usize,
    /// Whether there is a traffic signal at the end of the edge: the edge's own flag
    /// (directional signals) or its end node's. Only meaningful where the path reaches the
    /// end (`target` 1).
    pub signal_at_end: bool,
    /// Whether there is a stop sign at the end of the edge.
    pub stop_sign_at_end: bool,
}

/// Figures for telling good matches from bad ones.
#[derive(Clone, Debug, Default)]
pub struct MatchQuality {
    /// Measurements after densifying.
    pub points: usize,
    pub matched: usize,
    pub interpolated: usize,
    pub unmatched: usize,
    /// Breaks in the matched path.
    pub discontinuities: usize,
    pub shape_length_m: f64,
    pub path_length_m: f64,
    /// Quantiles of the distance from each matched point to the shape point it came from.
    pub offset_p50_m: f64,
    pub offset_p95_m: f64,
    pub offset_max_m: f64,
}

impl MatchQuality {
    /// Matched path length over shape length.
    pub fn length_ratio(&self) -> f64 {
        if self.shape_length_m > 0.0 {
            self.path_length_m / self.shape_length_m
        } else {
            0.0
        }
    }

    /// The reasons the match looks wrong, if any (empty when it looks fine).
    pub fn problems(&self) -> Vec<&'static str> {
        let mut p = Vec::new();
        if self.discontinuities > 0 {
            p.push("discontinuous");
        }
        let ratio = self.length_ratio();
        if !(CLEAN_LENGTH_RATIO.0..=CLEAN_LENGTH_RATIO.1).contains(&ratio) {
            p.push("length");
        }
        #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
        if self.points > 0 && self.unmatched as f64 > CLEAN_MAX_UNMATCHED_SHARE * self.points as f64
        {
            p.push("unmatched");
        }
        if self.offset_p95_m > CLEAN_MAX_OFFSET_P95_M {
            p.push("offset");
        }
        p
    }
}

/// A shape's match.
#[derive(Clone, Debug)]
pub struct ShapeMatch {
    pub edges: Vec<MatchedEdge>,
    pub quality: MatchQuality,
    /// Where each point of the densified shape matched, if it did.
    pub snapped: Vec<Option<(f64, f64)>>,
}

/// Matches one shape's densified line (from [`MatchSettings::polyline`]).
///
/// # Errors
///
/// Fails if Meili fails (for example, no candidates anywhere near the shape), or if a matched
/// edge can't be read from its tile.
#[expect(clippy::too_many_lines, reason = "one pass: match, tie, measure")]
pub fn match_shape<P: GraphTileProvider>(
    matcher: &MapMatcher,
    provider: &P,
    workspace: &mut Workspace,
    line: &Polyline,
    settings: &MatchSettings,
) -> Result<ShapeMatch, ShapeMatchError> {
    let (measured, shape_along) = (line.points(), line.along());
    if measured.len() < 2 {
        return Err(ShapeMatchError::TooFewPoints);
    }
    let last = measured.len() - 1;
    let measurements = measured
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let kind = if i == 0 || i == last {
                LocationType::KBreak
            } else {
                LocationType::KThrough
            };
            Measurement::new(
                p,
                settings.gps_accuracy_m,
                settings.search_radius_m,
                -1.0,
                kind,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let best = matcher
        .offline_match(provider, workspace, &measurements, 1, &|| false)?
        .into_iter()
        .next()
        .ok_or(ShapeMatchError::NoMatch)?;

    let mut edges = Vec::with_capacity(best.segments.len());
    let mut path_m = 0.0;
    let mut piece = 0;
    for seg in &best.segments {
        let edge_id = seg.edge_id;
        let tile = provider
            .get_handle_for_tile_containing(edge_id)
            .map_err(|source| ShapeMatchError::Tile {
                edge: edge_id,
                source,
            })?;
        let edge = tile
            .get_directed_edge(edge_id)
            .map_err(|source| ShapeMatchError::Edge {
                edge: edge_id,
                source,
            })?;
        let way_id = tile
            .get_edge_info(edge)
            .map_err(|source| ShapeMatchError::EdgeInfo {
                edge: edge_id,
                source,
            })?
            .way_id();
        let end = edge.end_node_id();
        let node_signal = provider
            .get_handle_for_tile_containing(end)
            .map_err(|source| ShapeMatchError::NodeTile { node: end, source })?
            .get_node(end)
            .map_err(|source| ShapeMatchError::Node { node: end, source })?
            .is_traffic_signal();
        let signal_at_end = edge.has_traffic_signal() || node_signal;
        let stop_sign_at_end = edge.has_stop_sign();
        let edge_length_m = f64::from(edge.length());
        let part = (seg.target - seg.source).max(0.0) * edge_length_m;
        edges.push(MatchedEdge {
            edge_id: seg.edge_id,
            way_id,
            way_forward: edge.edge_info_is_forward(),
            road_class: edge.classification(),
            road_use: edge.road_use().ok(),
            edge_length_m,
            source: seg.source,
            target: seg.target,
            path_start_m: path_m,
            path_end_m: path_m + part,
            shape_start_m: f64::NAN,
            shape_end_m: f64::NAN,
            discontinuity_after: seg.discontinuity,
            piece,
            signal_at_end,
            stop_sign_at_end,
        });
        path_m += part;
        if seg.discontinuity {
            piece += 1;
        }
    }

    // Ties between path distance and shape distance, from points matched onto a segment,
    // kept per continuous piece of the path: across a break, interpolating between the
    // pieces would hand the stretch Meili skipped to the edges on either side.
    let pieces = edges.last().map_or(0, |e| e.piece + 1);
    let mut ties: Vec<Vec<(f64, f64)>> = vec![Vec::new(); pieces];
    for (seg, e) in best.segments.iter().zip(&edges) {
        let (Some(first), Some(last)) = (seg.first_match_idx, seg.last_match_idx) else {
            continue;
        };
        #[expect(
            clippy::needless_range_loop,
            reason = "indexes results and shape_along together"
        )]
        for i in first..=last.min(best.results.len().saturating_sub(1)) {
            let r = &best.results[i];
            if r.edge_id != Some(seg.edge_id) || r.match_type() == MatchResultType::Unmatched {
                continue;
            }
            let along = (r.distance_along - seg.source).clamp(0.0, seg.target - seg.source);
            ties[e.piece].push((e.path_start_m + along * e.edge_length_m, shape_along[i]));
        }
    }
    // Keep each piece's ties increasing in both distances, so the mapping is monotone.
    for piece in &mut ties {
        piece.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut mono: Vec<(f64, f64)> = Vec::with_capacity(piece.len());
        for &t in piece.iter() {
            if mono.last().is_none_or(|l| t.0 >= l.0 && t.1 >= l.1) {
                mono.push(t);
            }
        }
        *piece = mono;
    }
    for e in &mut edges {
        e.shape_start_m = interpolate(&ties[e.piece], e.path_start_m);
        e.shape_end_m = interpolate(&ties[e.piece], e.path_end_m);
    }

    let mut quality = MatchQuality {
        points: measured.len(),
        discontinuities: best.segments.iter().filter(|s| s.discontinuity).count(),
        shape_length_m: shape_along.last().copied().unwrap_or(0.0),
        path_length_m: path_m,
        ..MatchQuality::default()
    };
    let mut offsets = Vec::with_capacity(best.results.len());
    let mut snapped = Vec::with_capacity(best.results.len());
    for (r, &p) in best.results.iter().zip(measured) {
        match r.match_type() {
            MatchResultType::Matched => quality.matched += 1,
            MatchResultType::Interpolated => quality.interpolated += 1,
            MatchResultType::Unmatched => quality.unmatched += 1,
        }
        if r.edge_id.is_some() {
            offsets.push(distance_m(p, r.lnglat));
            snapped.push(Some(r.lnglat));
        } else {
            snapped.push(None);
        }
    }
    offsets.sort_by(f64::total_cmp);
    quality.offset_p50_m = quantile(&offsets, 0.5);
    quality.offset_p95_m = quantile(&offsets, 0.95);
    quality.offset_max_m = offsets.last().copied().unwrap_or(0.0);

    Ok(ShapeMatch {
        edges,
        quality,
        snapped,
    })
}

/// Linear interpolation through sorted (x, y) ties, extrapolating with slope 1 past the ends.
fn interpolate(ties: &[(f64, f64)], x: f64) -> f64 {
    let (Some(&first), Some(&last)) = (ties.first(), ties.last()) else {
        return f64::NAN;
    };
    if x <= first.0 {
        return (first.1 - (first.0 - x)).max(0.0);
    }
    if x >= last.0 {
        return last.1 + (x - last.0);
    }
    let i = ties.partition_point(|t| t.0 <= x);
    let (a, b) = (ties[i - 1], ties[i]);
    if b.0 - a.0 <= f64::EPSILON {
        return a.1;
    }
    a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0)
}

/// A quantile of sorted values (nearest rank), or 0 for none.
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
    let i = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolate_between_and_past_ties() {
        let ties = [(10.0, 12.0), (20.0, 20.0)];
        assert!((interpolate(&ties, 15.0) - 16.0).abs() < 1e-9);
        assert!((interpolate(&ties, 25.0) - 25.0).abs() < 1e-9);
        assert!((interpolate(&ties, 4.0) - 6.0).abs() < 1e-9);
        assert!(interpolate(&[], 1.0).is_nan());
    }
}
