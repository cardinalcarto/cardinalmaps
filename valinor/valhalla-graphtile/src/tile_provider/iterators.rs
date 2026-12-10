//! # Graph iterators
//!
//! This module supports filtered iteration over graph tiles.
//! While this module appears to make quite heavy use of the Rust type system's abstractions,
//! the code has been benchmarked against large scale datasets to ensure performance matches
//! the same code as if it were inlined (tested using release builds with LTO).
//!
//! # Partial tile sets
//!
//! A regional extract only contains some tiles,
//! and the tiles at its edge reference features in tiles that are not present.
//! The searches here skip those references
//! (they report what they can reach, and nothing beyond the edge of the extract),
//! rather than failing the whole search.
//! Any other failure (I/O, corrupt data, and so on) is reported as an error item.

use crate::graph_tile::{DirectedEdge, GraphTile, NodeInfo};
use crate::spatial::DistanceApproximator;
use crate::tile_hierarchy::STANDARD_LEVELS;
use crate::tile_provider::{
    GraphTileProvider, GraphTileProviderError, InvalidSearchError, TileAvailability,
};
use crate::{BIN_COUNT, GraphId};
use core::cmp::Ordering;
use core::fmt::Display;
use core::marker::PhantomData;
use core::ops::RangeInclusive;
use geo::{Coord, CoordFloat, GeoFloat, Point, coord};
use num_traits::FromPrimitive;
use std::collections::VecDeque;

/// The number of edge bins along each side of a tile.
const BINS_PER_SIDE: usize = 5;
/// [`BINS_PER_SIDE`] as a float.
const BINS_PER_SIDE_F64: f64 = 5.0;
const _: () = assert!(
    BINS_PER_SIDE * BINS_PER_SIDE == BIN_COUNT,
    "the edge bin grid of a tile must be square"
);

/// The earth radius (in meters) that edge searches measure with.
///
/// It is a lower bound on every distance that a search promises to cover,
/// so that a search never misses an edge within its radius by any of them:
///
/// - The haversine distance with the mean earth radius ([`Haversine`], 6,371,008.8 m).
/// - Mainline's [`midgard::PointLL::distance`] (a haversine with 6,378,160.187 m).
/// - The geodesic distance on the WGS84 ellipsoid,
///   whose radii of curvature are all at least `a(1 - e²)` = 6,335,439 m.
/// - Mainline's approximate distances ([`midgard::DistanceApproximator`],
///   and [`midgard::PointLL::closest_point`], which Loki and Meili use),
///   which take a degree of latitude as 110,567 m (a radius of 6,335,090 m).
///
/// The margin below the smallest of these (about 0.08%) absorbs rounding,
/// and the single-precision longitude scale of mainline's approximations.
/// The price is that a search reaches up to about 0.65% beyond its radius
/// by haversine distance.
///
/// [`Haversine`]: geo::Haversine
/// [`midgard::PointLL::distance`]: crate::midgard::PointLL::distance
/// [`midgard::DistanceApproximator`]: crate::midgard::DistanceApproximator
/// [`midgard::PointLL::closest_point`]: crate::midgard::PointLL::closest_point
const SEARCH_EARTH_RADIUS_M: f64 = 6_330_000.0;

/// How far (in degrees) a search widens its bounding box on every side.
///
/// Valhalla divides tiles into bins with its own floating point arithmetic,
/// so a shape point right next to a bin line may be in the bin on either side.
/// A ten-millionth of a degree is about 1 cm, and far beyond any such rounding.
const BBOX_PAD_DEGREES: f64 = 1e-7;

/// The longest reach (in meters) for which [`SearchArea::may_reach`] takes a shortcut.
///
/// Beyond this, it doesn't save enough to be worth it.
const SHORTCUT_MAX_METERS: f64 = 20_000.0;

/// The meters that [`SearchArea::may_reach`] allows on top of an edge's stored length:
/// Valhalla rounds the length to a whole meter,
/// and a node's coordinate (single precision, relative to its tile)
/// can be a fraction of a meter away from the end of the shape.
const SHORTCUT_SLACK_M: f64 = 2.0;

/// The share of an edge's stored length that [`SearchArea::may_reach`] adds,
/// for the length of a shape whose segments are straight in longitude and latitude
/// rather than great circles (a second order difference: well under this).
const SHORTCUT_SLACK_FRACTION: f64 = 1e-3;

/// Converts an `f32` into the float type of a search.
///
/// This is a helper to avoid ambiguity between [`From::from`] and [`num_traits::NumCast::from`].
#[inline]
fn from_f32<N: From<f32>>(value: f32) -> N {
    N::from(value)
}

/// Converts a float of any type into `f64`, for error reporting.
#[inline]
fn report<N: CoordFloat>(value: N) -> f64 {
    value.to_f64().unwrap_or(f64::NAN)
}

/// Wraps a difference of longitudes (in degrees) into `[-180, 180]`.
#[inline]
fn wrap_lon_delta(delta: f64) -> f64 {
    if delta > 180.0 {
        delta - 360.0
    } else if delta < -180.0 {
        delta + 360.0
    } else {
        delta
    }
}

/// A local plane around a search center, in which distances are a lower bound
/// on great circle distances (on a sphere of [`SEARCH_EARTH_RADIUS_M`])
/// to points within a band of latitude around the center.
///
/// Longitude is scaled by the cosine of the most poleward latitude in the band.
/// A degree of longitude is no longer than that anywhere in the band,
/// so the length of any path that stays in the band is at least its length in the plane,
/// which is at least the straight line between its ends.
/// The shortest path from the center to a point at distance `d` stays within `d` of the center,
/// and so within the band if the band is at least `d` wide.
///
/// Straight lines in longitude and latitude stay straight in the plane,
/// so the closest point of a polyline is exact, and cheap (no trigonometry).
#[derive(Copy, Clone, Debug)]
struct LowerBoundPlane {
    center: Coord<f64>,
    meters_per_lon_degree: f64,
}

impl LowerBoundPlane {
    /// The meters in a degree of latitude, and of longitude at the equator.
    const METERS_PER_DEGREE: f64 = SEARCH_EARTH_RADIUS_M * core::f64::consts::PI / 180.0;

    /// A plane for points within `band` radians of latitude of `center`.
    fn new(center: Coord<f64>, band: f64) -> Self {
        let poleward = center.y.abs().to_radians() + band;
        // Past a pole, longitude says nothing about distance.
        let lon_scale = if poleward < core::f64::consts::FRAC_PI_2 {
            poleward.cos()
        } else {
            0.0
        };
        Self {
            center,
            meters_per_lon_degree: lon_scale * Self::METERS_PER_DEGREE,
        }
    }

