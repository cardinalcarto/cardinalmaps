//! The owner of timetable state, and the immutable snapshots a query pins.
//!
//! [`TransitState`] holds everything that changes over time: the current GTFS-RT messages,
//! the materialized service windows, and the latest [`TransitSnapshot`].
//! It uses no runtime, opens no connections, and reads no clock; `now` is always an argument.
//! The caller decides how bytes arrive and when to rebuild,
//! which is what lets a server's poller and a phone's foreground refresh share it.
//!
//! # Lifecycle
//!
//! A snapshot is immutable once published; a query pins one with [`TransitState::pin`] and holds
//! the `Arc` for all of its searches, however many later refreshes happen meanwhile.
//! The states and transitions are:
//!
//! | From | Event | To |
//! |---|---|---|
//! | (none) | first `pin` or `refresh` | Scheduled |
//! | Scheduled | fresh bytes ingested | Updated (real-time applied) |
//! | Updated | newer bytes ingested | Updated |
//! | Updated | feed passes its age limit | Stale (that feed falls back to the schedule) |
//! | Stale | fresh bytes ingested | Updated |
//! | Updated | undecodable bytes ingested | Undecodable (that feed falls back to the schedule) |
//! | Undecodable | decodable bytes ingested | Updated |
//! | Updated | feed cleared | Scheduled |
//! | any | service date changes at a query's `now` | window rolled over; feeds kept |
//!
//! Each of these transitions has a test in `scenario_tests.rs`.
//!
//! # Served windows
//!
//! By default a window is built on the heap when a query first needs it, for whatever dates the
//! query departs on. A server instead calls [`TransitState::serve_windows`]: the window for the
//! present (yesterday, today, and tomorrow in each file) is written to a file in a cache
//! directory and mapped, before any query, and the window then follows a [`WallClock`] rather
//! than queries' `now`:
//!
//! | From | Event | To |
//! |---|---|---|
//! | Starting | `serve_windows` | Ready (window built, or reused from its file) |
//! | Ready | a departure outside the window | Ready; refused, [`StateError::OutOfWindow`] |
//! | Ready | the window nears its end ([`TransitState::maintain_windows`]) | Ready, next window built |
//! | Next window built | the current one's end | Ready, windows swapped; the old file is deleted once no snapshot holds it |
//! | Ready | building the next window fails | Ready, retrying with backoff |
//! | Retrying | the current window's end | Not ready: queries are refused, [`StateError::NotReady`] |
//! | Not ready | a build succeeds | Ready, windows swapped |
//!
//! Each of these transitions has a test in `window_tests.rs`.
//!
//! # Concurrency
//!
//! The published pointer sits behind a read-write lock that only guards cloning an `Arc`,
//! and rebuilds are serialized by a separate mutex.
//! The feeds have a lock of their own, held only to store a message or to copy them for a
//! rebuild, so an ingest never waits for a rebuild.
//! A pin that finds its snapshot behind only on feed bytes serves it while a rebuild is in
//! flight, so queries don't wait for newer real-time data.
//! It waits only when the service date has rolled over or a feed's freshness has flipped,
//! because then the current snapshot would be wrong, not merely not the newest.
//!
//! With [`StateConfig::max_feed_lag`], a pin also serves a snapshot that is behind only on
//! feed bytes when no rebuild is in flight, until the oldest message it lacks is that old.
//! The caller then rebuilds in the background with [`TransitState::catch_up`], so a stream
//! of ingests costs one rebuild per interval rather than one per message, and none on a query.

use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, TryLockError};

use tracing::{info, warn};
use valinor_gtfs::{GtfsRoute, LatLon, LoadedTimetable, TimetableSet, civil_date_of};
use valinor_gtfs_rt::{
    DecodeError, FeedId, FeedInput, FeedKind, FeedStatus, NewStop, OverlayOptions, OverlayStats,
    RiderData, build_overlay,
};
use valinor_transit::{RouteId, ServiceDate, Snapshot, StopId};
use valinor_walk::{SnappedStop, StopAttachments, StopSnaps, TransferTable, WalkError};

use crate::error::StateError;
use crate::lookup::CompiledLookup;
use crate::plan::TravelMode;
use crate::response::{VehicleUpdate, vehicle_update};
use crate::window::{
    WindowData, any_service_at, calendar_date, coverage_end, dates_around, dates_of_service_day,
    outside_dates, required_dates,
};
use crate::window_cache::{WallClock, WindowCache};

/// Materialized windows kept for reuse: the current one, its predecessor, and an on-demand one.
///
/// A window is the expensive thing to build, so rollovers and repeat on-demand dates reuse it.
const WINDOW_CACHE_SIZE: usize = 3;

/// On-demand snapshots kept, each tied to one state of the feeds.
const ON_DEMAND_CACHE_SIZE: usize = 2;

/// How long before a served window stops covering the present the next one is built, in
/// seconds: long enough for a planet's window, and for retries if that fails.
pub(crate) const NEXT_WINDOW_LEAD_SECONDS: i64 = 2 * 3600;

/// The wait after a first failed build of the next window, in seconds; it doubles with each
/// failure in a row, up to [`RETRY_MAX_SECONDS`].
pub(crate) const RETRY_FIRST_SECONDS: i64 = 30;

/// The longest wait between attempts to build the next window, in seconds.
const RETRY_MAX_SECONDS: i64 = 1800;

/// How far around a file's stops a place counts as near it, in degrees.
///
/// Generous: a file counted near a place it isn't only makes a refusal at the window's edge
/// more likely, never an answer wrong.
const NEAR_PADDING_DEGREES: f64 = 0.5;

/// Where a request departs from, so that its departure is checked against the window being
/// served in the right files' clocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Departing<'a> {
    /// From a place: the files with stops near it.
    Near(LatLon),
    /// From a stop of a feed: that feed's file.
    InFeed(&'a str),
}

/// Fixed choices made when a [`TransitState`] is created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateConfig {
    /// Passed through to the overlay builder.
    pub overlay: OverlayOptions,
    /// How long, in seconds, a pin may serve a snapshot that lacks newer ingested messages
    /// rather than rebuild for them, counted from the oldest message it lacks.
    ///
    /// For a caller that rebuilds in the background with [`TransitState::catch_up`]; past the
    /// limit, as when that has stopped, a pin catches up itself. `None` (the default): a pin
    /// always catches up itself. A rolled-over date or a feed gone stale is never served late.
    pub max_feed_lag: Option<i64>,
    /// What a GTFS-RT message may cost to decode.
    ///
    /// The default is sized for a phone; a server that takes national feeds wants
    /// [`valinor_gtfs_rt::DecodeLimits::server`].
    pub feed_limits: valinor_gtfs_rt::DecodeLimits,
    /// The most memory all stored GTFS-RT messages may hold together, as
    /// [`valinor_gtfs_rt::DecodedFeed::decoded_bytes`] estimates it.
    ///
    /// `feed_limits` bounds one message, and a state stores one for each feed and kind.
    /// A message that would take the total past this is refused as undecodable,
    /// so its feed falls back to the schedule and says why. `None` (the default): no limit.
    pub max_stored_feed_bytes: Option<usize>,
}

