//! JSON bytes in and out, so the server and the app answer requests identically.

use serde::{Deserialize, Serialize};
use serde_json::json;
use valinor_gtfs::LatLon;
use valinor_walk::WalkError;

use crate::departures::DeparturesRequest;
use crate::error::{PlanError, StateError};
use crate::nearby::{
    DEFAULT_HORIZON_SECONDS, DEFAULT_NEARBY_DEPARTURES, NearbyRequest, RouteDetailRequest,
    TripChoice,
};
use crate::plan::{DepartureRange, TransitOptions, TransitRequest, TravelMode};
use crate::plan_from_ride::{RideOrigin, RidePlanRequest};
use crate::response::language_supported;
use crate::ride::RideRequest;
use crate::stop_departures::StopDeparturesRequest;
use crate::street::{StreetError, StreetPlanner};

/// What the server or bridge sends back: a status and a JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonResponse {
    /// The HTTP status a server would send.
    pub status: u16,
    /// The JSON body: a response, or `{"error": ..., "kind": ...}`.
    pub body: Vec<u8>,
}

fn error_body(status: u16, kind: &str, message: impl Into<String>) -> JsonResponse {
    let body = json!({ "error": message.into(), "kind": kind });
    JsonResponse {
        status,
        body: serde_json::to_vec(&body).unwrap_or_default(),
    }
}

/// A coordinate in a request body.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct JsonCoordinate {
    /// Degrees north.
    pub lat: f64,
    /// Degrees east.
    pub lon: f64,
}

/// A transit planning request, as the server and the bridge take it.
///
/// It plans from a place, `origin`, or from a ride the rider is on, `from_ride`: exactly one.
#[derive(Debug, Clone, Deserialize)]
pub struct PlanRequestBody {
    /// Where the rider starts.
    #[serde(default)]
    pub origin: Option<JsonCoordinate>,
    /// The ride the rider is on, to plan from instead of a place. Its journeys depart with the
    /// ride, so a request with one has no `departure` or `window_seconds`.
    #[serde(default)]
    pub from_ride: Option<RideOriginBody>,
    /// Where the rider is going.
    pub destination: JsonCoordinate,
    /// The start of the departure window, in POSIX seconds; `now` when absent.
    #[serde(default)]
    pub departure: Option<i64>,
    /// The departure window's length in seconds; 60 minutes when absent.
    #[serde(default)]
    pub window_seconds: Option<u32>,
    /// `walking` (the default), `cycling`, or `wheelchair`.
    #[serde(default)]
    pub mode: Option<String>,
    /// A cycling client that warns about unknown bus bike policies can opt in to those buses.
    #[serde(default)]
    pub allow_unknown_bus_bikes: bool,
    /// A cycling client that warns on all transit can include any trip with no bike policy.
    #[serde(default)]
    pub allow_unknown_bikes: bool,
    /// The most trips a journey may use.
    #[serde(default)]
    pub max_trips: Option<u8>,
    /// The longest access or egress walk, in seconds.
    #[serde(default)]
    pub max_walk_seconds: Option<u32>,
    /// How many departures before its own each ride lists; two when absent.
    #[serde(default)]
    pub departures_before: Option<u8>,
    /// How many departures after its own each ride lists; six when absent.
    #[serde(default)]
    pub departures_after: Option<u8>,
    /// The narration language for walking and cycling legs (a BCP 47 tag); `en-US` when absent.
    #[serde(default)]
    pub language: Option<String>,
}

/// The ride a plan starts on, by the identifiers a plan's transit leg or a stop's departures
/// gave.
#[derive(Debug, Clone, Deserialize)]
pub struct RideOriginBody {
    /// The feed of the trip and its stops.
    pub feed: String,
    /// The trip's `trip_id`, as a leg's `trip` or a departure named it.
    pub trip_id: String,
    /// The trip's `start_date`.
    pub start_date: String,
    /// The next stop the vehicle reaches, by its `stop_id`: the first the rider can get off at.
    pub next_stop_id: String,
    /// When the trip reaches that stop, in POSIX seconds, as the leg's stop visit said; which
    /// visit is meant on a loop or a frequency trip. The one nearest now when absent.
    #[serde(default)]
    pub next_stop_arrival: Option<i64>,
}

