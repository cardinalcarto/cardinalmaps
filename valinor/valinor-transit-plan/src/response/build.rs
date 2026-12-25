//! Turns a profile's journeys into rider-facing legs.

use core::cell::RefCell;
use std::collections::HashMap;

use valinor_gtfs::{
    Accessibility as GtfsAccessibility, AgencyInfo, GtfsRoute, LatLon, RouteInfo, StopInfo,
    TimetablePart, TimetableSet, TripInfo, TripSegmentInfo,
};
use valinor_gtfs_rt::proto::alert::Effect;
use valinor_gtfs_rt::proto::trip_update::stop_time_update::ScheduleRelationship;
use valinor_gtfs_rt::{
    FeedId, FeedKind, FeedStatus, ScopedId, StopTimeDetails, TripDetails, TripState,
    VehicleDetails, VehicleRef,
};
use valinor_transit::{
    Leg, Profile, ProfileEntry, Ride, RouteId, StopEvent, StopId, StopRules, TripId, TripKey,
};

use crate::error::NotRunning;
use crate::plan::{
    AccessEgressRequest, AccessEgressSearch, DepartureRange, DirectSearch, PlanStage,
    TransitRequest, TravelMode,
};
use crate::response::alerts::{LegSelectorContext, LegStop, ServiceRun, leg_alerts};
use crate::response::departures::DepartureCache;
use crate::response::vehicle::{lower, vehicle_from};
use crate::response::{
    AccessEgressLeg, Accessibility, AgencyResponse, DirectResponse, FeedReport, FeedState, Journey,
    JourneyLeg, LegAlert, NoJourneysReason, PlanResponse, RealtimeLevel, RealtimeStatus,
    RideSegment, RouteResponse, StopMovedNotice, StopRef, StopVisit, TransferLeg, TransitLeg,
    TripResponse, WalkDurations, WalkPath, Window,
};
use crate::state::TransitSnapshot;
use crate::window::calendar_date;

/// Where a plan's journeys begin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JourneyStart {
    /// At the request's origin, with an access leg.
    Origin,
    /// On a ride the rider is already on: each journey's first ride is the rest of it, which
    /// lists no other departures, since the rider is aboard already.
    ///
    /// With what real-time data said of the run when the ride ignores it, riding the run on
    /// the schedule; the first ride then reads no real-time stop times, and says so.
    OnBoard(Option<NotRunning>),
}

pub(crate) fn build_response<A: AccessEgressSearch>(
    snapshot: &TransitSnapshot,
    request: &TransitRequest,
    profile: Profile<A::Walk>,
    direct: &DirectSearch,
    (access_egress, start): (&mut A, JourneyStart),
) -> Result<PlanResponse, A::Error> {
    // A slower trip can still save walking or rolling. Compare only the
    // street legs, before drawing paths and looking up departures.
    let limit = match (request.mode, direct) {
        (TravelMode::Walking | TravelMode::Wheelchair, DirectSearch::Found(seconds)) => {
            Some(i64::from(seconds.into_inner()))
        }
        _ => None,
    };
    let mut builder = JourneyBuilder::new(snapshot, request, access_egress, start);
    let mut journeys = Vec::with_capacity(profile.entries.len());
    let mut reason = NoJourneysReason::NoService;
    for entry in profile.entries {
        if let Some(limit) = limit {
            let walking: i64 = entry
                .journey
                .legs
                .iter()
                .map(|leg| builder.street_seconds(leg))
                .sum();
            if walking > limit {
                reason = NoJourneysReason::MoreWalkingThanDirect;
                continue;
            }
        }
        journeys.push(builder.journey(entry)?);
    }
    let reason = journeys.is_empty().then_some(reason);
    Ok(assemble(snapshot, request, journeys, reason, direct))
}

/// A response with no journeys, for a query that found nothing to search.
pub(crate) fn empty_response(
    snapshot: &TransitSnapshot,
    request: &TransitRequest,
    reason: NoJourneysReason,
    direct: &DirectSearch,
) -> PlanResponse {
    assemble(snapshot, request, Vec::new(), Some(reason), direct)
}

fn assemble(
    snapshot: &TransitSnapshot,
    request: &TransitRequest,
    journeys: Vec<Journey>,
    no_journeys_reason: Option<NoJourneysReason>,
    direct: &DirectSearch,
) -> PlanResponse {
    PlanResponse {
        generated_at: request.now,
        window: Window {
            earliest: request.departure,
            latest: request.departure + i64::from(request.window_seconds),
        },
        realtime: realtime_status(snapshot, request.now),
        journeys,
        no_journeys_reason,
        direct: direct_response(direct),
    }
}

fn direct_response(direct: &DirectSearch) -> DirectResponse {
    let status = match direct {
        DirectSearch::Found(_) => "found",
        DirectSearch::NoRoute => "no_route",
        DirectSearch::NotSearched => "not_searched",
        DirectSearch::Failed(_) => "failed",
    };
    DirectResponse {
        status,
        seconds: match direct {
            DirectSearch::Found(seconds) => Some(seconds.into_inner()),
            _ => None,
        },
        error: match direct {
            DirectSearch::Failed(error) => Some(error.clone()),
            _ => None,
        },
    }
}

/// How current a snapshot's real-time data is at `now`, as every response states it.
pub(crate) fn realtime_status(snapshot: &TransitSnapshot, now: i64) -> RealtimeStatus {
    let feeds: Vec<FeedReport> = snapshot
        .feed_status_at(now)
        .iter()
        .map(feed_report)
        .collect();
    RealtimeStatus {
        level: realtime_level(&feeds),
        built_at: snapshot.built_at,
        feeds,
    }
}

/// Whether Ilúvatar can narrate this language.
pub(crate) fn language_supported(language: &str) -> bool {
    illuvatar::is_supported_language(language)
}

fn realtime_level(feeds: &[FeedReport]) -> RealtimeLevel {
    let applied = feeds
        .iter()
        .filter(|feed| feed.state == FeedState::Applied)
        .count();
    match (applied, feeds.len()) {
        (0, _) => RealtimeLevel::Schedule,
        (applied, total) if applied == total => RealtimeLevel::Realtime,
        _ => RealtimeLevel::Degraded,
    }
}

/// The JSON form of one feed's status.
pub(crate) fn feed_report(status: &FeedStatus) -> FeedReport {
    let state = if status.error.is_some() {
        FeedState::Undecodable
    } else if status.stale {
        FeedState::Stale
    } else {
        FeedState::Applied
    };
    FeedReport {
        feed: status.feed.to_string(),
        kind: match status.kind {
            FeedKind::TripUpdates => "trip_updates",
            FeedKind::VehiclePositions => "vehicle_positions",
            FeedKind::Alerts => "alerts",
            FeedKind::Combined => "combined",
        },
        state,
        age_seconds: status.age,
        header_timestamp: status.header_timestamp,
        stale_after_seconds: status.stale_after,
        entities_dropped: status.entities_dropped,
        error: status.error.as_ref().map(ToString::to_string),
    }
}

/// A stop's name by its feed-scoped ID, whatever kind of stop it is.
pub(crate) fn stop_name_of(
    snapshot: &TransitSnapshot,
    feed: &FeedId,
    stop_id: &str,
) -> Option<String> {
    let part = snapshot.data.set.part_of_feed(feed.as_str());
    part.and_then(|part| {
        let compiled = part.compiled();
        compiled
            .location_by_gtfs_id(feed.as_str(), stop_id)
            .and_then(|location| compiled.location(location))
            .and_then(|info| info.name.map(str::to_owned))
    })
    .or_else(|| {
        snapshot
            .new_stops
            .iter()
            .find(|stop| stop.id.feed == *feed && &*stop.id.id == stop_id)
            .and_then(new_stop_name)
    })
}

