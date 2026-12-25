//! The query API: one request over one pinned snapshot, answered as rider-facing journeys.

use core::error::Error;

use valinor_gtfs::LatLon;
use valinor_transit::{
    RouteAttributes, RouteFilter, Router, SearchError, Seconds, StopId, StopTable, Time,
    TransferSearch, TransitQuery,
};
use valinor_walk::transfer_tile::TransferMode;

use crate::error::PlanError;
use crate::response::{
    JourneyStart, NoJourneysReason, PlanResponse, WalkPath, build_response, empty_response,
};
use crate::state::{Departing, TransitSnapshot, TransitState};

/// The longest departure window a query may ask for.
///
/// A profile's cost grows with its window, and a window spanning days has no rider-facing use.
pub const MAX_DEPARTURE_WINDOW_SECONDS: u32 = 24 * 3600;

/// How a rider travels between transit legs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TravelMode {
    /// On foot; all routes may be ridden.
    #[default]
    Walking,
    /// With a bicycle on board, requiring explicit permission.
    Cycling,
    /// Also include buses whose agency publishes no bus bike rules.
    /// The client must warn the rider when permission is unknown.
    CyclingWithUnknownBusPolicy,
    /// Allow unknown bike policy on any trip, with a warning.
    CyclingWithUnknownPolicy,
    /// In a wheelchair: only trips and stops not marked inaccessible may be used.
    Wheelchair,
}

impl TravelMode {
    pub(crate) fn route_filter(self) -> RouteFilter {
        match self {
            Self::Walking => RouteFilter::ALL,
            Self::Cycling => RouteFilter::requiring(RouteAttributes::BIKES_ALLOWED),
            Self::CyclingWithUnknownBusPolicy => RouteFilter::CYCLING_WITH_UNKNOWN_BUS_POLICY,
            Self::CyclingWithUnknownPolicy => RouteFilter::CYCLING_WITH_UNKNOWN_POLICY,
            Self::Wheelchair => RouteFilter::WHEELCHAIR,
        }
    }

    /// Boarding policy never changes the street search or transfer tables.
    pub(crate) fn transfer_mode(self) -> TransferMode {
        match self {
            Self::Walking => TransferMode::Walking,
            Self::Cycling | Self::CyclingWithUnknownBusPolicy | Self::CyclingWithUnknownPolicy => {
                TransferMode::Cycling
            }
            Self::Wheelchair => TransferMode::Wheelchair,
        }
    }

    /// The name used in response JSON.
    pub(crate) fn name(self) -> &'static str {
        self.transfer_mode().as_str()
    }
}

/// Knobs a query sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitOptions {
    /// The most trips a journey may use; at most [`valinor_transit::MAX_TRIPS`].
    pub max_trips: u8,
    /// The longest access or egress leg to consider, in seconds.
    pub max_walk_seconds: u32,
    /// Which other departures each ride lists; see [`DepartureRange`].
    pub departures: DepartureRange,
}

impl Default for TransitOptions {
    fn default() -> Self {
        Self {
            max_trips: 8,
            max_walk_seconds: 1800,
            departures: DepartureRange::default(),
        }
    }
}

/// The most departures a ride may list on either side of its own; see [`DepartureRange`].
pub const MAX_RANGE_DEPARTURES: u8 = 10;

/// Which other departures between a ride's two stops each ride lists, around the one the journey
/// takes: of any route that serves the boarding stop and then the alighting stop.
///
/// A ride lists up to `before` departures leaving its boarding stop before its own,
/// and up to `after` leaving after it, no further from its own than the two bounds.
/// Zero on both sides lists none, not even the ride's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepartureRange {
    /// The most departures before the ride's own; at most [`MAX_RANGE_DEPARTURES`].
    pub before: u8,
    /// The most departures after the ride's own; at most [`MAX_RANGE_DEPARTURES`].
    pub after: u8,
    /// How long before the ride's own departure to look, in seconds.
    pub before_seconds: u32,
    /// How long after the ride's own departure to look, in seconds.
    pub after_seconds: u32,
}