/// What a planning request plans from.
enum PlanFrom {
    /// A place.
    Origin(TransitRequest),
    /// A ride the rider is on.
    Ride(RidePlanRequest),
}

/// A planning request from a place, for tests, which expect the body to parse as one.
#[cfg(test)]
pub(crate) fn parse_body_for_test(body: &[u8], now: i64) -> (TransitRequest, String) {
    match parse_plan(body, now) {
        Ok((PlanFrom::Origin(request), language)) => (request, language),
        Ok((PlanFrom::Ride(_), _)) => panic!("the body plans from a ride"),
        Err(response) => panic!(
            "the body doesn't parse: {}",
            String::from_utf8_lossy(&response.body)
        ),
    }
}

/// A planning request from a ride, for tests, which expect the body to parse as one.
#[cfg(test)]
pub(crate) fn parse_ride_plan_for_test(body: &[u8], now: i64) -> Result<RidePlanRequest, u16> {
    match parse_plan(body, now) {
        Ok((PlanFrom::Ride(request), _)) => Ok(request),
        Ok((PlanFrom::Origin(_), _)) => panic!("the body plans from a place"),
        Err(response) => Err(response.status),
    }
}

/// A request's travel mode, `walking` when absent.
fn parse_mode(
    mode: Option<&str>,
    allow_unknown_bus_bikes: bool,
    allow_unknown_bikes: bool,
) -> Result<TravelMode, JsonResponse> {
    match mode {
        None | Some("walking") => Ok(TravelMode::Walking),
        Some("cycling") if allow_unknown_bikes => Ok(TravelMode::CyclingWithUnknownPolicy),
        Some("cycling") if allow_unknown_bus_bikes => Ok(TravelMode::CyclingWithUnknownBusPolicy),
        Some("cycling") => Ok(TravelMode::Cycling),
        Some("wheelchair") => Ok(TravelMode::Wheelchair),
        Some(other) => Err(error_body(
            400,
            "invalid_request",
            format!("unknown mode {other:?}"),
        )),
    }
}

fn parse_json<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, JsonResponse> {
    serde_json::from_slice(body)
        .map_err(|error| error_body(400, "invalid_request", error.to_string()))
}

fn parse_plan(body: &[u8], now: i64) -> Result<(PlanFrom, String), JsonResponse> {
    let parsed: PlanRequestBody = parse_json(body)?;
    let mode = parse_mode(
        parsed.mode.as_deref(),
        parsed.allow_unknown_bus_bikes,
        parsed.allow_unknown_bikes,
    )?;
    let language = parsed
        .language
        .clone()
        .unwrap_or_else(|| "en-US".to_owned());
    if !language_supported(&language) {
        return Err(error_body(
            400,
            "invalid_request",
            format!("unsupported language {language:?}"),
        ));
    }
    let defaults = TransitOptions::default();
    let options = TransitOptions {
        max_trips: parsed.max_trips.unwrap_or(defaults.max_trips),
        max_walk_seconds: parsed.max_walk_seconds.unwrap_or(defaults.max_walk_seconds),
        departures: DepartureRange {
            before: parsed
                .departures_before
                .unwrap_or(defaults.departures.before),
            after: parsed.departures_after.unwrap_or(defaults.departures.after),
            ..defaults.departures
        },
    };
    let destination = LatLon {
        lat: parsed.destination.lat,
        lon: parsed.destination.lon,
    };
    let invalid = |message: &str| Err(error_body(400, "invalid_request", message));
    let origin = match (parsed.origin, parsed.from_ride) {
        (Some(origin), None) => origin,
        (None, Some(ride)) => {
            if parsed.departure.is_some() || parsed.window_seconds.is_some() {
                return invalid("a plan from a ride departs with the ride, not in a window");
            }
            let request = RidePlanRequest {
                ride: RideOrigin {
                    feed: ride.feed,
                    trip_id: ride.trip_id,
                    start_date: ride.start_date,
                    next_stop_id: ride.next_stop_id,
                    next_stop_arrival: ride.next_stop_arrival,
                },
                destination,
                options,
                mode,
                now,
            };
            return Ok((PlanFrom::Ride(request), language));
        }
        (Some(_), Some(_)) => return invalid("a plan is from an origin or a ride, not both"),
        (None, None) => return invalid("a plan needs an origin or a ride to plan from"),
    };
    let mut request = TransitRequest::new(
        LatLon {
            lat: origin.lat,
            lon: origin.lon,
        },
        destination,
        parsed.departure.unwrap_or(now),
        now,
    );
    request.mode = mode;
    if let Some(seconds) = parsed.window_seconds {
        request.window_seconds = seconds;
    }
    request.options = options;
    Ok((PlanFrom::Origin(request), language))
}