fn new_stop_name(stop: &valinor_gtfs_rt::NewStop) -> Option<String> {
    stop.details
        .stop_name
        .as_ref()
        .and_then(|name| name.translation.first())
        .map(|translation| translation.text.clone())
}

/// Describes rides from one pinned snapshot: their trips, stops, shapes, vehicles, alerts,
/// departures, and accessibility.
///
/// It knows nothing of where a rider starts or ends, or of walks: a plan's
/// [`JourneyBuilder`] holds those and uses one of these for its rides, and nearby departures
/// and a route's detail, which have no walks to draw, use one on its own.
pub(super) struct RideDescriber<'a> {
    pub(super) snapshot: &'a TransitSnapshot,
    /// The travel mode, whose rules a ride's departures are read with.
    pub(super) mode: TravelMode,
    /// Which other departures a ride lists; see [`Self::ride_departures`].
    pub(super) departures: DepartureRange,
    /// What rides have already worked out about their departures.
    pub(super) departure_cache: RefCell<DepartureCache>,
}

/// Builds a plan's journeys: its access, transfer, and egress walks, drawn by an
/// [`AccessEgressSearch`], around rides a [`RideDescriber`] describes.
///
/// Only this reads the request's origin and destination.
pub(super) struct JourneyBuilder<'a, A: AccessEgressSearch> {
    rides: RideDescriber<'a>,
    request: &'a TransitRequest,
    access_egress: &'a mut A,
    start: JourneyStart,
    /// Expanded once per stop: many journeys of a window share their access and egress.
    access_paths: HashMap<StopId, Option<WalkPath>>,
    egress_paths: HashMap<StopId, Option<WalkPath>>,
}

/// What a ride's trip is, resolved once from the timetable and real-time data.
pub(super) struct RideView<'a> {
    /// The file and the file's number of the ride's trip, unless only real-time data knows it.
    trip_part: Option<(TimetablePart<'a>, TripId)>,
    pub(super) static_trip: Option<TripInfo<'a>>,
    /// The original trips of a combined stay-seated trip; empty for a plain one.
    trip_segments: Vec<TripSegmentInfo<'a>>,
    /// The original trip the ride boards, on a combined trip.
    pub(super) boarded_segment: Option<TripSegmentInfo<'a>>,
    /// The real-time details of the stretch the rider boards.
    pub(super) details: Option<&'a TripDetails>,
    /// The original trips the ride rides, in order; empty for a ride on one plain trip.
    ridden_segments: Vec<TripSegmentInfo<'a>>,
    /// Whether the ride is on its trip's own stop pattern, so static positions are valid.
    on_base_pattern: bool,
    /// The file that answers for the ride.
    pub(super) part: Option<TimetablePart<'a>>,
    /// The GTFS route boarded, by file: what tells two rides' routes apart, unlike its names.
    pub(super) gtfs_route: Option<(usize, GtfsRoute)>,
    pub(super) route: Option<RouteInfo<'a>>,
    agency: Option<AgencyInfo<'a>>,
    pub(super) feed: Option<FeedId>,
    pub(super) trip_id: String,
}

/// A stop visit's times, from the window, the schedule, and real-time data.
pub(super) struct VisitTimes {
    /// As routing used them, in POSIX seconds.
    pub(super) arrival: i64,
    pub(super) departure: i64,
    /// Scheduled `(arrival, departure)`, in POSIX seconds.
    pub(super) scheduled: Option<(i64, i64)>,
    pub(super) predicted_arrival: Option<i64>,
    pub(super) predicted_departure: Option<i64>,
    pub(super) arrival_delay: Option<i32>,
    pub(super) departure_delay: Option<i32>,
}

/// The vehicle running a ride: what the overlay stored, and the trip update's descriptor.
type ChosenVehicle<'a> = (Option<&'a VehicleDetails>, Option<&'a VehicleRef>);

impl<'a, A: AccessEgressSearch> JourneyBuilder<'a, A> {
    /// A builder for one request's journeys, drawing walks with `access_egress`.
    fn new(
        snapshot: &'a TransitSnapshot,
        request: &'a TransitRequest,
        access_egress: &'a mut A,
        start: JourneyStart,
    ) -> Self {
        Self {
            rides: RideDescriber::new(snapshot, request.mode, request.options.departures),
            request,
            access_egress,
            start,
            access_paths: HashMap::new(),
            egress_paths: HashMap::new(),
        }
    }

    fn access_path(&mut self, stop: StopId) -> Result<Option<WalkPath>, A::Error> {
        if let Some(path) = self.access_paths.get(&stop) {
            return Ok(path.clone());
        }
        let snapshot = self.rides.snapshot;
        let request = AccessEgressRequest {
            origin: self.request.origin,
            destination: self.request.destination,
            mode: self.request.mode,
            snapshot,
        };
        let path = self.access_egress.access_path(&request, stop)?;
        self.access_egress.enter_stage(PlanStage::Assemble);
        self.access_paths.insert(stop, path.clone());
        Ok(path)
    }

    fn egress_path(&mut self, stop: StopId) -> Result<Option<WalkPath>, A::Error> {
        if let Some(path) = self.egress_paths.get(&stop) {
            return Ok(path.clone());
        }
        let snapshot = self.rides.snapshot;
        let request = AccessEgressRequest {
            origin: self.request.origin,
            destination: self.request.destination,
            mode: self.request.mode,
            snapshot,
        };
        let path = self.access_egress.egress_path(&request, stop)?;
        self.access_egress.enter_stage(PlanStage::Assemble);
        self.egress_paths.insert(stop, path.clone());
        Ok(path)
    }

    /// What is known about a walking or cycling leg: a wheelchair search routes on streets
    /// that allow a wheelchair; a search on foot or by bicycle says nothing about access.
    fn walking_accessibility(&self) -> Accessibility {
        if self.request.mode == TravelMode::Wheelchair {
            Accessibility::Accessible
        } else {
            Accessibility::Unknown
        }
    }