/// Bytes for one feed, for [`TransitState::ingest`].
#[derive(Debug, Clone, Copy)]
pub struct FeedUpdate<'a> {
    /// The feed these belong to, by its ID in the compiled timetable.
    pub feed: &'a str,
    /// What the bytes carry.
    pub kind: FeedKind,
    /// The feed message; `None` clears this feed.
    pub bytes: Option<&'a [u8]>,
    /// When the bytes were received, in POSIX seconds.
    ///
    /// A message's own header timestamp takes precedence for judging its age.
    pub received_at: i64,
    /// Overrides the default age limit for this kind of feed, in seconds.
    pub stale_after: Option<i64>,
}

/// What [`TransitState::ingest`] did with some bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    /// The bytes decoded and will take effect at the next rebuild.
    Accepted,
    /// There were no bytes, so the feed was cleared.
    Cleared,
    /// The bytes couldn't be decoded. The feed falls back to the schedule, and the reason
    /// is reported in every response until better bytes arrive.
    Undecodable(DecodeError),
}

/// What [`TransitState::ingest_and_refresh`] did.
#[derive(Debug)]
pub struct IngestAndRefresh {
    /// What became of the bytes.
    pub outcome: IngestOutcome,
    /// The snapshot built from them, or why none could be built.
    pub snapshot: Result<Arc<TransitSnapshot>, StateError>,
}

/// Snaps stops to the street network for a travel mode.
///
/// The state owner has no tiles; a [`crate::StreetPlanner`] provides this, and tests can fake it.
pub trait StopSnapper: core::fmt::Debug + Send + Sync {
    /// Every stop's snap, by position, for the static table.
    ///
    /// In production these were saved by the offline build; tests may snap in memory.
    ///
    /// # Errors
    ///
    /// If a tile can't be read, or a stop lands in a tile of a different build.
    fn snap_all(&self, mode: TravelMode, stops: &[(f64, f64)])
    -> Result<Arc<StopSnaps>, WalkError>;

    /// Snaps one stop that arrived with a real-time overlay.
    ///
    /// # Errors
    ///
    /// If a tile can't be read.
    fn snap_one(&self, mode: TravelMode, ll: (f64, f64)) -> Result<SnappedStop, WalkError>;

    /// The walks between nearby stops for a travel mode, in the snapshot's stop numbering.
    ///
    /// In production these were loaded from transfer tiles; tests may build them in memory.
    ///
    /// # Errors
    ///
    /// If a tile can't be read, or the snaps are of a different build.
    fn base_transfers(
        &self,
        mode: TravelMode,
        snaps: &Arc<StopSnaps>,
    ) -> Result<Arc<TransferTable>, WalkError>;

    /// What an overlay's new stops add for a travel mode, for `snaps` that cover them and every
    /// base stop: their bindings, and a table that adds their walks to `base`.
    ///
    /// Both are side tables: the base stops' bindings and walks are used as they are.
    ///
    /// # Errors
    ///
    /// If a tile can't be read, or the snaps are of a different build.
    fn add_new_stops(
        &self,
        mode: TravelMode,
        base: &TransferTable,
        snaps: &Arc<StopSnaps>,
        new_stops: &[StopId],
    ) -> Result<NewStopTables, WalkError>;
}

/// What a GTFS-RT overlay's new stops add for one travel mode; see
/// [`StopSnapper::add_new_stops`].
#[derive(Debug)]
pub struct NewStopTables {
    /// Where the new stops meet the street graph
    /// ([`StopAttachments::for_new_stops`]), consulted after the base stops' bindings.
    pub bindings: Arc<StopAttachments>,
    /// The base walks with the new stops' walks added in a side table
    /// ([`TransferTable::with_new_stops`]).
    pub transfers: TransferTable,
}

/// Each travel mode's snaps of a snapshot's stops.
#[derive(Debug, Clone)]
pub struct ModeSnaps {
    walking: Arc<StopSnaps>,
    cycling: Arc<StopSnaps>,
    wheelchair: Arc<StopSnaps>,
    walking_transfers: Arc<TransferTable>,
    cycling_transfers: Arc<TransferTable>,
    wheelchair_transfers: Arc<TransferTable>,
    /// Each mode's bindings of an overlay's new stops, if it has any.
    new_stops: Option<[Arc<StopAttachments>; 3]>,
}

impl ModeSnaps {
    /// The snaps for a travel mode.
    pub fn for_mode(&self, mode: TravelMode) -> &Arc<StopSnaps> {
        match mode {
            TravelMode::Walking => &self.walking,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => &self.cycling,
            TravelMode::Wheelchair => &self.wheelchair,
        }
    }

    /// Where an overlay's new stops meet the street graph for a travel mode, consulted after
    /// the base stops' bindings; `None` without new stops.
    pub fn new_stop_bindings(&self, mode: TravelMode) -> Option<&Arc<StopAttachments>> {
        let [walking, cycling, wheelchair] = self.new_stops.as_ref()?;
        Some(match mode {
            TravelMode::Walking => walking,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => cycling,
            TravelMode::Wheelchair => wheelchair,
        })
    }

    /// The precomputed walks between stops for a travel mode.
    pub fn transfers_for_mode(&self, mode: TravelMode) -> &Arc<TransferTable> {
        match mode {
            TravelMode::Walking => &self.walking_transfers,
            TravelMode::Cycling | TravelMode::CyclingWithUnknownBusPolicy => {
                &self.cycling_transfers
            }
            TravelMode::Wheelchair => &self.wheelchair_transfers,
        }
    }

    fn with_new_stops(
        &self,
        snapper: &dyn StopSnapper,
        new_stops: &[NewStop],
    ) -> Result<Self, WalkError> {
        if new_stops.is_empty() {
            return Ok(self.clone());
        }
        // A clone shares the base stops' snaps, so the copies cost only the new stops.
        let (mut walking, mut cycling, mut wheelchair) = (
            (*self.walking).clone(),
            (*self.cycling).clone(),
            (*self.wheelchair).clone(),
        );
        for stop in new_stops {
            let ll = (f64::from(stop.longitude), f64::from(stop.latitude));
            walking.insert(stop.stop, snapper.snap_one(TravelMode::Walking, ll)?)?;
            cycling.insert(stop.stop, snapper.snap_one(TravelMode::Cycling, ll)?)?;
            wheelchair.insert(stop.stop, snapper.snap_one(TravelMode::Wheelchair, ll)?)?;
        }
        let (walking, cycling, wheelchair) =
            (Arc::new(walking), Arc::new(cycling), Arc::new(wheelchair));
        let stops: Vec<StopId> = new_stops.iter().map(|stop| stop.stop).collect();
        let walking_new = snapper.add_new_stops(
            TravelMode::Walking,
            &self.walking_transfers,
            &walking,
            &stops,
        )?;
        let cycling_new = snapper.add_new_stops(
            TravelMode::Cycling,
            &self.cycling_transfers,
            &cycling,
            &stops,
        )?;
        let wheelchair_new = snapper.add_new_stops(
            TravelMode::Wheelchair,
            &self.wheelchair_transfers,
            &wheelchair,
            &stops,
        )?;
        Ok(Self {
            walking,
            cycling,
            wheelchair,
            walking_transfers: Arc::new(walking_new.transfers),
            cycling_transfers: Arc::new(cycling_new.transfers),
            wheelchair_transfers: Arc::new(wheelchair_new.transfers),
            new_stops: Some([
                walking_new.bindings,
                cycling_new.bindings,
                wheelchair_new.bindings,
            ]),
        })
    }
}

