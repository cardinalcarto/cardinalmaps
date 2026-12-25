//! Real streets: planning with `valinor-walk` over Valhalla tiles.
//!
//! [`StreetPlanner`] opens a tile set beside a [`TransitState`] and a [`TransitBuild`]'s walks,
//! keeps a pool of per-thread search
//! workers, and answers requests with real walking and cycling legs:
//! stop tables from [`valinor_walk::StopTables`], transfers from [`valinor_walk::TableTransfers`],
//! and shapes and instructions by converting through [`valinor_walk::paths`] to Thor's
//! [`Paths`](valinor_thor::Paths), [`Thor::build_trip`](valinor_thor::Thor::build_trip), and
//! Ilúvatar's narration.
//!
//! The planner, like [`TransitState`], has no runtime and reads no clock.

use core::fmt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use illuvatar::Odin;
use jiff::Timestamp;
use self_cell::self_cell;
use thiserror::Error;
use tracing::warn;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::BuildId;
use valhalla_proto::costing::Type as CostingType;
use valhalla_proto::lat_lng::{HasLat, HasLng};
use valhalla_proto::location::{HasMinimumReachability, HasSearchCutoff};
use valhalla_proto::options::HasLanguage;
use valhalla_proto::{Api, Costing as CostingProto, LatLng, Location, Options};
use valhalla_response::ErrorCode;
use valinor_gtfs::{LatLon, TimetableSet};
use valinor_loki::{parse_location, search as loki_search};
use valinor_router::OpenError;
use valinor_router::tiles::TileSets;
use valinor_sif::costing_options::parse_costing;
use valinor_sif::json::JsonValue;
use valinor_sif::{AnyCosting, TravelMode as SifMode};
use valinor_thor::{Leg as ThorLeg, Retention, Thor, ThorConfig, Workspace};
use valinor_transit::{Router, Seconds, StopId, StopTable};
use valinor_walk::paths::{access_leg, route_paths};
use valinor_walk::transfer_tile::TransferMode;
use valinor_walk::{
    AccessSide, CYCLING_ACCESS_COST_FACTOR, DEFAULT_TRANSFER_SECONDS, SnapConfig, SnappedStop,
    StopAttachments, StopSnaps, StopTables, TableRequest, TableSeed, TableTransfers, TableWalk,
    TransferTable, WalkError, snap_stop,
};

#[cfg(any(test, feature = "test-support"))]
use valinor_walk::snap_stops;

use crate::build::{
    BindingsSource, BuildLoadError, BuildLoadReport, LoadOptions, StreetKey, TransitBuild,
};
use crate::departures::{DeparturesRequest, departures};
use crate::error::{PlanError, StateError};
use crate::nearby::{
    NearbyRequest, RouteDetailRequest, nearby_pinned, route_detail, validated_nearby,
};
use crate::plan::{
    AccessEgressRequest, AccessEgressSearch, AccessEgressTables, AccessRequest, DirectSearch,
    EgressRequest, PlanStage, TransitRequest, TravelMode, plan_pinned, validated_latest,
};
use crate::plan_from_ride::{RidePlanRequest, plan_from_ride_pinned, validated_ride_plan};
use crate::response::{
    DeparturesResponse, NearbyResponse, PlanResponse, RideResponse, RouteDetailResponse,
    StopDeparturesResponse, VehicleUpdate, WalkManeuver, WalkPath, lower,
};
use crate::ride::{RideRequest, ride};
use crate::state::{
    Departing, ModeSnaps, NewStopTables, StateConfig, StopSnapper, TransitSnapshot, TransitState,
};
use crate::stop_departures::{StopDeparturesRequest, stop_departures};
use crate::window_cache::{SystemClock, WindowCache};

/// The farthest an origin or destination may be from a usable street, in meters.
const LOCATION_SEARCH_CUTOFF_M: u32 = 500;

/// How long a straight-line trip must take, at most, for a direct street search to be worth it.
///
/// Transit beats any walk that would take longer than this, so the search is skipped,
/// sparing a long pedestrian search for a trip across the whole region.
const DIRECT_SEARCH_MAX_SECONDS: f64 = 2.0 * 3600.0;

const WALKING_SPEED_MPS: f64 = 1.4;
const CYCLING_SPEED_MPS: f64 = 5.0;
/// Sif's default for a wheelchair is slower than walking, around 3.6 km/h.
const WHEELCHAIR_SPEED_MPS: f64 = 1.0;