    /// Time moving on the street, shared by the direct comparison and the
    /// displayed durations. A transfer's routing cost can include waiting.
    fn street_seconds(&self, leg: &Leg<A::Walk>) -> i64 {
        match leg {
            Leg::Access { duration, .. } | Leg::Egress { duration, .. } => {
                i64::from(duration.into_inner())
            }
            Leg::Transfer { walk, duration, .. } => i64::from(
                self.access_egress
                    .transfer_seconds(walk)
                    .unwrap_or_else(|| duration.into_inner()),
            ),
            Leg::Ride(_) => 0,
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one linear assembly of a journey's legs"
    )]
    fn journey(&mut self, entry: ProfileEntry<A::Walk>) -> Result<Journey, A::Error> {
        let origin = self.rides.origin();
        let departure = origin + i64::from(entry.departure.into_inner());
        let arrival = origin + i64::from(entry.arrival.into_inner());
        let mode = self.request.mode.name();
        let walking_accessibility = self.walking_accessibility();
        let mut legs = Vec::with_capacity(entry.journey.legs.len());
        let mut clock = departure;
        let (mut access, mut transfers, mut egress, mut waiting) = (0_i64, 0_i64, 0_i64, 0_i64);
        // The earliest the rider can board at the next ride's stop, as routing counts it:
        // the request's departure plus the access, or the last alighting plus the walk's cost or,
        // with no walk, the stop's change time. A departure before this is one the rider misses.
        let mut ready = self.request.departure;
        let mut alighted: Option<(i64, StopId)> = None;
        // The last ride's arrival at its alighting stop, kept across the walk after it,
        // from which the next ride's `transfer_seconds` counts.
        let mut previous_arrival: Option<i64> = None;
        // The ride a journey from a ride begins with, which the rider is on already, with what
        // real-time data said of it when the ride ignores that.
        let mut aboard = match self.start {
            JourneyStart::Origin => None,
            JourneyStart::OnBoard(ignored) => Some(ignored),
        };
        for leg in entry.journey.legs {
            let duration = self.street_seconds(&leg);
            match leg {
                Leg::Access { stop, .. } => {
                    ready = self.request.departure + duration;
                    access += duration;
                    let walk = self.access_path(stop)?;
                    legs.push(JourneyLeg::Access(AccessEgressLeg {
                        mode,
                        accessibility: walking_accessibility,
                        duration_seconds: duration,
                        departure: clock,
                        arrival: clock + duration,
                        stop: self.rides.stop_ref(stop),
                        walk,
                        stop_moved: Vec::new(),
                    }));
                    clock += duration;
                }
                Leg::Ride(ride) => {
                    let board = origin + i64::from(ride.board_time.into_inner());
                    let alight = origin + i64::from(ride.alight_time.into_inner());
                    let wait = board - clock;
                    waiting += wait;
                    if let Some((alighted_at, stop)) = alighted.take() {
                        // Two rides in a row change at one stop.
                        debug_assert_eq!(stop, ride.board_stop, "a change without a walk");
                        let change = self.rides.snapshot.snapshot.min_change(stop).unwrap_or(0);
                        ready = alighted_at + i64::from(change);
                    }
                    self.access_egress.enter_stage(PlanStage::TransitLeg);
                    let on_board = aboard.take();
                    let ignored = on_board.flatten();
                    let mut leg = self.rides.transit_leg_reading(
                        &ride,
                        wait,
                        &|stage| {
                            self.access_egress.enter_stage(stage);
                        },
                        if ignored.is_some() {
                            StopTimes::Schedule
                        } else {
                            StopTimes::Realtime
                        },
                    );
                    leg.realtime_ignored = ignored.map(NotRunning::name);
                    leg.transfer_seconds = previous_arrival.map(|arrival| ready - arrival);
                    if on_board.is_none() && !self.request.options.departures.is_empty() {
                        self.access_egress.enter_stage(PlanStage::Departures);
                        let (departures, alerts) = self.rides.ride_departures(&ride, ready, &leg);
                        leg.departures = departures;
                        leg.departure_alerts = alerts;
                    }
                    self.access_egress.enter_stage(PlanStage::Assemble);
                    legs.push(JourneyLeg::Transit(Box::new(leg)));
                    clock = alight;
                    alighted = Some((alight, ride.alight_stop));
                    previous_arrival = Some(alight);
                }
                Leg::Transfer {
                    from,
                    to,
                    duration: cost,
                    walk,
                } => {
                    // Routing's cost of the walk, which includes any minimum transfer time.
                    if let Some((alighted_at, _)) = alighted.take() {
                        ready = alighted_at + i64::from(cost.into_inner());
                    }
                    // The walk's own seconds: any more the transfer cost is a wait to board,
                    // which the next ride's `wait_seconds` shows.
                    transfers += duration;
                    let path = {
                        let snapshot = self.rides.snapshot;
                        let request = AccessEgressRequest {
                            origin: self.request.origin,
                            destination: self.request.destination,
                            mode: self.request.mode,
                            snapshot,
                        };
                        self.access_egress
                            .transfer_path(&request, &walk, from, to)?
                    };
                    self.access_egress.enter_stage(PlanStage::Assemble);
                    legs.push(JourneyLeg::Transfer(Box::new(TransferLeg {
                        mode,
                        accessibility: walking_accessibility,
                        duration_seconds: duration,
                        departure: clock,
                        arrival: clock + duration,
                        from: self.rides.stop_ref(from),
                        to: self.rides.stop_ref(to),
                        walk: path,
                        stop_moved: Vec::new(),
                    })));
                    clock += duration;
                }
                Leg::Egress { stop, .. } => {
                    egress += duration;
                    let walk = self.egress_path(stop)?;
                    legs.push(JourneyLeg::Egress(AccessEgressLeg {
                        mode,
                        accessibility: walking_accessibility,
                        duration_seconds: duration,
                        departure: clock,
                        arrival: clock + duration,
                        stop: self.rides.stop_ref(stop),
                        walk,
                        stop_moved: Vec::new(),
                    }));
                    clock += duration;
                }
            }
        }
        mark_moved_stop_walks(&mut legs);
        Ok(Journey {
            departure,
            arrival,
            duration_seconds: arrival - departure,
            trips: entry.trips,
            walking: WalkDurations {
                access_seconds: access,
                transfer_seconds: transfers,
                egress_seconds: egress,
                total_seconds: access + transfers + egress,
            },
            wait_seconds: waiting,
            legs,
        })
    }
}

impl<'a> RideDescriber<'a> {
    /// A describer of rides from `snapshot`, reading departures with `mode`'s rules and
    /// listing a ride's others by `departures`.
    pub(super) fn new(
        snapshot: &'a TransitSnapshot,
        mode: TravelMode,
        departures: DepartureRange,
    ) -> Self {
        Self {
            snapshot,
            mode,
            departures,
            departure_cache: RefCell::new(DepartureCache::default()),
        }
    }