/// A stop that a street search can snap: base stops and an overlay's new ones.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StopLocation {
    /// The stop's number in the snapshot.
    pub stop: StopId,
    /// Degrees north.
    pub latitude: f64,
    /// Degrees east.
    pub longitude: f64,
}

/// The compiled timetables and everything derived once from them.
#[derive(Debug)]
pub(crate) struct TimetableData {
    /// Every loaded file, numbered as one.
    pub(crate) set: TimetableSet,
    /// Every feed in the set.
    pub(crate) feeds: Vec<FeedId>,
    /// Which routes each combined trip's pattern runs, worked out when an alert first asks.
    seated: OnceLock<SeatedPatterns>,
}

/// Which GTFS routes each combined trip's pattern runs, in both directions.
#[derive(Debug, Default)]
pub(crate) struct SeatedPatterns {
    by_route: HashMap<(usize, GtfsRoute), Vec<RouteId>>,
    by_pattern: HashMap<RouteId, Vec<(usize, GtfsRoute)>>,
}

impl SeatedPatterns {
    /// The combined patterns running `route` of file `part`.
    pub(crate) fn patterns_of_route(&self, part: usize, route: GtfsRoute) -> Vec<RouteId> {
        self.by_route
            .get(&(part, route))
            .cloned()
            .unwrap_or_default()
    }

    /// The `(file, route)` pairs a combined pattern runs.
    pub(crate) fn routes_of_pattern(&self, pattern: RouteId) -> &[(usize, GtfsRoute)] {
        self.by_pattern.get(&pattern).map_or(&[], Vec::as_slice)
    }
}

impl TimetableData {
    /// The combined patterns' routes; the first caller pays to read every file's segments.
    pub(crate) fn seated(&self) -> &SeatedPatterns {
        self.seated.get_or_init(|| {
            let mut seated = SeatedPatterns::default();
            for part in self.set.parts() {
                for (pattern, route) in part.compiled().combined_pattern_routes() {
                    let pattern = part.global_route(pattern);
                    let entry = (part.index(), route);
                    let routes = seated.by_pattern.entry(pattern).or_default();
                    if !routes.contains(&entry) {
                        routes.push(entry);
                    }
                    let patterns = seated.by_route.entry(entry).or_default();
                    if !patterns.contains(&pattern) {
                        patterns.push(pattern);
                    }
                }
            }
            seated
        })
    }
}

/// Immutable timetable state: everything one query reads.
///
/// Clones of the `Arc` are cheap; a query holds one for its whole duration.
#[derive(Debug)]
pub struct TransitSnapshot {
    pub(crate) data: Arc<TimetableData>,
    pub(crate) window: Arc<WindowData>,
    pub(crate) snapshot: Arc<Snapshot>,
    pub(crate) rider: RiderData,
    pub(crate) new_stops: Vec<NewStop>,
    pub(crate) stats: OverlayStats,
    pub(crate) built_at: i64,
    pub(crate) snaps: Option<ModeSnaps>,
    /// The dates this window was chosen for, for a snapshot of the current moment.
    ///
    /// `None` for an on-demand window, which never rolls over.
    center: Option<Vec<valinor_transit::ServiceDate>>,
    feed_generation: u64,
}

impl TransitSnapshot {
    /// Each mode's snaps of this snapshot's stops, when a street network is attached.
    ///
    /// These cover the overlay's new stops, and are bound to the tile build they were made on.
    pub fn snaps(&self) -> Option<&ModeSnaps> {
        self.snaps.as_ref()
    }

    /// The timetable state a search pins.
    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.snapshot
    }

    /// Everything real-time for the response layer.
    pub fn rider(&self) -> &RiderData {
        &self.rider
    }

    /// What the overlay build did.
    pub fn stats(&self) -> &OverlayStats {
        &self.stats
    }

    /// When this snapshot was built, in POSIX seconds.
    pub fn built_at(&self) -> i64 {
        self.built_at
    }

    /// The POSIX time of the window clock's zero.
    pub fn origin_unix(&self) -> i64 {
        self.window.origin_unix
    }

    /// Stops that exist only in real-time data.
    pub fn new_stops(&self) -> &[NewStop] {
        &self.new_stops
    }

    /// Each feed's status as of `now`.
    ///
    /// Staleness and decodability decided at the build are what took effect on routing,
    /// and a pin rebuilds whenever those flip, so these agree with what a query read.
    pub fn feed_status_at(&self, now: i64) -> Vec<FeedStatus> {
        self.rider
            .feed_status()
            .iter()
            .map(|status| status.aged_to(self.built_at, now))
            .collect()
    }

    /// Every stop a street search can snap, in the snapshot's stop numbering.
    ///
    /// Stops the file holds without coordinates are omitted.
    pub fn stop_locations(&self) -> impl Iterator<Item = StopLocation> + '_ {
        self.data
            .set
            .parts()
            .flat_map(|part| {
                let count = u32::try_from(part.compiled().stop_count()).unwrap_or(u32::MAX);
                (0..count).filter_map(move |raw| {
                    let local = StopId::new(raw);
                    let coordinate = part.compiled().stop(local)?.coordinate?;
                    Some(StopLocation {
                        stop: part.global_stop(local),
                        latitude: coordinate.lat,
                        longitude: coordinate.lon,
                    })
                })
            })
            .chain(self.new_stops.iter().map(|stop| StopLocation {
                stop: stop.stop,
                latitude: f64::from(stop.latitude),
                longitude: f64::from(stop.longitude),
            }))
    }
}