    /// The offset of a point from the center, in meters east and north.
    #[inline]
    fn offset(&self, c: Coord<f64>) -> (f64, f64) {
        (
            wrap_lon_delta(c.x - self.center.x) * self.meters_per_lon_degree,
            (c.y - self.center.y) * Self::METERS_PER_DEGREE,
        )
    }

    /// The squared distance from the center to a point.
    #[inline]
    fn distance_squared(&self, c: Coord<f64>) -> f64 {
        let (x, y) = self.offset(c);
        x * x + y * y
    }

    /// The distance from the center to the closest point of a polyline,
    /// whose segments are straight in longitude and latitude.
    ///
    /// Returns `None` for an empty polyline, or one with no finite coordinates.
    fn distance_to_polyline(&self, shape: &[Coord<f64>]) -> Option<f64> {
        let mut points = shape.iter().map(|&c| self.offset(c));
        let mut a = points.next()?;
        let mut best = a.0 * a.0 + a.1 * a.1;
        for b in points {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let length_squared = dx * dx + dy * dy;
            let t = if length_squared > 0.0 {
                (-(a.0 * dx + a.1 * dy) / length_squared).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (x, y) = (a.0 + t * dx, a.1 + t * dy);
            // `min` ignores a NaN on either side.
            best = best.min(x * x + y * y);
            a = b;
        }
        let distance = best.sqrt();
        distance.is_finite().then_some(distance)
    }
}

/// A validated circular search area.
///
/// The bounding box is in double precision whatever the float type of the search,
/// and wraps across the antimeridian when `west > east`.
#[derive(Copy, Clone, Debug)]
pub(super) struct SearchArea<N: CoordFloat> {
    center: Point<N>,
    radius: N,
    north: f64,
    east: f64,
    south: f64,
    west: f64,
    /// The radius in double precision.
    radius_m: f64,
    /// Measures distances to edges (for points within the radius).
    plane: LowerBoundPlane,
    /// Measures distances for [`SearchArea::may_reach`]
    /// (for points within [`SHORTCUT_MAX_METERS`]).
    shortcut_plane: LowerBoundPlane,
}

impl<N: CoordFloat + FromPrimitive> SearchArea<N> {
    /// Validates the parameters of a search,
    /// and computes its bounding box.
    ///
    /// The bounding box holds every point within the radius by any of the distances that
    /// [`SEARCH_EARTH_RADIUS_M`] lists, and every point at which [`SearchArea::edge_distance`]
    /// can measure an edge within the radius.
    /// It covers every longitude if the search reaches a pole.
    ///
    /// # Errors
    ///
    /// The center must be a WGS84 coordinate (with finite components),
    /// and the radius must be finite and non-negative.
    pub(super) fn new(center: Point<N>, radius: N) -> Result<Self, InvalidSearchError> {
        let (lon, lat) = (report(center.x()), report(center.y()));
        // These comparisons are false for NaN, so they also reject non-finite values.
        let lon_ok = (-180.0..=180.0).contains(&lon);
        let lat_ok = (-90.0..=90.0).contains(&lat);
        if !(lon_ok && lat_ok) {
            return Err(InvalidSearchError::InvalidCenter { lon, lat });
        }
        let radius_m = report(radius);
        if !(radius_m >= 0.0 && radius_m.is_finite()) {
            return Err(InvalidSearchError::InvalidRadius(radius_m));
        }

        let center_f64 = coord! { x: lon, y: lat };
        // The radius as an angle (radians), and in degrees of latitude.
        let reach = radius_m / SEARCH_EARTH_RADIUS_M;
        let plane = LowerBoundPlane::new(center_f64, reach);
        let shortcut_plane =
            LowerBoundPlane::new(center_f64, SHORTCUT_MAX_METERS / SEARCH_EARTH_RADIUS_M);

        // The bounding box of the points that `plane` puts within the radius.
        let reach_degrees = reach.to_degrees();
        let north = (lat + reach_degrees + BBOX_PAD_DEGREES).min(90.0);
        let south = (lat - reach_degrees - BBOX_PAD_DEGREES).max(-90.0);
        let half_width = if plane.meters_per_lon_degree > 0.0 {
            radius_m / plane.meters_per_lon_degree + BBOX_PAD_DEGREES
        } else {
            f64::INFINITY
        };
        let (west, east) = if half_width >= 180.0 {
            (-180.0, 180.0)
        } else {
            let west = lon - half_width;
            let east = lon + half_width;
            // Wrap across the antimeridian (at most one side can cross it).
            (
                if west < -180.0 { west + 360.0 } else { west },
                if east > 180.0 { east - 360.0 } else { east },
            )
        };
        if ![north, east, south, west].iter().all(|v| v.is_finite()) {
            return Err(InvalidSearchError::NonFiniteBoundingBox);
        }

        Ok(Self {
            center,
            radius,
            north,
            east,
            south,
            west,
            radius_m,
            plane,
            shortcut_plane,
        })
    }

    /// The base IDs of all tiles (at every standard level) that intersect the search area.
    ///
    /// This is purely geometric; some of the tiles may not exist in the tile set.
    pub(super) fn candidate_tiles(&self) -> impl Iterator<Item = GraphId> + '_ {
        STANDARD_LEVELS.iter().flat_map(|level| {
            level.tiles_intersecting_bbox(self.north, self.east, self.south, self.west)
        })
    }

    /// The longitude range of the search area that overlaps a tile.
    ///
    /// When the search area crosses the antimeridian, its bounding box has `west > east`.
    /// A tile lies entirely on one side of the antimeridian,
    /// so only the part of the box on that side matters.
    fn lon_range_for_tile(&self, tile_west: f64) -> (f64, f64) {
        if self.west > self.east {
            if tile_west >= 0.0 {
                (self.west, 180.0)
            } else {
                (-180.0, self.east)
            }
        } else {
            (self.west, self.east)
        }
    }

    /// The ranges of bin columns and rows of a level 2 tile that the search area overlaps.
    ///
    /// `sw` is the tile's south-west corner, and `tile_size` its size in degrees.
    ///
    /// # Errors
    ///
    /// Fails if the range can't be computed (only possible for a non-finite tile corner).
    fn bin_ranges(
        &self,
        sw: Coord<f32>,
        tile_size: f32,
    ) -> Result<(RangeInclusive<usize>, RangeInclusive<usize>), InvalidSearchError> {
        // In double precision, like Valhalla's bin lines,
        // rather than with a single precision bin size, which puts each line a little off.
        let size = f64::from(tile_size);
        let bin_size = size / BINS_PER_SIDE_F64;
        let (sw_lon, sw_lat) = (f64::from(sw.x), f64::from(sw.y));
        let (west, east) = self.lon_range_for_tile(sw_lon);
        let x = bin_range(west.max(sw_lon), east.min(sw_lon + size), sw_lon, bin_size)?;
        let y = bin_range(
            self.south.max(sw_lat),
            self.north.min(sw_lat + size),
            sw_lat,
            bin_size,
        )?;
        Ok((x, y))
    }