impl DepartureRange {
    /// A range that lists nothing.
    pub const NONE: Self = Self {
        before: 0,
        after: 0,
        before_seconds: 0,
        after_seconds: 0,
    };

    /// Whether this range lists anything at all.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.before == 0 && self.after == 0
    }
}

impl Default for DepartureRange {
    /// Two before and six after, within an hour before and two hours after.
    fn default() -> Self {
        Self {
            before: 2,
            after: 6,
            before_seconds: 3600,
            after_seconds: 2 * 3600,
        }
    }
}

/// One planning question.
#[derive(Debug, Clone, Copy)]
pub struct TransitRequest {
    /// Where the rider starts.
    pub origin: LatLon,
    /// Where the rider is going.
    pub destination: LatLon,
    /// The start of the departure window, in POSIX seconds.
    pub departure: i64,
    /// The length of the departure window, in seconds; see [`Self::new`] for the default.
    pub window_seconds: u32,
    /// Knobs for the search.
    pub options: TransitOptions,
    /// How the rider travels between transit legs.
    pub mode: TravelMode,
    /// The moment the query runs, in POSIX seconds.
    pub now: i64,
}

impl TransitRequest {
    /// A request with a 60-minute window and default options.
    pub fn new(origin: LatLon, destination: LatLon, departure: i64, now: i64) -> Self {
        Self {
            origin,
            destination,
            departure,
            window_seconds: 3600,
            options: TransitOptions::default(),
            mode: TravelMode::Walking,
            now,
        }
    }
}

/// What an [`AccessEgressSearch`] is asked.
#[derive(Debug, Clone, Copy)]
pub struct AccessEgressRequest<'a> {
    /// Where the rider starts.
    pub origin: LatLon,
    /// Where the rider is going.
    pub destination: LatLon,
    /// How the rider travels.
    pub mode: TravelMode,
    /// The pinned state, for its stop numbering and locations.
    pub snapshot: &'a TransitSnapshot,
}

/// What an [`AccessEgressSearch`] is asked for an access table alone,
/// as a nearby-departures query asks: where a rider can walk to from one place.
#[derive(Debug, Clone, Copy)]
pub struct AccessRequest<'a> {
    /// Where the rider starts.
    pub origin: LatLon,
    /// How the rider travels.
    pub mode: TravelMode,
    /// The pinned state, for its stop numbering and locations.
    pub snapshot: &'a TransitSnapshot,
}

/// What an [`AccessEgressSearch`] is asked for an egress table alone,
/// as a plan from a ride the rider is on asks: where a rider can get to the destination from.
#[derive(Debug, Clone, Copy)]
pub struct EgressRequest<'a> {
    /// Where the rider is going.
    pub destination: LatLon,
    /// How the rider travels.
    pub mode: TravelMode,
    /// The pinned state, for its stop numbering and locations.
    pub snapshot: &'a TransitSnapshot,
}

/// Stop tables for one query.
#[derive(Debug, Clone)]
pub struct AccessEgressTables {
    /// Seconds from the origin to each stop.
    pub access: StopTable,
    /// Seconds from each stop to the destination.
    pub egress: StopTable,
    /// How a direct trip without transit fared, for comparison.
    pub direct: DirectSearch,
}

/// The outcome of a direct street search for the whole trip.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DirectSearch {
    /// Found: this many seconds.
    Found(Seconds),
    /// The search ran and the streets don't connect the two ends.
    NoRoute,
    /// The search didn't run, because it would take longer than transit could ever matter.
    #[default]
    NotSearched,
    /// The search ran into a problem; the plan is still valid without the comparison.
    Failed(String),
}