/// Owns timetable state and publishes snapshots; see the module documentation.
#[derive(Debug)]
pub struct TransitState {
    data: Arc<TimetableData>,
    config: StateConfig,
    current: RwLock<Option<Arc<TransitSnapshot>>>,
    pub(crate) writer: Mutex<Writer>,
    snapper: Option<Box<dyn StopSnapper>>,
    /// The static stops' snaps, made once.
    base_snaps: Option<ModeSnaps>,
    /// The latest message of each feed, apart from the writer so ingests don't wait on rebuilds.
    feeds: Mutex<Feeds>,
    /// Bumped by every ingest under the feeds' lock, so a pin can see a snapshot is behind
    /// without taking a mutex.
    feed_generation: AtomicU64,
    /// When the oldest message that no snapshot built or being built has was received;
    /// [`NOTHING_UNBUILT`] if none. Changed under the feeds' lock, read without it.
    unbuilt_since: AtomicI64,
    /// Called by a rebuild just after it copies the feeds, so a test can ingest mid-build.
    #[cfg(test)]
    pub(crate) after_feed_copy: Mutex<FeedCopyHook>,
    /// The served window, once [`Self::serve_windows`] has been called.
    served: Option<Served>,
}

/// Windows served from files, following a clock; see the module documentation.
#[derive(Debug)]
struct Served {
    cache: WindowCache,
    clock: Arc<dyn WallClock>,
    current: RwLock<ServedWindow>,
    maintenance: Mutex<Maintenance>,
    /// Per file, its stops' `[south, west, north, east]`, or `None` if none has a place.
    bounds: Vec<Option<[f64; 4]>>,
}

/// A served window and how long it covers the present.
#[derive(Debug, Clone)]
struct ServedWindow {
    window: Arc<WindowData>,
    /// When it stops covering the present, or `None` if it never does.
    covers_until: Option<i64>,
}

/// The next window, while it's being prepared.
#[derive(Debug, Default)]
struct Maintenance {
    /// A window built ahead of time, and when it takes over.
    next: Option<(i64, ServedWindow)>,
    /// Failed builds in a row.
    failures: u32,
    /// When to try again after a failure.
    retry_at: Option<i64>,
}

impl Served {
    fn current(&self) -> ServedWindow {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn ready(&self) -> bool {
        let covers_until = self
            .current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .covers_until;
        covers_until.is_none_or(|end| self.clock.now() < end)
    }
}

/// A test's call into a rebuild just after it copies the feeds.
#[cfg(test)]
pub(crate) struct FeedCopyHook(pub(crate) Option<FeedCopyFn>);

/// What a [`FeedCopyHook`] calls.
#[cfg(test)]
pub(crate) type FeedCopyFn = Box<dyn Fn(&TransitState) + Send + Sync>;

#[cfg(test)]
impl core::fmt::Debug for FeedCopyHook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("FeedCopyHook")
    }
}

/// [`TransitState::unbuilt_since`] when every message is in a snapshot built or being built:
/// the largest time, so the oldest message is always the `fetch_min`.
const NOTHING_UNBUILT: i64 = i64::MAX;

#[derive(Debug, Default)]
struct Feeds {
    /// Shared, so a rebuild's copy under the lock is only reference counts.
    inputs: HashMap<(FeedId, FeedKind), Arc<FeedInput>>,
}

#[derive(Debug, Default)]
pub(crate) struct Writer {
    /// Most recently used first.
    windows: Vec<Arc<WindowData>>,
    /// Most recently used first.
    on_demand: Vec<Arc<TransitSnapshot>>,
}

impl TransitState {
    /// Takes ownership of one loaded timetable.
    ///
    /// # Performance
    ///
    /// Checks every stop event once. A window is materialized on first use.
    ///
    /// # Errors
    ///
    /// If `valinor-transit` rejects the file's tables.
    pub fn new(loaded: LoadedTimetable, config: StateConfig) -> Result<Self, StateError> {
        Self::from_set(TimetableSet::single(loaded)?, config)
    }

    /// Takes ownership of several loaded timetables, numbered as one.
    ///
    /// # Performance
    ///
    /// Checks every stop event of every file once, in place.
    /// A window is materialized on first use, from the memory-mapped files.
    ///
    /// # Errors
    ///
    /// If `valinor-transit` rejects a file's tables.
    pub fn from_set(set: TimetableSet, config: StateConfig) -> Result<Self, StateError> {
        Self::build(set, config, None)
    }

    /// Takes ownership of timetables and snaps their stops to a street network.
    ///
    /// New stops in overlays are snapped with `snapper` when each overlay is built.
    ///
    /// # Performance
    ///
    /// Snaps every stop for each travel mode once, which is the slow part of startup.
    ///
    /// # Errors
    ///
    /// If `valinor-transit` rejects a file's tables, or a stop can't be snapped.
    pub fn with_snapper(
        set: TimetableSet,
        config: StateConfig,
        snapper: Box<dyn StopSnapper>,
    ) -> Result<Self, StateError> {
        Self::build(set, config, Some(snapper))
    }

    fn build(
        set: TimetableSet,
        config: StateConfig,
        snapper: Option<Box<dyn StopSnapper>>,
    ) -> Result<Self, StateError> {
        for part in set.parts() {
            part.compiled().check_routable()?;
        }
        let mut feeds = Vec::new();
        for (id, _) in set.feeds() {
            let feed = FeedId::new(id).map_err(|_| {
                StateError::Timetable(valinor_gtfs::DecodeError::InvalidValue {
                    table: "feeds",
                    reason: "a feed has an empty identifier",
                })
            })?;
            feeds.push(feed);
        }
        let base_snaps = match &snapper {
            None => None,
            Some(snapper) => {
                let points = stop_points(&set);
                let walking = snapper.snap_all(TravelMode::Walking, &points)?;
                let cycling = snapper.snap_all(TravelMode::Cycling, &points)?;
                let wheelchair = snapper.snap_all(TravelMode::Wheelchair, &points)?;
                let walking_transfers = snapper.base_transfers(TravelMode::Walking, &walking)?;
                let cycling_transfers = snapper.base_transfers(TravelMode::Cycling, &cycling)?;
                let wheelchair_transfers =
                    snapper.base_transfers(TravelMode::Wheelchair, &wheelchair)?;
                Some(ModeSnaps {
                    walking,
                    cycling,
                    wheelchair,
                    walking_transfers,
                    cycling_transfers,
                    wheelchair_transfers,
                    new_stops: None,
                })
            }
        };
        Ok(Self {
            data: Arc::new(TimetableData {
                set,
                feeds,
                seated: OnceLock::new(),
            }),
            config,
            current: RwLock::new(None),
            writer: Mutex::new(Writer::default()),
            snapper,
            base_snaps,
            feeds: Mutex::new(Feeds::default()),
            feed_generation: AtomicU64::new(0),
            unbuilt_since: AtomicI64::new(NOTHING_UNBUILT),
            #[cfg(test)]
            after_feed_copy: Mutex::new(FeedCopyHook(None)),
            served: None,
        })
    }