/// A nearby-departures request, as the server and the bridge take it.
#[derive(Debug, Clone, Deserialize)]
pub struct NearbyRequestBody {
    /// Where the rider is.
    pub location: JsonCoordinate,
    /// When the rider sets off, in POSIX seconds; `now` when absent.
    #[serde(default)]
    pub time: Option<i64>,
    /// `walking` (the default) or `wheelchair`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Include wheelchair-inaccessible trips and stops when browsing service.
    #[serde(default)]
    pub include_inaccessible: bool,
    /// The longest walk to a stop, in seconds; 30 minutes when absent.
    #[serde(default)]
    pub max_walk_seconds: Option<u32>,
    /// How far ahead departures are listed, in seconds; two hours when absent.
    #[serde(default)]
    pub horizon_seconds: Option<u32>,
    /// How many departures that run each page lists (canceled and skipped ones among
    /// them don't count), at most ten; three when absent.
    #[serde(default)]
    pub max_departures: Option<u8>,
    /// How many routes to list, soonest first; 50 when absent.
    #[serde(default)]
    pub max_routes: Option<u32>,
}

/// A route-detail request, as the server and the bridge take it,
/// by the identifiers a nearby response gave.
#[derive(Debug, Clone, Deserialize)]
pub struct RouteRequestBody {
    /// The route's feed.
    pub feed: String,
    /// `route_id`.
    pub route_id: String,
    /// The page's `headsigns`, as the nearby page gave them; empty for a page without any.
    pub headsigns: Vec<String>,
    /// The stop's `stop_id`, in the route's feed.
    pub stop_id: String,
    /// When the rider sets off, in POSIX seconds; `now` when absent.
    #[serde(default)]
    pub time: Option<i64>,
    /// `walking` (the default) or `wheelchair`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Include wheelchair-inaccessible trips and stops when browsing service.
    #[serde(default)]
    pub include_inaccessible: bool,
    /// The walk to the stop, in seconds; zero when absent.
    #[serde(default)]
    pub walk_seconds: Option<u32>,
    /// How far ahead departures are listed, in seconds; two hours when absent.
    #[serde(default)]
    pub horizon_seconds: Option<u32>,
    /// How many departures that run to list (canceled and skipped ones among them don't
    /// count), at most ten; three when absent.
    #[serde(default)]
    pub max_departures: Option<u8>,
    /// The trip whose stops to show, by a departure's `trip_id`; the next that runs when absent.
    #[serde(default)]
    pub trip_id: Option<String>,
    /// That departure's `start_date`, which tells a trip's runs on two service days apart.
    #[serde(default)]
    pub start_date: Option<String>,
}

/// A ride lookup, as the server and the bridge take it, by the identifiers a plan gave:
/// a transit leg's stops, and one of its `departures`.
#[derive(Debug, Clone, Deserialize)]
pub struct RideRequestBody {
    /// The feed of the leg's stops.
    pub feed: String,
    /// The leg's boarding stop: its first stop's `stop_id`.
    pub board_stop_id: String,
    /// The leg's alighting stop: its last stop's `stop_id`. When absent, the ride goes on
    /// from the boarding stop to where its vehicle stops carrying riders.
    #[serde(default)]
    pub alight_stop_id: Option<String>,
    /// The departure's `trip_id`.
    pub trip_id: String,
    /// The departure's `start_date`, or the leg's trip's when the departure leaves it out.
    pub start_date: String,
    /// The departure's `departure`, which tells a frequency trip's runs apart; the first run
    /// of the trip on its date when absent.
    #[serde(default)]
    pub departure: Option<i64>,
    /// The plan's mode: `walking` (the default), `cycling`, or `wheelchair`.
    #[serde(default)]
    pub mode: Option<String>,
    /// A cycling client that warns about unknown bus bike policies can opt in to those buses.
    #[serde(default)]
    pub allow_unknown_bus_bikes: bool,
    /// A cycling client that warns on all transit can include any trip with no bike policy.
    #[serde(default)]
    pub allow_unknown_bikes: bool,
}

