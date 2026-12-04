//! A stop's departures: every route's departures from one stop in a span of time.
//!
//! See `docs/transit.md` ("Departures from a stop"). A rider who has just boarded a vehicle
//! may have boarded another than the plan's: this lists every vehicle that left the stop around
//! then, whatever its route, so the rider can say which one they are on. The span may reach into
//! the past. A request may name a later stop, and each departure then says whether it lets the
//! rider off there, and when.
//!
//! Like [`crate::plan`], this has no clock: `now` is always an argument.

use core::error::Error;

use crate::error::{Missing, PlanError, StateError};
use crate::plan::TravelMode;
use crate::response::{StopDeparturesResponse, StopPairError, build_stop_departures};
use crate::state::{Departing, TransitSnapshot, TransitState};

/// The longest span of departures a stop's departures may ask for: two hours.
///
/// A busy stop has hundreds of departures in a few hours, each described in full; a client
/// that wants to know which vehicle a rider boarded asks for minutes.
pub const MAX_STOP_DEPARTURES_SECONDS: i64 = 2 * 3600;

/// Every departure from one stop between two moments, by the identifiers a plan gave.
#[derive(Debug, Clone)]
pub struct StopDeparturesRequest {
    /// The feed of the stop.
    pub feed: String,
    /// The stop, by its `stop_id` in the feed.
    pub stop_id: String,
    /// The earliest departure to list, in POSIX seconds, inclusive.
    pub from: i64,
    /// The latest departure to list, in POSIX seconds, inclusive.
    pub to: i64,
    /// A later stop, by its `stop_id` in the feed: each departure that lets the rider off there
    /// says when it gets there. `None` for none.
    pub alight_stop_id: Option<String>,
    /// The travel mode, whose rules the departures are read with.
    pub mode: TravelMode,
    /// The moment the query runs, in POSIX seconds.
    pub now: i64,
}

/// Checks a request's span.
fn validated<T: Error + 'static, A: Error + 'static>(
    request: &StopDeparturesRequest,
) -> Result<(), PlanError<T, A>> {
    if request.from > request.to {
        return Err(PlanError::InvalidRequest(
            "a stop's departures end before they begin",
        ));
    }
    if request.to.saturating_sub(request.from) > MAX_STOP_DEPARTURES_SECONDS {
        return Err(PlanError::InvalidRequest(
            "a stop's departures span more than two hours",
        ));
    }
    Ok(())
}

/// Answers a stop's departures over one pinned snapshot, pinning one as a plan departing in
/// the span would: the current one when its window has the span's service days, else a window
/// around it with the same feeds.
///
/// # Errors
///
/// If the request is invalid or names what isn't there, no timetable covers the span,
/// or `interrupt` asks to stop.
pub fn stop_departures<T, A>(
    state: &TransitState,
    request: &StopDeparturesRequest,
    interrupt: &dyn Fn() -> bool,
) -> Result<StopDeparturesResponse, PlanError<T, A>>
where
    T: Error + 'static,
    A: Error + 'static,
{
    validated(request)?;
    let snapshot = state.pin_departing(
        request.now,
        request.from,
        request.to,
        Departing::InFeed(&request.feed),
    )?;
    stop_departures_pinned(&snapshot, request, interrupt)
}

/// Answers a stop's departures over a snapshot the caller has already pinned.
///
/// # Errors
///
/// As [`stop_departures`], but for the span's coverage: a snapshot whose window doesn't have
/// the span's service days lists what it has.
pub fn stop_departures_pinned<T, A>(
    snapshot: &TransitSnapshot,
    request: &StopDeparturesRequest,
    interrupt: &dyn Fn() -> bool,
) -> Result<StopDeparturesResponse, PlanError<T, A>>
where
    T: Error + 'static,
    A: Error + 'static,
{
    validated::<T, A>(request)?;
    let response = build_stop_departures(snapshot, request).map_err(|error| match error {
        StopPairError::UnknownFeed(feed) => PlanError::State(StateError::UnknownFeed(feed)),
        StopPairError::UnknownStop => PlanError::NotFound(Missing::Stop),
    })?;
    if interrupt() {
        return Err(PlanError::Interrupted);
    }
    Ok(response)
}