    pub(super) fn set(&self) -> &'a TimetableSet {
        &self.snapshot.data.set
    }

    pub(super) fn origin(&self) -> i64 {
        self.snapshot.window.origin_unix
    }

    pub(super) fn stop_ref(&self, stop: StopId) -> StopRef {
        if let Some((part, local)) = self.set().stop_part(stop)
            && let Some(info) = part.compiled().stop(local)
        {
            return Self::static_stop_ref(part, info);
        }
        let new = self.snapshot.new_stops.iter().find(|s| s.stop == stop);
        StopRef {
            accessibility: new.map_or(Accessibility::Unknown, |s| {
                match s.details.wheelchair_boarding() {
                    valinor_gtfs_rt::proto::stop::WheelchairBoarding::Available => {
                        Accessibility::Accessible
                    }
                    valinor_gtfs_rt::proto::stop::WheelchairBoarding::NotAvailable => {
                        Accessibility::Inaccessible
                    }
                    valinor_gtfs_rt::proto::stop::WheelchairBoarding::Unknown => {
                        Accessibility::Unknown
                    }
                }
            }),
            feed: new.map(|s| s.id.feed.to_string()),
            stop_id: new.map_or_else(|| stop.to_string(), |s| s.id.id.to_string()),
            name: new.and_then(new_stop_name),
            code: new.and_then(|s| first_text(s.details.stop_code.as_ref())),
            platform: new.and_then(|s| first_text(s.details.platform_code.as_ref())),
            latitude: new.map(|s| f64::from(s.latitude)),
            longitude: new.map(|s| f64::from(s.longitude)),
            wheelchair_boarding: new.and_then(|s| match s.details.wheelchair_boarding() {
                valinor_gtfs_rt::proto::stop::WheelchairBoarding::Available => Some("yes"),
                valinor_gtfs_rt::proto::stop::WheelchairBoarding::NotAvailable => Some("no"),
                valinor_gtfs_rt::proto::stop::WheelchairBoarding::Unknown => None,
            }),
            parent_station: None,
            parent_station_name: None,
            time_zone: new.and_then(|s| s.details.stop_timezone.clone()),
        }
    }

    /// A stop by its `stop_id` in `feed`, which `part` is the file of: one of the file's own,
    /// or one real-time data added to the feed.
    pub(super) fn feed_stop(
        &self,
        part: TimetablePart<'_>,
        feed: &str,
        stop_id: &str,
    ) -> Option<StopId> {
        part.compiled()
            .stop_by_gtfs_id(feed, stop_id)
            .map(|stop| part.global_stop(stop))
            .or_else(|| {
                self.snapshot
                    .new_stops
                    .iter()
                    .find(|new| new.id.feed.as_str() == feed && *new.id.id == *stop_id)
                    .map(|new| new.stop)
            })
    }

    /// Where a stop is: the timetable's coordinate, or an added stop's; `None` when neither
    /// says.
    pub(super) fn stop_coordinate(&self, stop: StopId) -> Option<LatLon> {
        if let Some((part, local)) = self.set().stop_part(stop)
            && let Some(info) = part.compiled().stop(local)
        {
            return info.coordinate;
        }
        self.snapshot
            .new_stops
            .iter()
            .find(|s| s.stop == stop)
            .map(|s| LatLon {
                lat: f64::from(s.latitude),
                lon: f64::from(s.longitude),
            })
    }

    fn static_stop_ref(part: TimetablePart<'_>, info: StopInfo<'_>) -> StopRef {
        let parent = info
            .parent_station
            .and_then(|id| part.compiled().location(id));
        StopRef {
            accessibility: accessibility_of(info.wheelchair_boarding),
            feed: Some(info.feed.to_owned()),
            stop_id: info.gtfs_id.to_owned(),
            name: info.name.map(str::to_owned),
            code: info.code.map(str::to_owned),
            platform: info.platform.map(str::to_owned),
            latitude: info.coordinate.map(|c| c.lat),
            longitude: info.coordinate.map(|c| c.lon),
            wheelchair_boarding: accessibility(info.wheelchair_boarding),
            parent_station: parent.map(|p| p.gtfs_id.to_owned()),
            parent_station_name: parent.and_then(|p| p.name.map(str::to_owned)),
            time_zone: Some(info.time_zone.to_owned()),
        }
    }

    /// Resolves what a ride's trip is, for a leg or for one of a leg's departures.
    pub(super) fn ride_view(&self, ride: &Ride) -> RideView<'a> {
        self.trip_view(
            ride.trip,
            ride.route,
            (ride.board_position, ride.alight_position),
        )
    }

    /// Resolves what a run is, ridden on `pattern` between two of its positions: what
    /// [`Self::ride_view`] reads of a ride, for a run that needn't have been found in a lane.
    pub(super) fn trip_view(
        &self,
        key: TripKey,
        pattern: RouteId,
        (board_position, alight_position): (u32, u32),
    ) -> RideView<'a> {
        let set = self.set();
        let rider = &self.snapshot.rider;
        let trip_part = set.trip_part(key.trip);
        let static_trip = trip_part.and_then(|(part, local)| part.compiled().trip(local));
        // The original trip this ride boards, on a combined stay-seated trip.
        let trip_segments = trip_part
            .map(|(part, local)| part.compiled().trip_segments(local))
            .unwrap_or_default();
        let boarded_segment = trip_segments
            .iter()
            .find(|s| s.first_position <= board_position && board_position <= s.last_position)
            .copied();
        // A combined trip's update is about one original trip, so a leg on another reads nothing
        // from it: `details` belongs to the stretch the rider boards.
        let details = match boarded_segment {
            Some(segment) => rider.trip_details_named(key, segment.gtfs_id),
            None => rider.trip_by_key(key),
        };
        // The stretches this ride actually rides, in order; empty for a ride on one plain trip.
        let ridden_segments: Vec<TripSegmentInfo<'_>> = trip_segments
            .iter()
            .filter(|s| s.first_position <= alight_position && board_position <= s.last_position)
            .copied()
            .collect();
        // Static positions are valid only when the ride is on the trip's own stop pattern.
        let on_base_pattern = trip_part
            .zip(static_trip)
            .is_some_and(|((part, _), info)| part.global_route(info.pattern) == pattern);
        // Which file answers for this leg: its trip's, or for a trip only real-time data knows,
        // the file of its feed or of its route.
        let part = trip_part
            .map(|(part, _)| part)
            .or_else(|| {
                details
                    .and_then(|d| d.feed.as_ref())
                    .and_then(|feed| set.part_of_feed(feed.as_str()))
            })
            .or_else(|| set.route_part(pattern).map(|(part, _)| part));
        let gtfs_route = boarded_segment
            .map(|segment| segment.route)
            .or_else(|| part.and_then(|part| gtfs_route_of(set, part, static_trip, details)));
        let route = part
            .zip(gtfs_route)
            .and_then(|(part, route)| part.compiled().route(route));
        let agency = part
            .zip(route.and_then(|r| r.agency))
            .and_then(|(part, agency)| part.compiled().agency(agency));
        let feed = self.feed_of(route, details);
        let trip_id = boarded_segment
            .map(|segment| segment.gtfs_id.to_owned())
            .or_else(|| static_trip.map(|info| info.gtfs_id.to_owned()))
            .or_else(|| details.map(|d| d.trip_id.clone()))
            .unwrap_or_default();
        RideView {
            trip_part,
            static_trip,
            trip_segments,
            boarded_segment,
            details,
            ridden_segments,
            on_base_pattern,
            part,
            gtfs_route: part
                .zip(gtfs_route)
                .map(|(part, route)| (part.index(), route)),
            route,
            agency,
            feed,
            trip_id,
        }
    }

    /// A ride's leg, telling `stage` when its shape is encoded and done.
    pub(super) fn transit_leg(
        &self,
        ride: &Ride,
        wait: i64,
        stage: &impl Fn(PlanStage),
    ) -> TransitLeg {
        self.transit_leg_reading(ride, wait, stage, StopTimes::Realtime)
    }

    /// [`Self::transit_leg`], its visits reading `stop_times`.
    pub(super) fn transit_leg_reading(
        &self,
        ride: &Ride,
        wait: i64,
        stage: &impl Fn(PlanStage),
        stop_times: StopTimes,
    ) -> TransitLeg {
        let view = self.ride_view(ride);
        let events = self
            .snapshot
            .snapshot
            .lane_trip_events(ride.lane, ride.row)
            .unwrap_or_default();
        let route_stops = self
            .snapshot
            .snapshot
            .route_stops(ride.route)
            .unwrap_or(&[]);
        let context = VisitContext {
            stop_times,
            ..self.visit_context(&view, ride.trip)
        };

        let mut stops = Vec::new();
        // For each ridden position, its index in `stops`, where a same-stop join appears once.
        let mut stop_indices = Vec::new();
        for position in ride.board_position..=ride.alight_position {
            let index = position as usize;
            let (Some(stop), Some(event)) = (route_stops.get(index), events.get(index)) else {
                continue;
            };
            let visit = self.stop_visit(&context, index, *stop, *event);
            // Where one original trip ends and the next starts at the same stop,
            // a rider sees one stop: the arrival of the first and the departure of the next.
            let joins_previous = stops.last().is_some_and(|previous: &StopVisit| {
                previous.stop.stop_id == visit.stop.stop_id
                    && previous.stop.feed == visit.stop.feed
                    && is_segment_start(&view.trip_segments, position)
            });
            stop_indices.push(stops.len().saturating_sub(usize::from(joins_previous)));
            if joins_previous {
                if let Some(previous) = stops.last_mut() {
                    previous.departure = visit.departure;
                    previous.scheduled_departure = visit.scheduled_departure;
                    previous.predicted_departure = visit.predicted_departure;
                    previous.departure_delay_seconds = visit.departure_delay_seconds;
                    previous.departure_uncertainty_seconds = visit.departure_uncertainty_seconds;
                }
            } else {
                stops.push(visit);
            }
        }

        let board_unix = self.origin() + i64::from(ride.board_time.into_inner());
        let alight_unix = self.origin() + i64::from(ride.alight_time.into_inner());
        let vehicle = self
            .ride_vehicle(&view, ride)
            .map(|(chosen, reference)| vehicle_from(self.snapshot, chosen, reference));
        let alerts = self.ride_alerts(&view, ride, route_stops, (board_unix, alight_unix));

        let shape = view
            .trip_part
            .filter(|_| view.on_base_pattern)
            .and_then(|(part, local)| {
                part.compiled().shape_points_between(
                    local,
                    ride.board_position as usize,
                    ride.alight_position as usize,
                )
            })
            .map(|points| {
                stage(PlanStage::TransitShape);
                let shape = encode_polyline6(&points);
                stage(PlanStage::TransitLeg);
                shape
            });
        let segments = Self::ride_segments(view.part, &view.trip_segments, ride, &stop_indices);

        let realtime = stops
            .iter()
            .any(|s| s.predicted_arrival.is_some() || s.predicted_departure.is_some());
        let delay_seconds = stops.first().and_then(|s| s.departure_delay_seconds);
        let accessibility = leg_accessibility(
            trip_accessibility(&view),
            stops.first().map(|visit| visit.stop.accessibility),
            stops.last().map(|visit| visit.stop.accessibility),
        );
        TransitLeg {
            accessibility,
            departure: board_unix,
            arrival: alight_unix,
            duration_seconds: alight_unix - board_unix,
            wait_seconds: wait,
            transfer_seconds: None,
            delay_seconds,
            realtime,
            route: view.route.map(route_response),
            agency: view.agency.map(agency_response),
            trip: trip_response(ride, &view, self.snapshot),
            stops,
            segments,
            shape,
            vehicle,
            alerts,
            departures: Vec::new(),
            departure_alerts: Vec::new(),
            realtime_ignored: None,
        }
    }

    /// What a stop visit of this ride needs to know about it.
    pub(super) fn visit_context<'v>(
        &self,
        view: &'v RideView<'a>,
        key: TripKey,
    ) -> VisitContext<'v> {
        VisitContext {
            feed: view.feed.as_ref(),
            part: view.part,
            static_trip: view.static_trip.filter(|_| view.on_base_pattern),
            details: view.details,
            day_start: view
                .part
                .and_then(|part| self.snapshot.window.day_start_unix(part.index(), key.date)),
            key,
            stop_times: StopTimes::Realtime,
        }
    }

    /// The vehicle running a ride, or `None` if nothing names one.
    pub(super) fn ride_vehicle(
        &self,
        view: &RideView<'a>,
        ride: &Ride,
    ) -> Option<ChosenVehicle<'a>> {
        let feed = view.feed.as_ref()?;
        let headway_based = view.static_trip.is_some_and(|info| info.headway_based);
        self.vehicle_for(feed, &view.trip_id, ride, view.details, headway_based)
            .or_else(|| {
                // On a combined trip the vehicle may be reporting another original trip's ID.
                view.trip_segments
                    .iter()
                    .find_map(|segment| self.vehicle_for(feed, segment.gtfs_id, ride, None, false))
            })
    }

    /// The alerts that apply to a ride between its boarding and alighting, `times` in POSIX seconds.
    ///
    /// A stay-seated ride is matched stretch by stretch, each as its own original trip.
    pub(super) fn ride_alerts(
        &self,
        view: &RideView<'a>,
        ride: &Ride,
        route_stops: &[StopId],
        (board_unix, alight_unix): (i64, i64),
    ) -> Vec<LegAlert> {
        let rider = &self.snapshot.rider;
        let (Some(feed), Some(part)) = (view.feed.as_ref(), view.part) else {
            return Vec::new();
        };
        let (static_trip, details) = (view.static_trip, view.details);
        let leg_stops = |from: u32, to: u32| -> Vec<LegStop<'a>> {
            (from..=to)
                .filter_map(|position| {
                    let stop = *route_stops.get(position as usize)?;
                    Some(LegStop {
                        stop,
                        gtfs_id: self.stop_gtfs_id_of(stop),
                    })
                })
                .collect()
        };
        if view.trip_segments.is_empty() {
            return leg_alerts(
                part,
                rider,
                &LegSelectorContext {
                    feed,
                    agency_id: view.agency.and_then(|a| a.gtfs_id),
                    route_id: view.route.map(|r| r.gtfs_id),
                    route_type: view.route.map(|r| i32::from(r.route_type)),
                    direction_id: static_trip
                        .and_then(|i| i.direction)
                        .map(u32::from)
                        .or_else(|| details.and_then(|d| d.direction_id)),
                    trip_id: &view.trip_id,
                    date: calendar_date(ride.trip.date),
                    run: Some(ServiceRun {
                        trip: static_trip.map(|_| ride.trip.trip),
                        date: ride.trip.date,
                        start_time: details.and_then(|d| d.start_time).or_else(|| {
                            let (_, first) = static_trip?.time_at(0)?;
                            u32::try_from(first).ok()
                        }),
                    }),
                    stops: leg_stops(ride.board_position, ride.alight_position),
                    from: board_unix,
                    to: alight_unix,
                },
            );
        }
        let mut alerts: Vec<LegAlert> = Vec::new();
        for segment in &view.trip_segments {
            let from = segment.first_position.max(ride.board_position);
            let to = segment.last_position.min(ride.alight_position);
            if from > to {
                continue;
            }
            let route = part.compiled().route(segment.route);
            let found = leg_alerts(
                part,
                rider,
                &LegSelectorContext {
                    feed,
                    agency_id: view.agency.and_then(|a| a.gtfs_id),
                    route_id: route.map(|r| r.gtfs_id),
                    route_type: route.map(|r| i32::from(r.route_type)),
                    direction_id: segment.direction.map(u32::from),
                    trip_id: segment.gtfs_id,
                    date: calendar_date(ride.trip.date),
                    run: Some(ServiceRun {
                        trip: static_trip.map(|_| ride.trip.trip),
                        date: ride.trip.date,
                        start_time: static_trip
                            .and_then(|info| info.time_at(segment.first_position as usize))
                            .and_then(|(_, first)| u32::try_from(first).ok()),
                    }),
                    stops: leg_stops(from, to),
                    from: board_unix,
                    to: alight_unix,
                },
            );
            for alert in found {
                if !alerts.contains(&alert) {
                    alerts.push(alert);
                }
            }
        }
        alerts
    }

    /// The original trips a stay-seated ride spans; empty for a ride on one trip.
    fn ride_segments(
        part: Option<TimetablePart<'_>>,
        segments: &[TripSegmentInfo<'_>],
        ride: &Ride,
        stop_indices: &[usize],
    ) -> Vec<RideSegment> {
        let Some(part) = part else {
            return Vec::new();
        };
        if segments.len() < 2 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for segment in segments {
            let from = segment.first_position.max(ride.board_position);
            let to = segment.last_position.min(ride.alight_position);
            if from > to {
                continue;
            }
            let route = part.compiled().route(segment.route).map(route_response);
            let index_of = |position: u32| {
                stop_indices
                    .get((position - ride.board_position) as usize)
                    .copied()
                    .unwrap_or(0)
            };
            out.push(RideSegment {
                trip_id: segment.gtfs_id.to_owned(),
                route,
                headsign: segment.headsign.map(str::to_owned),
                first_stop_index: index_of(from),
                last_stop_index: index_of(to),
            });
        }
        // A ride within one original trip is just a ride on that trip.
        if out.len() < 2 {
            out.clear();
        }
        out
    }

    /// The feed a trip belongs to, from its route or its real-time record.
    fn feed_of(
        &self,
        route: Option<RouteInfo<'_>>,
        details: Option<&TripDetails>,
    ) -> Option<FeedId> {
        details.and_then(|d| d.feed.clone()).or_else(|| {
            route.and_then(|r| {
                self.snapshot
                    .data
                    .feeds
                    .iter()
                    .find(|f| f.as_str() == r.feed)
                    .cloned()
            })
        })
    }

    pub(super) fn stop_gtfs_id_of(&self, stop: StopId) -> Option<&'a str> {
        self.set()
            .stop_part(stop)
            .and_then(|(part, local)| part.compiled().stop(local))
            .map(|info| info.gtfs_id)
            .or_else(|| {
                self.snapshot
                    .new_stops
                    .iter()
                    .find(|n| n.stop == stop)
                    .map(|n| &*n.id.id)
            })
    }

    fn stop_visit(
        &self,
        visit: &VisitContext<'_>,
        index: usize,
        stop: StopId,
        event: StopEvent,
    ) -> StopVisit {
        let live = match visit.stop_times {
            StopTimes::Realtime => self.live_at(visit.key, index),
            StopTimes::Schedule => None,
        };
        let times = self.visit_times(visit, index, live, event);
        let VisitTimes {
            arrival,
            departure,
            scheduled,
            predicted_arrival,
            predicted_departure,
            ..
        } = times;

        let stop_ref = self.stop_ref(stop);
        let (skipped, removed_by_alert) =
            self.skip_marks(visit, index, live, event, &stop_ref, (arrival, departure));

        let approximate = visit
            .static_trip
            .and_then(|info| info.time_is_approximate_at(index))
            .filter(|&approximate| approximate);

        let headsign = stop_headsign(visit, index, live);

        let (pickup_type, drop_off_type) = visit.static_trip.map_or((None, None), |info| {
            (
                pickup_or_drop_off(info.pickup_type_at(index)),
                pickup_or_drop_off(info.drop_off_type_at(index)),
            )
        });

        StopVisit {
            stop: stop_ref,
            stop_sequence: live.and_then(|s| s.stop_sequence).or_else(|| {
                visit
                    .static_trip
                    .and_then(|info| info.stop_sequence_at(index))
            }),
            arrival,
            departure,
            scheduled_arrival: scheduled.map(|(a, _)| a),
            scheduled_departure: scheduled.map(|(_, d)| d),
            predicted_arrival,
            predicted_departure,
            arrival_delay_seconds: times.arrival_delay,
            departure_delay_seconds: times.departure_delay,
            arrival_uncertainty_seconds: live.and_then(|s| s.arrival_uncertainty),
            departure_uncertainty_seconds: live.and_then(|s| s.departure_uncertainty),
            approximate,
            schedule_relationship: live
                .and_then(|s| s.relationship)
                .map(|relationship| lower(relationship.as_str_name())),
            skipped,
            removed_by_alert,
            pickup_type,
            drop_off_type,
            headsign,
            assigned_stop_id: live.and_then(|s| s.assigned_stop_id.clone()),
            occupancy: live
                .and_then(|s| s.occupancy)
                .map(|occupancy| lower(occupancy.as_str_name())),
            utc_offset_seconds: self
                .set()
                .stop_part(stop)
                .and_then(|(part, local)| part.compiled().stop_utc_offset_at(local, departure)),
        }
    }

    /// A run's real-time details at one position, from whichever of its updates has it.
    pub(super) fn live_at(&self, key: TripKey, index: usize) -> Option<&'a StopTimeDetails> {
        u32::try_from(index)
            .ok()
            .and_then(|position| self.snapshot.rider.stop_details_at(key, position))
    }

    /// A visit's times at one position of a ride, given its stop event in the window.
    pub(super) fn visit_times(
        &self,
        visit: &VisitContext<'_>,
        index: usize,
        live: Option<&StopTimeDetails>,
        event: StopEvent,
    ) -> VisitTimes {
        let origin = self.origin();
        let scheduled = visit.scheduled(index).or_else(|| {
            let live = live?;
            Some((live.scheduled_arrival?, live.scheduled_departure?))
        });
        let unix_of = |time: i32| origin + i64::from(time);
        // A trip that exists only in real-time data has no schedule; its times are predictions.
        let added_only = visit.static_trip.is_none() && live.is_none() && visit.details.is_some();
        let predicted_arrival = live
            .and_then(|s| s.predicted_arrival)
            .or_else(|| added_only.then(|| unix_of(event.arrival.into_inner())));
        let predicted_departure = live
            .and_then(|s| s.predicted_departure)
            .or_else(|| added_only.then(|| unix_of(event.departure.into_inner())));
        VisitTimes {
            arrival: unix_of(event.arrival.into_inner()),
            departure: unix_of(event.departure.into_inner()),
            scheduled,
            predicted_arrival,
            predicted_departure,
            arrival_delay: live
                .and_then(|s| s.arrival_delay)
                .or_else(|| delay_between(predicted_arrival, scheduled.map(|(a, _)| a))),
            departure_delay: live
                .and_then(|s| s.departure_delay)
                .or_else(|| delay_between(predicted_departure, scheduled.map(|(_, d)| d))),
        }
    }

    /// Whether a stop is skipped, and whether an alert is why.
    fn skip_marks(
        &self,
        visit: &VisitContext<'_>,
        index: usize,
        live: Option<&StopTimeDetails>,
        event: StopEvent,
        stop_ref: &StopRef,
        times: (i64, i64),
    ) -> (bool, bool) {
        if let Some(live) = live {
            let skipped = live.relationship == Some(ScheduleRelationship::Skipped);
            return (skipped, live.removed_by_alert);
        }
        // Without a stop time update, a `SKIPPED` event can only come from a `NO_SERVICE` alert
        // on this stop, unless the schedule itself forbids both boarding and alighting.
        let Some(info) = visit.static_trip else {
            return (false, false);
        };
        if event.rules != StopRules::SKIPPED {
            return (false, false);
        }
        let scheduled_as_skip =
            info.pickup_type_at(index) == 1 && info.drop_off_type_at(index) == 1;
        if scheduled_as_skip {
            return (false, false);
        }
        let removed_by_alert = visit.feed.is_some_and(|feed| {
            self.snapshot
                .rider
                .alerts_for_stop(&ScopedId::new(feed, &stop_ref.stop_id))
                .iter()
                .any(|alert| {
                    alert.effect == Some(Effect::NoService)
                        && alert
                            .active_periods
                            .iter()
                            .chain(&alert.impact_periods)
                            .any(|period| {
                                period.start.is_none_or(|start| start <= times.1)
                                    && period.end.is_none_or(|end| times.0 < end)
                            })
                })
        });
        (true, removed_by_alert)
    }

    /// The vehicle running a ride.
    ///
    /// Vehicles are matched by run, and headway-based runs by the real-time descriptor's
    /// `start_time`, because two vehicles can resolve to one grid run.
    fn vehicle_for(
        &self,
        feed: &FeedId,
        trip_id: &str,
        ride: &Ride,
        details: Option<&'a TripDetails>,
        headway_based: bool,
    ) -> Option<ChosenVehicle<'a>> {
        let rider = &self.snapshot.rider;
        let candidates: Vec<_> = rider
            .vehicles_on_trip(&ScopedId::new(feed, trip_id))
            .into_iter()
            .filter(|vehicle| vehicle.trip_key == Some(ride.trip))
            .collect();
        let chosen = if headway_based {
            match details.and_then(|d| d.start_time) {
                Some(start_time) => candidates
                    .iter()
                    .copied()
                    .find(|vehicle| vehicle.start_time == Some(start_time)),
                // Nothing says which vehicle this grid run is, so don't guess between several.
                None if candidates.len() == 1 => candidates.first().copied(),
                None => None,
            }
        } else {
            candidates.first().copied()
        };
        // Feeds can send an empty descriptor; only one that names the vehicle counts.
        let reference = details
            .and_then(|d| d.vehicle.as_ref())
            .filter(|v| v.id.is_some() || v.label.is_some() || v.license_plate.is_some());
        let chosen = chosen.or_else(|| {
            let id = reference?.id.as_deref()?;
            rider.vehicle(&ScopedId::new(feed, id))
        });
        match (chosen, reference) {
            (None, None) => None,
            pair => Some(pair),
        }
    }
}