    /// Whether an edge of `length_m` meters (as stored), with a shape point at `coord`,
    /// may come within the radius.
    ///
    /// This is a cheap test, with no need to decode the shape,
    /// that never rejects an edge within the radius:
    /// every point of an edge is within its length of every other point.
    fn may_reach(&self, coord: Coord<f64>, length_m: u32) -> bool {
        let reach = self.radius_m
            + f64::from(length_m) * (1.0 + SHORTCUT_SLACK_FRACTION)
            + SHORTCUT_SLACK_M;
        if reach >= SHORTCUT_MAX_METERS {
            return true;
        }
        // A NaN coordinate is unordered, and so is never rejected.
        self.shortcut_plane
            .distance_squared(coord)
            .partial_cmp(&(reach * reach))
            != Some(Ordering::Greater)
    }

    /// A lower bound on the distance from the center to an edge's shape
    /// (by any of the distances that [`SEARCH_EARTH_RADIUS_M`] lists),
    /// close to the great circle distance on a sphere of that radius
    /// for small radii away from the poles.
    ///
    /// Mainline's approximate distance is covered at latitudes up to about 89.99°;
    /// beyond that, the rounding of its single precision longitude scale grows
    /// past the margin that [`SEARCH_EARTH_RADIUS_M`] leaves for it.
    ///
    /// The shape's segments are taken as straight lines in longitude and latitude,
    /// as Valhalla takes them when it finds the closest point of an edge.
    ///
    /// Returns `None` for an empty shape.
    fn edge_distance(&self, shape: &[Coord<f64>]) -> Option<N> {
        N::from_f64(self.plane.distance_to_polyline(shape)?)
    }
}

/// A handle to an object in the graph in response to a search.
pub struct GraphSearchResult<T, N: CoordFloat + FromPrimitive, H: GraphTile> {
    handle: H,
    graph_id: GraphId,
    approx_distance: N,
    _marker: PhantomData<T>,
}

impl<T, N: CoordFloat + FromPrimitive, H: GraphTile> GraphSearchResult<T, N, H> {
    /// The full graph ID of the result.
    #[inline]
    pub fn graph_id(&self) -> GraphId {
        self.graph_id
    }

    /// The approximate distance (in meters) to the object from the query point.
    ///
    /// For a node, the distance is calculated using the squares approximator
    /// ([`crate::spatial::DistanceApproximator`]),
    /// which is not quite as accurate as Haversine distance, but is significantly faster and has
    /// acceptable error over short distances.
    ///
    /// For an edge, it is a lower bound on the distance to the closest point of its shape
    /// by every distance listed in [`GraphTileProvider::edges_within_radius`]
    /// (up to about 0.65% short of the haversine distance, and more near the poles).
    #[inline]
    pub fn approx_distance(&self) -> N {
        self.approx_distance
    }

    /// The tile that contains the result.
    #[inline]
    pub fn tile(&self) -> &H {
        &self.handle
    }
}

impl<N: CoordFloat + FromPrimitive, H: GraphTile> GraphSearchResult<NodeInfo, N, H> {
    /// Retrieves the node info for the graph node.
    ///
    /// # Performance
    ///
    /// This is a cheap operation, since this struct keeps an internal handle to the tile.
    ///
    /// # Errors
    ///
    /// The search only returns nodes that it found in the tile,
    /// so this does not fail in practice.
    /// It is fallible so that no tile access can panic.
    #[inline]
    pub fn node_info(&self) -> Result<&NodeInfo, crate::graph_tile::LookupError> {
        self.handle.get_node(self.graph_id)
    }
}

impl<N: CoordFloat + FromPrimitive, H: GraphTile> GraphSearchResult<DirectedEdge, N, H> {
    /// Retrieves the directed edge.
    ///
    /// # Performance
    ///
    /// This is a cheap operation, since this struct keeps an internal handle to the tile.
    ///
    /// # Errors
    ///
    /// The search only returns edges that it found in the tile,
    /// so this does not fail in practice.
    /// It is fallible so that no tile access can panic.
    #[inline]
    pub fn directed_edge(&self) -> Result<&DirectedEdge, crate::graph_tile::LookupError> {
        self.handle.get_directed_edge(self.graph_id)
    }
}

/// An item yielded by a spatial search.
pub(super) type SearchItem<T, N, H> = Result<GraphSearchResult<T, N, H>, GraphTileProviderError>;

/// The results of a spatial search within a single tile.
type TileSearchResults<T, N, H> = Result<Vec<GraphSearchResult<T, N, H>>, GraphTileProviderError>;

/// An iterator over results within a given radius.
///
/// Used internally and returned as an opaque `impl Iterator`.
pub(super) struct ResultsWithinRadius<
    'prov,
    F: Fn(&T) -> bool,
    T,
    P: GraphTileProvider,
    N: CoordFloat + FromPrimitive,
> {
    provider: &'prov P,
    filter_predicate: F,
    area: SearchArea<N>,
    /// The level 2 tiles that are yet to be searched.
    tile_ids: Vec<GraphId>,
    buffer: VecDeque<GraphSearchResult<T, N, P::TileHandle>>,
}

impl<'prov, F: Fn(&T) -> bool, T, P: GraphTileProvider, N: CoordFloat + FromPrimitive + From<f32>>
    ResultsWithinRadius<'prov, F, T, P, N>
{
    pub(super) fn new(provider: &'prov P, filter_predicate: F, area: SearchArea<N>) -> Self {
        // We can use the edge bins at L2 which also contain L0 and L1 edges; clever, right?
        let tile_ids = area
            .candidate_tiles()
            .filter(|tile| tile.level() == 2)
            .collect();

        Self {
            provider,
            filter_predicate,
            area,
            tile_ids,
            buffer: VecDeque::new(),
        }
    }

    /// Advances to the next result,
    /// searching one tile at a time with `search_tile`.
    fn next_with<S>(&mut self, search_tile: S) -> Option<SearchItem<T, N, P::TileHandle>>
    where
        S: Fn(&P, P::TileHandle, &F, &SearchArea<N>) -> TileSearchResults<T, N, P::TileHandle>,
    {
        // A loop rather than recursion,
        // so that a long run of empty or missing tiles cannot overflow the stack.
        loop {
            if let Some(result) = self.buffer.pop_front() {
                return Some(Ok(result));
            }

            let base_id = self.tile_ids.pop()?;
            let tile_handle = match self
                .provider
                .get_handle_for_tile_containing(base_id)
                .if_available()
            {
                Ok(Some(tile_handle)) => tile_handle,
                // The tile is outside the extract; there is nothing to find there.
                Ok(None) => continue,
                Err(err) => return Some(Err(err)),
            };

            match search_tile(
                self.provider,
                tile_handle,
                &self.filter_predicate,
                &self.area,
            ) {
                Ok(results) => self.buffer.extend(results),
                Err(err) => return Some(Err(err)),
            }
        }
    }
}

