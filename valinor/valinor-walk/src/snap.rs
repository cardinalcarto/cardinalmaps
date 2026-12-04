//! Snapping stops onto the street network.
//!
//! A stop lands on an edge with a fraction along it, via Loki's search and reach filter,
//! so that it doesn't land on a disconnected footpath, or in a garage it can't ride out of.
//! The result is bound to the build of the tiles it was snapped on, like
//! [`TileSets`](https://docs.rs/valinor-router) refuses to mix tile builds.
//! Snapping one stop is cheap and needs no global state,
//! as new stops can arrive with a GTFS-RT overlay at any time.

use std::sync::Arc;

use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::{BuildId, GraphTile};
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valhalla_proto::lat_lng::{HasLat, HasLng};
use valhalla_proto::location::{HasMinimumReachability, HasSearchCutoff};
use valhalla_proto::{LatLng, Location, PathEdge};
use valinor_loki::{LokiConfig, parse_location, search};
use valinor_sif::Costing;
use valinor_transit::StopId;

use crate::error::WalkError;

/// How far Loki is allowed to look, in meters, by default.
///
/// Stops sit at the curb: if nothing walkable is within this distance, the snap is wrong.
pub const DEFAULT_MAX_SNAP_DISTANCE_M: u32 = 400;

/// How many nodes a snap must be able to reach, in and out, to count as connected.
///
/// Above a route request's 50 (mainline's default), because a stop is ridden from and to:
/// its edge must lead out to the network as well as in. A pocket the mode can enter but not
/// leave passes a smaller bound when it has enough nodes of its own. By bicycle, SeaTac/Airport
/// station's southbound platform landed in the airport garage, whose 50 to 100 nodes have no
/// exit a bicycle may take, so no ride could end there; an airport road with 100 to 250 did the
/// same to King County Metro's airport stop. Over Washington's 19,866 stops, 250 moves those two
/// snaps and no others, and 1,000 moves none more, in any mode. Stops are snapped offline, apart
/// from a GTFS-RT overlay's new stops, and that takes about four times as long as at 50.
/// A plan correlates its origin and destination by the same bound.
pub const DEFAULT_MIN_REACHABILITY: u32 = 250;

/// Options for snapping stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapConfig {
    /// The farthest a stop may be from its edge, in meters.
    pub max_distance_m: u32,
    /// The reachability, in nodes, a snap must have to count as connected.
    ///
    /// Loki counts reach in 16 bits, as mainline does, so above 65,535 no edge counts as
    /// connected and every stop keeps its closest edge.
    pub min_reachability: u32,
}

impl SnapConfig {
    /// Loki's configuration for locations snapped with this reachability.
    ///
    /// A request's `minimum_reachability` is capped by `service_limits.max_reachability`
    /// (100 by default), which bounds what one HTTP request may ask a server for.
    /// A snap isn't such a request, so the cap is raised to [`Self::min_reachability`].
    #[must_use]
    pub fn loki_config(&self) -> LokiConfig {
        let mut loki = LokiConfig::default();
        loki.service_limits.max_reachability = loki
            .service_limits
            .max_reachability
            .max(self.min_reachability);
        loki
    }
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            max_distance_m: DEFAULT_MAX_SNAP_DISTANCE_M,
            min_reachability: DEFAULT_MIN_REACHABILITY,
        }
    }
}

/// Where on the street network a stop is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapPoint {
    /// The directed edge the stop is on.
    pub edge: GraphId,
    /// The fraction along that edge, in the edge's direction.
    pub percent_along: f32,
    /// The distance from the stop to the edge, in meters.
    pub distance_m: f32,
    /// The point on the edge, as longitude and latitude.
    pub point: (f64, f64),
}

/// How good a snap is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapQuality {
    /// The snap's edge reaches at least the configured number of nodes in both directions.
    Connected,
    /// Loki found only edges that don't reach far enough;
    /// the stop keeps the closest, and may be cut off from the rest of the network.
    Disconnected,
}