/// A part of answering a query, so that a caller can see where the time goes.
///
/// A probe hears each stage as it begins; what runs until the next one belongs to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PlanStage {
    /// Pinning a snapshot, taking a search worker, and building trip options.
    Setup,
    /// Correlating the origin and destination to the streets.
    Locate,
    /// The access table, from the origin to every stop.
    AccessTable,
    /// The egress table, from every stop to the destination.
    EgressTable,
    /// The direct street route for the whole trip.
    DirectRoute,
    /// The transit search over the access and egress tables.
    Search,
    /// Reconstructing an access or egress leg from a table's labels.
    DrawAccessEgress,
    /// Searching a transfer again, to draw it, and reconstructing its leg.
    DrawTransfer,
    /// Thor building a walking leg's trip, including its encoded polyline.
    ThorTrip,
    /// Ilúvatar narrating a walking leg.
    Narrate,
    /// Turning a narrated leg into a response's walk path.
    ConvertWalkPath,
    /// A ride's stops, alerts, and route details.
    TransitLeg,
    /// Encoding a ride's shape.
    TransitShape,
    /// Finding a ride's other departures, and describing them.
    Departures,
    /// Assembling journeys from their legs, and the rest of the response.
    Assemble,
    /// Returning the search worker to its pool.
    Release,
}

/// Computes access and egress tables, once per query, and expands walking legs for the response.
///
/// A table must cover every stop riders could use: the search doesn't walk between it and the
/// first boarding, or between the last alighting and the destination.
/// `valinor-walk` implements this over tiles ([`crate::StreetPlanner`]); tests use a
/// straight-line search. The expansion methods run after the journeys are found.
pub trait AccessEgressSearch {
    /// A failure of the search itself.
    type Error: Error + 'static;

    /// Notes that the work from here on belongs to `stage`. By default, nothing listens.
    fn enter_stage(&self, _stage: PlanStage) {}

    /// The transfer search's resolved walk, which [`Self::transfer_path`] expands.
    type Walk;