// Node iterator
impl<F: Fn(&NodeInfo) -> bool, P: GraphTileProvider, N: CoordFloat + FromPrimitive + From<f32>>
    Iterator for ResultsWithinRadius<'_, F, NodeInfo, P, N>
{
    type Item = SearchItem<NodeInfo, N, P::TileHandle>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.next_with(nodes_within_radius)
    }
}

// Edge iterator
impl<
    F: Fn(&DirectedEdge) -> bool,
    P: GraphTileProvider,
    N: GeoFloat + CoordFloat + FromPrimitive + From<f32> + Display,
> Iterator for ResultsWithinRadius<'_, F, DirectedEdge, P, N>
{
    type Item = SearchItem<DirectedEdge, N, P::TileHandle>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.next_with(edges_within_radius)
    }
}

/// Keeps a "sticky" tile handle while visiting features in tile order,
/// so that consecutive features in the same tile only fetch it once.
///
/// It also remembers the last tile that was not available,
/// so that a run of references into a missing tile only looks it up once.
struct StickyTile<'a, P: GraphTileProvider> {
    provider: &'a P,
    tile: P::TileHandle,
    missing: Option<GraphId>,
}

impl<'a, P: GraphTileProvider> StickyTile<'a, P> {
    fn new(provider: &'a P, tile: P::TileHandle) -> Self {
        Self {
            provider,
            tile,
            missing: None,
        }
    }

    /// Switches to the tile containing `graph_id`.
    ///
    /// Returns `Ok(None)` if that tile is not available.
    fn get(&mut self, graph_id: GraphId) -> Result<Option<&P::TileHandle>, GraphTileProviderError> {
        if self.tile.may_contain_id(graph_id) {
            return Ok(Some(&self.tile));
        }

        let base_id = graph_id.tile_base_id();
        if self.missing == Some(base_id) {
            return Ok(None);
        }

        if let Some(tile) = self
            .provider
            .get_handle_for_tile_containing(graph_id)
            .if_available()?
        {
            self.tile = tile;
            Ok(Some(&self.tile))
        } else {
            self.missing = Some(base_id);
            Ok(None)
        }
    }
}

/// A helper function that finds nodes using L2 edge bins as a spatial filter.
///
/// This function uses edge bins to prune the search space without iterating over every node in the tile
/// (and in some cases, skipping tile levels entirely).
///
/// Nodes in tiles that are not available are skipped.
fn nodes_within_radius<P: GraphTileProvider, F, N: CoordFloat + FromPrimitive + From<f32>>(
    provider: &P,
    tile: P::TileHandle,
    node_filter_predicate: &F,
    area: &SearchArea<N>,
) -> TileSearchResults<NodeInfo, N, P::TileHandle>
where
    F: Fn(&NodeInfo) -> bool,
{
    let approximator = DistanceApproximator::new(area.center.into());
    let radius_squared = area.radius * area.radius;
    let tile_graph_id = tile.graph_id();

    // Use edge bins to get a set of candidate *edges*.
    let initial_edge_ids = prefilter_edge_ids(&tile, area)?;

    let mut results = Vec::with_capacity(initial_edge_ids.len());
    let mut unresolved_edge_ids = Vec::new();
    let mut deferred_node_lookups = Vec::with_capacity(initial_edge_ids.len());

    // Records a node in `tile`, or defers it if it lives in another tile.
    let visit_node = |node_id: GraphId,
                      tile: &P::TileHandle,
                      results: &mut Vec<_>,
                      deferred: &mut Vec<GraphId>|
     -> Result<(), GraphTileProviderError> {
        if tile.may_contain_id(node_id) {
            if let Some(result) = filter_node(
                &approximator,
                node_id,
                tile,
                node_filter_predicate,
                radius_squared,
            )? {
                results.push(result);
            }
        } else {
            deferred.push(node_id);
        }
        Ok(())
    };

    // First, we iterate over the very rough list of candidate edge IDs from the edge bins
    // (a spatial filter) and find the start and end node ID (or as much of it as we can).
    for edge_id in initial_edge_ids {
        if !tile.may_contain_id(edge_id) {
            // Edge is in another tile.
            unresolved_edge_ids.push(edge_id);
            continue;
        }

        let end_node_id = tile.get_directed_edge(edge_id)?.end_node_id();
        visit_node(end_node_id, &tile, &mut results, &mut deferred_node_lookups)?;

        // To get the start node, we need to follow the opposing edge.
        let opp_edge_index = tile.get_opp_edge_index(edge_id)?;
        if opp_edge_index.end_node_id.tile_base_id() == tile_graph_id {
            // The opposing edge is contained within the tile
            let opp_edge_id = provider.graph_id_for_opposing_edge_index(opp_edge_index, &tile)?;
            let start_node_id = tile.get_directed_edge(opp_edge_id)?.end_node_id();
            visit_node(
                start_node_id,
                &tile,
                &mut results,
                &mut deferred_node_lookups,
            )?;
        }
        // Otherwise, the opposing edge is in a different tile.
        // Its end node (our start node) is the end node of some edge in that tile,
        // so that tile's own search finds it when it intersects the search area.
    }

    // Sort unresolved edge IDs by tile to minimize tile handle churn.
    unresolved_edge_ids.sort_unstable_by_key(GraphId::tile_base_id);

    // Resolve edges from other tiles.
    let mut sticky = StickyTile::new(provider, tile);
    for edge_id in unresolved_edge_ids {
        // An edge in a tile that is not in the extract can't be resolved; skip it.
        let Some(tile) = sticky.get(edge_id)? else {
            continue;
        };

        let end_node_id = tile.get_directed_edge(edge_id)?.end_node_id();
        visit_node(end_node_id, tile, &mut results, &mut deferred_node_lookups)?;

        let opp_edge_index = tile.get_opp_edge_index(edge_id)?;
        if opp_edge_index.end_node_id.tile_base_id() == tile.graph_id() {
            // Fast path: the opposing edge is also contained within the tile!
            let opp_edge_id = provider.graph_id_for_opposing_edge_index(opp_edge_index, tile)?;
            let start_node_id = tile.get_directed_edge(opp_edge_id)?.end_node_id();
            visit_node(
                start_node_id,
                tile,
                &mut results,
                &mut deferred_node_lookups,
            )?;
        }
    }

    // Sort and deduplicate node IDs to avoid processing the same node multiple times
    // and to ensure cache-friendly access patterns.
    deferred_node_lookups.sort_unstable();
    deferred_node_lookups.dedup();

    for node_id in deferred_node_lookups {
        // A node in a tile that is not in the extract is beyond its edge; skip it.
        let Some(tile) = sticky.get(node_id)? else {
            continue;
        };

        if let Some(result) = filter_node(
            &approximator,
            node_id,
            tile,
            node_filter_predicate,
            radius_squared,
        )? {
            results.push(result);
        }
    }

    results.sort_unstable_by_key(|result| result.graph_id);
    results.dedup_by_key(|result| result.graph_id);

    Ok(results)
}

