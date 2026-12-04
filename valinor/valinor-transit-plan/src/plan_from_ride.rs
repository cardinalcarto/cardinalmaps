//! Planning from a ride: journeys to a destination for a rider already on a trip.
//!
//! See `docs/transit.md` ("Planning from a ride"). A rider who stayed on past their stop, or
//! boarded a vehicle that doesn't serve it, needs a plan from where they are: on that trip.
//! Every later stop of the trip is a place they can start from, at the time the trip reaches
//! it (its real-time time, when there is one), and staying on to it costs nothing more.
//! The answer is a plan's, each journey beginning with the rest of the ride to where the rider
//! leaves it.
//!
//! Like [`crate::plan`], this has no clock: `now` is always an argument.

use core::error::Error;

use valinor_gtfs::{LatLon, parse_service_date};
use valinor_gtfs_rt::CalendarDate;
use valinor_transit::{MAX_TRIPS, OnBoardQuery, Router, SearchError, ServiceDate, TransferSearch};

use crate::error::{PlanError, StateError};
use crate::plan::{
    AccessEgressSearch, DirectSearch, EgressRequest, PlanStage, TransitOptions, TransitRequest,
    TravelMode, coordinates_are_valid, validated_range,
};
use crate::response::{
    JourneyStart, NoJourneysReason, PlanResponse, RideLookupError, build_response, empty_response,
    locate_ride,
};
use crate::state::{TransitSnapshot, TransitState};

/// The ride a rider is on, by the identifiers a plan or a stop's departures gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RideOrigin {
    /// The feed of the trip and its stops.
    pub feed: String,
    /// The trip's `trip_id`: the one a leg or a departure named, or on a stay-seated combined
    /// trip, any of its original trips'.
    pub trip_id: String,
    /// The trip's `start_date`, as `YYYYMMDD`.
    pub start_date: String,
    /// The next stop the vehicle reaches, by its `stop_id` in the feed: the first the rider can
    /// still get off at.
    pub next_stop_id: String,
    /// When the trip reaches the next stop, in POSIX seconds, as a leg's stop visit said: which
    /// of several visits is meant, on a loop or a frequency trip. The one nearest the query's
    /// `now` when `None`.
    pub next_stop_arrival: Option<i64>,
}

/// One planning question from a ride.
#[derive(Debug, Clone)]
pub struct RidePlanRequest {
    /// The ride the rider is on.
    pub ride: RideOrigin,
    /// Where the rider is going.
    pub destination: LatLon,
    /// Knobs for the search. `max_trips` counts the ride the rider is on, so one plans only
    /// getting off and going on foot.
    pub options: TransitOptions,
    /// How the rider travels between transit legs, and the rules of the trips after the ride.
    pub mode: TravelMode,
    /// The moment the query runs, in POSIX seconds.
    pub now: i64,
}

/// Checks a request, returning the service date of its ride.
pub(crate) fn validated_ride_plan<T: Error + 'static, A: Error + 'static>(
    request: &RidePlanRequest,
) -> Result<ServiceDate, PlanError<T, A>> {
    if !coordinates_are_valid(request.destination) {
        return Err(PlanError::InvalidRequest(
            "a coordinate is not a valid latitude and longitude",
        ));
    }
    // The ride counts, and the search's rounds are the trips after it.
    if request.options.max_trips == 0 || request.options.max_trips > MAX_TRIPS {
        return Err(PlanError::InvalidRequest("max_trips is out of range"));
    }
    validated_range(request.options.departures)?;
    CalendarDate::parse(&request.ride.start_date)
        .and_then(|_| parse_service_date(&request.ride.start_date))
        .ok_or(PlanError::InvalidRequest(
            "start_date is not a YYYYMMDD date",
        ))
}

