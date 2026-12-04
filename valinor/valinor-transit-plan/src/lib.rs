//! Connects the compiled timetable, GTFS-RT overlay, and router, and builds rider-facing responses.
//!
//! See `docs/transit.md` for the design this crate serves. In outline:
//!
//! - [`TransitBuild`] loads a build directory: a chosen subset of its feeds' timetables,
//!   and the transfer tiles present on disk, checked against the build's manifest.
//! - [`TransitState`] owns the compiled timetables and service windows, accepts optional GTFS-RT
//!   bytes per feed, and publishes an immutable [`TransitSnapshot`] that a query pins.
//!   It has no runtime, network access, or clock; `now` is always an argument,
//!   so a server and a phone use it identically.
//! - [`plan`] answers a [`TransitRequest`] over one pinned snapshot, using an
//!   [`AccessEgressSearch`] for stop tables and a [`valinor_transit::TransferSearch`] for walks,
//!   and [`plan_from_ride()`] answers a [`RidePlanRequest`] alike, for a rider already on a trip.
//! - [`nearby()`] answers which routes a rider can catch near a place, a page per headsign,
//!   and [`route_detail()`] one page of them from one stop, over a pinned snapshot alike.
//! - [`ride()`] describes one of a plan ride's departures as the plan's leg on it would be,
//!   and [`departures()`] lists every route's departures between two stops around a moment,
//!   as a plan's ride lists them around its own.
//! - [`stop_departures()`] lists every route's departures from one stop in a span of time,
//!   which may reach into the past, for a rider who has just boarded one of them.
//! - [`PlanResponse`] is the rider-facing JSON answer, with its own endpoint's schema
//!   rather than Valhalla's.
//! - [`CompiledLookup`] is the bridge that lets the GTFS-RT overlay builder see compiled GTFS.

mod build;
mod departures;
mod error;
mod json;
mod lookup;
mod nearby;
mod plan;
mod plan_from_ride;
pub mod response;
mod ride;
mod state;
mod stop_departures;
mod street;
mod window;
mod window_cache;
#[cfg(test)]
mod window_tests;

#[cfg(test)]
mod build_tests;
#[cfg(test)]
mod departure_tests;
#[cfg(test)]
mod e2e_tests;
#[cfg(test)]
mod multi_feed_regressions;
#[cfg(test)]
mod multi_feed_tests;
#[cfg(test)]
mod nearby_seated_tests;
#[cfg(test)]
mod nearby_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod scenario_tests;
#[cfg(test)]
mod street_tests;
#[cfg(test)]
mod testing;

pub use build::{
    BuildLoadError, BuildLoadReport, LoadOptions, TransitBuild, default_decode_limits,
};
pub use departures::{DeparturesRequest, departures, departures_pinned};
pub use error::{Missing, NotRunning, PlanError, StateError};
pub use json::{
    DeparturesRequestBody, JsonCoordinate, JsonResponse, NearbyRequestBody, PlanRequestBody,
    RideOriginBody, RideRequestBody, RouteRequestBody, StopDeparturesRequestBody,
};
pub use lookup::CompiledLookup;
pub use nearby::{
    DEFAULT_HORIZON_SECONDS, DEFAULT_NEARBY_DEPARTURES, DEFAULT_NEARBY_WALK_SECONDS, NearbyRequest,
    RouteDetailRequest, TripChoice, nearby, nearby_pinned, route_detail, route_detail_pinned,
};
pub use plan::{
    AccessEgressRequest, AccessEgressSearch, AccessEgressTables, AccessRequest, DepartureRange,
    DirectSearch, EgressRequest, MAX_DEPARTURE_WINDOW_SECONDS, MAX_RANGE_DEPARTURES, PlanStage,
    TransitOptions, TransitRequest, TravelMode, plan, plan_pinned,
};
pub use plan_from_ride::{RideOrigin, RidePlanRequest, plan_from_ride, plan_from_ride_pinned};
pub use response::{
    Accessibility, DepartureFromStop, DepartureStatus, DeparturesResponse, NearbyResponse,
    PlanResponse, RideDeparture, RideResponse, RouteDetailResponse, StopDeparturesResponse,
    StopMovedNotice, Vehicle, VehicleUpdate, WalkManeuver, WalkPath,
};
pub use ride::{RideRequest, ride, ride_pinned};
pub use state::{
    Departing, FeedUpdate, IngestAndRefresh, IngestOutcome, ModeSnaps, NewStopTables, StateConfig,
    StopLocation, StopSnapper, TransitSnapshot, TransitState,
};
pub use stop_departures::{
    MAX_STOP_DEPARTURES_SECONDS, StopDeparturesRequest, stop_departures, stop_departures_pinned,
};
pub use street::{
    OpenPlannerError, PrepareReport, ServiceLimits, StreetConfig, StreetError, StreetPlanError,
    StreetPlanner,
};
pub use window_cache::{SystemClock, WallClock, WindowCache};
#[cfg(test)]
mod seated_realtime_tests;