    /// Serves windows from files in `cache` from now on, following `clock`, starting with the
    /// window for the clock's present, which this builds (or maps, if its file is there).
    ///
    /// From then on no window is built in a query: a departure on a date outside the window is
    /// refused, and [`Self::maintain_windows`] builds the next window before it's needed.
    /// Other window files of this build and feed set are deleted.
    ///
    /// # Performance
    ///
    /// Builds a window, writing it to disk: seconds to minutes for a planet.
    ///
    /// # Errors
    ///
    /// If no file has service at the clock's present, or the window can't be written.
    pub fn serve_windows(
        &mut self,
        cache: WindowCache,
        clock: Arc<dyn WallClock>,
    ) -> Result<(), StateError> {
        let now = clock.now();
        let current = build_served(&self.data.set, &cache, now)?;
        if let Some(file) = &current.window.file {
            cache.remove_others(&[file]);
        }
        let bounds = part_bounds(&self.data.set);
        *self
            .current
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let writer = self
            .writer
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        writer.windows.clear();
        writer.on_demand.clear();
        self.served = Some(Served {
            cache,
            clock,
            current: RwLock::new(current),
            maintenance: Mutex::new(Maintenance::default()),
            bounds,
        });
        Ok(())
    }

    /// Whether queries can be answered: always, unless windows are served (see
    /// [`Self::serve_windows`]) and the one in service no longer covers the present.
    pub fn is_ready(&self) -> bool {
        self.served.as_ref().is_none_or(Served::ready)
    }

    /// Does what's due for the served windows at the clock's present, and says when to call
    /// again, in POSIX seconds; `None` if windows aren't served or nothing is ever due.
    ///
    /// Swaps in a window built ahead once the current one's end comes; builds the next window
    /// once that end is near ([`NEXT_WINDOW_LEAD_SECONDS`]), and if it fails, logs it and tries
    /// again later, waiting longer after each failure. Queries keep using the current window
    /// meanwhile. [`Self::spawn_window_thread`] calls this in a loop.
    pub fn maintain_windows(&self) -> Option<i64> {
        let served = self.served.as_ref()?;
        let mut maintenance = served
            .maintenance
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = served.clock.now();
        if let Some((at, _)) = &maintenance.next
            && now >= *at
            && let Some((_, next)) = maintenance.next.take()
        {
            self.install(served, next);
        }
        let current = served.current();
        let end = current.covers_until?;
        let due = maintenance.next.is_none()
            && now >= end - NEXT_WINDOW_LEAD_SECONDS
            && maintenance.retry_at.is_none_or(|retry| now >= retry);
        if due {
            // The window for the moment this one ends, or for now if that has passed.
            let target = end.max(now);
            match build_served(&self.data.set, &served.cache, target) {
                Ok(next) => {
                    maintenance.failures = 0;
                    maintenance.retry_at = None;
                    info!(
                        "built the next transit window, {} days, for {target}",
                        next.window.dates.len()
                    );
                    if served.clock.now() >= target {
                        self.install(served, next);
                    } else {
                        maintenance.next = Some((target, next));
                    }
                }
                Err(error) => {
                    maintenance.failures = maintenance.failures.saturating_add(1);
                    let wait = RETRY_FIRST_SECONDS
                        .saturating_mul(1 << maintenance.failures.min(16).saturating_sub(1))
                        .min(RETRY_MAX_SECONDS);
                    maintenance.retry_at = Some(served.clock.now() + wait);
                    warn!(
                        "couldn't build the next transit window (attempt {}), trying again in                          {wait} s: {error}",
                        maintenance.failures
                    );
                }
            }
        }
        let current = served.current();
        let end = current.covers_until?;
        Some(match (&maintenance.next, maintenance.retry_at) {
            (Some((at, _)), _) => *at,
            (None, Some(retry)) => retry,
            (None, None) => end - NEXT_WINDOW_LEAD_SECONDS,
        })
    }

    /// Puts `next` in service, retires the window it replaces, and publishes a snapshot of it.
    fn install(&self, served: &Served, next: ServedWindow) {
        let old = core::mem::replace(
            &mut *served
                .current
                .write()
                .unwrap_or_else(PoisonError::into_inner),
            next,
        );
        if let Some(file) = &old.window.file {
            file.retire();
        }
        drop(old);
        info!("swapped in the next transit window");
        // At once, so the old window's file can go as soon as in-flight queries finish.
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = self.rebuild(&mut writer, served.clock.now()) {
            warn!("couldn't publish a snapshot of the new transit window: {error}");
        }
    }

    /// Starts a thread that calls [`Self::maintain_windows`] whenever it's due, for as long as
    /// this state exists. Does nothing unless windows are served.
    ///
    /// # Errors
    ///
    /// If the thread can't be started.
    pub fn spawn_window_thread(self: &Arc<Self>) -> std::io::Result<()> {
        let Some(served) = &self.served else {
            return Ok(());
        };
        let clock = Arc::clone(&served.clock);
        let state = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("transit-windows".to_owned())
            .spawn(move || {
                while let Some(state) = state.upgrade() {
                    let wake = state.maintain_windows();
                    drop(state);
                    clock.sleep_until(wake.unwrap_or(i64::MAX));
                }
            })?;
        Ok(())
    }

    /// The window in service, when windows are served.
    #[cfg(test)]
    pub(crate) fn served_window(&self) -> Option<Arc<WindowData>> {
        Some(self.served.as_ref()?.current().window)
    }

    /// The loaded timetables.
    pub fn timetables(&self) -> &TimetableSet {
        &self.data.set
    }

    /// The feeds this timetable can take real-time data for.
    pub fn feeds(&self) -> &[FeedId] {
        &self.data.feeds
    }

    /// Replaces what is known about one feed.
    ///
    /// Undecodable bytes replace the feed's previous message: the feed then falls back to the
    /// schedule and reports why, so a rider is never shown an old update as if it were current.
    /// Neither happens until the next rebuild, which [`Self::pin`] does itself if needed
    /// (see [`StateConfig::max_feed_lag`]). It doesn't wait for a rebuild in flight.
    ///
    /// # Errors
    ///
    /// If the feed isn't in the compiled timetable.
    pub fn ingest(&self, update: FeedUpdate<'_>) -> Result<IngestOutcome, StateError> {
        self.ingest_with_expiry(update, None)
    }

    /// Ingests a message with an independent absolute cache expiry (POSIX seconds).
    ///
    /// # Errors
    ///
    /// As [`Self::ingest`].
    pub fn ingest_with_expiry(
        &self,
        update: FeedUpdate<'_>,
        expires_at: Option<i64>,
    ) -> Result<IngestOutcome, StateError> {
        self.store_update(update, expires_at)
    }