/// Copies each `STOP_MOVED` mark of a ride onto the walk that reaches or leaves that stop.
fn mark_moved_stop_walks(legs: &mut [JourneyLeg]) {
    for index in 0..legs.len() {
        let notices: Vec<(usize, StopMovedNotice)> = match &legs[index] {
            JourneyLeg::Transit(leg) => leg
                .alerts
                .iter()
                .flat_map(|alert| walks_affected_by(index, alert))
                .collect(),
            _ => continue,
        };
        for (walk, notice) in notices {
            if let Some(leg) = legs.get_mut(walk) {
                match leg {
                    JourneyLeg::Access(leg) | JourneyLeg::Egress(leg) => {
                        leg.stop_moved.push(notice);
                    }
                    JourneyLeg::Transfer(leg) => leg.stop_moved.push(notice),
                    JourneyLeg::Transit(_) => {}
                }
            }
        }
    }
}

/// The walking legs next to ride `index` that a `STOP_MOVED` alert concerns.
fn walks_affected_by(index: usize, alert: &LegAlert) -> Vec<(usize, StopMovedNotice)> {
    let Some(moved) = &alert.moved_stops else {
        return Vec::new();
    };
    moved
        .iter()
        .filter_map(|stop| {
            // Walks run to a boarding and from an alighting.
            let (walk, walk_end) = match stop.role {
                "boarding" => (index.checked_sub(1)?, "end"),
                "alighting" => (index + 1, "start"),
                _ => return None,
            };
            Some((
                walk,
                StopMovedNotice {
                    walk_end,
                    stop_id: stop.stop_id.clone(),
                    name: stop.name.clone(),
                    header: alert.alert.header.clone(),
                    description: alert.alert.description.clone(),
                    url: alert.alert.url.clone(),
                },
            ))
        })
        .collect()
}