/// Why a stop wasn't snapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapFailure {
    /// No edge the costing could use is within the configured distance.
    NothingNearby,
}

/// A stop's snap, or why there isn't one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnappedStop {
    /// The snap, or the reason there is none.
    pub result: Result<SnapPoint, SnapFailure>,
    /// How good the snap is (`Disconnected` if there is no snap).
    pub quality: SnapQuality,
    /// The build ID of the tile the snap's edge is in, or `None` if the stop isn't snapped.
    pub build_id: Option<BuildId>,
}

/// A problem found while snapping a stop, for reporting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SnapReport {
    /// The stop could not be snapped; it can't be reached by a street search.
    Unsnapped(StopId),
    /// The stop was snapped, but to an edge that isn't connected to much.
    Disconnected(StopId, SnapPoint),
}

/// The snap of every stop of a [`Snapshot`](valinor_transit::Snapshot), by [`StopId`].
///
/// Bound to the build of the tiles the stops were snapped on:
/// searches over other tiles are refused, as [`TileSets`](https://docs.rs/valinor-router)
/// refuses to mix builds.
///
/// A clone shares the stops it has with the original, so a GTFS-RT overlay's copy with its new
/// stops [inserted](Self::insert) past them costs only the new stops.
#[derive(Clone, Debug)]
pub struct StopSnaps {
    build_id: BuildId,
    /// The snaps of the stops a clone shares.
    points: Arc<Vec<Option<SnapPoint>>>,
    /// The snaps of stops numbered past `points`, inserted into this copy.
    added: Vec<Option<SnapPoint>>,
    reports: Arc<Vec<SnapReport>>,
    /// The reports of stops inserted into this copy past `points`.
    added_reports: Vec<SnapReport>,
}

impl PartialEq for StopSnaps {
    /// Equal when they have the same build, stops, snaps, and reports, however shared.
    fn eq(&self, other: &Self) -> bool {
        self.build_id == other.build_id
            && self.stop_count() == other.stop_count()
            && self.points().eq(other.points())
            && self.reports().eq(other.reports())
    }
}

impl StopSnaps {
    /// An empty table of snaps for `stop_count` stops, for tiles of the given build.
    pub fn new(build_id: BuildId, stop_count: usize) -> Self {
        Self {
            build_id,
            points: Arc::new(vec![None; stop_count]),
            added: Vec::new(),
            reports: Arc::default(),
            added_reports: Vec::new(),
        }
    }

    /// Every stop's snap, by number.
    fn points(&self) -> impl Iterator<Item = &Option<SnapPoint>> {
        self.points.iter().chain(&self.added)
    }

    /// The build these snaps were made on.
    #[inline]
    pub fn build_id(&self) -> BuildId {
        self.build_id
    }

    /// How many stops this table covers.
    #[inline]
    pub fn stop_count(&self) -> usize {
        self.points.len() + self.added.len()
    }

    /// The snap of a stop, if it has one.
    pub fn point(&self, stop: StopId) -> Option<SnapPoint> {
        let at = index(stop);
        match at.checked_sub(self.points.len()) {
            None => self.points.get(at).copied().flatten(),
            Some(added) => self.added.get(added).copied().flatten(),
        }
    }

    /// The stops that were not snapped, or that landed on a disconnected piece of the network.
    pub fn reports(&self) -> impl Iterator<Item = &SnapReport> {
        self.reports.iter().chain(&self.added_reports)
    }

    /// How many [reports](Self::reports) there are.
    pub fn report_count(&self) -> usize {
        self.reports.len() + self.added_reports.len()
    }