    /// [`Self::ingest`] and [`Self::refresh`] as one step.
    ///
    /// Queries in the meantime keep serving the previous snapshot, since the rebuild holds
    /// the writer from the moment the new bytes arrive.
    ///
    /// # Errors
    ///
    /// If the feed isn't in the compiled timetable. A rebuild failure is in the result:
    /// by then the bytes have been stored.
    pub fn ingest_and_refresh(
        &self,
        update: FeedUpdate<'_>,
        now: i64,
    ) -> Result<IngestAndRefresh, StateError> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = self.store_update(update, None)?;
        let snapshot = self.rebuild(&mut writer, now);
        Ok(IngestAndRefresh { outcome, snapshot })
    }

    fn store_update(
        &self,
        update: FeedUpdate<'_>,
        expires_at: Option<i64>,
    ) -> Result<IngestOutcome, StateError> {
        let feed = self
            .data
            .feeds
            .iter()
            .find(|feed| feed.as_str() == update.feed)
            .cloned()
            .ok_or_else(|| StateError::UnknownFeed(update.feed.to_owned()))?;
        let key = (feed.clone(), update.kind);
        // Decoded before taking the lock, which only guards the map.
        let input = update.bytes.map(|bytes| {
            let mut input =
                FeedInput::from_bytes_with(feed, update.kind, bytes, self.config.feed_limits);
            input.received_at = Some(update.received_at);
            input.expires_at = expires_at;
            if let Some(stale_after) = update.stale_after {
                input.stale_after = stale_after;
            }
            input
        });
        let mut feeds = self.feeds.lock().unwrap_or_else(PoisonError::into_inner);
        let mut input = input;
        if let (Some(limit), Some(input)) = (self.config.max_stored_feed_bytes, &mut input) {
            // What the others hold; the message this one replaces is on its way out.
            let others = feeds
                .inputs
                .iter()
                .filter(|(stored, _)| **stored != key)
                .map(|(_, stored)| stored_bytes(stored))
                .fold(0, usize::saturating_add);
            if others.saturating_add(stored_bytes(input)) > limit {
                input.decoded = Err(DecodeError::TooLarge {
                    what: "stored feeds' decoded bytes",
                    limit,
                });
            }
        }
        let outcome = match &input {
            None => IngestOutcome::Cleared,
            Some(input) => match &input.decoded {
                Ok(_) => IngestOutcome::Accepted,
                Err(error) => IngestOutcome::Undecodable(error.clone()),
            },
        };
        match input {
            None => {
                feeds.inputs.remove(&key);
            }
            Some(input) => {
                feeds.inputs.insert(key, Arc::new(input));
            }
        }
        self.unbuilt_since
            .fetch_min(update.received_at, Ordering::AcqRel);
        // Inside the lock, so a rebuild reads feeds no older than the generation it records.
        self.feed_generation.fetch_add(1, Ordering::Release);
        Ok(outcome)
    }

    /// Rebuilds and publishes a snapshot for `now` from the current feeds.
    ///
    /// Call this after [`Self::ingest`] from a background thread so queries don't pay for it,
    /// or use [`Self::ingest_and_refresh`].
    ///
    /// # Errors
    ///
    /// If `now` is outside the timetable's coverage, or building fails.
    pub fn refresh(&self, now: i64) -> Result<Arc<TransitSnapshot>, StateError> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        self.rebuild(&mut writer, now)
    }

    /// Rebuilds and publishes a snapshot for `now` if the current one is out of date, as a
    /// pin would, and returns it; `None` if the current one is up to date.
    ///
    /// For a background thread to call every few seconds with [`StateConfig::max_feed_lag`]:
    /// it applies every message ingested since the last rebuild at once, and also catches up
    /// with a rolled-over date or a feed gone stale before a query would have to.
    /// Does nothing while windows are served but none is ready.
    ///
    /// # Errors
    ///
    /// If `now` is outside the timetable's coverage, or building fails.
    pub fn catch_up(&self, now: i64) -> Result<Option<Arc<TransitSnapshot>>, StateError> {
        if !self.is_ready() {
            return Ok(None);
        }
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(current) = self.read_current()
            && !self.is_out_of_date(&current, now)
        {
            return Ok(None);
        }
        self.rebuild(&mut writer, now).map(Some)
    }

    /// The snapshot for `now`, rebuilt first if it is out of date.
    ///
    /// A snapshot is out of date if a feed changed, a feed's freshness flipped,
    /// or the service date rolled over. A query calls this once and keeps the `Arc`.
    ///
    /// # Errors
    ///
    /// If `now` is outside the timetable's coverage and no snapshot covers it.
    pub fn pin(&self, now: i64) -> Result<Arc<TransitSnapshot>, StateError> {
        if !self.is_ready() {
            return Err(StateError::NotReady);
        }
        let current = self.read_current();
        if let Some(snapshot) = &current
            && !self.is_out_of_date(snapshot, now)
        {
            return Ok(Arc::clone(snapshot));
        }
        // Behind only on feed bytes, and not by long: a background rebuild will catch it up.
        if let Some(snapshot) = &current
            && self.feed_lag_allowed(now)
            && !self.is_wrong_at(snapshot, now)
        {
            return Ok(Arc::clone(snapshot));
        }
        let mut writer = match self.writer.try_lock() {
            Ok(writer) => writer,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                // A rebuild is running. If this snapshot is only behind on feed bytes,
                // that rebuild will catch it up, and a query needn't wait for it.
                if let Some(snapshot) = current
                    && !self.is_wrong_at(&snapshot, now)
                {
                    return Ok(snapshot);
                }
                self.writer.lock().unwrap_or_else(PoisonError::into_inner)
            }
        };
        // Somebody else may have rebuilt while we waited for the mutex.
        if let Some(current) = self.read_current()
            && !self.is_out_of_date(&current, now)
        {
            return Ok(current);
        }
        self.rebuild(&mut writer, now)
    }

    /// The snapshot for a query departing between two POSIX times.
    ///
    /// Usually this is the current snapshot. A departure on another date gets a window of its
    /// own, with the same feeds applied, so alerts for that date still take effect.
    ///
    /// # Errors
    ///
    /// If the departure is outside the timetable's coverage, or building fails.
    pub fn pin_for_departure(
        &self,
        now: i64,
        earliest: i64,
        latest: i64,
    ) -> Result<Arc<TransitSnapshot>, StateError> {
        if self.served.is_some() {
            return self.pin_served_departure(now, earliest, None);
        }
        let needed = required_dates(&self.data.set, earliest, latest)?;
        match self.pin(now) {
            Ok(current) if current.window.covers(&needed) => return Ok(current),
            // `now` may legitimately be outside the feed; the departure isn't.
            Ok(_) | Err(StateError::DateNotCovered(_)) => {}
            Err(error) => return Err(error),
        }
        self.pin_on_demand(now, needed)
    }

    /// [`Self::pin_for_departure`], for a request departing from somewhere in particular.
    ///
    /// When windows are served, the departure's service date in the files `from` names must be
    /// in the window, or it's refused; in [`Self::pin_for_departure`], every file's must.
    /// Otherwise this is [`Self::pin_for_departure`].
    ///
    /// # Errors
    ///
    /// As [`Self::pin_for_departure`], and [`StateError::OutOfWindow`].
    pub fn pin_departing(
        &self,
        now: i64,
        earliest: i64,
        latest: i64,
        from: Departing<'_>,
    ) -> Result<Arc<TransitSnapshot>, StateError> {
        let Some(served) = &self.served else {
            return self.pin_for_departure(now, earliest, latest);
        };
        let parts: Vec<usize> = match from {
            Departing::Near(place) => served
                .bounds
                .iter()
                .enumerate()
                .filter(|(_, bounds)| bounds.is_some_and(|b| near(b, place)))
                .map(|(part, _)| part)
                .collect(),
            Departing::InFeed(feed) => self
                .data
                .set
                .part_of_feed(feed)
                .map(|part| part.index())
                .into_iter()
                .collect(),
        };
        self.pin_served_departure(now, earliest, Some(&parts))
    }

    /// The served window's snapshot, if the departure's service date in `parts` (every file
    /// with `None`) is in it.
    fn pin_served_departure(
        &self,
        now: i64,
        earliest: i64,
        parts: Option<&[usize]>,
    ) -> Result<Arc<TransitSnapshot>, StateError> {
        if !any_service_at(&self.data.set, earliest) {
            return Err(StateError::DateNotCovered(earliest));
        }
        let snapshot = self.pin(now)?;
        if let Some(date) = outside_dates(&self.data.set, &snapshot.window.dates, earliest, parts) {
            return Err(out_of_window(date));
        }
        Ok(snapshot)
    }

    /// The snapshot for a query about the trips of one service date.
    ///
    /// Usually this is the current snapshot, whose window has yesterday's, today's, and
    /// tomorrow's trips. Another date gets a window around it of its own, as a departure on
    /// that date would in [`Self::pin_for_departure`], with the same feeds applied.
    ///
    /// # Errors
    ///
    /// If no compiled timetable has the date, or building fails.
    pub fn pin_for_service_date(
        &self,
        now: i64,
        date: ServiceDate,
    ) -> Result<Arc<TransitSnapshot>, StateError> {
        if self.served.is_some() {
            let snapshot = self.pin(now)?;
            if !snapshot.window.covers(&[date]) {
                return Err(out_of_window(date));
            }
            return Ok(snapshot);
        }
        match self.pin(now) {
            Ok(current) if current.window.covers(&[date]) => return Ok(current),
            Ok(_) | Err(StateError::DateNotCovered(_)) => {}
            Err(error) => return Err(error),
        }
        let needed = dates_of_service_day(&self.data.set, date);
        if !needed.contains(&date) {
            let named = calendar_date(date).map_or_else(|| date.to_string(), |d| d.to_string());
            return Err(StateError::ServiceDateNotCovered(named));
        }
        self.pin_on_demand(now, needed)
    }

    /// A snapshot of a window of `needed` dates other than the current one: a cached one with
    /// the current feeds, or a new one.
    fn pin_on_demand(
        &self,
        now: i64,
        needed: Vec<ServiceDate>,
    ) -> Result<Arc<TransitSnapshot>, StateError> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        // A cached snapshot is reused if no message has arrived since it was built, or, with a
        // feed lag, if it was built so recently that any it lacks are younger than the lag.
        let generation = self.feed_generation.load(Ordering::Acquire);
        let max_lag = self.config.max_feed_lag;
        if let Some(position) = writer.on_demand.iter().position(|snapshot| {
            snapshot.window.dates == needed
                && (snapshot.feed_generation == generation
                    || max_lag.is_some_and(|max| now.saturating_sub(snapshot.built_at) < max))
                && !Self::stale_flipped(snapshot, now)
        }) {
            let found = writer.on_demand.remove(position);
            writer.on_demand.insert(0, Arc::clone(&found));
            return Ok(found);
        }
        let window = self.window(&mut writer, needed)?;
        let built = Arc::new(self.build_snapshot(window, None, now, false)?);
        writer.on_demand.insert(0, Arc::clone(&built));
        writer.on_demand.truncate(ON_DEMAND_CACHE_SIZE);
        Ok(built)
    }

    /// The latest real-time state of one vehicle, by its feed and vehicle ID.
    ///
    /// # Errors
    ///
    /// If `now` is outside the timetable's coverage, or building a snapshot fails.
    pub fn vehicle(&self, now: i64, feed: &str, id: &str) -> Result<VehicleUpdate, StateError> {
        let snapshot = self.pin(now)?;
        Ok(vehicle_update(&snapshot, now, feed, id))
    }

    fn read_current(&self) -> Option<Arc<TransitSnapshot>> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether a pin may serve a snapshot behind on feed bytes at `now`; see
    /// [`StateConfig::max_feed_lag`].
    fn feed_lag_allowed(&self, now: i64) -> bool {
        let Some(max) = self.config.max_feed_lag else {
            return false;
        };
        let since = self.unbuilt_since.load(Ordering::Acquire);
        since == NOTHING_UNBUILT || now.saturating_sub(since) < max
    }

    fn is_out_of_date(&self, snapshot: &TransitSnapshot, now: i64) -> bool {
        snapshot.feed_generation != self.feed_generation.load(Ordering::Acquire)
            || self.is_wrong_at(snapshot, now)
    }

    /// Whether a snapshot is wrong at `now`, rather than only behind the newest feed bytes.
    ///
    /// A served window is wrong once another is in service; otherwise a window is wrong once
    /// the dates around `now` differ from those it was built for.
    fn is_wrong_at(&self, snapshot: &TransitSnapshot, now: i64) -> bool {
        let window_wrong = match &self.served {
            Some(served) => !Arc::ptr_eq(&snapshot.window, &served.current().window),
            None => {
                snapshot.center.as_deref() != Some(dates_around(&self.data.set, now).as_slice())
            }
        };
        window_wrong || Self::stale_flipped(snapshot, now)
    }

    /// Whether any feed's staleness differs at `now` from what the snapshot applied.
    fn stale_flipped(snapshot: &TransitSnapshot, now: i64) -> bool {
        snapshot
            .rider
            .feed_status()
            .iter()
            .any(|status| status.aged_to(snapshot.built_at, now).stale != status.stale)
    }

    fn rebuild(&self, writer: &mut Writer, now: i64) -> Result<Arc<TransitSnapshot>, StateError> {
        let (window, center) = if let Some(served) = &self.served {
            (served.current().window, None)
        } else {
            let center = dates_around(&self.data.set, now);
            if center.is_empty() {
                return Err(StateError::DateNotCovered(now));
            }
            (self.window(writer, center.clone())?, Some(center))
        };
        let built = Arc::new(self.build_snapshot(window, center, now, true)?);
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&built));
        Ok(built)
    }

    fn window(
        &self,
        writer: &mut Writer,
        dates: Vec<valinor_transit::ServiceDate>,
    ) -> Result<Arc<WindowData>, StateError> {
        if let Some(position) = writer.windows.iter().position(|w| w.dates == dates) {
            let window = writer.windows.remove(position);
            writer.windows.insert(0, Arc::clone(&window));
            return Ok(window);
        }
        let window = Arc::new(WindowData::materialize(&self.data.set, dates)?);
        writer.windows.insert(0, Arc::clone(&window));
        writer.windows.truncate(WINDOW_CACHE_SIZE);
        Ok(window)
    }

    /// Builds a snapshot of the feeds as they are now. The caller holds the writer.
    ///
    /// For the snapshot to be published (`publishes`), the feeds' unbuilt mark moves to the
    /// first message after the copy, and back if the build fails.
    fn build_snapshot(
        &self,
        window: Arc<WindowData>,
        center: Option<Vec<valinor_transit::ServiceDate>>,
        now: i64,
        publishes: bool,
    ) -> Result<TransitSnapshot, StateError> {
        let (shared, feed_generation, taken) = {
            let feeds = self.feeds.lock().unwrap_or_else(PoisonError::into_inner);
            // Together, so the generation and mark are those of these very feeds.
            let taken = if publishes {
                self.unbuilt_since.swap(NOTHING_UNBUILT, Ordering::AcqRel)
            } else {
                NOTHING_UNBUILT
            };
            (
                feeds_in_order(&feeds.inputs),
                self.feed_generation.load(Ordering::Acquire),
                taken,
            )
        };
        #[cfg(test)]
        if let Some(hook) = self
            .after_feed_copy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .as_ref()
        {
            hook(self);
        }
        let built = self.build_from(&shared, window, center, now, feed_generation);
        if built.is_err() {
            // Not built after all: those messages are still waiting.
            self.unbuilt_since.fetch_min(taken, Ordering::AcqRel);
        }
        built
    }

    fn build_from(
        &self,
        shared: &[Arc<FeedInput>],
        window: Arc<WindowData>,
        center: Option<Vec<valinor_transit::ServiceDate>>,
        now: i64,
        feed_generation: u64,
    ) -> Result<TransitSnapshot, StateError> {
        let lookup = CompiledLookup::new(&self.data, &window);
        // The builder reads the stored messages where they are: a national feed is too large
        // to copy for every rebuild.
        let overlay = build_overlay(
            &lookup,
            Arc::clone(&window.base),
            shared,
            now,
            self.config.overlay,
        )?;
        let snaps = match (&self.base_snaps, &self.snapper) {
            (Some(base), Some(snapper)) => {
                Some(base.with_new_stops(snapper.as_ref(), &overlay.new_stops)?)
            }
            _ => None,
        };
        Ok(TransitSnapshot {
            data: Arc::clone(&self.data),
            window,
            snapshot: overlay.snapshot,
            rider: overlay.rider,
            new_stops: overlay.new_stops,
            stats: overlay.stats,
            built_at: now,
            snaps,
            center,
            feed_generation,
        })
    }
}