fn parse_ride(body: &[u8], now: i64) -> Result<RideRequest, JsonResponse> {
    let parsed: RideRequestBody = parse_json(body)?;
    Ok(RideRequest {
        feed: parsed.feed,
        board_stop_id: parsed.board_stop_id,
        alight_stop_id: parsed.alight_stop_id,
        trip_id: parsed.trip_id,
        start_date: parsed.start_date,
        departure: parsed.departure,
        mode: parse_mode(
            parsed.mode.as_deref(),
            parsed.allow_unknown_bus_bikes,
            parsed.allow_unknown_bikes,
        )?,
        now,
    })
}

/// A departures lookup, as the server and the bridge take it, by the identifiers a plan gave:
/// a transit leg's stops, and the time to list departures around.
#[derive(Debug, Clone, Deserialize)]
pub struct DeparturesRequestBody {
    /// The feed of the two stops.
    pub feed: String,
    /// The boarding stop's `stop_id`: a leg's first stop's.
    pub board_stop_id: String,
    /// The alighting stop's `stop_id`: a leg's last stop's.
    pub alight_stop_id: String,
    /// The departure time to centre the list on, in POSIX seconds.
    pub around: i64,
    /// How many departures leaving before `around` to list, at most ten; two when absent.
    #[serde(default)]
    pub departures_before: Option<u8>,
    /// How many departures leaving at `around` or later to list, at most ten; six when absent.
    #[serde(default)]
    pub departures_after: Option<u8>,
    /// When the rider can be at the boarding stop, in POSIX seconds:
    /// departures leaving before it are `missed`. None is when absent.
    #[serde(default)]
    pub ready: Option<i64>,
    /// The plan's mode: `walking` (the default), `cycling`, or `wheelchair`.
    #[serde(default)]
    pub mode: Option<String>,
    /// A cycling client that warns about unknown bus bike policies can opt in to those buses.
    #[serde(default)]
    pub allow_unknown_bus_bikes: bool,
    /// A cycling client that warns on all transit can include any trip with no bike policy.
    #[serde(default)]
    pub allow_unknown_bikes: bool,
}

pub(crate) fn parse_departures(body: &[u8], now: i64) -> Result<DeparturesRequest, JsonResponse> {
    let parsed: DeparturesRequestBody = parse_json(body)?;
    let defaults = DepartureRange::default();
    Ok(DeparturesRequest {
        feed: parsed.feed,
        board_stop_id: parsed.board_stop_id,
        alight_stop_id: parsed.alight_stop_id,
        around: parsed.around,
        range: DepartureRange {
            before: parsed.departures_before.unwrap_or(defaults.before),
            after: parsed.departures_after.unwrap_or(defaults.after),
            ..defaults
        },
        ready: parsed.ready,
        mode: parse_mode(
            parsed.mode.as_deref(),
            parsed.allow_unknown_bus_bikes,
            parsed.allow_unknown_bikes,
        )?,
        now,
    })
}

/// A stop's departures, as the server and the bridge take it: every route's departures from
/// one stop in a span of time, by the identifiers a plan gave.
#[derive(Debug, Clone, Deserialize)]
pub struct StopDeparturesRequestBody {
    /// The feed of the stop.
    pub feed: String,
    /// The stop's `stop_id`.
    pub stop_id: String,
    /// The earliest departure to list, in POSIX seconds, inclusive; it may be in the past.
    pub from: i64,
    /// The latest departure to list, in POSIX seconds, inclusive; at most two hours after `from`.
    pub to: i64,
    /// A later stop's `stop_id`, in the same feed: each departure that lets the rider off
    /// there says when it gets there.
    #[serde(default)]
    pub alight_stop_id: Option<String>,
    /// `walking` (the default), `cycling`, or `wheelchair`.
    #[serde(default)]
    pub mode: Option<String>,
    /// A cycling client that warns about unknown bus bike policies can opt in to those buses.
    #[serde(default)]
    pub allow_unknown_bus_bikes: bool,
    /// A cycling client that warns on all transit can include any trip with no bike policy.
    #[serde(default)]
    pub allow_unknown_bikes: bool,
}