    /// Adds one more stop's snap, keyed by its [`StopId`], growing the table if needed.
    ///
    /// New stops arrive with GTFS-RT overlays; call this for each of them when the overlay
    /// is built.
    ///
    /// # Errors
    ///
    /// Refuses a snap from a different tile build.
    pub fn insert(&mut self, stop: StopId, snapped: SnappedStop) -> Result<(), WalkError> {
        if let Some(found) = snapped.build_id
            && found != self.build_id
        {
            return Err(WalkError::BuildMismatch {
                snaps: self.build_id,
                tiles: found,
            });
        }
        let at = index(stop);
        let point = snapped.result.ok();
        let report = match snapped.result {
            Ok(point) => (snapped.quality == SnapQuality::Disconnected)
                .then_some(SnapReport::Disconnected(stop, point)),
            Err(SnapFailure::NothingNearby) => Some(SnapReport::Unsnapped(stop)),
        };
        match at.checked_sub(self.points.len()) {
            // A stop this copy shares: copied first if another copy shares it too.
            None => {
                Arc::make_mut(&mut self.points)[at] = point;
                Arc::make_mut(&mut self.reports).extend(report);
            }
            Some(added) => {
                if added >= self.added.len() {
                    self.added.resize(added + 1, None);
                }
                self.added[added] = point;
                self.added_reports.extend(report);
            }
        }
        Ok(())
    }

    /// Moves every stop of `part` into this table, `part`'s stop `n` becoming `ids[n]`.
    ///
    /// A build snaps stops in batches of neighbours, then gathers them into one table.
    ///
    /// # Errors
    ///
    /// Refuses a part from another tile build, or `ids` that don't match `part`.
    pub fn absorb(&mut self, part: &Self, ids: &[u32]) -> Result<(), WalkError> {
        if part.build_id != self.build_id {
            return Err(WalkError::BuildMismatch {
                snaps: self.build_id,
                tiles: part.build_id,
            });
        }
        if ids.len() != part.stop_count() || ids.iter().any(|&id| id as usize >= self.stop_count())
        {
            return Err(WalkError::TooLarge);
        }
        for (&id, point) in ids.iter().zip(part.points()) {
            let at = id as usize;
            match at.checked_sub(self.points.len()) {
                None => Arc::make_mut(&mut self.points)[at] = *point,
                Some(added) => self.added[added] = *point,
            }
        }
        for report in part.reports() {
            let remap = |stop: StopId| StopId::new(ids[index(stop)]);
            Arc::make_mut(&mut self.reports).push(match *report {
                SnapReport::Unsnapped(stop) => SnapReport::Unsnapped(remap(stop)),
                SnapReport::Disconnected(stop, point) => {
                    SnapReport::Disconnected(remap(stop), point)
                }
            });
        }
        Ok(())
    }

    /// Whether every stop in the table has a snap.
    pub fn all_snapped(&self) -> bool {
        self.points().all(Option::is_some)
    }
}

#[inline]
fn index(stop: StopId) -> usize {
    stop.into_inner() as usize
}

/// A location for Loki with the reachability and search cutoff `config` asks for.
fn location_for(ll: (f64, f64), config: SnapConfig, loki: &LokiConfig) -> Location {
    let mut location = Location {
        ll: Some(LatLng {
            has_lat: Some(HasLat::Lat(ll.1)),
            has_lng: Some(HasLng::Lng(ll.0)),
        }),
        has_minimum_reachability: Some(HasMinimumReachability::MinimumReachability(
            config.min_reachability,
        )),
        has_search_cutoff: Some(HasSearchCutoff::SearchCutoff(config.max_distance_m)),
        ..Location::default()
    };
    parse_location(&mut location, loki);
    location
}