/// Returns the node as a search result if it passes the filter and is within the radius.
///
/// # Errors
///
/// Fails if `node_id` is not a node of `tile`.
fn filter_node<F, N: CoordFloat + FromPrimitive + From<f32>, T: GraphTile + Clone>(
    approximator: &DistanceApproximator<N>,
    node_id: GraphId,
    tile: &T,
    node_filter_predicate: &F,
    radius_squared: N,
) -> Result<Option<GraphSearchResult<NodeInfo, N, T>>, GraphTileProviderError>
where
    F: Fn(&NodeInfo) -> bool,
{
    let node = tile.get_node(node_id)?;

    // Apply the filter predicate first.
    if !node_filter_predicate(node) {
        return Ok(None);
    }

    // Check distance.
    let sw = tile.header().sw_corner();
    let sq_dist = approximator.distance_squared(convert_coord(node.coordinate(sw)));

    Ok((sq_dist <= radius_squared).then(|| GraphSearchResult {
        handle: tile.clone(),
        graph_id: node_id,
        approx_distance: sq_dist.sqrt(),
        _marker: PhantomData,
    }))
}

/// Converts an `f32` coordinate into the float type of a search.
#[inline]
fn convert_coord<N: CoordFloat + From<f32>>(c: Coord<f32>) -> Coord<N> {
    coord! { x: from_f32(c.x), y: from_f32(c.y) }
}

/// A helper function that finds edges using L2 edge bins as a spatial filter.
///
/// Edges in tiles that are not available are skipped.
/// When an edge is available but its opposing edge is not
/// (the edge leaves the extract), only the available edge is returned.
fn edges_within_radius<
    P: GraphTileProvider,
    F,
    N: GeoFloat + CoordFloat + FromPrimitive + From<f32> + Display,
>(
    provider: &P,
    tile: P::TileHandle,
    edge_filter_predicate: &F,
    area: &SearchArea<N>,
) -> TileSearchResults<DirectedEdge, N, P::TileHandle>
where
    F: Fn(&DirectedEdge) -> bool,
{
    let tile_graph_id = tile.graph_id();

    // Build up the set of edge IDs.
    // Our decision for the moment is to make the API easy to use, which means we make a break
    // from how Loki does things, only returning one edge or the other based on a filter.
    // To make our iterator easy to use, we're rolling with all (sortof) edges.
    //
    // The "sortof" qualifier is because edge bins don't include inbound edges for tweeners,
    // which is great, since this isn't what we're searching for anyway.
    // This will give us a set of all edge IDs that are possibly relevant in both directions.
    // This enables the caller to filter based on what they will actually use
    // in terms of forward edges, and removes some of the 4D mental chess burden.
    let initial_edge_ids = prefilter_edge_ids(&tile, area)?;

    let mut edge_ids = Vec::with_capacity(initial_edge_ids.len() * 2);
    let mut unresolved_opp_edge_indexes = Vec::new();
    let mut unresolved_opp_edge_index_lookups = Vec::new();

    // First, we iterate over the very rough list of candidate edge IDs from the edge bins
    // (a spatial filter) and calculate the opposing edge ID (or as much of it as we can).
    for edge_id in initial_edge_ids {
        if tile.may_contain_id(edge_id) {
            let opp_edge_index = tile.get_opp_edge_index(edge_id)?;
            if opp_edge_index.end_node_id.tile_base_id() == tile_graph_id {
                // Fast path: the edge and its opposing edge are fully contained within the tile.
                let opp_edge_id =
                    provider.graph_id_for_opposing_edge_index(opp_edge_index, &tile)?;
                edge_ids.push(edge_id);
                edge_ids.push(opp_edge_id);
            } else {
                // The edge starts in this tile but ends in another.
                // We eventually need to hit another tile, but we can at least build up the index struct.
                unresolved_opp_edge_indexes.push((edge_id, opp_edge_index));
            }
        } else {
            // The edge doesn't start in this tile (e.g. an L0 or L1 edge); defer processing until later
            unresolved_opp_edge_index_lookups.push(edge_id);
        }
    }

    // Sort the lists of unresolved items so that we don't need to keep churning through tile handles
    unresolved_opp_edge_indexes.sort_unstable_by_key(|(_, index)| index.end_node_id.tile_base_id());
    unresolved_opp_edge_index_lookups.sort_unstable_by_key(GraphId::tile_base_id);

    // Set up a tile handle that will be "sticky" (low churn)
    // as we iterate through the "foreign" edges in tile order
    let mut other_tile = StickyTile::new(provider, tile.clone());

    // Resolve opposing edge indexes which originate in the current tile but end in another.
    for (edge_id, opp_edge_index) in unresolved_opp_edge_indexes {
        // The edge itself is in this tile, so it is always a candidate.
        edge_ids.push(edge_id);
        // Its opposing edge is only a candidate if its tile is in the extract.
        if let Some(end_tile) = other_tile.get(opp_edge_index.end_node_id)? {
            edge_ids.push(provider.graph_id_for_opposing_edge_index(opp_edge_index, end_tile)?);
        }
    }

    // Resolve cases where neither edge is in the current L2 tile
    for edge_id in unresolved_opp_edge_index_lookups {
        // If the edge's own tile is not in the extract, there is nothing to report.
        let Some(edge_tile) = other_tile.get(edge_id)? else {
            continue;
        };

        edge_ids.push(edge_id);
        if let Some(opp_edge_id) = provider
            .get_opposing_edge_id(edge_id, edge_tile)
            .if_available()?
        {
            edge_ids.push(opp_edge_id);
        }
    }
    drop(other_tile);

    // Sort the final vector to ensure we hit tiles in a more cache-friendly order
    // and don't churn tile handles.
    edge_ids.sort_unstable();

    // It's possible for an edge to show up multiple times.
    // This efficiently removes all dupes as the vector is sorted.
    edge_ids.dedup();

    let mut results = Vec::with_capacity(edge_ids.len());

    // Final "sticky" tile handle; we'll iterate in order, so we only need to remember the last one.
    let mut sticky = StickyTile::new(provider, tile);

    // Loop through the pre-filtered edges (only a subset of levels with binning; otherwise all edges)
    // NOTE: We may currently invoke calculate_distance on both edges in the pair.
    // There is probably a way to avoid doing this, but initial attempts at stashing the opposing edge ID
    // in the vector and using a HashMap to save distance calculations didn't show any improvement.
    for edge_id in edge_ids {
        // Every edge here was found in an available tile above,
        // but skipping is the right answer if the tile has since become unavailable.
        let Some(tile) = sticky.get(edge_id)? else {
            continue;
        };

        let edge = tile.get_directed_edge(edge_id)?;
        if edge_filter_predicate(edge)
            && let Some(d) = calculate_distance(tile, edge_id, edge, area)?
            && d <= area.radius
        {
            results.push(GraphSearchResult {
                handle: tile.clone(),
                graph_id: edge_id,
                approx_distance: d,
                _marker: PhantomData,
            });
        }
    }

    Ok(results)
}