/// Why a street-based query couldn't be served.
#[derive(Debug, Error)]
pub enum StreetError {
    /// A street search or stop snap failed, or tiles and snaps disagree on their build.
    #[error(transparent)]
    Walk(#[from] WalkError),
    /// A costing couldn't be parsed; only a bad constant does this.
    #[error("set up costing: {0}")]
    Costing(String),
    /// Thor or Ilúvatar couldn't turn a leg into a path.
    #[error("build a walking path: {0}")]
    Path(String),
    /// No street near a query's origin or destination.
    #[error("find a street near the {0}")]
    NoStreetNearby(&'static str),
    /// The snapshot has no stop snaps, so the planner can't reach its stops.
    #[error("use a snapshot without stop snaps for this travel mode")]
    NoSnaps,
}

/// The most a server or device will do for one query, as Valhalla's service limits are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceLimits {
    /// The longest access or egress leg a query may ask for, in seconds.
    ///
    /// Table work and the street graph retained after a query grow with the area it covers,
    /// so an unbounded value is an unbounded query.
    pub max_walk_seconds: u32,
    /// The most search storage one idle worker may keep for the next query, in bytes.
    ///
    /// A worker that retains more after a query gives back its searches' storage
    /// (street table labels and edge states, and transit labels),
    /// which the next query allocates again;
    /// if what is left is still more, the worker is dropped.
    pub max_retained_worker_bytes: usize,
    /// How many idle workers are kept. Concurrent queries beyond this make temporary workers,
    /// so the caller bounds them by how many queries it runs at once.
    pub max_idle_workers: usize,
}

impl Default for ServiceLimits {
    fn default() -> Self {
        Self {
            max_walk_seconds: 3600,
            max_retained_worker_bytes: 512 * 1024 * 1024,
            max_idle_workers: 32,
        }
    }
}

/// Choices for a [`StreetPlanner`].
#[derive(Debug, Clone)]
pub struct StreetConfig {
    /// Passed through to the state owner.
    pub state: StateConfig,
    /// How GTFS-RT new stops are snapped, and how a query's origin and destination are correlated.
    ///
    /// A build's stops come snapped by the offline build.
    pub snap: SnapConfig,
    /// The most one query may ask for and keep.
    pub limits: ServiceLimits,
    /// How much of a Thor workspace a worker keeps between queries.
    pub retention: Retention,
    /// The longest transfer between two stops on foot, in seconds.
    ///
    /// Only used when walks are built in memory; a build's manifest states its own bound.
    pub max_walking_transfer_seconds: u32,
    /// The longest transfer between two stops by bicycle, in seconds.
    pub max_cycling_transfer_seconds: u32,
    /// The longest transfer between two stops in a wheelchair, in seconds.
    pub max_wheelchair_transfer_seconds: u32,
    /// A writable directory on local disk for service window files; see
    /// [`TransitState::serve_windows`]. A server needs one: with it, the window is built when
    /// the planner opens, rebuilt in the background before each service day ends, and never
    /// built in a query, and departures outside it are refused.
    ///
    /// Without one (a phone), a window is built on the heap when a query first needs it,
    /// for whatever date it departs on.
    pub window_cache: Option<PathBuf>,
}

impl Default for StreetConfig {
    fn default() -> Self {
        Self {
            state: StateConfig::default(),
            snap: SnapConfig::default(),
            limits: ServiceLimits::default(),
            retention: Retention::default(),
            max_walking_transfer_seconds: DEFAULT_TRANSFER_SECONDS,
            max_cycling_transfer_seconds: DEFAULT_TRANSFER_SECONDS,
            max_wheelchair_transfer_seconds: DEFAULT_TRANSFER_SECONDS,
            window_cache: None,
        }
    }
}

/// The pedestrian, bicycle, or wheelchair costing, as Thor's options and a Sif costing.
fn costing_parts(mode: TravelMode) -> Result<(CostingProto, i32), StreetError> {
    let (costing_type, options, key): (_, &[u8], _) = match mode {
        TravelMode::Walking => (CostingType::Pedestrian, b"{}", "/none"),
        TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => {
            (CostingType::Bicycle, b"{}", "/none")
        }
        TravelMode::Wheelchair => (
            CostingType::Pedestrian,
            br#"{"o":{"type":"wheelchair"}}"#,
            "/o",
        ),
    };
    let doc = JsonValue::parse(options).map_err(|e| StreetError::Costing(format!("{e:?}")))?;
    let mut proto = CostingProto::default();
    parse_costing(&doc, key, &mut proto, &mut Vec::new(), Some(costing_type))
        .map_err(|e| StreetError::Costing(format!("{e:?}")))?;
    Ok((proto, costing_type as i32))
}

fn any_costing(mode: TravelMode) -> Result<AnyCosting, StreetError> {
    let (proto, _) = costing_parts(mode)?;
    AnyCosting::new(&proto).map_err(|e| StreetError::Costing(e.to_string()))
}

/// Trip options for building one mode's walking legs.
fn trip_options(mode: TravelMode, language: &str) -> Result<Options, StreetError> {
    let (proto, costing_type) = costing_parts(mode)?;
    let mut options = Options {
        costing_type,
        has_language: Some(HasLanguage::Language(language.to_owned())),
        ..Options::default()
    };
    options.costings.insert(costing_type, proto);
    Ok(options)
}

fn sif_mode(mode: TravelMode) -> SifMode {
    match mode {
        TravelMode::Walking | TravelMode::Wheelchair => SifMode::Pedestrian,
        TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => SifMode::Bicycle,
    }
}

/// A location at a point, correlated to the streets by Loki.
///
/// Its edges must reach as far as a stop's (see [`SnapConfig::min_reachability`]):
/// a journey leaves its origin and enters its destination as it does a stop, and an edge into a
/// pocket the mode can't leave, such as a garage with no exit for a bicycle, would strand it.
fn correlated(
    tiles: &TileSets,
    costing: &AnyCosting,
    snap: SnapConfig,
    point: LatLon,
) -> Result<Location, StreetError> {
    let loki = snap.loki_config();
    let mut location = Location {
        ll: Some(LatLng {
            has_lat: Some(HasLat::Lat(point.lat)),
            has_lng: Some(HasLng::Lng(point.lon)),
        }),
        has_minimum_reachability: Some(HasMinimumReachability::MinimumReachability(
            snap.min_reachability,
        )),
        has_search_cutoff: Some(HasSearchCutoff::SearchCutoff(LOCATION_SEARCH_CUTOFF_M)),
        ..Location::default()
    };
    parse_location(&mut location, &loki);
    let mut locations = [location];
    loki_search(&mut locations, &tiles, costing)
        .map_err(|e| StreetError::Walk(WalkError::Loki(e)))?;
    let [location] = locations;
    Ok(location)
}

#[expect(clippy::cast_possible_truncation, reason = "a fraction along one edge")]
fn seeds_of(location: &Location) -> Vec<TableSeed> {
    location
        .correlation
        .as_ref()
        .map_or(&[][..], |c| c.edges.as_slice())
        .iter()
        .filter_map(|edge| {
            Some(TableSeed {
                edge: GraphId::try_from_id(edge.graph_id).ok()?,
                percent_along: edge.percent_along as f32,
                initial: 0.0,
            })
        })
        .collect()
}

/// Where Loki put `location` on `edge`, as longitude and latitude: the point on the street a
/// walk from or to it starts or ends at, as a stop's walk does at its snapped point. Thor draws
/// a leg from its locations' points, so the location's own point would add a straight line
/// from the street to it, through whatever is between.
fn point_on(location: &Location, edge: GraphId) -> Option<(f64, f64)> {
    let candidate = location
        .correlation
        .as_ref()?
        .edges
        .iter()
        .find(|candidate| candidate.graph_id == edge.value())?;
    lng_lat(candidate.ll.as_ref()?)
}

/// A Loki point as longitude and latitude, if it has both.
fn lng_lat(ll: &LatLng) -> Option<(f64, f64)> {
    match (ll.has_lat, ll.has_lng) {
        (Some(HasLat::Lat(lat)), Some(HasLng::Lng(lng))) => Some((lng, lat)),
        _ => None,
    }
}

/// A point's key in [`StreetSearch::located`].
fn located_key(point: LatLon) -> (u64, u64) {
    (point.lon.to_bits(), point.lat.to_bits())
}

fn lon_lat(point: LatLon) -> (f64, f64) {
    (point.lon, point.lat)
}

/// Meters between two points, for the direct-search bound.
fn approximate_meters(a: LatLon, b: LatLon) -> f64 {
    const EARTH_RADIUS_METERS: f64 = 6_371_008.8;
    let lat = f64::midpoint(a.lat, b.lat).to_radians();
    let dx = (b.lon - a.lon).to_radians() * lat.cos();
    let dy = (b.lat - a.lat).to_radians();
    (dx * dx + dy * dy).sqrt() * EARTH_RADIUS_METERS
}

/// Binds `table` to the planner's shared `bindings` of the base stops, and to the snapshot's
/// side table of its overlay's new stops, if it has any.
///
/// Neither is built here: the base stops are bound when the planner opens, and new stops when
/// the snapshot is built, so a query binds nothing.
fn bind_stops(
    table: &mut StopTables<&TileSets, AnyCosting>,
    bindings: &Arc<StopAttachments>,
    snaps: &ModeSnaps,
    mode: TravelMode,
) {
    table.bind_shared(Arc::clone(bindings));
    table.bind_new_stops(snaps.new_stop_bindings(mode).cloned());
}

/// Each travel mode's stop bindings (where every base stop meets the street graph),
/// built once per planner and shared by every worker.
#[derive(Clone)]
struct ModeBindings {
    walking: Arc<StopAttachments>,
    cycling: Arc<StopAttachments>,
    wheelchair: Arc<StopAttachments>,
}

impl ModeBindings {
    /// Attaches each mode's base stops to the street tiles.
    ///
    /// # Errors
    ///
    /// If a tile can't be read, or the snaps are of another street build.
    fn build(
        tiles: &TileSets,
        snaps: &dyn Fn(TravelMode) -> Arc<StopSnaps>,
    ) -> Result<Self, StreetError> {
        let attach = |mode| -> Result<Arc<StopAttachments>, StreetError> {
            Ok(Arc::new(StopAttachments::new(
                tiles,
                any_costing(mode)?,
                snaps(mode),
            )?))
        };
        Ok(Self {
            walking: attach(TravelMode::Walking)?,
            cycling: attach(TravelMode::Cycling)?,
            wheelchair: attach(TravelMode::Wheelchair)?,
        })
    }

    /// Each mode's bindings of a build's base stops, from its `prepared/` directory
    /// (see [`BindingsSource::bindings`]), or built in memory without a build.
    ///
    /// # Errors
    ///
    /// If a build opened without writing has none, a tile can't be read, the snaps are of
    /// another street build, or the bindings can't be written or mapped.
    fn open(
        tiles: &TileSets,
        snaps: &dyn Fn(TravelMode) -> Arc<StopSnaps>,
        source: Option<&BindingsSource>,
    ) -> Result<Self, OpenPlannerError> {
        let Some(source) = source else {
            return Ok(Self::build(tiles, snaps)?);
        };
        let mut ids: Vec<u64> = tiles
            .current_tile_ids()
            .map_err(|e| StreetError::Walk(e.into()))?
            .iter()
            .map(GraphId::value)
            .collect();
        let street = StreetKey::new(u32::from(tiles.build_id().value()), &mut ids);
        let attach = |mode| -> Result<Arc<StopAttachments>, OpenPlannerError> {
            let snaps = snaps(mode);
            let bindings = source.bindings(
                transfer_mode(mode),
                street,
                Arc::clone(&snaps),
                || -> Result<StopAttachments, OpenPlannerError> {
                    let costing = any_costing(mode)?;
                    Ok(StopAttachments::new(tiles, costing, snaps).map_err(StreetError::Walk)?)
                },
            )?;
            Ok(Arc::new(bindings))
        };
        Ok(Self {
            walking: attach(TravelMode::Walking)?,
            cycling: attach(TravelMode::Cycling)?,
            wheelchair: attach(TravelMode::Wheelchair)?,
        })
    }

    fn for_mode(&self, mode: TravelMode) -> &Arc<StopAttachments> {
        match mode {
            TravelMode::Walking => &self.walking,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => &self.cycling,
            TravelMode::Wheelchair => &self.wheelchair,
        }
    }
}

/// The transfer tiles' name for a travel mode.
fn transfer_mode(mode: TravelMode) -> TransferMode {
    match mode {
        TravelMode::Walking => TransferMode::Walking,
        TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => TransferMode::Cycling,
        TravelMode::Wheelchair => TransferMode::Wheelchair,
    }
}

/// The shared bindings, and the tile sets' [`TileSets::generation`] they were made at.
struct SharedBindings {
    generation: u64,
    modes: ModeBindings,
}

/// The planner's bindings of the base stops, held by its worker pool and its snapper.
struct Bindings(RwLock<SharedBindings>);

impl Bindings {
    /// The bindings, made again first if tiles have arrived since they were made
    /// (a stop whose tile was missing wasn't attached).
    ///
    /// Only a planner over tile directories sees tiles arrive; over tarballs, this never binds.
    ///
    /// # Errors
    ///
    /// If binding again fails.
    fn current(&self, tiles: &TileSets) -> Result<ModeBindings, StreetError> {
        let generation = tiles.generation();
        {
            let shared = self.0.read().unwrap_or_else(PoisonError::into_inner);
            if shared.generation == generation {
                return Ok(shared.modes.clone());
            }
        }
        let mut shared = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if shared.generation != generation {
            let modes = shared.modes.clone();
            shared.modes =
                ModeBindings::build(tiles, &|mode| Arc::clone(modes.for_mode(mode).snaps()))?;
            shared.generation = generation;
        }
        Ok(shared.modes.clone())
    }
}

/// One travel mode's search storage in one worker.
struct ModeWorker<'a> {
    router: Router<TableTransfers>,
    /// Separate, because a table only reconstructs legs from its most recent search.
    access: StopTables<&'a TileSets, AnyCosting>,
    egress: StopTables<&'a TileSets, AnyCosting>,
    /// Routes the transfers of a result.
    transfer: StopTables<&'a TileSets, AnyCosting>,
    /// Access and egress tables that queries have given back
    /// ([`AccessEgressSearch::recycle_table`]), for the next query to fill.
    spare_tables: Vec<StopTable>,
    costing: AnyCosting,
}