    /// Computes the tables for one request.
    ///
    /// # Errors
    ///
    /// Only for failures of the search; check `interrupt` and return an empty table to stop.
    fn tables(
        &mut self,
        request: &AccessEgressRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<AccessEgressTables, Self::Error>;

    /// Computes the access table alone, by the same search as [`Self::tables`]'s.
    ///
    /// By default this computes both tables, the destination being the origin, and keeps the
    /// access; a search whose egress or direct search costs anything should override it.
    ///
    /// # Errors
    ///
    /// As [`Self::tables`].
    fn access_table(
        &mut self,
        request: &AccessRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<StopTable, Self::Error> {
        let both = AccessEgressRequest {
            origin: request.origin,
            destination: request.origin,
            mode: request.mode,
            snapshot: request.snapshot,
        };
        Ok(self.tables(&both, interrupt)?.access)
    }

    /// Computes the egress table alone, by the same search as [`Self::tables`]'s.
    ///
    /// By default this computes both tables, the origin being the destination, and keeps the
    /// egress; a search whose access or direct search costs anything should override it.
    /// [`Self::egress_path`] then draws from this table's search.
    ///
    /// # Errors
    ///
    /// As [`Self::tables`].
    fn egress_table(
        &mut self,
        request: &EgressRequest<'_>,
        interrupt: &dyn Fn() -> bool,
    ) -> Result<StopTable, Self::Error> {
        let both = AccessEgressRequest {
            origin: request.destination,
            destination: request.destination,
            mode: request.mode,
            snapshot: request.snapshot,
        };
        Ok(self.tables(&both, interrupt)?.egress)
    }

    /// Takes back a table this search returned, once the query is done with it, so that a
    /// later query can fill it again rather than make a new one. By default, drops it.
    fn recycle_table(&mut self, _table: StopTable) {}

    /// The walking path from the origin to `stop`, or `None` if it has none to show.
    ///
    /// # Errors
    ///
    /// If the path can't be expanded.
    fn access_path(
        &mut self,
        _request: &AccessEgressRequest<'_>,
        _stop: StopId,
    ) -> Result<Option<WalkPath>, Self::Error> {
        Ok(None)
    }

    /// The walking path from `stop` to the destination, or `None` if it has none to show.
    ///
    /// # Errors
    ///
    /// If the path can't be expanded.
    fn egress_path(
        &mut self,
        _request: &AccessEgressRequest<'_>,
        _stop: StopId,
    ) -> Result<Option<WalkPath>, Self::Error> {
        Ok(None)
    }

    /// How long a transfer's walk itself takes, or `None` when the search can't say.
    ///
    /// A transfer's cost in a journey can be longer, by the stops' transfer times;
    /// the rest of that cost is waiting at the boarding stop.
    fn transfer_seconds(&self, _walk: &Self::Walk) -> Option<u32> {
        None
    }

    /// The walking path of a transfer between two stops, or `None` if it has none to show.
    ///
    /// # Errors
    ///
    /// If the path can't be expanded.
    fn transfer_path(
        &mut self,
        _request: &AccessEgressRequest<'_>,
        _walk: &Self::Walk,
        _from: StopId,
        _to: StopId,
    ) -> Result<Option<WalkPath>, Self::Error> {
        Ok(None)
    }
}

/// Checks a request and returns the last departure of its window.
pub(crate) fn validated_latest<T, A>(request: &TransitRequest) -> Result<i64, PlanError<T, A>>
where
    T: Error + 'static,
    A: Error + 'static,
{
    if request.window_seconds > MAX_DEPARTURE_WINDOW_SECONDS {
        return Err(PlanError::InvalidRequest("the window is longer than a day"));
    }
    if !coordinates_are_valid(request.origin) || !coordinates_are_valid(request.destination) {
        return Err(PlanError::InvalidRequest(
            "a coordinate is not a valid latitude and longitude",
        ));
    }
    if request.options.max_trips == 0 || request.options.max_trips > valinor_transit::MAX_TRIPS {
        return Err(PlanError::InvalidRequest("max_trips is out of range"));
    }
    validated_range(request.options.departures)?;
    request
        .departure
        .checked_add(i64::from(request.window_seconds))
        .ok_or(PlanError::InvalidRequest("the departure is out of range"))
}

/// Checks that a departure range lists no more, and looks no further, than a query may ask.
pub(crate) fn validated_range<T, A>(range: DepartureRange) -> Result<(), PlanError<T, A>>
where
    T: Error + 'static,
    A: Error + 'static,
{
    if range.before > MAX_RANGE_DEPARTURES || range.after > MAX_RANGE_DEPARTURES {
        return Err(PlanError::InvalidRequest(
            "a departure range lists more than ten departures on one side",
        ));
    }
    if range.before_seconds > MAX_DEPARTURE_WINDOW_SECONDS
        || range.after_seconds > MAX_DEPARTURE_WINDOW_SECONDS
    {
        return Err(PlanError::InvalidRequest(
            "a departure range looks further than a day",
        ));
    }
    Ok(())
}

/// Answers a request over one pinned snapshot, pinning it first.
///
/// # Errors
///
/// If the request is invalid, `interrupt` asks to stop, or a search fails.
pub fn plan<T, A>(
    state: &TransitState,
    router: &mut Router<T>,
    access_egress: &mut A,
    request: &TransitRequest,
    interrupt: &dyn Fn() -> bool,
) -> Result<PlanResponse, PlanError<T::Error, A::Error>>
where
    T: TransferSearch,
    A: AccessEgressSearch<Walk = T::Walk>,
{
    let latest_unix = validated_latest(request)?;
    let snapshot = state.pin_departing(
        request.now,
        request.departure,
        latest_unix,
        Departing::Near(request.origin),
    )?;
    plan_pinned(&snapshot, router, access_egress, request, interrupt)
}

/// Answers a request over a snapshot the caller has already pinned.
///
/// A caller that pins first can prepare per-snapshot state (see [`crate::StreetPlanner`]).
///
/// # Errors
///
/// If the request is invalid, `interrupt` asks to stop, or a search fails.
pub fn plan_pinned<T, A>(
    snapshot: &TransitSnapshot,
    router: &mut Router<T>,
    access_egress: &mut A,
    request: &TransitRequest,
    interrupt: &dyn Fn() -> bool,
) -> Result<PlanResponse, PlanError<T::Error, A::Error>>
where
    T: TransferSearch,
    A: AccessEgressSearch<Walk = T::Walk>,
{
    let latest_unix = validated_latest(request)?;
    let tables = access_egress
        .tables(
            &AccessEgressRequest {
                origin: request.origin,
                destination: request.destination,
                mode: request.mode,
                snapshot,
            },
            interrupt,
        )
        .map_err(PlanError::AccessEgress)?;
    let response = plan_over_tables(
        snapshot,
        router,
        access_egress,
        request,
        latest_unix,
        &tables,
        interrupt,
    );
    // Recycled however the query ended, so that a cancelled or failed one keeps them too.
    access_egress.recycle_table(tables.access);
    access_egress.recycle_table(tables.egress);
    response
}

/// [`plan_pinned`]'s search and response, over its access and egress tables.
fn plan_over_tables<T, A>(
    snapshot: &TransitSnapshot,
    router: &mut Router<T>,
    access_egress: &mut A,
    request: &TransitRequest,
    latest_unix: i64,
    tables: &AccessEgressTables,
    interrupt: &dyn Fn() -> bool,
) -> Result<PlanResponse, PlanError<T::Error, A::Error>>
where
    T: TransferSearch,
    A: AccessEgressSearch<Walk = T::Walk>,
{
    if interrupt() {
        // A search over empty tables would finish before ever checking the interrupt.
        return Err(PlanError::Interrupted);
    }
    if tables.access.is_empty() || tables.egress.is_empty() {
        let reason = if tables.access.is_empty() {
            NoJourneysReason::NoAccess
        } else {
            NoJourneysReason::NoEgress
        };
        return Ok(empty_response(snapshot, request, reason, &tables.direct));
    }

    access_egress.enter_stage(PlanStage::Search);
    let earliest = window_time(snapshot, request.departure)?;
    let latest = window_time(snapshot, latest_unix)?;

    let query = TransitQuery {
        snapshot: snapshot.snapshot.clone(),
        access: &tables.access,
        egress: &tables.egress,
        filter: request.mode.route_filter(),
        max_trips: request.options.max_trips,
    };
    let profile = router
        .profile(&query, earliest, latest, interrupt)
        .map_err(|error| match error {
            SearchError::Interrupted => PlanError::Interrupted,
            other => PlanError::Search(other),
        })?;

    access_egress.enter_stage(PlanStage::Assemble);
    build_response(
        snapshot,
        request,
        profile,
        &tables.direct,
        (access_egress, JourneyStart::Origin),
    )
    .map_err(PlanError::AccessEgress)
}

pub(crate) fn window_time<T: Error + 'static, A: Error + 'static>(
    snapshot: &TransitSnapshot,
    unix: i64,
) -> Result<Time, PlanError<T, A>> {
    let seconds = unix.saturating_sub(snapshot.window.origin_unix);
    i32::try_from(seconds)
        .ok()
        .and_then(|time| Time::try_new(time).ok())
        .ok_or(PlanError::TimeOutOfRange(seconds))
}

pub(crate) fn coordinates_are_valid(coordinate: LatLon) -> bool {
    coordinate.lat.is_finite()
        && coordinate.lon.is_finite()
        && (-90.0..=90.0).contains(&coordinate.lat)
        && (-180.0..=180.0).contains(&coordinate.lon)
}