/// What a stop visit needs to know about its ride.
pub(super) struct VisitContext<'a> {
    feed: Option<&'a FeedId>,
    /// The file this leg's trip is in, when it has one.
    part: Option<TimetablePart<'a>>,
    /// Set only when the ride is on the trip's own pattern, so positions agree.
    static_trip: Option<TripInfo<'a>>,
    details: Option<&'a TripDetails>,
    day_start: Option<i64>,
    /// The ride's run, for finding its real-time details position by position.
    key: TripKey,
    /// Whether real-time stop times are read at all.
    stop_times: StopTimes,
}

/// Which stop times a ride's visits read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopTimes {
    /// The run's real-time stop times, where real-time data has them.
    Realtime,
    /// The schedule's alone: for a ride on its scheduled run whose real-time data the ride
    /// ignores, and whose stop time updates may be for another pattern's positions.
    Schedule,
}

impl VisitContext<'_> {
    /// Scheduled arrival and departure from the compiled file, in POSIX seconds.
    fn scheduled(&self, index: usize) -> Option<(i64, i64)> {
        let info = self.static_trip?;
        let day_start = self.day_start?;
        let (arrival, departure) = info.time_at(index)?;
        Some((
            day_start + i64::from(arrival),
            day_start + i64::from(departure),
        ))
    }
}