/// The snap in a location Loki has correlated.
fn snap_of<P: GraphTileProvider>(
    location: &Location,
    config: SnapConfig,
    provider: &P,
) -> Result<SnappedStop, WalkError> {
    let candidates = location
        .correlation
        .as_ref()
        .map_or(&[][..], |c| c.edges.as_slice());
    let is_connected = |e: &PathEdge| {
        u32::try_from(e.outbound_reach.max(0)).unwrap_or(0) >= config.min_reachability
            && u32::try_from(e.inbound_reach.max(0)).unwrap_or(0) >= config.min_reachability
    };
    let chosen = candidates.iter().find(|e| is_connected(e));
    let (edge, quality) = match chosen.or_else(|| candidates.first()) {
        Some(edge) if chosen.is_some() => (edge, SnapQuality::Connected),
        Some(edge) => (edge, SnapQuality::Disconnected),
        None => {
            return Ok(SnappedStop {
                result: Err(SnapFailure::NothingNearby),
                quality: SnapQuality::Disconnected,
                build_id: None,
            });
        }
    };
    let edge_id = GraphId::try_from_id(edge.graph_id).map_err(|_| {
        WalkError::SnappedEdgeMissing(
            GraphId::try_from_id(0).unwrap_or_else(|_| unreachable!("zero is a valid ID")),
        )
    })?;
    let build_id = provider
        .with_tile_containing(edge_id, |tile| tile.header().build_id())
        .map_err(WalkError::from)?;
    let ll = edge.ll.as_ref();
    let lat = match ll.and_then(|l| l.has_lat.as_ref()) {
        Some(HasLat::Lat(v)) => *v,
        None => 0.0,
    };
    let lng = match ll.and_then(|l| l.has_lng.as_ref()) {
        Some(HasLng::Lng(v)) => *v,
        None => 0.0,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "percent and distance as floats"
    )]
    Ok(SnappedStop {
        result: Ok(SnapPoint {
            edge: edge_id,
            percent_along: edge.percent_along as f32,
            distance_m: edge.distance as f32,
            point: (lng, lat),
        }),
        quality,
        build_id: Some(build_id),
    })
}

/// Snaps a single stop, for a GTFS-RT stop arriving with an overlay.
///
/// # Performance
///
/// Runs one Loki search; nothing here depends on other stops.
///
/// # Errors
///
/// Fails if a tile can't be read.
pub fn snap_stop<P: GraphTileProvider, C: Costing>(
    provider: &P,
    costing: &C,
    config: &SnapConfig,
    ll: (f64, f64),
) -> Result<SnappedStop, WalkError> {
    let loki = config.loki_config();
    let mut locations = [location_for(ll, *config, &loki)];
    search(&mut locations, provider, costing)?;
    snap_of(&locations[0], *config, provider)
}