/// Returns the range of bins along one axis that overlap `[min, max]`.
///
/// `origin` is the coordinate of the tile's south-west corner along the axis.
/// Values outside the tile are clamped to its first or last bin.
fn bin_range<N: CoordFloat>(
    min: N,
    max: N,
    origin: N,
    bin_size: N,
) -> Result<RangeInclusive<usize>, InvalidSearchError> {
    let last = BINS_PER_SIDE - 1;
    let to_bin = |value: N| -> Result<usize, InvalidSearchError> {
        let bin = ((value - origin) / bin_size).floor();
        if !bin.is_finite() {
            return Err(InvalidSearchError::NonFiniteBoundingBox);
        }
        if bin <= N::zero() {
            return Ok(0);
        }
        // A finite value only fails to convert if it is larger than `usize::MAX`.
        Ok(bin.to_usize().map_or(last, |bin| bin.min(last)))
    };

    Ok(to_bin(min)?..=to_bin(max)?)
}

/// Returns a pre-filtered list of edge IDs in a tile,
/// based on the search area, using edge bins as a rough index.
///
/// This function assumes that tiles at level 2 have valid edge bins
/// (a standard step in the Valhalla tile build).
/// If edge bins don't exist at level 2, this function will fail to find any edges.
///
/// # Errors
///
/// Fails if the bin range can't be computed
/// (only possible for a non-finite search area or tile corner),
/// or if a feature ID can't be constructed for a tile at another level.
fn prefilter_edge_ids<T: GraphTile, N: CoordFloat + FromPrimitive + From<f32>>(
    tile: &T,
    area: &SearchArea<N>,
) -> Result<Vec<GraphId>, GraphTileProviderError> {
    let header = tile.header();
    let graph_id = header.graph_id();
    let sw = header.sw_corner();

    if graph_id.level() != 2 {
        // No bins available at this level, so we need to scan the whole tile
        return (0..u64::from(header.directed_edge_count()))
            .map(|idx| Ok(graph_id.with_feature_index(idx)?))
            .collect();
    }

    let tile_size = STANDARD_LEVELS[2].tiling_system.tile_size;
    let (x_bins, y_bins) = area.bin_ranges(sw, tile_size)?;

    // Collect candidate edges from bins
    let mut edge_ids: Vec<GraphId> = Vec::new();
    for bin_y in y_bins {
        for bin_x in x_bins.clone() {
            // The bin ranges are clamped to the grid, so the index always exists.
            if let Some(bin_index) = tile.bin_index_xy(bin_x, bin_y) {
                edge_ids.extend(tile.edges_in_bin(bin_index));
            }
        }
    }

    Ok(edge_ids)
}