pub(crate) fn parse_stop_departures(
    body: &[u8],
    now: i64,
) -> Result<StopDeparturesRequest, JsonResponse> {
    let parsed: StopDeparturesRequestBody = parse_json(body)?;
    Ok(StopDeparturesRequest {
        feed: parsed.feed,
        stop_id: parsed.stop_id,
        from: parsed.from,
        to: parsed.to,
        alight_stop_id: parsed.alight_stop_id,
        mode: parse_mode(
            parsed.mode.as_deref(),
            parsed.allow_unknown_bus_bikes,
            parsed.allow_unknown_bikes,
        )?,
        now,
    })
}

pub(crate) fn parse_nearby(body: &[u8], now: i64) -> Result<NearbyRequest, JsonResponse> {
    let parsed: NearbyRequestBody = parse_json(body)?;
    let mut request = NearbyRequest::new(
        LatLon {
            lat: parsed.location.lat,
            lon: parsed.location.lon,
        },
        parsed.time.unwrap_or(now),
        now,
    );
    request.mode = parse_mode(parsed.mode.as_deref(), false, false)?;
    request.include_inaccessible = parsed.include_inaccessible;
    request.max_walk_seconds = parsed.max_walk_seconds.unwrap_or(request.max_walk_seconds);
    request.horizon_seconds = parsed.horizon_seconds.unwrap_or(request.horizon_seconds);
    request.max_departures = parsed.max_departures.unwrap_or(request.max_departures);
    request.max_routes = parsed.max_routes.or(request.max_routes);
    Ok(request)
}

fn parse_route(body: &[u8], now: i64) -> Result<RouteDetailRequest, JsonResponse> {
    let parsed: RouteRequestBody = parse_json(body)?;
    let trip = match (parsed.trip_id, parsed.start_date) {
        (Some(trip_id), start_date) => Some(TripChoice {
            trip_id,
            start_date,
        }),
        (None, None) => None,
        (None, Some(_)) => {
            return Err(error_body(
                400,
                "invalid_request",
                "a start_date needs the trip_id it is of",
            ));
        }
    };
    Ok(RouteDetailRequest {
        feed: parsed.feed,
        route_id: parsed.route_id,
        headsigns: parsed.headsigns,
        stop_id: parsed.stop_id,
        time: parsed.time.unwrap_or(now),
        now,
        mode: parse_mode(parsed.mode.as_deref(), false, false)?,
        include_inaccessible: parsed.include_inaccessible,
        walk_seconds: parsed.walk_seconds.unwrap_or(0),
        horizon_seconds: parsed.horizon_seconds.unwrap_or(DEFAULT_HORIZON_SECONDS),
        max_departures: parsed.max_departures.unwrap_or(DEFAULT_NEARBY_DEPARTURES),
        trip,
    })
}

impl StreetPlanner {
    /// Answers a JSON nearby-departures request, as the HTTP endpoint and the app's bridge do.
    pub fn nearby_json(&self, body: &[u8], now: i64, interrupt: &dyn Fn() -> bool) -> JsonResponse {
        let request = match parse_nearby(body, now) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        match self.nearby(&request, interrupt) {
            Ok(response) => ok_body(&response),
            Err(error) => plan_error(&error),
        }
    }

    /// Answers a JSON route-detail request, as the HTTP endpoint and the app's bridge do.
    pub fn route_json(&self, body: &[u8], now: i64, interrupt: &dyn Fn() -> bool) -> JsonResponse {
        let request = match parse_route(body, now) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        match self.route_detail(&request, interrupt) {
            Ok(response) => ok_body(&response),
            Err(error) => plan_error(&error),
        }
    }