/// Snaps every stop, for building a [`StopSnaps`] table at startup.
///
/// `build_id` is the build of the tiles (for example [`TileSets::build_id`]); a tile
/// from any other build refuses the whole table.
///
/// # Errors
///
/// Fails if a tile can't be read, or a stop lands in a tile of a different build.
pub fn snap_stops<P: GraphTileProvider, C: Costing>(
    provider: &P,
    costing: &C,
    config: &SnapConfig,
    build_id: BuildId,
    stops: &[(f64, f64)],
) -> Result<StopSnaps, WalkError> {
    let loki = config.loki_config();
    let mut locations: Vec<Location> = stops
        .iter()
        .map(|&ll| location_for(ll, *config, &loki))
        .collect();
    search(&mut locations, provider, costing)?;
    let mut table = StopSnaps::new(build_id, stops.len());
    for (i, location) in locations.iter().enumerate() {
        let stop = StopId::new(u32::try_from(i).map_err(|_| WalkError::TooLarge)?);
        table.insert(stop, snap_of(location, *config, provider)?)?;
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use valhalla_proto::location::{HasMinimumInboundReachability, HasMinimumOutboundReachability};

    use super::*;

    /// The reachability Loki will check for a location snapped with `config`.
    fn checked_reachability(config: SnapConfig) -> (u32, u32) {
        let location = location_for((0.0, 0.0), config, &config.loki_config());
        let Some(HasMinimumInboundReachability::MinimumInboundReachability(inbound)) =
            location.has_minimum_inbound_reachability
        else {
            panic!("no inbound reachability");
        };
        let Some(HasMinimumOutboundReachability::MinimumOutboundReachability(outbound)) =
            location.has_minimum_outbound_reachability
        else {
            panic!("no outbound reachability");
        };
        (inbound, outbound)
    }

    #[test]
    fn a_snap_checks_all_the_reach_it_asks_for() {
        // A request's minimum reachability is capped at 100 nodes, which would let a stop
        // land in a pocket of 100 to 250, such as an airport road a bicycle can't leave.
        assert!(DEFAULT_MIN_REACHABILITY > LokiConfig::default().service_limits.max_reachability);
        assert_eq!(
            checked_reachability(SnapConfig::default()),
            (DEFAULT_MIN_REACHABILITY, DEFAULT_MIN_REACHABILITY)
        );
        let config = SnapConfig {
            min_reachability: 5000,
            ..SnapConfig::default()
        };
        assert_eq!(checked_reachability(config), (5000, 5000));
    }

    #[test]
    fn a_small_reachability_keeps_lokis_own_cap() {
        let config = SnapConfig {
            min_reachability: 10,
            ..SnapConfig::default()
        };
        assert_eq!(config.loki_config(), LokiConfig::default());
        assert_eq!(checked_reachability(config), (10, 10));
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    fn snapped(edge: u64) -> SnappedStop {
        SnappedStop {
            result: Ok(SnapPoint {
                edge: GraphId::try_from_id(edge).expect("an ID"),
                percent_along: 0.5,
                distance_m: 1.0,
                point: (1.5, 42.5),
            }),
            quality: SnapQuality::Connected,
            build_id: Some(BuildId::new(7)),
        }
    }

    /// A copy with stops inserted past the ones it has shares those, and costs only the new.
    #[test]
    fn a_copy_with_new_stops_shares_the_old_ones() {
        let mut base = StopSnaps::new(BuildId::new(7), 3);
        base.insert(StopId::new(1), snapped(11)).expect("insert");
        let mut copy = base.clone();
        copy.insert(StopId::new(4), snapped(44)).expect("insert");
        copy.insert(
            StopId::new(5),
            SnappedStop {
                result: Err(SnapFailure::NothingNearby),
                quality: SnapQuality::Disconnected,
                build_id: None,
            },
        )
        .expect("insert");
        assert!(
            Arc::ptr_eq(&base.points, &copy.points),
            "shared, not copied"
        );
        assert_eq!((base.stop_count(), copy.stop_count()), (3, 6));
        assert_eq!(copy.point(StopId::new(1)), base.point(StopId::new(1)));
        assert!(copy.point(StopId::new(3)).is_none());
        assert!(copy.point(StopId::new(4)).is_some());
        assert!(base.point(StopId::new(4)).is_none());
        assert_eq!(
            copy.reports().copied().collect::<Vec<_>>(),
            [SnapReport::Unsnapped(StopId::new(5))]
        );
        assert_eq!(base.report_count(), 0);

        // Changing a shared stop copies first, leaving the original as it was.
        copy.insert(StopId::new(0), snapped(10)).expect("insert");
        assert!(!Arc::ptr_eq(&base.points, &copy.points));
        assert!(base.point(StopId::new(0)).is_none());
        // Equality is of contents, however they're shared.
        let mut same = StopSnaps::new(BuildId::new(7), 6);
        for (stop, edge) in [(0, 10), (1, 11), (4, 44)] {
            same.insert(StopId::new(stop), snapped(edge))
                .expect("insert");
        }
        same.insert(
            StopId::new(5),
            SnappedStop {
                result: Err(SnapFailure::NothingNearby),
                quality: SnapQuality::Disconnected,
                build_id: None,
            },
        )
        .expect("insert");
        assert_eq!(same, copy);
    }
}