/// The served window for the moment `at`: yesterday, today, and tomorrow in each file.
fn build_served(
    set: &TimetableSet,
    cache: &WindowCache,
    at: i64,
) -> Result<ServedWindow, StateError> {
    let dates = dates_around(set, at);
    if dates.is_empty() {
        return Err(StateError::DateNotCovered(at));
    }
    let window = Arc::new(WindowData::materialize_in(set, dates, cache)?);
    Ok(ServedWindow {
        covers_until: coverage_end(set, &window.dates, at),
        window,
    })
}

/// The refusal of a departure on `date`.
fn out_of_window(date: ServiceDate) -> StateError {
    StateError::OutOfWindow(
        civil_date_of(date).map_or_else(|_| date.to_string(), |d| d.to_string()),
    )
}

/// Each file's stops' `[south, west, north, east]`, or `None` if none has a place.
fn part_bounds(set: &TimetableSet) -> Vec<Option<[f64; 4]>> {
    set.parts()
        .map(|part| {
            let compiled = part.compiled();
            let count = u32::try_from(compiled.stop_count()).unwrap_or(u32::MAX);
            (0..count)
                .filter_map(|raw| compiled.stop(StopId::new(raw))?.coordinate)
                .fold(None, |bounds: Option<[f64; 4]>, at| {
                    let [south, west, north, east] =
                        bounds.unwrap_or([at.lat, at.lon, at.lat, at.lon]);
                    Some([
                        south.min(at.lat),
                        west.min(at.lon),
                        north.max(at.lat),
                        east.max(at.lon),
                    ])
                })
        })
        .collect()
}