/// Plans from a ride over one pinned snapshot, pinning one that has the ride's start date's
/// trips (and the days either side of it, as every window has).
///
/// # Errors
///
/// If the request is invalid or names what isn't there, `interrupt` asks to stop, or a search
/// fails. A ride real-time data canceled, or moved off its next stop, isn't an error: the rider
/// is aboard, so it is ridden on its scheduled times, and its leg says so (`realtime_ignored`).
pub fn plan_from_ride<T, A>(
    state: &TransitState,
    router: &mut Router<T>,
    access_egress: &mut A,
    request: &RidePlanRequest,
    interrupt: &dyn Fn() -> bool,
) -> Result<PlanResponse, PlanError<T::Error, A::Error>>
where
    T: TransferSearch,
    A: AccessEgressSearch<Walk = T::Walk>,
{
    let date = validated_ride_plan(request)?;
    let snapshot = state.pin_for_service_date(request.now, date)?;
    plan_from_ride_pinned(&snapshot, router, access_egress, request, interrupt)
}

/// Plans from a ride over a snapshot the caller has already pinned.
///
/// # Errors
///
/// As [`plan_from_ride`]; a snapshot whose window doesn't have the start date has no such trip.
pub fn plan_from_ride_pinned<T, A>(
    snapshot: &TransitSnapshot,
    router: &mut Router<T>,
    access_egress: &mut A,
    request: &RidePlanRequest,
    interrupt: &dyn Fn() -> bool,
) -> Result<PlanResponse, PlanError<T::Error, A::Error>>
where
    T: TransferSearch,
    A: AccessEgressSearch<Walk = T::Walk>,
{
    let date = validated_ride_plan(request)?;
    let located =
        locate_ride(snapshot, &request.ride, date, request.now).map_err(|error| match error {
            RideLookupError::UnknownFeed(feed) => PlanError::State(StateError::UnknownFeed(feed)),
            RideLookupError::NotFound(missing) => PlanError::NotFound(missing),
            RideLookupError::NotRunning(why) => PlanError::NotRunning(why),
        })?;
    // A plan's journeys start at its origin and depart in its window; these start on the ride,
    // all at the moment it left the stop its first ride boards at, so the window is that moment.
    // The origin is where the rider can first get off: nothing is drawn from it, since no
    // journey walks from it.
    let plan = TransitRequest {
        origin: located.next_stop_at.unwrap_or(request.destination),
        destination: request.destination,
        departure: located.departure,
        window_seconds: 0,
        options: request.options,
        mode: request.mode,
        now: request.now,
    };
    let egress = access_egress
        .egress_table(
            &EgressRequest {
                destination: request.destination,
                mode: request.mode,
                snapshot,
            },
            interrupt,
        )
        .map_err(PlanError::AccessEgress)?;
    if interrupt() {
        // A search over an empty table would finish before ever checking the interrupt.
        access_egress.recycle_table(egress);
        return Err(PlanError::Interrupted);
    }
    // No direct route is searched: the rider is on a vehicle, not at a place to set off from.
    let direct = DirectSearch::NotSearched;
    if egress.is_empty() {
        access_egress.recycle_table(egress);
        return Ok(empty_response(
            snapshot,
            &plan,
            NoJourneysReason::NoEgress,
            &direct,
        ));
    }

    access_egress.enter_stage(PlanStage::Search);
    let query = OnBoardQuery {
        snapshot: snapshot.snapshot.clone(),
        ride: located.on_board,
        egress: &egress,
        filter: request.mode.route_filter(),
        max_further_trips: request.options.max_trips - 1,
    };
    let profile = router.on_board(&query, interrupt);
    // Recycled however the search ended, so that a cancelled query keeps it too.
    access_egress.recycle_table(egress);
    let profile = profile.map_err(|error| match error {
        SearchError::Interrupted => PlanError::Interrupted,
        other => PlanError::Search(other),
    })?;

    access_egress.enter_stage(PlanStage::Assemble);
    build_response(
        snapshot,
        &plan,
        profile,
        &direct,
        (
            access_egress,
            JourneyStart::OnBoard(located.realtime_ignored),
        ),
    )
    .map_err(PlanError::AccessEgress)
}