    /// Answers a JSON ride lookup, as the HTTP endpoint and the app's bridge do.
    pub fn ride_json(&self, body: &[u8], now: i64, interrupt: &dyn Fn() -> bool) -> JsonResponse {
        let request = match parse_ride(body, now) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        match self.ride(&request, interrupt) {
            Ok(response) => ok_body(&response),
            Err(error) => plan_error(&error),
        }
    }

    /// Answers a JSON departures lookup, as the HTTP endpoint and the app's bridge do.
    pub fn departures_json(
        &self,
        body: &[u8],
        now: i64,
        interrupt: &dyn Fn() -> bool,
    ) -> JsonResponse {
        let request = match parse_departures(body, now) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        match self.departures(&request, interrupt) {
            Ok(response) => ok_body(&response),
            Err(error) => plan_error(&error),
        }
    }

    /// Answers a JSON stop's departures request, as the HTTP endpoint and the app's bridge do.
    pub fn stop_departures_json(
        &self,
        body: &[u8],
        now: i64,
        interrupt: &dyn Fn() -> bool,
    ) -> JsonResponse {
        let request = match parse_stop_departures(body, now) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        match self.stop_departures(&request, interrupt) {
            Ok(response) => ok_body(&response),
            Err(error) => plan_error(&error),
        }
    }

    /// Answers a JSON planning request, as the HTTP endpoint and the app's bridge do.
    ///
    /// A request with `from_ride` plans from that ride (see [`StreetPlanner::plan_from_ride`]).
    pub fn plan_json(&self, body: &[u8], now: i64, interrupt: &dyn Fn() -> bool) -> JsonResponse {
        let (from, language) = match parse_plan(body, now) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        let answer = match from {
            PlanFrom::Origin(request) => self.plan(&request, &language, interrupt),
            PlanFrom::Ride(request) => self.plan_from_ride(&request, &language, interrupt),
        };
        match answer {
            Ok(response) => ok_body(&response),
            Err(error) => plan_error(&error),
        }
    }

    /// Answers a vehicle lookup as JSON.
    pub fn vehicle_json(&self, feed: &str, id: &str, now: i64) -> JsonResponse {
        match self.vehicle(now, feed, id) {
            Ok(update) => match serde_json::to_vec(&update) {
                Ok(body) => JsonResponse { status: 200, body },
                Err(error) => error_body(500, "internal", error.to_string()),
            },
            Err(error) => state_error(&error),
        }
    }
}

fn ok_body<T: Serialize>(response: &T) -> JsonResponse {
    match serde_json::to_vec(response) {
        Ok(body) => JsonResponse { status: 200, body },
        Err(error) => error_body(500, "internal", error.to_string()),
    }
}

pub(crate) fn state_error(error: &StateError) -> JsonResponse {
    match error {
        StateError::DateNotCovered(_) | StateError::ServiceDateNotCovered(_) => {
            error_body(404, "date_not_covered", error.to_string())
        }
        StateError::UnknownFeed(_) => error_body(404, "unknown_feed", error.to_string()),
        // The request is valid, but for a date this server doesn't plan.
        StateError::OutOfWindow(_) => error_body(400, "out_of_window", error.to_string()),
        // Not the request's fault, and not for long: the service window is being rebuilt.
        StateError::NotReady => error_body(503, "not_ready", error.to_string()),
        other => error_body(500, "internal", other.to_string()),
    }
}

fn plan_error(error: &PlanError<WalkError, StreetError>) -> JsonResponse {
    match error {
        PlanError::InvalidRequest(reason) => error_body(400, "invalid_request", *reason),
        PlanError::Interrupted => error_body(499, "interrupted", error.to_string()),
        PlanError::State(state) => state_error(state),
        PlanError::NotFound(missing) => error_body(
            404,
            &format!("unknown_{}", missing.name()),
            error.to_string(),
        ),
        // It's there, but real-time data took it away: what was asked conflicts with now.
        PlanError::NotRunning(why) => {
            error_body(409, &format!("departure_{}", why.name()), error.to_string())
        }
        PlanError::AccessEgress(StreetError::NoStreetNearby(which)) => error_body(
            400,
            "no_street_nearby",
            format!("no street near the {which}"),
        ),
        other => error_body(500, "internal", other.to_string()),
    }
}