/// How many given-back tables a mode's searches keep: one for access, one for egress.
const SPARE_TABLES: usize = 2;

impl<'a> ModeWorker<'a> {
    fn new(tiles: &'a TileSets, mode: TravelMode) -> Result<Self, StreetError> {
        let mut access = StopTables::new(tiles, any_costing(mode)?);
        let mut egress = StopTables::new(tiles, any_costing(mode)?);
        // Access and egress run on every plan; transfers and their draws keep the table's factor.
        if matches!(
            mode,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy
        ) {
            access.set_cost_factor_override(Some(CYCLING_ACCESS_COST_FACTOR));
            egress.set_cost_factor_override(Some(CYCLING_ACCESS_COST_FACTOR));
        }
        Ok(Self {
            router: Router::new(TableTransfers::empty()),
            access,
            egress,
            transfer: StopTables::new(tiles, any_costing(mode)?),
            spare_tables: Vec::new(),
            costing: any_costing(mode)?,
        })
    }
}

impl ModeWorker<'_> {
    /// What this mode's searches keep for the next query, in bytes: never the stop bindings,
    /// which the planner (base stops) and snapshots (new stops) share among workers.
    fn retained_bytes(&self) -> usize {
        [&self.access, &self.egress, &self.transfer]
            .iter()
            .map(|table| table.bytes_without_attachments())
            .chain(self.spare_tables.iter().map(StopTable::resident_bytes))
            .fold(
                self.router
                    .transfers()
                    .working_memory_bytes()
                    .saturating_add(self.router.label_bytes()),
                usize::saturating_add,
            )
    }

    /// Gives back what this mode's searches keep from their last query,
    /// keeping the bound stops and the graph's numbering.
    fn release_search(&mut self) {
        self.router.release_labels();
        self.access.release_search();
        self.egress.release_search();
        self.transfer.release_search();
        self.spare_tables.iter_mut().for_each(StopTable::release);
    }

    /// Forgets the tiles this mode's searches have read, and those they found missing,
    /// and the stops they attached (a stop whose tile was missing wasn't attached).
    fn forget_tiles(&mut self) {
        for table in [&mut self.access, &mut self.egress, &mut self.transfer] {
            table.forget_tiles();
            table.unbind();
        }
    }
}

/// One thread's search storage: per-mode searches and a Thor workspace.
struct Worker<'a> {
    walking: ModeWorker<'a>,
    cycling: ModeWorker<'a>,
    wheelchair: ModeWorker<'a>,
    thor: Thor<&'a TileSets>,
    workspace: Workspace,
    /// The tile sets' [`TileSets::generation`] when the searches last forgot their tiles:
    /// a search remembers tiles it found missing, which may have arrived since.
    tiles_generation: u64,
}

impl<'a> Worker<'a> {
    fn new(tiles: &'a TileSets, retention: Retention) -> Result<Self, StreetError> {
        Ok(Self {
            tiles_generation: tiles.generation(),
            walking: ModeWorker::new(tiles, TravelMode::Walking)?,
            cycling: ModeWorker::new(tiles, TravelMode::Cycling)?,
            wheelchair: ModeWorker::new(tiles, TravelMode::Wheelchair)?,
            thor: Thor::new(ThorConfig::default(), tiles),
            workspace: Workspace::new(retention),
        })
    }

    /// What this worker's searches keep for the next query, in bytes, besides stop bindings.
    fn retained_bytes(&self) -> usize {
        [&self.walking, &self.cycling, &self.wheelchair]
            .into_iter()
            .map(ModeWorker::retained_bytes)
            .fold(self.workspace.retained_bytes(), usize::saturating_add)
    }

    /// Gives back what every mode's searches keep from their last query.
    fn release_search(&mut self) {
        self.walking.release_search();
        self.cycling.release_search();
        self.wheelchair.release_search();
    }

    /// Makes the searches see tiles that arrived since they last looked
    /// (they remember missing tiles), if the tile sets were refreshed since.
    fn catch_up_with(&mut self, tiles: &TileSets) {
        let generation = tiles.generation();
        if generation != self.tiles_generation {
            self.walking.forget_tiles();
            self.cycling.forget_tiles();
            self.wheelchair.forget_tiles();
            self.tiles_generation = generation;
        }
    }
}

/// The per-query [`AccessEgressSearch`] over a worker's storage.
struct StreetSearch<'w, 'a> {
    tiles: &'a TileSets,
    mode: TravelMode,
    mode_worker_access: &'w mut StopTables<&'a TileSets, AnyCosting>,
    mode_worker_egress: &'w mut StopTables<&'a TileSets, AnyCosting>,
    mode_worker_transfer: &'w mut StopTables<&'a TileSets, AnyCosting>,
    /// The mode worker's given-back tables.
    spare_tables: &'w mut Vec<StopTable>,
    /// The planner's bindings of the base stops for this mode.
    bindings: Arc<StopAttachments>,
    costing: &'w AnyCosting,
    thor: &'w Thor<&'a TileSets>,
    workspace: &'w mut Workspace,
    odin: &'w Odin,
    options: Options,
    now: Timestamp,
    interrupt: &'w dyn Fn() -> bool,
    probe: &'w dyn Fn(PlanStage),
    max_walk_seconds: u32,
    /// How the origin and destination are correlated, as stops are snapped.
    snap: SnapConfig,
    /// Transfers drawn so far: journeys of a window share them, and a draw is a street search.
    /// Keyed by everything a draw depends on within one query.
    transfer_paths: HashMap<(AccessSide, StopId, StopId), Option<WalkPath>>,
    /// The query's origin and destination as Loki correlated them, by their points' bits:
    /// the tables search from them, and the access and egress walks are drawn to them.
    located: HashMap<(u64, u64), Arc<Location>>,
}

impl StreetSearch<'_, '_> {
    /// A table to fill: one a query gave back, or a new one.
    fn spare_table(&mut self) -> StopTable {
        self.spare_tables.pop().unwrap_or_else(|| StopTable::new(0))
    }

    /// [`correlated`], once a query for each point.
    fn correlate(&mut self, point: LatLon) -> Result<Arc<Location>, StreetError> {
        if let Some(location) = self.located.get(&located_key(point)) {
            return Ok(Arc::clone(location));
        }
        let location = Arc::new(correlated(self.tiles, self.costing, self.snap, point)?);
        self.located
            .insert(located_key(point), Arc::clone(&location));
        Ok(location)
    }

    /// Where the access or egress walk drawn from or to `point` meets the street: where
    /// [`correlate`](Self::correlate) put it on `edge`, the walk's seed edge.
    ///
    /// The tables correlated `point` and seeded their searches with its candidates, so a walk
    /// they found has one of them as its seed edge, and this needs no search of its own.
    /// Should that fail, the walk is drawn from `point` itself, and the log says so.
    fn street_point(&self, point: LatLon, edge: Option<GraphId>) -> (f64, f64) {
        let located = self.located.get(&located_key(point));
        let on_street = edge
            .zip(located)
            .and_then(|(edge, location)| point_on(location, edge));
        on_street.unwrap_or_else(|| {
            warn!(
                ?edge,
                correlated = located.is_some(),
                "a walk's seed edge isn't among its place's correlated candidates: \
                 drawing it from the place itself"
            );
            lon_lat(point)
        })
    }

    /// A snapped stop's point on the street network.
    fn stop_point(snaps: &StopSnaps, stop: StopId) -> Option<(f64, f64)> {
        snaps.point(stop).map(|snap| snap.point)
    }