/// Whether `place` is within [`NEAR_PADDING_DEGREES`] of `bounds`.
fn near([south, west, north, east]: [f64; 4], place: LatLon) -> bool {
    let pad = NEAR_PADDING_DEGREES;
    (south - pad..=north + pad).contains(&place.lat)
        && (west - pad..=east + pad).contains(&place.lon)
}

/// Every static stop's coordinates as `(lon, lat)`, by the set's stop number.
///
/// A stop with no coordinates is at `(0, 0)`, where no tile set has a street, so it stays
/// unsnapped; the table keeps its numbering.
pub(crate) fn stop_points(set: &TimetableSet) -> Vec<(f64, f64)> {
    let mut points = Vec::with_capacity(set.stop_count());
    for part in set.parts() {
        let count = u32::try_from(part.compiled().stop_count()).unwrap_or(u32::MAX);
        points.extend((0..count).map(|raw| {
            part.compiled()
                .stop(StopId::new(raw))
                .and_then(|info| info.coordinate)
                .map_or((0.0, 0.0), |coordinate| (coordinate.lon, coordinate.lat))
        }));
    }
    points
}

/// The feeds in a stable order, so overlays and statuses are deterministic.
/// The memory a stored message holds; one that didn't decode holds none.
fn stored_bytes(input: &FeedInput) -> usize {
    input
        .decoded
        .as_ref()
        .map_or(0, valinor_gtfs_rt::DecodedFeed::decoded_bytes)
}

fn feeds_in_order(feeds: &HashMap<(FeedId, FeedKind), Arc<FeedInput>>) -> Vec<Arc<FeedInput>> {
    let mut inputs: Vec<(&FeedId, u8, &Arc<FeedInput>)> = feeds
        .iter()
        .map(|((feed, kind), input)| (feed, kind_rank(*kind), input))
        .collect();
    inputs.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    inputs
        .into_iter()
        .map(|(_, _, input)| Arc::clone(input))
        .collect()
}

/// A stable order for feed kinds, which have no natural one.
fn kind_rank(kind: FeedKind) -> u8 {
    match kind {
        FeedKind::TripUpdates => 0,
        FeedKind::VehiclePositions => 1,
        FeedKind::Alerts => 2,
        FeedKind::Combined => 3,
    }
}