/// Computes the distance from the search center to an edge (see [`SearchArea::edge_distance`]),
/// or `None` if the edge is certainly too far away (or has an empty shape).
///
/// # Errors
///
/// Fails if the edge info or shape of the edge can't be decoded.
fn calculate_distance<T: GraphTile, N: CoordFloat + FromPrimitive>(
    tile: &T,
    edge_id: GraphId,
    edge: &DirectedEdge,
    area: &SearchArea<N>,
) -> Result<Option<N>, GraphTileProviderError> {
    let shape_error = |source| GraphTileProviderError::InvalidShape { edge_id, source };

    // Decoded lazily, since the shortcut below often makes it unnecessary.
    let mut edge_info = None;

    // Short circuit if the edge can't come near the center,
    // judging by one end of it and its length, before decoding its shape.
    // In a real-world dataset, this cuts about 2/3 of the runtime.
    let any_coord: Coord<f64> = if let Ok(end_node) = tile.get_node(edge.end_node_id()) {
        // Path 1: If we can cheaply get the end node (this is always faster than getting the start node
        // due to the singly linked list pointer structure),
        // use that coordinate
        let c = end_node.coordinate(tile.header().sw_corner());
        coord! { x: f64::from(c.x), y: f64::from(c.y) }
    } else {
        // Path 2: Just decode the first coordinate of its geometry.
        let ei = tile.get_edge_info(edge)?;
        let first = ei.decode_first_coordinate().map_err(shape_error)?;
        edge_info = Some(ei);
        first
    };

    if !area.may_reach(any_coord, edge.length()) {
        return Ok(None);
    }

    // Note: it doesn't matter if the edge info is forward or reverse here; we just need the closest point.
    let ei = match edge_info {
        Some(ei) => ei,
        None => tile.get_edge_info(edge)?,
    };
    let shape: Vec<Coord<f64>> = ei.decode_raw_shape().map_err(shape_error)?;
    Ok(area.edge_distance(&shape))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midgard;
    use geo::{Destination, Distance, Haversine, point};
    use proptest::prelude::*;

    /// Proptest cases per property (few under Miri, which is slow).
    const CASES: u32 = if cfg!(miri) { 4 } else { 1024 };

    /// A latitude, weighted toward high latitudes (where the longitude scale matters most).
    fn latitude(max: f64) -> impl Strategy<Value = f64> {
        prop_oneof![-max..=max, 60.0..=max, -max..=-60.0]
    }

    /// A straight segment (in longitude and latitude) whose midpoint is `foot`,
    /// heading `bearing` degrees, about `half_m` meters each way.
    fn segment_through(foot: Point<f64>, bearing: f64, half_m: f64) -> Vec<Coord<f64>> {
        let ahead = Haversine.destination(foot, bearing, half_m);
        let mut dlon = ahead.x() - foot.x();
        if dlon > 180.0 {
            dlon -= 360.0;
        } else if dlon < -180.0 {
            dlon += 360.0;
        }
        let dlat = ahead.y() - foot.y();
        vec![
            coord! { x: foot.x() - dlon, y: foot.y() - dlat },
            coord! { x: foot.x() + dlon, y: foot.y() + dlat },
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(CASES))]

        /// An edge with a point `d` meters from the center (by any of the distances the search
        /// promises to cover) is within a search of radius `d`.
        #[test]
        fn edge_just_inside_radius_is_within(
            lat in latitude(85.0),
            lon in -180.0f64..=180.0,
            bearing in 0.0f64..360.0,
            tilt in -80.0f64..80.0,
            d in 0.5f64..500.0,
            half_m in 1.0f64..3_000.0,
        ) {
            let foot = point!(x: lon, y: lat);
            let center = Haversine.destination(foot, bearing, d);
            // The segment runs across the line to the center, give or take the tilt,
            // so that the foot is (nearly) the closest point.
            let shape = segment_through(foot, bearing + 90.0 + tilt, half_m);
            let foot = coord! {
                x: f64::midpoint(shape[0].x, shape[1].x),
                y: f64::midpoint(shape[0].y, shape[1].y),
            };

            let center_ll = midgard::PointLL::new(center.x(), center.y());
            let shape_ll: Vec<_> = shape.iter().map(|c| midgard::PointLL::new(c.x, c.y)).collect();
            let (_, valhalla_approx, _) = center_ll.closest_point(&shape_ll).expect("a shape");
            for (measure, radius) in [
                ("haversine", Haversine.distance(center, foot.into())),
                ("PointLL::distance", center_ll.distance(midgard::PointLL::new(foot.x, foot.y))),
                ("PointLL::closest_point", valhalla_approx),
            ] {
                let area = SearchArea::new(center, radius).expect("valid area");
                let found = area.edge_distance(&shape);
                prop_assert!(
                    found.is_some_and(|found| found <= radius),
                    "{measure}: {radius} m away, but the search measured {found:?}"
                );
            }
        }

        /// The distance to an edge is a lower bound, but not much lower:
        /// the search doesn't reach much beyond its radius.
        #[test]
        fn edge_distance_is_close_to_haversine(
            lat in latitude(80.0),
            lon in -180.0f64..=180.0,
            bearing in 0.0f64..360.0,
            d in 0.0f64..1_000.0,
        ) {
            let center = point!(x: lon, y: lat);
            let p = Haversine.destination(center, bearing, d);
            let area = SearchArea::new(center, d).expect("valid area");
            let found = area.edge_distance(&[p.into()]).expect("a distance");
            let haversine = Haversine.distance(center, p);
            // The smaller earth radius, and the longitude scale at the poleward edge of the band.
            let band = d / SEARCH_EARTH_RADIUS_M;
            let floor = haversine * SEARCH_EARTH_RADIUS_M / Haversine.radius()
                * (1.0 - 3.0 * (lat.abs().to_radians() + band).tan() * band);
            prop_assert!(found <= haversine + 1e-9, "{found} > {haversine}");
            prop_assert!(found >= floor - 1e-9, "{found} < {floor} ({haversine})");
        }

        /// Every point within the radius (by haversine distance) is in the bounding box,
        /// and in one of the candidate tiles, even next to the poles and the antimeridian.
        #[test]
        fn bbox_contains_the_circle(
            lat in prop_oneof![-90.0f64..=90.0, 85.0f64..=90.0, -90.0f64..=-85.0],
            lon in prop_oneof![-180.0f64..=180.0, 179.0f64..=180.0, -180.0f64..=-179.0],
            bearing in 0.0f64..360.0,
            radius in 0.0f64..50_000.0,
            fraction in 0.0f64..=1.0,
        ) {
            let center = point!(x: lon, y: lat);
            let area = SearchArea::new(center, radius).expect("valid area");
            let p = Haversine.destination(center, bearing, radius * fraction);
            prop_assert!(p.y() <= area.north && p.y() >= area.south, "{p:?} outside {area:?}");
            let lon_inside = if area.west <= area.east {
                p.x() >= area.west && p.x() <= area.east
            } else {
                p.x() >= area.west || p.x() <= area.east
            };
            prop_assert!(lon_inside, "{p:?} outside {area:?}");

            let level = &STANDARD_LEVELS[2];
            let tiles_of_p = level.tiles_intersecting_bbox(p.y(), p.x(), p.y(), p.x());
            let candidates: Vec<_> = area.candidate_tiles().collect();
            prop_assert!(
                tiles_of_p.iter().any(|t| candidates.contains(t)),
                "the tile of {p:?} is not a candidate for {area:?}"
            );
        }

        /// The shortcut never rejects an edge that comes within the radius:
        /// a straight edge from a point within the radius,
        /// with the length Valhalla would store for it.
        #[test]
        fn shortcut_keeps_edges_that_reach(
            lat in latitude(80.0),
            lon in -180.0f64..=180.0,
            to_start in 0.0f64..360.0,
            radius in 0.0f64..200.0,
            fraction in 0.0f64..=1.0,
            heading in 0.0f64..360.0,
            length in 1.0f64..19_000.0,
        ) {
            let center = point!(x: lon, y: lat);
            let start = Haversine.destination(center, to_start, radius * fraction);
            let end = Haversine.destination(start, heading, length);
            let start_ll = midgard::PointLL::new(start.x(), start.y());
            let end_ll = midgard::PointLL::new(end.x(), end.y());
            // Valhalla stores the length of the shape, by its own distance, rounded.
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a short length")]
            let stored = start_ll.distance(end_ll).round() as u32;
            let area = SearchArea::new(center, radius).expect("valid area");
            prop_assert!(area.may_reach(end.into(), stored), "{start:?} to {end:?} ({stored} m)");
        }

        /// The bins a search looks in include every bin (as Valhalla divides a tile)
        /// that holds a point within the radius, right next to the bin lines.
        #[test]
        fn bins_cover_points_next_to_bin_lines(
            tile in 0u64..u64::from(STANDARD_LEVELS[2].tiling_system.tile_count()),
            bin_x in 0usize..=BINS_PER_SIDE,
            bin_y in 0usize..=BINS_PER_SIDE,
            nudge_x in -1e-8f64..1e-8,
            nudge_y in -1e-8f64..1e-8,
            radius in prop_oneof![Just(0.0f64), 0.0f64..1.0],
        ) {
            let level = &STANDARD_LEVELS[2];
            let sw = level.tiling_system.base_coordinate(tile).expect("a tile");
            let tile_size = level.tiling_system.tile_size;
            // Valhalla's bin lines, in double precision.
            let bin_size = f64::from(tile_size) / 5.0;
            #[expect(clippy::cast_precision_loss, reason = "small numbers")]
            let center = point!(
                x: (f64::from(sw.x) + bin_x as f64 * bin_size + nudge_x).clamp(-180.0, 180.0),
                y: (f64::from(sw.y) + bin_y as f64 * bin_size + nudge_y).clamp(-90.0, 90.0),
            );
            let area = SearchArea::new(center, radius).expect("valid area");
            let (xs, ys) = area.bin_ranges(sw, tile_size).expect("bins");
            for bearing in [0.0, 90.0, 180.0, 270.0] {
                for p in [center, Haversine.destination(center, bearing, radius)] {
                    let x = (p.x() - f64::from(sw.x)) / bin_size;
                    let y = (p.y() - f64::from(sw.y)) / bin_size;
                    if !(0.0..5.0).contains(&x) || !(0.0..5.0).contains(&y) {
                        // Not in this tile.
                        continue;
                    }
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "in range")]
                    let (x, y) = (x.floor() as usize, y.floor() as usize);
                    prop_assert!(xs.contains(&x) && ys.contains(&y), "bin ({x}, {y}) of {p:?} not in {xs:?} x {ys:?}");
                }
            }
        }
    }

    #[test]
    fn shortcut_keeps_long_edges_at_high_latitudes() {
        // A long straight edge from the center, heading poleward on a diagonal:
        // a longitude scale taken at the center puts its far end too far away.
        for (lat, heading) in [(80.0, 45.0), (80.0, 315.0), (-80.0, 135.0), (-80.0, 225.0)] {
            let center = point!(x: 10.0, y: lat);
            let end = Haversine.destination(center, heading, 19_000.0);
            let length = midgard::PointLL::new(center.x(), center.y())
                .distance(midgard::PointLL::new(end.x(), end.y()));
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a short length"
            )]
            let stored = length.round() as u32;
            let area = SearchArea::new(center, 0.0).expect("valid area");
            assert!(area.may_reach(end.into(), stored), "{lat} {heading}");
        }
    }

    #[test]
    fn shortcut_keeps_edges_across_the_antimeridian() {
        let area = SearchArea::new(point!(x: 179.9999, y: 10.0), 5.0).expect("valid area");
        assert!(area.may_reach(coord! { x: -179.9999, y: 10.0 }, 25));
        let area = SearchArea::new(point!(x: -179.9999, y: -10.0), 5.0).expect("valid area");
        assert!(area.may_reach(coord! { x: 179.9999, y: -10.0 }, 25));
    }

    #[test]
    fn edge_distance_across_the_antimeridian() {
        let area = SearchArea::new(point!(x: 179.9999, y: 10.0), 50.0).expect("valid area");
        let shape = [
            coord! { x: -179.9999, y: 9.0 },
            coord! { x: -179.9999, y: 11.0 },
        ];
        // The line is about 22 m east of the center.
        let d = area.edge_distance(&shape).expect("a distance");
        assert!((21.0..23.0).contains(&d), "{d}");
    }

    #[test]
    fn edge_distance_of_degenerate_shapes() {
        let center = point!(x: 1.5, y: 42.5);
        let area = SearchArea::new(center, 50.0).expect("valid area");
        let near = Haversine.destination(center, 30.0, 20.0);
        // A single point, and a segment of length zero, are still where they are.
        for shape in [vec![near.into()], vec![near.into(), near.into()]] {
            let d = area.edge_distance(&shape).expect("a distance");
            assert!(d <= 20.0 && d > 19.0, "{d}");
        }
        assert_eq!(area.edge_distance(&[]), None);
    }

    #[test]
    fn search_area_rejects_invalid_parameters() {
        for (lon, lat) in [
            (f64::NAN, 0.0),
            (0.0, f64::NAN),
            (f64::INFINITY, 0.0),
            (0.0, f64::NEG_INFINITY),
            (180.5, 0.0),
            (0.0, -90.5),
        ] {
            let err = SearchArea::new(point!(x: lon, y: lat), 25.0).expect_err("invalid center");
            assert!(
                matches!(err, InvalidSearchError::InvalidCenter { .. }),
                "({lon}, {lat}) gave {err:?}"
            );
        }

        for radius in [f64::NAN, f64::INFINITY, -1.0] {
            let err = SearchArea::new(point!(x: 1.5, y: 42.5), radius).expect_err("invalid radius");
            assert!(
                matches!(err, InvalidSearchError::InvalidRadius(_)),
                "{radius} gave {err:?}"
            );
        }

        // Edge cases which are valid
        for (lon, lat) in [(180.0, 90.0), (-180.0, -90.0), (0.0, 0.0)] {
            SearchArea::new(point!(x: lon, y: lat), 0.0).expect("valid search area");
        }
        for (lon, lat) in [(180.0f32, 90.0f32), (-180.0, -90.0)] {
            SearchArea::new(point!(x: lon, y: lat), 0.0).expect("valid search area");
        }
    }

    #[test]
    fn search_area_lon_range_across_antimeridian() {
        let area = SearchArea::new(point!(x: 179.99, y: 0.0), 5_000.0).expect("valid area");
        assert!(area.west > area.east, "the bbox should wrap");

        let (w, e) = area.lon_range_for_tile(179.75);
        assert_eq!((w, e), (area.west, 180.0));
        let (w, e) = area.lon_range_for_tile(-180.0);
        assert_eq!((w, e), (-180.0, area.east));

        // Both sides of the antimeridian are candidates
        let tiles: Vec<_> = area.candidate_tiles().filter(|t| t.level() == 2).collect();
        let level = &STANDARD_LEVELS[2];
        let n_cols = u64::from(level.tiling_system.n_cols);
        assert!(tiles.iter().any(|t| t.tile_id() % n_cols == 0));
        assert!(tiles.iter().any(|t| t.tile_id() % n_cols == n_cols - 1));
    }

    #[test]
    fn bin_range_clamps() {
        // A box entirely inside a 0.25 degree tile at the origin, with 0.05 degree bins
        assert_eq!(bin_range(0.06, 0.11, 0.0, 0.05), Ok(1..=2));
        // Out of range on both sides
        assert_eq!(bin_range(-10.0, 10.0, 0.0, 0.05), Ok(0..=4));
        // Huge values clamp instead of overflowing
        assert_eq!(bin_range(0.0, 1e300, 0.0, 0.05), Ok(0..=4));
        assert_eq!(
            bin_range(f64::NAN, 0.1, 0.0, 0.05),
            Err(InvalidSearchError::NonFiniteBoundingBox)
        );
    }
}