    fn snaps<'s>(&self, snapshot: &'s TransitSnapshot) -> Result<&'s StopSnaps, StreetError> {
        snapshot
            .snaps()
            .map(|snaps| snaps.for_mode(self.mode).as_ref())
            .ok_or(StreetError::NoSnaps)
    }

    /// Thor builds the leg's shape and Ilúvatar narrates it.
    fn build_path(&mut self, leg: ThorLeg) -> Result<WalkPath, StreetError> {
        (self.probe)(PlanStage::ThorTrip);
        let mut api = Api {
            options: Some(self.options.clone()),
            ..Api::default()
        };
        self.thor
            .build_trip_interruptible(&mut api, &route_paths(vec![leg]), self.now, self.interrupt)
            .map_err(|e| StreetError::Path(e.to_string()))?;
        (self.probe)(PlanStage::Narrate);
        self.odin
            .narrate(&mut api)
            .map_err(|e| StreetError::Path(e.to_string()))?;
        let directions = api
            .directions
            .ok_or_else(|| StreetError::Path("narration produced no directions".to_owned()))?;
        (self.probe)(PlanStage::ConvertWalkPath);
        let route = directions.routes.into_iter().next();
        let leg = route
            .and_then(|route| route.legs.into_iter().next())
            .ok_or_else(|| StreetError::Path("narration produced no legs".to_owned()))?;
        Ok(walk_path(leg))
    }

    /// Routes a transfer again by the search that found it, and builds its path.
    fn draw_transfer(
        &mut self,
        request: &AccessEgressRequest<'_>,
        walk: &TableWalk,
        from: StopId,
        to: StopId,
    ) -> Result<Option<WalkPath>, StreetError> {
        (self.probe)(PlanStage::DrawTransfer);
        let snaps = self.snaps(request.snapshot)?;
        let (Some(start), Some(end)) = (Self::stop_point(snaps, from), Self::stop_point(snaps, to))
        else {
            return Ok(None);
        };
        // The search that found this walk, so the drawn route matches its seconds: a walk from a
        // base stop to a GTFS-RT new stop was found by a backward search from the new stop.
        // It runs at the table's own limit, which sets the search's cost bound.
        bind_stops(
            self.mode_worker_transfer,
            &self.bindings,
            request.snapshot.snaps().ok_or(StreetError::NoSnaps)?,
            request.mode,
        );
        let (seed_stop, target_stop) = match walk.search {
            AccessSide::Access => (walk.from, walk.to),
            AccessSide::Egress => (walk.to, walk.from),
        };
        let max_seconds = request
            .snapshot
            .snaps()
            .ok_or(StreetError::NoSnaps)?
            .transfers_for_mode(request.mode)
            .max_seconds();
        let seeds = self.mode_worker_transfer.stop_seeds(seed_stop)?;
        if !self.mode_worker_transfer.search_to_stop(
            &TableRequest {
                side: walk.search,
                seeds: &seeds,
                max_seconds,
                interrupt: self.interrupt,
            },
            target_stop,
        )? {
            return Ok(None);
        }
        let Some(leg) = self.mode_worker_transfer.leg(target_stop) else {
            return Ok(None);
        };
        let Some(thor_leg) = access_leg(&leg, sif_mode(self.mode), 0, 1, start, end) else {
            return Ok(None);
        };
        self.build_path(thor_leg).map(Some)
    }

    /// How a direct search for the whole trip fares, when it is worth running.
    fn direct(
        &mut self,
        origin: &Location,
        destination: &Location,
        from: LatLon,
        to: LatLon,
    ) -> DirectSearch {
        let speed = match self.mode {
            TravelMode::Walking => WALKING_SPEED_MPS,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => CYCLING_SPEED_MPS,
            TravelMode::Wheelchair => WHEELCHAIR_SPEED_MPS,
        };
        if approximate_meters(from, to) / speed > DIRECT_SEARCH_MAX_SECONDS {
            return DirectSearch::NotSearched;
        }
        let mut options = self.options.clone();
        options.locations = vec![origin.clone(), destination.clone()];
        let mut api = Api {
            options: Some(options),
            ..Api::default()
        };
        let paths =
            match self
                .thor
                .route_interruptible(self.workspace, &mut api, self.now, self.interrupt)
            {
                Ok(paths) => paths,
                Err(error) if error.code() == ErrorCode::NoPathFound => {
                    return DirectSearch::NoRoute;
                }
                Err(error) => return DirectSearch::Failed(error.to_string()),
            };
        let Some(edge) = paths
            .routes
            .first()
            .and_then(|route| route.legs.first())
            .and_then(|leg| leg.edges.last())
        else {
            return DirectSearch::NoRoute;
        };
        #[expect(clippy::cast_possible_truncation, reason = "a search's seconds")]
        #[expect(clippy::cast_sign_loss, reason = "elapsed seconds are positive")]
        let seconds = edge.elapsed_cost.secs.ceil() as u32;
        Seconds::try_new(seconds).map_or(DirectSearch::NotSearched, DirectSearch::Found)
    }
}

/// A route's first leg of directions, as this crate's walk path.
fn walk_path(leg: valhalla_proto::DirectionsLeg) -> WalkPath {
    let summary = leg.summary.unwrap_or_default();
    let maneuvers = leg
        .maneuver
        .into_iter()
        .map(|maneuver| WalkManeuver {
            kind: maneuver_name(&maneuver),
            instruction: maneuver.text_instruction,
            verbal_pre_transition_instruction: non_empty(
                maneuver.verbal_pre_transition_instruction,
            ),
            verbal_post_transition_instruction: non_empty(
                maneuver.verbal_post_transition_instruction,
            ),
            street_names: maneuver
                .street_name
                .into_iter()
                .map(|name| name.value)
                .collect(),
            distance_meters: rounded(f64::from(maneuver.length) * 1000.0),
            duration_seconds: rounded(maneuver.time),
            begin_shape_index: maneuver.begin_shape_index,
            end_shape_index: maneuver.end_shape_index,
        })
        .collect();
    WalkPath {
        distance_meters: rounded(f64::from(summary.length) * 1000.0),
        duration_seconds: rounded(summary.time),
        shape: leg.shape,
        maneuvers,
    }
}