/// What a rider waiting at a ride's boarding stop reads on the vehicle, as a leg shows it:
/// the stop's headsign there (real-time data's, or the schedule's), or else the trip's.
pub(super) fn boarding_headsign(
    view: &RideView<'_>,
    visit: &VisitContext<'_>,
    index: usize,
    live: Option<&StopTimeDetails>,
) -> Option<String> {
    stop_headsign(visit, index, live).or_else(|| trip_headsign(view))
}

/// A visit's headsign when it differs from the trip's: from real-time data, or the schedule's.
pub(super) fn stop_headsign(
    visit: &VisitContext<'_>,
    index: usize,
    live: Option<&StopTimeDetails>,
) -> Option<String> {
    live.and_then(|s| s.stop_headsign.clone()).or_else(|| {
        let info = visit.static_trip?;
        let text = visit.part?.compiled().stop_headsign(&info, index)?;
        (Some(text) != info.headsign).then(|| text.to_owned())
    })
}

/// Whether a position is the start of a later original trip on a combined one.
fn is_segment_start(segments: &[TripSegmentInfo<'_>], position: u32) -> bool {
    segments
        .iter()
        .skip(1)
        .any(|segment| segment.first_position == position)
}

pub(super) fn gtfs_route_of(
    set: &TimetableSet,
    part: TimetablePart<'_>,
    static_trip: Option<TripInfo<'_>>,
    details: Option<&TripDetails>,
) -> Option<GtfsRoute> {
    if let Some(info) = static_trip {
        return Some(info.route);
    }
    let details = details?;
    let route = details
        .route
        .and_then(|route| set.route_part(route))
        .filter(|(found, _)| found.index() == part.index())
        .and_then(|(found, local)| found.compiled().pattern(local))
        .map(|pattern| pattern.route);
    route.or_else(|| {
        let feed = details.feed.as_ref()?;
        part.compiled()
            .route_by_gtfs_id(feed.as_str(), details.route_id.as_deref()?)
    })
}

pub(super) fn route_response(route: RouteInfo<'_>) -> RouteResponse {
    RouteResponse {
        route_id: route.gtfs_id.to_owned(),
        short_name: route.short_name.map(str::to_owned),
        long_name: route.long_name.map(str::to_owned),
        description: route.description.map(str::to_owned),
        route_type: route.route_type,
        color: route.color.map(hex),
        text_color: route.text_color.map(hex),
        url: route.url.map(str::to_owned),
    }
}

pub(super) fn agency_response(agency: AgencyInfo<'_>) -> AgencyResponse {
    AgencyResponse {
        agency_id: agency.gtfs_id.map(str::to_owned),
        name: agency.name.to_owned(),
        url: agency.url.map(str::to_owned),
        phone: agency.phone.map(str::to_owned),
        fare_url: agency.fare_url.map(str::to_owned),
    }
}

fn trip_response(ride: &Ride, view: &RideView<'_>, snapshot: &TransitSnapshot) -> TripResponse {
    let (static_trip, boarded_segment, details) =
        (view.static_trip, view.boarded_segment, view.details);
    // A ride shows what real-time data did to the stretches it rides, and no others.
    let state = if view.ridden_segments.is_empty() {
        snapshot.rider.trip_state(ride.trip)
    } else {
        view.ridden_segments
            .iter()
            .map(|s| snapshot.rider.stretch_state(ride.trip, s.first_position))
            .find(|state| *state != TripState::Scheduled)
            .unwrap_or(TripState::Scheduled)
    };
    TripResponse {
        feed: view.feed.as_ref().map(ToString::to_string),
        trip_id: view.trip_id.clone(),
        start_date: calendar_date(ride.trip.date).map(|date| date.to_string()),
        start_time: details.and_then(|d| d.start_time),
        headsign: trip_headsign(view),
        direction_id: boarded_segment
            .and_then(|s| s.direction)
            .or_else(|| static_trip.and_then(|i| i.direction))
            .map(u32::from)
            .or_else(|| details.and_then(|d| d.direction_id)),
        block_id: static_trip.and_then(|i| i.block_id.map(str::to_owned)),
        headway_based: static_trip.map(|i| i.headway_based).filter(|&based| based),
        wheelchair_accessible: boarded_segment
            .map(|s| s.wheelchair_accessible)
            .or_else(|| static_trip.map(|i| i.wheelchair_accessible))
            .and_then(accessibility),
        bikes_allowed: trip_bikes_allowed(view),
        schedule_relationship: details
            .and_then(|d| d.relationship)
            .map(|relationship| lower(relationship.as_str_name())),
        realtime_state: match state {
            TripState::Scheduled | TripState::Canceled | TripState::NoService => None,
            TripState::Delayed => Some("delayed"),
            TripState::StopSkipped => Some("stop_skipped"),
            TripState::Added => Some("added"),
            TripState::Replaced => Some("replaced"),
        },
        delay_seconds: details.and_then(|d| d.delay),
        updated_at: details.and_then(|d| d.timestamp),
    }
}

/// A ride's headsign: from real-time data, the boarded stretch, or the trip.
pub(super) fn trip_headsign(view: &RideView<'_>) -> Option<String> {
    view.details
        .and_then(|d| d.headsign.clone())
        .or_else(|| {
            view.boarded_segment
                .and_then(|s| s.headsign.map(str::to_owned))
        })
        .or_else(|| view.static_trip.and_then(|i| i.headsign.map(str::to_owned)))
}

/// A ride's `bikes_allowed`: the boarded stretch's, or the trip's.
pub(super) fn trip_bikes_allowed(view: &RideView<'_>) -> Option<&'static str> {
    view.boarded_segment
        .map(|s| s.bikes_allowed)
        .or_else(|| view.static_trip.map(|i| i.bikes_allowed))
        .and_then(accessibility)
}

/// What the trip of a ride says about wheelchairs; a stay-seated ride is as accessible as its
/// least accessible ridden stretch.
pub(super) fn trip_accessibility(view: &RideView<'_>) -> Option<Accessibility> {
    if view.ridden_segments.is_empty() {
        view.static_trip
            .map(|info| accessibility_of(info.wheelchair_accessible))
    } else {
        Some(combined_accessibility(
            view.ridden_segments
                .iter()
                .map(|s| accessibility_of(s.wheelchair_accessible)),
        ))
    }
}

fn accessibility(value: GtfsAccessibility) -> Option<&'static str> {
    match value {
        GtfsAccessibility::Unknown => None,
        GtfsAccessibility::Yes => Some("yes"),
        GtfsAccessibility::No => Some("no"),
    }
}

fn accessibility_of(value: GtfsAccessibility) -> Accessibility {
    match value {
        GtfsAccessibility::Unknown => Accessibility::Unknown,
        GtfsAccessibility::Yes => Accessibility::Accessible,
        GtfsAccessibility::No => Accessibility::Inaccessible,
    }
}

/// The least accessible of several values: known-inaccessible beats unknown beats accessible.
fn combined_accessibility(parts: impl Iterator<Item = Accessibility>) -> Accessibility {
    let mut combined = Accessibility::Accessible;
    for part in parts {
        combined = match (combined, part) {
            (Accessibility::Inaccessible, _) | (_, Accessibility::Inaccessible) => {
                Accessibility::Inaccessible
            }
            (Accessibility::Unknown, _) | (_, Accessibility::Unknown) => Accessibility::Unknown,
            _ => Accessibility::Accessible,
        };
    }
    combined
}

/// A transit leg's accessibility: its trip's and its boarding and alighting stops'.
pub(super) fn leg_accessibility(
    trip: Option<Accessibility>,
    board: Option<Accessibility>,
    alight: Option<Accessibility>,
) -> Accessibility {
    // A trip known only from real-time data can have no static trip record.
    // Even two accessible stops can't establish whether its vehicle is accessible.
    combined_accessibility(
        [trip, board, alight]
            .into_iter()
            .map(|part| part.unwrap_or(Accessibility::Unknown)),
    )
}

#[test]
fn missing_wheelchair_information_never_confirms_access() {
    let yes = Some(Accessibility::Accessible);
    let no = Some(Accessibility::Inaccessible);
    assert_eq!(leg_accessibility(None, yes, yes), Accessibility::Unknown);
    assert_eq!(leg_accessibility(yes, None, yes), Accessibility::Unknown);
    assert_eq!(
        leg_accessibility(None, yes, no),
        Accessibility::Inaccessible
    );
}

/// The name of a `pickup_type` or `drop_off_type` that isn't regular.
fn pickup_or_drop_off(value: u8) -> Option<&'static str> {
    match value {
        0 => None,
        1 => Some("none"),
        2 => Some("phone_agency"),
        3 => Some("coordinate_with_driver"),
        _ => Some("unknown"),
    }
}