/// A tenth of a meter or second: anything finer is float noise, and churns snapshots.
fn rounded(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn maneuver_name(maneuver: &valhalla_proto::directions_leg::Maneuver) -> String {
    let name = maneuver.r#type().as_str_name();
    let trimmed = name.strip_prefix('k').unwrap_or(name);
    // `kSlightRight` to `slight_right`.
    let mut out = String::with_capacity(trimmed.len() + 4);
    for (i, c) in trimmed.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    lower(&out)
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

impl AccessEgressSearch for StreetSearch<'_, '_> {
    type Error = StreetError;
    type Walk = TableWalk;

    fn enter_stage(&self, stage: PlanStage) {
        (self.probe)(stage);
    }

    fn transfer_seconds(&self, walk: &TableWalk) -> Option<u32> {
        Some(walk.seconds)
    }

    fn recycle_table(&mut self, table: StopTable) {
        if self.spare_tables.len() < SPARE_TABLES {
            self.spare_tables.push(table);
        }
    }

    fn tables(
        &mut self,
        request: &AccessEgressRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<AccessEgressTables, StreetError> {
        let snaps = request.snapshot.snaps().ok_or(StreetError::NoSnaps)?;
        let stop_count = request.snapshot.snapshot().stop_count();
        bind_stops(self.mode_worker_access, &self.bindings, snaps, request.mode);
        bind_stops(self.mode_worker_egress, &self.bindings, snaps, request.mode);

        (self.probe)(PlanStage::Locate);
        let origin = self.correlate(request.origin)?;
        let destination = self.correlate(request.destination)?;
        let origin_seeds = seeds_of(&origin);
        let destination_seeds = seeds_of(&destination);
        if origin_seeds.is_empty() {
            return Err(StreetError::NoStreetNearby("origin"));
        }
        if destination_seeds.is_empty() {
            return Err(StreetError::NoStreetNearby("destination"));
        }

        (self.probe)(PlanStage::AccessTable);
        let mut access = self.spare_table();
        let access_done = self.mode_worker_access.compute_into(
            &mut access,
            stop_count,
            &TableRequest {
                side: AccessSide::Access,
                seeds: &origin_seeds,
                max_seconds: self.max_walk_seconds,
                interrupt,
            },
        );
        let access_done = match access_done {
            Ok(done) => done,
            Err(error) => {
                // A failed search leaves its table empty, ready for another query.
                self.recycle_table(access);
                return Err(error.into());
            }
        };
        (self.probe)(PlanStage::EgressTable);
        let mut egress = self.spare_table();
        let egress_done = self.mode_worker_egress.compute_into(
            &mut egress,
            stop_count,
            &TableRequest {
                side: AccessSide::Egress,
                seeds: &destination_seeds,
                max_seconds: self.max_walk_seconds,
                interrupt,
            },
        );
        let egress_done = match egress_done {
            Ok(done) => done,
            Err(error) => {
                self.recycle_table(access);
                self.recycle_table(egress);
                return Err(error.into());
            }
        };
        if !(access_done && egress_done) {
            // Interrupted: empty tables, and the profile reports the interrupt.
            access.reset(stop_count);
            egress.reset(stop_count);
        }
        (self.probe)(PlanStage::DirectRoute);
        let direct = self.direct(&origin, &destination, request.origin, request.destination);
        Ok(AccessEgressTables {
            access,
            egress,
            direct,
        })
    }

    fn access_table(
        &mut self,
        request: &AccessRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<StopTable, StreetError> {
        let snaps = request.snapshot.snaps().ok_or(StreetError::NoSnaps)?;
        let stop_count = request.snapshot.snapshot().stop_count();
        bind_stops(self.mode_worker_access, &self.bindings, snaps, request.mode);

        (self.probe)(PlanStage::Locate);
        let origin = self.correlate(request.origin)?;
        let seeds = seeds_of(&origin);
        if seeds.is_empty() {
            return Err(StreetError::NoStreetNearby("location"));
        }
        (self.probe)(PlanStage::AccessTable);
        let mut access = self.spare_table();
        // Interrupted, this leaves the table empty, and the caller reports the interrupt.
        let done = self.mode_worker_access.compute_into(
            &mut access,
            stop_count,
            &TableRequest {
                side: AccessSide::Access,
                seeds: &seeds,
                max_seconds: self.max_walk_seconds,
                interrupt,
            },
        );
        if let Err(error) = done {
            self.recycle_table(access);
            return Err(error.into());
        }
        Ok(access)
    }

    fn egress_table(
        &mut self,
        request: &EgressRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<StopTable, StreetError> {
        let snaps = request.snapshot.snaps().ok_or(StreetError::NoSnaps)?;
        let stop_count = request.snapshot.snapshot().stop_count();
        bind_stops(self.mode_worker_egress, &self.bindings, snaps, request.mode);

        (self.probe)(PlanStage::Locate);
        let destination = self.correlate(request.destination)?;
        let seeds = seeds_of(&destination);
        if seeds.is_empty() {
            return Err(StreetError::NoStreetNearby("destination"));
        }
        (self.probe)(PlanStage::EgressTable);
        let mut egress = self.spare_table();
        // Interrupted, this leaves the table empty, and the caller reports the interrupt.
        let done = self.mode_worker_egress.compute_into(
            &mut egress,
            stop_count,
            &TableRequest {
                side: AccessSide::Egress,
                seeds: &seeds,
                max_seconds: self.max_walk_seconds,
                interrupt,
            },
        );
        if let Err(error) = done {
            self.recycle_table(egress);
            return Err(error.into());
        }
        Ok(egress)
    }

    fn access_path(
        &mut self,
        request: &AccessEgressRequest<'_>,
        stop: StopId,
    ) -> Result<Option<WalkPath>, StreetError> {
        (self.probe)(PlanStage::DrawAccessEgress);
        let snaps = self.snaps(request.snapshot)?;
        let Some(end) = Self::stop_point(snaps, stop) else {
            return Ok(None);
        };
        let Some(leg) = self.mode_worker_access.leg(stop) else {
            return Ok(None);
        };
        let start = self.street_point(request.origin, leg.edges.first().map(|e| e.edge));
        let Some(thor_leg) = access_leg(&leg, sif_mode(self.mode), 0, 1, start, end) else {
            return Ok(None);
        };
        self.build_path(thor_leg).map(Some)
    }

    fn egress_path(
        &mut self,
        request: &AccessEgressRequest<'_>,
        stop: StopId,
    ) -> Result<Option<WalkPath>, StreetError> {
        (self.probe)(PlanStage::DrawAccessEgress);
        let snaps = self.snaps(request.snapshot)?;
        let Some(start) = Self::stop_point(snaps, stop) else {
            return Ok(None);
        };
        let Some(leg) = self.mode_worker_egress.leg(stop) else {
            return Ok(None);
        };
        let end = self.street_point(request.destination, leg.edges.last().map(|e| e.edge));
        let Some(thor_leg) = access_leg(&leg, sif_mode(self.mode), 0, 1, start, end) else {
            return Ok(None);
        };
        self.build_path(thor_leg).map(Some)
    }

    fn transfer_path(
        &mut self,
        request: &AccessEgressRequest<'_>,
        walk: &TableWalk,
        from: StopId,
        to: StopId,
    ) -> Result<Option<WalkPath>, StreetError> {
        let key = (walk.search, from, to);
        if let Some(path) = self.transfer_paths.get(&key) {
            return Ok(path.clone());
        }
        let path = self.draw_transfer(request, walk, from, to)?;
        self.transfer_paths.insert(key, path.clone());
        Ok(path)
    }
}

/// The search workers borrow the tile sets.
struct WorkerPool<'a> {
    tiles: &'a TileSets,
    idle: Mutex<Vec<Worker<'a>>>,
    /// Every worker's bindings of the base stops.
    bindings: Arc<Bindings>,
    odin: Odin,
    limits: ServiceLimits,
    retention: Retention,
    snap: SnapConfig,
}

impl<'a> WorkerPool<'a> {
    fn take(&self) -> Result<Worker<'a>, StreetError> {
        let idle = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        match idle {
            Some(mut worker) => {
                worker.catch_up_with(self.tiles);
                Ok(worker)
            }
            None => Worker::new(self.tiles, self.retention),
        }
    }

    /// The shared bindings of the base stops; see [`Bindings::current`].
    ///
    /// # Errors
    ///
    /// If binding again fails.
    fn bindings(&self) -> Result<ModeBindings, StreetError> {
        self.bindings.current(self.tiles)
    }

    /// Keeps a worker for the next query, unless it holds too much or enough are idle.
    fn put(&self, mut worker: Worker<'a>) {
        // Thor's searches keep their storage until their next start; give it back now.
        worker.workspace.trim();
        if worker.retained_bytes() > self.limits.max_retained_worker_bytes {
            // The searches' storage is what grows from query to query (and from mode to mode);
            // the next query allocates what it needs again.
            worker.release_search();
            if worker.retained_bytes() > self.limits.max_retained_worker_bytes {
                // What is left (bound stops, the graph's numbering, Thor's retention)
                // is still too much: let the worker go.
                return;
            }
        }
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < self.limits.max_idle_workers {
            idle.push(worker);
        }
    }
}

self_cell!(
    struct Cell {
        owner: Arc<TileSets>,
        #[not_covariant]
        dependent: WorkerPool,
    }
);

/// A snapper over an owned tile set, for the state owner.
struct TileSnapper {
    tiles: Arc<TileSets>,
    config: SnapConfig,
    transfers: BaseTransfers,
    snaps: BaseSnaps,
    /// The base stops' bindings, which an overlay's new stops' walks are searched over.
    bindings: Arc<Bindings>,
}

/// Each mode's snaps of the static stops.
struct BaseSnaps {
    walking: Arc<StopSnaps>,
    cycling: Arc<StopSnaps>,
    wheelchair: Arc<StopSnaps>,
}

impl BaseSnaps {
    fn for_mode(&self, mode: TravelMode) -> Arc<StopSnaps> {
        Arc::clone(match mode {
            TravelMode::Walking => &self.walking,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => &self.cycling,
            TravelMode::Wheelchair => &self.wheelchair,
        })
    }
}

/// Where a planner's walks between stops come from.
enum BaseTransfers {
    /// Assembled from a build's transfer tiles, which is the only path in production.
    Loaded {
        walking: Arc<TransferTable>,
        cycling: Arc<TransferTable>,
        wheelchair: Arc<TransferTable>,
    },
    /// Built in memory from the street network, for tests.
    #[cfg(any(test, feature = "test-support"))]
    Build {
        walking_seconds: u32,
        cycling_seconds: u32,
        wheelchair_seconds: u32,
    },
}

impl fmt::Debug for TileSnapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TileSnapper").finish_non_exhaustive()
    }
}

impl StopSnapper for TileSnapper {
    /// The snaps made before the state, which the base stops' bindings were made from.
    fn snap_all(
        &self,
        mode: TravelMode,
        stops: &[(f64, f64)],
    ) -> Result<Arc<StopSnaps>, WalkError> {
        let _ = stops;
        Ok(self.snaps.for_mode(mode))
    }

    fn snap_one(&self, mode: TravelMode, ll: (f64, f64)) -> Result<SnappedStop, WalkError> {
        let tiles: &TileSets = &self.tiles;
        let costing = any_costing(mode).map_err(snap_setup_error)?;
        snap_stop(&tiles, &costing, &self.config, ll)
    }

    fn base_transfers(
        &self,
        mode: TravelMode,
        snaps: &Arc<StopSnaps>,
    ) -> Result<Arc<TransferTable>, WalkError> {
        // Only the in-memory build needs the snaps.
        let _ = snaps;
        match &self.transfers {
            BaseTransfers::Loaded {
                walking,
                cycling,
                wheelchair,
                ..
            } => Ok(Arc::clone(match mode {
                TravelMode::Walking => walking,
                TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => cycling,
                TravelMode::Wheelchair => wheelchair,
            })),
            #[cfg(any(test, feature = "test-support"))]
            BaseTransfers::Build {
                walking_seconds,
                cycling_seconds,
                wheelchair_seconds,
            } => {
                let tiles: &TileSets = &self.tiles;
                let costing = any_costing(mode).map_err(snap_setup_error)?;
                let threads =
                    std::thread::available_parallelism().unwrap_or(core::num::NonZeroUsize::MIN);
                let seconds = match mode {
                    TravelMode::Walking => *walking_seconds,
                    TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => {
                        *cycling_seconds
                    }
                    TravelMode::Wheelchair => *wheelchair_seconds,
                };
                TransferTable::build(&tiles, &costing, snaps, seconds, threads, &|| false)?
                    .map(Arc::new)
                    .ok_or(WalkError::NoCandidates)
            }
        }
    }

    fn add_new_stops(
        &self,
        mode: TravelMode,
        base: &TransferTable,
        snaps: &Arc<StopSnaps>,
        new_stops: &[StopId],
    ) -> Result<NewStopTables, WalkError> {
        let tiles: &TileSets = &self.tiles;
        let costing = any_costing(mode).map_err(snap_setup_error)?;
        let base_bindings = Arc::clone(
            self.bindings
                .current(tiles)
                .map_err(|error| match error {
                    StreetError::Walk(error) => error,
                    _ => WalkError::NoCandidates,
                })?
                .for_mode(mode),
        );
        // The new stops are numbered past every base stop the bindings cover.
        let first = base_bindings.snaps().stop_count();
        let bindings = Arc::new(StopAttachments::for_new_stops(
            tiles,
            costing.clone(),
            Arc::clone(snaps),
            first,
        )?);
        let transfers = base
            .with_new_stops_bound(
                &tiles,
                &costing,
                &base_bindings,
                &bindings,
                new_stops,
                &|| false,
            )?
            .ok_or(WalkError::NoCandidates)?;
        Ok(NewStopTables {
            bindings,
            transfers,
        })
    }
}

/// Costing setup only fails on a bad constant, which a snap can report as nothing nearby.
fn snap_setup_error(_: StreetError) -> WalkError {
    WalkError::NoCandidates
}

/// Plans over a compiled timetable, real-time overlays, and real streets.
///
/// One planner serves every thread; each [`Self::plan`] takes a search worker from a pool.
/// The pool keeps [`ServiceLimits::max_idle_workers`], and a query with none idle makes one,
/// so the number of workers alive is the number of queries the caller runs at once.
pub struct StreetPlanner {
    cell: Cell,
    state: Arc<TransitState>,
    limits: ServiceLimits,
    /// Whether the transit build has wheelchair tables; a build may be made without them.
    has_wheelchair: bool,
}

impl fmt::Debug for StreetPlanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreetPlanner")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// A mode the build has no tables for is a bad request, not a search that finds nothing.
pub(crate) fn require_mode_built<T, A>(
    mode: TravelMode,
    has_wheelchair: bool,
) -> Result<(), PlanError<T, A>>
where
    T: core::error::Error + 'static,
    A: core::error::Error + 'static,
{
    if mode == TravelMode::Wheelchair && !has_wheelchair {
        return Err(PlanError::InvalidRequest(
            "wheelchair routing, which this build has no tables for",
        ));
    }
    Ok(())
}

/// Why a [`StreetPlanner`] couldn't open.
#[derive(Debug, Error)]
pub enum OpenPlannerError {
    /// The tile sets couldn't be opened.
    #[error(transparent)]
    Tiles(#[from] OpenError),
    /// The timetable or stop snaps couldn't be set up.
    #[error(transparent)]
    State(#[from] StateError),
    /// The build can't be loaded or isn't consistent.
    #[error(transparent)]
    Build(#[from] BuildLoadError),
    /// The thread that builds service windows couldn't be started.
    #[error("start the thread that builds transit windows: {0}")]
    WindowThread(std::io::Error),
    /// A window cache was given for a timetable built in memory. Window files are named by
    /// their build's manifest ID, which such a timetable doesn't have, so another one could
    /// reuse its windows.
    #[error(
        "transit windows are cached only for a loaded build with a manifest; \
         a timetable built in memory can't use a window cache directory"
    )]
    WindowCacheNeedsManifest,
    /// The stops couldn't be bound to the street tiles.
    #[error("bind stops to the street tiles: {0}")]
    Street(#[from] StreetError),
}

/// What [`StreetPlanner::prepare`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareReport {
    /// What the transfer tables were prepared from.
    pub build: BuildLoadReport,
    /// Stops bound to the street tiles, per mode (walking, cycling, wheelchair).
    pub attached_stops: [usize; 3],
}

/// The error of [`StreetPlanner::plan`].
pub type StreetPlanError = PlanError<WalkError, StreetError>;

impl StreetPlanner {
    /// Opens a loaded transit build over tile sets.
    ///
    /// # Performance
    ///
    /// Stop snaps and tables of walks come from the build, so this only materializes state.
    ///
    /// # Errors
    ///
    /// If the tiles can't be opened, are of a different street build from the manifest,
    /// or the timetables can't be set up.
    pub fn from_build<P: AsRef<Path>>(
        build: TransitBuild,
        tile_sets: &[P],
        config: StreetConfig,
    ) -> Result<Self, OpenPlannerError> {
        Self::from_build_for(build, tile_sets, config, None)
    }

    /// [`StreetPlanner::from_build`], for street tiles of a known build
    /// (see [`TileSets::open_for_build`]): a tile directory may have no tiles yet.
    ///
    /// # Errors
    ///
    /// As [`StreetPlanner::from_build`].
    pub fn from_build_for<P: AsRef<Path>>(
        build: TransitBuild,
        tile_sets: &[P],
        config: StreetConfig,
        street_build: Option<BuildId>,
    ) -> Result<Self, OpenPlannerError> {
        let tiles = Arc::new(TileSets::open_for_build(tile_sets, street_build)?);
        if u32::from(tiles.build_id().value()) != build.valhalla_build_id {
            return Err(OpenPlannerError::Build(
                BuildLoadError::StreetBuildMismatch {
                    manifest: build.valhalla_build_id,
                    tiles: u32::from(tiles.build_id().value()),
                },
            ));
        }
        let has_wheelchair = build.has_wheelchair;
        let manifest_id = build.manifest_id;
        let bindings = build.bindings;
        let transfers = BaseTransfers::Loaded {
            walking: Arc::new(build.walking),
            cycling: Arc::new(build.cycling),
            wheelchair: Arc::new(build.wheelchair),
        };
        let snaps = BaseSnaps {
            walking: Arc::new(build.walking_snaps),
            cycling: Arc::new(build.cycling_snaps),
            wheelchair: Arc::new(build.wheelchair_snaps),
        };
        Self::open_tiles(
            build.set,
            tiles,
            (transfers, snaps),
            config,
            has_wheelchair,
            manifest_id,
            Some(&bindings),
        )
    }

    /// Prepares a build to be opened without writing: assembles its flat transfer tables, and
    /// binds its stops to these street tiles, under its `prepared/` directory.
    ///
    /// This is `valinor-transit-build prepare`, for a server whose build is a read-only image:
    /// run it on the build before making the image. A phone needn't, as its first open does it.
    ///
    /// # Errors
    ///
    /// As [`Self::from_build_for`], or if a file can't be written.
    pub fn prepare<P: AsRef<Path>>(
        directory: &Path,
        feeds: Option<&[String]>,
        tile_sets: &[P],
    ) -> Result<PrepareReport, OpenPlannerError> {
        let build = TransitBuild::load_with_options(directory, feeds, LoadOptions::default())?;
        let tiles = TileSets::open(tile_sets)?;
        if u32::from(tiles.build_id().value()) != build.valhalla_build_id {
            return Err(OpenPlannerError::Build(
                BuildLoadError::StreetBuildMismatch {
                    manifest: build.valhalla_build_id,
                    tiles: u32::from(tiles.build_id().value()),
                },
            ));
        }
        let (walking, cycling, wheelchair) = (
            Arc::new(build.walking_snaps),
            Arc::new(build.cycling_snaps),
            Arc::new(build.wheelchair_snaps),
        );
        let modes = ModeBindings::open(
            &tiles,
            &|mode| {
                Arc::clone(match mode {
                    TravelMode::Walking => &walking,
                    TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => &cycling,
                    TravelMode::Wheelchair => &wheelchair,
                })
            },
            Some(&build.bindings),
        )?;
        Ok(PrepareReport {
            build: build.report,
            attached_stops: [
                modes.walking.attached_stops(),
                modes.cycling.attached_stops(),
                modes.wheelchair.attached_stops(),
            ],
        })
    }

    /// Opens a compiled timetable over tile sets, building its walks in memory.
    ///
    /// For tests and tools only: production builds its tables offline, and loads them as tiles.
    /// Its windows are built on the heap: it has no manifest ID to name window files by, so
    /// it takes no [`StreetConfig::window_cache`].
    ///
    /// # Errors
    ///
    /// If `config` has a window cache, the tiles can't be opened, or the timetable can't be
    /// built.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_with_built_transfers<P: AsRef<Path>>(
        set: TimetableSet,
        tile_sets: &[P],
        config: StreetConfig,
    ) -> Result<Self, OpenPlannerError> {
        if config.window_cache.is_some() {
            return Err(OpenPlannerError::WindowCacheNeedsManifest);
        }
        let tiles = Arc::new(TileSets::open(tile_sets)?);
        let transfers = BaseTransfers::Build {
            walking_seconds: config.max_walking_transfer_seconds,
            cycling_seconds: config.max_cycling_transfer_seconds,
            wheelchair_seconds: config.max_wheelchair_transfer_seconds,
        };
        let points = crate::state::stop_points(&set);
        let snap = |mode| -> Result<Arc<StopSnaps>, OpenPlannerError> {
            let provider: &TileSets = &tiles;
            let costing = any_costing(mode)?;
            let snaps = snap_stops(&provider, &costing, &config.snap, tiles.build_id(), &points)
                .map_err(StreetError::Walk)?;
            Ok(Arc::new(snaps))
        };
        let snaps = BaseSnaps {
            walking: snap(TravelMode::Walking)?,
            cycling: snap(TravelMode::Cycling)?,
            wheelchair: snap(TravelMode::Wheelchair)?,
        };
        Self::open_tiles(set, tiles, (transfers, snaps), config, true, 0, None)
    }

    /// Opens a planner over tiles, with the base stops' walks and snaps, binding the stops
    /// first (from `source`'s `prepared/` directory, or in memory without one).
    fn open_tiles(
        set: TimetableSet,
        tiles: Arc<TileSets>,
        (transfers, snaps): (BaseTransfers, BaseSnaps),
        config: StreetConfig,
        has_wheelchair: bool,
        manifest_id: u64,
        source: Option<&BindingsSource>,
    ) -> Result<Self, OpenPlannerError> {
        // Before any query, so that no query binds stops.
        let bindings = Arc::new(Bindings(RwLock::new(SharedBindings {
            generation: tiles.generation(),
            modes: ModeBindings::open(&tiles, &|mode| snaps.for_mode(mode), source)?,
        })));
        let snapper = TileSnapper {
            tiles: Arc::clone(&tiles),
            config: config.snap,
            transfers,
            snaps,
            bindings: Arc::clone(&bindings),
        };
        let mut state = TransitState::with_snapper(set, config.state, Box::new(snapper))?;
        if let Some(directory) = config.window_cache {
            let cache = WindowCache::open(&directory, manifest_id, state.timetables())?;
            state.serve_windows(cache, Arc::new(SystemClock))?;
        }
        let state = Arc::new(state);
        state
            .spawn_window_thread()
            .map_err(OpenPlannerError::WindowThread)?;
        let cell = Cell::new(tiles, |tiles| WorkerPool {
            tiles,
            idle: Mutex::new(Vec::new()),
            bindings,
            odin: Odin::default(),
            limits: config.limits,
            retention: config.retention,
            snap: config.snap,
        });
        Ok(Self {
            cell,
            state,
            limits: config.limits,
            has_wheelchair,
        })
    }

    /// The timetable state, for ingesting GTFS-RT bytes and refreshing.
    pub fn state(&self) -> &Arc<TransitState> {
        &self.state
    }

    /// Plans one request with real streets, narrating maneuvers in `language`.
    ///
    /// # Performance
    ///
    /// Walking searches are not optimized yet.
    ///
    /// # Errors
    ///
    /// If the request is invalid, `interrupt` asks to stop, or a search or leg expansion fails.
    pub fn plan(
        &self,
        request: &TransitRequest,
        language: &str,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<PlanResponse, StreetPlanError> {
        self.plan_probed(request, language, interrupt, &|_| {})
    }

    /// [`Self::plan`], telling `probe` as each stage of the work begins,
    /// so that a tool can see where a plan's time goes.
    ///
    /// # Errors
    ///
    /// As [`Self::plan`].
    pub fn plan_probed(
        &self,
        request: &TransitRequest,
        language: &str,
        interrupt: &dyn Fn() -> bool,
        probe: &dyn Fn(PlanStage),
    ) -> Result<PlanResponse, StreetPlanError> {
        probe(PlanStage::Setup);
        let latest_unix = validated_latest::<WalkError, StreetError>(request)?;
        if request.options.max_walk_seconds > self.limits.max_walk_seconds {
            return Err(PlanError::InvalidRequest(
                "max_walk_seconds exceeds the service limit",
            ));
        }
        require_mode_built(request.mode, self.has_wheelchair)?;
        let snapshot = self.state.pin_departing(
            request.now,
            request.departure,
            latest_unix,
            Departing::Near(request.origin),
        )?;
        let now = Timestamp::from_second(request.now)
            .map_err(|_| PlanError::InvalidRequest("now is out of range"))?;
        self.cell.with_dependent(|_, pool| {
            let mut worker = pool.take().map_err(PlanError::AccessEgress)?;
            let result = Self::plan_with(
                pool,
                &mut worker,
                &snapshot,
                request,
                language,
                now,
                interrupt,
                probe,
            );
            probe(PlanStage::Release);
            pool.put(worker);
            result
        })
    }

    /// Plans from a ride the rider is on, with real streets, narrating maneuvers in `language`.
    ///
    /// # Errors
    ///
    /// If the request is invalid or names what isn't there, real-time data took the ride away
    /// from its next stop, `interrupt` asks to stop, or a search or leg expansion fails.
    pub fn plan_from_ride(
        &self,
        request: &RidePlanRequest,
        language: &str,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<PlanResponse, StreetPlanError> {
        self.plan_from_ride_probed(request, language, interrupt, &|_| {})
    }

    /// [`Self::plan_from_ride`], telling `probe` as each stage of the work begins.
    ///
    /// # Errors
    ///
    /// As [`Self::plan_from_ride`].
    pub fn plan_from_ride_probed(
        &self,
        request: &RidePlanRequest,
        language: &str,
        interrupt: &dyn Fn() -> bool,
        probe: &dyn Fn(PlanStage),
    ) -> Result<PlanResponse, StreetPlanError> {
        probe(PlanStage::Setup);
        if request.options.max_walk_seconds > self.limits.max_walk_seconds {
            return Err(PlanError::InvalidRequest(
                "max_walk_seconds exceeds the service limit",
            ));
        }
        require_mode_built(request.mode, self.has_wheelchair)?;
        let date = validated_ride_plan::<WalkError, StreetError>(request)?;
        let snapshot = self.state.pin_for_service_date(request.now, date)?;
        let now = Timestamp::from_second(request.now)
            .map_err(|_| PlanError::InvalidRequest("now is out of range"))?;
        self.cell.with_dependent(|_, pool| {
            let mut worker = pool.take().map_err(PlanError::AccessEgress)?;
            let result = Self::with_router(
                pool,
                &mut worker,
                &snapshot,
                QueryContext {
                    mode: request.mode,
                    language,
                    max_walk_seconds: request.options.max_walk_seconds,
                    now,
                    interrupt,
                    probe,
                },
                |router, search| {
                    plan_from_ride_pinned(&snapshot, router, search, request, interrupt)
                },
            );
            probe(PlanStage::Release);
            pool.put(worker);
            result
        })
    }

    /// The street tile sets.
    #[inline]
    pub fn tiles(&self) -> &TileSets {
        self.cell.borrow_owner()
    }

    /// Makes street tiles that arrived in the tile directories since the planner was opened
    /// (or last refreshed) available to plans ([`TileSets::refresh`]).
    ///
    /// Search workers remember tiles they found missing; each forgets them the next time
    /// it is taken for a plan, and the first plan after a refresh binds the stops to the
    /// street tiles again, once for every worker. Call it once new tile files are in place.
    /// It is safe while plans run; a plan that is running may or may not see the new tiles.
    pub fn refresh_tiles(&self) {
        self.tiles().refresh();
    }

    /// The latest real-time state of a vehicle.
    ///
    /// # Errors
    ///
    /// If `now` is outside the timetable's coverage.
    pub fn vehicle(&self, now: i64, feed: &str, id: &str) -> Result<VehicleUpdate, StateError> {
        self.state.vehicle(now, feed, id)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one query's context, for one call"
    )]
    fn plan_with<'a>(
        pool: &WorkerPool<'a>,
        worker: &mut Worker<'a>,
        snapshot: &Arc<TransitSnapshot>,
        request: &TransitRequest,
        language: &str,
        now: Timestamp,
        interrupt: &dyn Fn() -> bool,
        probe: &dyn Fn(PlanStage),
    ) -> Result<PlanResponse, StreetPlanError> {
        Self::with_router(
            pool,
            worker,
            snapshot,
            QueryContext {
                mode: request.mode,
                language,
                max_walk_seconds: request.options.max_walk_seconds,
                now,
                interrupt,
                probe,
            },
            |router, search| plan_pinned(snapshot, router, search, request, interrupt),
        )
    }

    /// Runs `plan` with a worker's router, its walks bound to the snapshot's transfers for the
    /// query's mode, and its street search.
    fn with_router<'a>(
        pool: &WorkerPool<'a>,
        worker: &mut Worker<'a>,
        snapshot: &Arc<TransitSnapshot>,
        context: QueryContext<'_>,
        plan: impl FnOnce(
            &mut Router<TableTransfers>,
            &mut StreetSearch<'_, 'a>,
        ) -> Result<PlanResponse, StreetPlanError>,
    ) -> Result<PlanResponse, StreetPlanError> {
        let snaps = snapshot
            .snaps()
            .ok_or(StreetError::NoSnaps)
            .map_err(PlanError::AccessEgress)?;
        let mode = context.mode;
        let (router, mut search) =
            Self::street_search(pool, worker, context).map_err(PlanError::AccessEgress)?;
        router
            .transfers_mut()
            .bind(Arc::clone(snaps.transfers_for_mode(mode)));
        plan(router, &mut search)
    }

    /// A worker's router and street search for one query's travel mode.
    fn street_search<'w, 'a>(
        pool: &'w WorkerPool<'a>,
        worker: &'w mut Worker<'a>,
        context: QueryContext<'w>,
    ) -> Result<(&'w mut Router<TableTransfers>, StreetSearch<'w, 'a>), StreetError> {
        let Worker {
            walking,
            cycling,
            wheelchair,
            thor,
            workspace,
            tiles_generation: _,
        } = worker;
        let ModeWorker {
            router,
            access,
            egress,
            transfer,
            spare_tables,
            costing,
        } = match context.mode {
            TravelMode::Walking => walking,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => cycling,
            TravelMode::Wheelchair => wheelchair,
        };
        let bindings = Arc::clone(pool.bindings()?.for_mode(context.mode));
        let search = StreetSearch {
            tiles: pool.tiles,
            mode: context.mode,
            mode_worker_access: access,
            mode_worker_egress: egress,
            mode_worker_transfer: transfer,
            spare_tables,
            bindings,
            costing,
            thor,
            workspace,
            odin: &pool.odin,
            options: trip_options(context.mode, context.language)?,
            now: context.now,
            interrupt: context.interrupt,
            probe: context.probe,
            max_walk_seconds: context.max_walk_seconds,
            snap: pool.snap,
            transfer_paths: HashMap::new(),
            located: HashMap::new(),
        };
        Ok((router, search))
    }

    /// Finds the routes a rider can catch near a place, in each direction, and when,
    /// walking on real streets to the stops as a plan's access does.
    ///
    /// # Errors
    ///
    /// If the request is invalid, `interrupt` asks to stop, or the access search fails.
    pub fn nearby(
        &self,
        request: &NearbyRequest,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<NearbyResponse, StreetPlanError> {
        self.nearby_probed(request, interrupt, &|_| {})
    }

    /// [`Self::nearby`], telling `probe` as each stage of the work begins.
    ///
    /// # Errors
    ///
    /// As [`Self::nearby`].
    pub fn nearby_probed(
        &self,
        request: &NearbyRequest,
        interrupt: &dyn Fn() -> bool,
        probe: &dyn Fn(PlanStage),
    ) -> Result<NearbyResponse, StreetPlanError> {
        probe(PlanStage::Setup);
        let latest = validated_nearby::<WalkError, StreetError>(request)?;
        if request.max_walk_seconds > self.limits.max_walk_seconds {
            return Err(PlanError::InvalidRequest(
                "max_walk_seconds exceeds the service limit",
            ));
        }
        require_mode_built(request.mode, self.has_wheelchair)?;
        let snapshot = self.state.pin_departing(
            request.now,
            request.time,
            latest,
            Departing::Near(request.location),
        )?;
        let now = Timestamp::from_second(request.now)
            .map_err(|_| PlanError::InvalidRequest("now is out of range"))?;
        self.cell.with_dependent(|_, pool| {
            let mut worker = pool.take().map_err(PlanError::AccessEgress)?;
            let result = Self::street_search(
                pool,
                &mut worker,
                QueryContext {
                    mode: request.mode,
                    // Nothing is narrated: a nearby query draws no walks.
                    language: "en-US",
                    max_walk_seconds: request.max_walk_seconds,
                    now,
                    interrupt,
                    probe,
                },
            )
            .map_err(PlanError::AccessEgress)
            .and_then(|(_, mut search)| nearby_pinned(&snapshot, &mut search, request, interrupt));
            probe(PlanStage::Release);
            pool.put(worker);
            result
        })
    }

    /// One route and direction from one stop: its next departures, a trip's stops and shape,
    /// and the route's vehicles in that direction.
    ///
    /// # Errors
    ///
    /// If the request is invalid or names what isn't loaded, or `interrupt` asks to stop.
    pub fn route_detail(
        &self,
        request: &RouteDetailRequest,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<RouteDetailResponse, StreetPlanError> {
        route_detail(&self.state, request, interrupt)
    }

    /// One of a plan ride's departures, as the plan's leg on it would be.
    ///
    /// # Errors
    ///
    /// If the request is invalid or names what isn't loaded, the departure doesn't run between
    /// its two stops, or `interrupt` asks to stop.
    pub fn ride(
        &self,
        request: &RideRequest,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<RideResponse, StreetPlanError> {
        ride(&self.state, request, interrupt)
    }

    /// Every route's departures between two stops around a moment, as a plan's ride lists them.
    ///
    /// # Errors
    ///
    /// If the request is invalid or names what isn't loaded, or `interrupt` asks to stop.
    pub fn departures(
        &self,
        request: &DeparturesRequest,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<DeparturesResponse, StreetPlanError> {
        departures(&self.state, request, interrupt)
    }

    /// Every route's departures from one stop in a span of time.
    ///
    /// # Errors
    ///
    /// If the request is invalid or names what isn't loaded, or `interrupt` asks to stop.
    pub fn stop_departures(
        &self,
        request: &StopDeparturesRequest,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<StopDeparturesResponse, StreetPlanError> {
        stop_departures(&self.state, request, interrupt)
    }
}

/// What a query's street search is set up with.
#[derive(Clone, Copy)]
struct QueryContext<'w> {
    mode: TravelMode,
    /// The narration language of the walks it draws.
    language: &'w str,
    max_walk_seconds: u32,
    now: Timestamp,
    interrupt: &'w dyn Fn() -> bool,
    probe: &'w dyn Fn(PlanStage),
}

/// What an idle worker keeps, for tests of the pool.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct IdleWorker {
    /// [`Worker::retained_bytes`].
    pub(crate) retained_bytes: usize,
    /// Per mode: how many of its tables are bound, and how many distinct stop attachments
    /// they hold between them.
    pub(crate) attachments: [(usize, usize); 3],
    /// Per mode: whether every bound table holds the planner's shared bindings.
    pub(crate) shared: [bool; 3],
    /// The heap bytes of the planner's shared bindings, all modes.
    pub(crate) shared_bytes: usize,
    /// Per mode: the given-back tables it keeps, and the bytes they hold.
    pub(crate) spare_tables: [(usize, usize); 3],
}

#[cfg(test)]
impl StreetPlanner {
    /// Where Loki puts `point` on the streets for `mode`, as the tables seed from it: each
    /// candidate edge's point, as longitude and latitude.
    pub(crate) fn correlated_points(&self, mode: TravelMode, point: LatLon) -> Vec<(f64, f64)> {
        self.cell.with_dependent(|_, pool| {
            let costing = any_costing(mode).expect("a costing");
            let location = correlated(pool.tiles, &costing, pool.snap, point).expect("correlates");
            let candidates = location.correlation.map(|c| c.edges).unwrap_or_default();
            candidates
                .iter()
                .filter_map(|candidate| lng_lat(candidate.ll.as_ref()?))
                .collect()
        })
    }

    /// The pool's idle workers, most recently returned last.
    pub(crate) fn idle_workers(&self) -> Vec<IdleWorker> {
        fn attachments(mode: &ModeWorker<'_>) -> (usize, usize) {
            let bound: Vec<&Arc<StopAttachments>> = [&mode.access, &mode.egress, &mode.transfer]
                .into_iter()
                .filter_map(|table| table.attachments())
                .collect();
            let distinct = bound
                .iter()
                .enumerate()
                .filter(|(i, a)| !bound[..*i].iter().any(|b| Arc::ptr_eq(a, b)))
                .count();
            (bound.len(), distinct)
        }
        fn shared(mode: &ModeWorker<'_>, bindings: &Arc<StopAttachments>) -> bool {
            [&mode.access, &mode.egress, &mode.transfer]
                .into_iter()
                .filter_map(|table| table.attachments())
                .all(|a| Arc::ptr_eq(a, bindings))
        }
        self.cell.with_dependent(|_, pool| {
            let bindings = pool.bindings().expect("bindings");
            pool.idle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|worker| IdleWorker {
                    retained_bytes: worker.retained_bytes(),
                    attachments: [
                        attachments(&worker.walking),
                        attachments(&worker.cycling),
                        attachments(&worker.wheelchair),
                    ],
                    shared: [
                        shared(&worker.walking, &bindings.walking),
                        shared(&worker.cycling, &bindings.cycling),
                        shared(&worker.wheelchair, &bindings.wheelchair),
                    ],
                    shared_bytes: bindings.walking.bytes()
                        + bindings.cycling.bytes()
                        + bindings.wheelchair.bytes(),
                    spare_tables: [&worker.walking, &worker.cycling, &worker.wheelchair].map(
                        |mode| {
                            let tables = &mode.spare_tables;
                            (
                                tables.len(),
                                tables.iter().map(StopTable::resident_bytes).sum(),
                            )
                        },
                    ),
                })
                .collect()
        })
    }

    /// The planner's shared bindings of the base stops for a mode.
    pub(crate) fn shared_bindings(&self, mode: TravelMode) -> Arc<StopAttachments> {
        self.cell
            .with_dependent(|_, pool| Arc::clone(pool.bindings().expect("bindings").for_mode(mode)))
    }

    /// Plans the same request on `workers` workers at once, so that each is a different one,
    /// and returns them all to the pool.
    pub(crate) fn plan_on_workers(&self, request: &TransitRequest, workers: usize) {
        self.cell.with_dependent(|_, pool| {
            let mut taken: Vec<Worker<'_>> =
                (0..workers).map(|_| pool.take().expect("worker")).collect();
            let snapshot = self
                .state
                .pin_for_departure(
                    request.now,
                    request.departure,
                    validated_latest::<WalkError, StreetError>(request).expect("valid"),
                )
                .expect("pin");
            let now = Timestamp::from_second(request.now).expect("now");
            for worker in &mut taken {
                Self::plan_with(
                    pool,
                    worker,
                    &snapshot,
                    request,
                    "en-US",
                    now,
                    &|| false,
                    &|_| {},
                )
                .expect("plans");
            }
            for worker in taken {
                pool.put(worker);
            }
        });
    }
}