fn delay_between(predicted: Option<i64>, scheduled: Option<i64>) -> Option<i32> {
    i32::try_from(predicted? - scheduled?).ok()
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("{r:02X}{g:02X}{b:02X}")
}

fn first_text(text: Option<&valinor_gtfs_rt::proto::TranslatedString>) -> Option<String> {
    text?.translation.first().map(|t| t.text.clone())
}

/// Encodes coordinates as a polyline with six decimal places, as Valhalla does.
pub(super) fn encode_polyline6(points: &[LatLon]) -> String {
    let mut encoded = String::with_capacity(points.len() * 8);
    let (mut last_lat, mut last_lon) = (0_i64, 0_i64);
    for point in points {
        let lat = to_polyline_units(point.lat);
        let lon = to_polyline_units(point.lon);
        encode_value(lat - last_lat, &mut encoded);
        encode_value(lon - last_lon, &mut encoded);
        (last_lat, last_lon) = (lat, lon);
    }
    encoded
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a coordinate times a million is far inside i64"
)]
fn to_polyline_units(degrees: f64) -> i64 {
    (degrees * 1e6).round() as i64
}

fn encode_value(value: i64, out: &mut String) {
    let mut value = (value << 1) ^ (value >> 63);
    loop {
        let mut chunk = u32::try_from(value & 0x1f).unwrap_or(0);
        value >>= 5;
        if value != 0 {
            chunk |= 0x20;
        }
        out.push(char::from_u32(chunk + 63).unwrap_or('?'));
        if value == 0 {
            break;
        }
    }
}
