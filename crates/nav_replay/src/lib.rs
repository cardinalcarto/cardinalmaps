//! Replaying a recorded navigation session through the app's own navigation code, without a
//! screen or a phone: the fixes a session log holds are fed back into a
//! [`NavigationSession`], route for route and in the order the app saw them, and what it
//! makes of each fix comes out beside what the app recorded at the time.
//!
//! The point is to judge off-route detection on real drives. A replay runs whatever detector
//! this build of `routing_flutter` has, so replaying the same logs before and after a change
//! to it shows what the change does to each drive, fix by fix.
//!
//! A replay mirrors the app rather than approximating it. Each fix is map matched with the
//! recent fixes before it, chosen exactly as the app's `MatchWindow` chooses them, by a
//! [`Matcher`]: the app's own over routing tiles ([`TileMatcher`]), or none
//! ([`NoMatcher`]), in which case navigation follows the raw fixes, as the app does where it
//! has no tiles. Routes start and change where the log says they did, each with its
//! context from the same matcher's tiles, as the app asks its own for it, so that the
//! off-route detector's estimates are replayed too where the tiles allow. Experimental
//! off-route detection, which lets those estimates say when the trip is off the route, is
//! on or off for each fix as the app recorded it (`estimate_decides` in its outcome), so a
//! drive recorded either way replays as it went. There is no clock:
//! a replay only puts events in their recorded order, so it runs as fast as navigation can.
//!
//! Replay sessions are detached from any active recording. Older recordings lack fix IDs,
//! so equal-time fixes are paired in arrival order. A skipped fix with a duplicate time
//! cannot always be distinguished in that format.

use nav_log::proto::{self, fix_outcome, record::Payload, route::Reason};
use nav_log::{ReadError, SessionReader};
use routing_flutter::api::directions::NavigableRoute;
use routing_flutter::api::matching::MatchedPosition;
use routing_flutter::api::navigation::{NavLocation, NavUpdate, NavigationMode, NavigationSession};
use routing_flutter::api::route_context::RouteContext;
use routing_flutter::api::router::OfflineRouter;
use std::collections::{HashMap, HashSet, VecDeque};

// Keep these rules in sync with Flutter's MatchWindow in road_matcher.dart.
const RECENT_WINDOW_MS: i64 = 20_000;
const SAMPLE_INTERVAL_MS: i64 = 5_000;

/// How long fixes may stop, in milliseconds, before the window starts over (`matchGap`).
const MATCH_GAP_MS: i64 = 10_000;

/// How far back the fixes matched with each new one go, in milliseconds (`matchWindow`).
const MATCH_WINDOW_MS: i64 = 300_000;

/// The most fixes matched together (`maxMatchFixes`).
const MAX_MATCH_FIXES: usize = 300;

/// Which of a session's fixes a replay gives to navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixes {
    /// Only the fixes the app itself processed (those with a recorded outcome): what the
    /// app did. The app hands navigation only the newest fix whenever it is free, so on a
    /// busy phone some fixes are never processed; this replays the same ones.
    Recorded,
    /// Every fix from the first route on: what navigation would make of the whole drive,
    /// had it processed every fix that came.
    All,
}

/// Matches a window of recent fixes to the roads, as the app's matcher does.
pub trait Matcher {
    /// Where on the roads the last fix of `window` was, matched together with the fixes
    /// before it (oldest first), for a trip traveling by `mode`, by wheelchair if `mode` is
    /// walking and `wheelchair` is set; none if it couldn't be matched.
    fn match_position(
        &mut self,
        mode: NavigationMode,
        wheelchair: bool,
        window: &[NavLocation],
    ) -> Option<MatchedPosition>;

    /// What the matcher's tiles say of `route`, for a trip traveling by `mode` (by
    /// wheelchair as for [`Self::match_position`]), as the app asks its own tiles when a
    /// route starts; none if there are no tiles or they can't place the route. Navigation
    /// is given it with the route, for the off-route detector.
    fn route_context(
        &mut self,
        route: &NavigableRoute,
        mode: NavigationMode,
        wheelchair: bool,
    ) -> Option<RouteContext>;
}

/// No tiles: nothing is ever matched, so navigation follows the raw fixes, as the app does
/// where it has no routing tiles for the trip. No route has a context either, so the
/// off-route detector makes no estimates.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoMatcher;

impl Matcher for NoMatcher {
    fn match_position(
        &mut self,
        _mode: NavigationMode,
        _wheelchair: bool,
        _window: &[NavLocation],
    ) -> Option<MatchedPosition> {
        None
    }

    fn route_context(
        &mut self,
        _route: &NavigableRoute,
        _mode: NavigationMode,
        _wheelchair: bool,
    ) -> Option<RouteContext> {
        None
    }
}

/// The app's own matcher over routing tiles: [`OfflineRouter::match_position`], which the
/// app calls for each fix it navigates by.
///
/// It matches the same windows the same way, so over the tiles the trip had, a replay gets
/// the matches the app got; over other tiles (another release, or a different region's
/// bundle), the matches may differ where the roads do.
pub struct TileMatcher {
    router: OfflineRouter,
}

impl TileMatcher {
    /// Opens routing tile sets, such as a phone bundle's `tiles.tar`, as one router, as
    /// [`OfflineRouter::open`] does without an expected build. Errs with the router's
    /// description of what is wrong with them.
    pub fn open(tiles: Vec<String>) -> Result<Self, String> {
        OfflineRouter::open(tiles, None)
            .map(|router| Self { router })
            .map_err(|error| error.message)
    }
}

impl Matcher for TileMatcher {
    fn match_position(
        &mut self,
        mode: NavigationMode,
        wheelchair: bool,
        window: &[NavLocation],
    ) -> Option<MatchedPosition> {
        self.router
            .match_position(mode, wheelchair, window.to_vec())
    }

    /// [`OfflineRouter::route_context`], which the app calls for each route it navigates.
    fn route_context(
        &mut self,
        route: &NavigableRoute,
        mode: NavigationMode,
        wheelchair: bool,
    ) -> Option<RouteContext> {
        self.router.route_context(route, mode, wheelchair)
    }
}

/// What a replay made of one fix.
#[derive(Clone, Debug, PartialEq)]
pub struct FixResult {
    /// When the fix's record was written, in microseconds since the session started.
    pub elapsed_us: u64,
    /// The fix, as the log holds it.
    pub fix: proto::Fix,
    /// Which route navigation followed for it: 0 for the first route, one more for each
    /// route record after it.
    pub route_index: usize,
    /// This operation set the route, rather than updating the current one.
    pub starts_route: bool,
    /// Where the matcher put the fix, given to navigation with it; none where it couldn't
    /// be matched, and for a fix a route was started from, which navigation takes as it
    /// came, as the app does.
    pub matched: Option<MatchedPosition>,
    /// What navigation made of the fix in the replay, as the app would have recorded it,
    /// with the off-route detector's estimate where the route had a context.
    pub replayed: proto::FixOutcome,
    /// What the app recorded it made of the fix, if it processed the fix.
    pub recorded: Option<proto::FixOutcome>,
}

/// A replayed session.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay {
    /// The session's header.
    pub header: proto::SessionHeader,
    /// What the replay made of each fix it gave navigation, in the order navigation took
    /// them. A fix that also started a reroute has a result for each operation.
    pub results: Vec<FixResult>,
    /// Distinct input arrivals, counting a fix reused for rerouting once.
    pub fix_count: usize,
    /// How many route records the replay followed: the first, and one for each reroute.
    pub routes: usize,
    /// Whether the file ended partway through a record, as one does when the app dies while
    /// writing it. The replay covers everything before that record.
    pub truncated: bool,
}

/// Why a session couldn't be replayed.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// The file couldn't be read, or is damaged somewhere before its end.
    #[error("{0}")]
    Read(#[from] ReadError),
    /// The file has no records, or its first record isn't the session header.
    #[error("the session log doesn't start with a header")]
    MissingHeader,
    /// The header doesn't say how the trip travels, or says it in a way this build doesn't
    /// know, so there is no navigation mode to replay with. Holds the mode's number.
    #[error("the session header has no travel mode this replay knows (mode {0})")]
    UnknownMode(i32),
    /// A route record says neither that it is the first route nor a reroute. Holds the
    /// reason's number.
    #[error("a route record has no reason this replay knows (reason {0})")]
    UnknownRouteReason(i32),
    /// A route record's bytes aren't a route as the app logs one.
    #[error("a route record can't be read: {0}")]
    BadRoute(String),
    /// A reroute comes before any first route, so there is no navigation to change.
    #[error("a reroute comes before the first route")]
    RerouteBeforeInitial,
    /// A route comes before any fix, so there is nothing to start it from.
    #[error("a route comes before any fix")]
    RouteBeforeFix,
    /// The app recorded what navigation made of a fix before any route started it.
    #[error("an outcome for the fix at {0} ms comes before the first route")]
    OutcomeBeforeRoute(i64),
    /// The app recorded what navigation made of a fix that has no record of its own, so
    /// there is no fix to replay. Holds the fix's `timestamp_ms`.
    #[error("an outcome names a fix at {0} ms that the log doesn't hold")]
    UnknownFix(i64),
    #[error("the session log has no preceding fix with ID {0}")]
    UnknownFixId(u32),
    #[error("the session log repeats fix ID {0}")]
    DuplicateFixId(u32),
    #[error("the fix reference in a route or outcome is inconsistent")]
    InconsistentFix,
}

/// The app's sparse five-minute history for matching each new fix.
/// Both replay and recordings made in tests use this window.
#[derive(Debug, Default)]
pub struct MatchWindow {
    fixes: Vec<NavLocation>,
}

impl MatchWindow {
    /// The sampled fixes, oldest first.
    pub fn fixes(&self) -> &[NavLocation] {
        &self.fixes
    }

    /// Add a raw arrival, including fixes skipped by navigation.
    pub fn add(&mut self, fix: NavLocation) {
        let at = fix.timestamp_ms;
        if let Some(last) = self.fixes.last()
            && at.saturating_sub(last.timestamp_ms) > MATCH_GAP_MS
        {
            self.fixes.clear();
        }
        self.fixes.push(fix);
        // Preserve every recent arrival and the first in each older clock interval.
        let mut sampled = HashSet::new();
        self.fixes.retain(|old| {
            let age = at.saturating_sub(old.timestamp_ms);
            age < MATCH_WINDOW_MS
                && (age < RECENT_WINDOW_MS || sampled.insert(old.timestamp_ms / SAMPLE_INTERVAL_MS))
        });
        if self.fixes.len() > MAX_MATCH_FIXES {
            self.fixes.drain(..self.fixes.len() - MAX_MATCH_FIXES);
        }
    }
}

/// A fix as navigation takes it: the log's fix, field for field.
fn location(fix: &proto::Fix) -> NavLocation {
    NavLocation {
        lat: fix.lat,
        lng: fix.lng,
        horizontal_accuracy: fix.horizontal_accuracy,
        course: fix.course,
        course_accuracy: fix.course_accuracy,
        speed: fix.speed,
        speed_accuracy: fix.speed_accuracy,
        fix_id: fix.fix_id,
        timestamp_ms: fix.timestamp_ms,
    }
}

/// The outcome the app records for an update or route start.
///
/// The same mapping as `routing_flutter`'s own (`session_log::outcome`, which isn't public),
/// through the same conversions, which are.
/// Pass the active session for location updates and None for a route start.
fn outcome(
    fix: NavLocation,
    matched: Option<MatchedPosition>,
    update: &NavUpdate,
    session: Option<&NavigationSession>,
) -> proto::FixOutcome {
    let estimate_retained = session.is_some_and(NavigationSession::estimate_retained);
    let estimate_decides = session.is_some_and(NavigationSession::estimate_decides);
    let off_route = session.and_then(NavigationSession::off_route_estimate);
    proto::FixOutcome {
        fix_timestamp_ms: fix.timestamp_ms,
        fix_id: fix.fix_id,
        starts_route: session.is_none() && fix.fix_id.is_some(),
        estimate_retained,
        matched: matched.map(Into::into),
        followed_match: update.matched && !(estimate_decides && estimate_retained),
        effective: update.effective_location.map(Into::into),
        status: fix_outcome::Status::from(update.status) as i32,
        deviation: fix_outcome::Deviation::from(update.deviation) as i32,
        deviation_meters: update.deviation_meters,
        step_index: update.step_index,
        geometry_index: update.geometry_index,
        distance_remaining: update.progress.map(|p| p.distance_remaining),
        duration_remaining: update.progress.map(|p| p.duration_remaining),
        off_route: off_route.map(|estimate| Box::new(estimate.into())),
        estimate_decides,
    }
}

/// How far apart two outcomes' `deviation_meters` may be and still agree, in meters.
const DEVIATION_TOLERANCE: f64 = 0.01;

/// How far apart two off-route estimates' probability, and each of their terms, may be and
/// still agree. The model is the same arithmetic on the same inputs either side, but the
/// phone's math library and the replaying machine's may differ in the last bits of a
/// logarithm or an exponential.
pub const ESTIMATE_TOLERANCE: f64 = 1e-6;

/// What two outcomes for a fix have to compare of the off-route detector's estimates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EstimateComparison {
    /// Neither has an estimate.
    Neither,
    /// Only one has: not a disagreement, since the app's tiles and the replay's may
    /// differ, so one may have had the route's context and the other not.
    OneSide,
    /// Both have, made by different models ([`proto::OffRouteEstimate::model`]), which
    /// aren't expected to agree, so they aren't compared.
    OtherModels,
    /// Both have, made by the same model: how far apart their probabilities are, and
    /// whether the levels match and probabilities and every term are within [`ESTIMATE_TOLERANCE`].
    Compared {
        probability_difference: f64,
        agree: bool,
    },
}

/// Compares the off-route estimates of two outcomes for a fix, if both have one of the same
/// model.
pub fn compare_estimates(a: &proto::FixOutcome, b: &proto::FixOutcome) -> EstimateComparison {
    let (a, b) = match (&a.off_route, &b.off_route) {
        (None, None) => return EstimateComparison::Neither,
        (Some(_), None) | (None, Some(_)) => return EstimateComparison::OneSide,
        (Some(a), Some(b)) => (a, b),
    };
    if a.model != b.model {
        return EstimateComparison::OtherModels;
    }
    let close = |x: f64, y: f64| (x - y).abs() <= ESTIMATE_TOLERANCE;
    let close_term = |x: Option<f64>, y: Option<f64>| match (x, y) {
        (None, None) => true,
        (Some(x), Some(y)) => close(x, y),
        _ => false,
    };
    EstimateComparison::Compared {
        probability_difference: (a.probability - b.probability).abs(),
        agree: a.level == b.level
            && close(a.probability, b.probability)
            && close(a.lateral_term, b.lateral_term)
            && close_term(a.heading_term, b.heading_term)
            && close_term(a.identity_term, b.identity_term)
            && close_term(a.matched_term, b.matched_term),
    }
}

/// Whether two outcomes for a fix say the same about where navigation stood: the same
/// status, deviation, step, point on the route's line and choice to follow the match, and
/// deviation distances within a centimeter of each other. Positions, the match itself and
/// the progress figures aren't compared.
///
/// Their off-route estimates are compared only where both have one, made by the same model
/// ([`compare_estimates`]). Levels must match and probabilities and terms must be within
/// [`ESTIMATE_TOLERANCE`]. An estimate on one side only isn't a disagreement.
pub fn agrees(a: &proto::FixOutcome, b: &proto::FixOutcome) -> bool {
    a.status == b.status
        && a.deviation == b.deviation
        && a.step_index == b.step_index
        && a.geometry_index == b.geometry_index
        && a.followed_match == b.followed_match
        && (a.deviation_meters - b.deviation_meters).abs() <= DEVIATION_TOLERANCE
        && !matches!(
            compare_estimates(a, b),
            EstimateComparison::Compared { agree: false, .. }
        )
}

/// The navigation mode a header's travel mode stands for.
fn navigation_mode(mode: i32) -> Result<NavigationMode, ReplayError> {
    match proto::TravelMode::try_from(mode) {
        Ok(proto::TravelMode::Driving) => Ok(NavigationMode::Driving),
        Ok(proto::TravelMode::Cycling) => Ok(NavigationMode::Cycling),
        Ok(proto::TravelMode::Walking) => Ok(NavigationMode::Walking),
        Ok(proto::TravelMode::Unspecified) | Err(_) => Err(ReplayError::UnknownMode(mode)),
    }
}

/// One call to navigation. An arrival may have zero, one or several calls.
/// References are to the input log, so planning never copies a route.
struct Call<'a> {
    fix: usize,
    route: Option<&'a proto::Route>,
    recorded: Option<&'a proto::FixOutcome>,
}

#[derive(Default)]
struct Plan<'a> {
    // Each fix in arrival order, with its elapsed time.
    inputs: Vec<(u64, &'a proto::Fix)>,
    calls: Vec<Call<'a>>,
}

impl<'a> Plan<'a> {
    fn build(records: &'a [proto::Record]) -> Result<Self, ReplayError> {
        let mut plan = Self::default();
        let mut ids = HashMap::new();
        // Older logs only have timestamps. Consume equal-time arrivals in order,
        // allowing a reroute to reuse the latest fix after its ordinary update.
        let mut legacy = HashMap::<i64, VecDeque<usize>>::new();
        let mut paired = None;
        for (i, record) in records.iter().enumerate() {
            let (route, recorded) = match &record.payload {
                Some(Payload::Fix(fix)) => {
                    let index = plan.inputs.len();
                    if let Some(id) = fix.fix_id {
                        if ids.insert(id, index).is_some() {
                            return Err(ReplayError::DuplicateFixId(id));
                        }
                    } else {
                        legacy.entry(fix.timestamp_ms).or_default().push_back(index);
                    }
                    plan.inputs.push((record.elapsed_us, fix));
                    continue;
                }
                Some(Payload::Route(route)) => {
                    // Worker calls are serialized, but Dart can append more fixes
                    // before the worker writes this route and its initial outcome.
                    let mut outcome = None;
                    for (j, later) in records.iter().enumerate().skip(i + 1) {
                        match &later.payload {
                            Some(Payload::Route(_)) => break,
                            Some(Payload::Outcome(o)) => {
                                if o.starts_route || (o.fix_id.is_none() && route.fix_id.is_none())
                                {
                                    paired = Some(j);
                                    outcome = Some(o);
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                    (Some(route), outcome)
                }
                Some(Payload::Outcome(o)) if paired != Some(i) => {
                    if o.starts_route {
                        return Err(ReplayError::InconsistentFix);
                    }
                    if plan.calls.is_empty() {
                        return Err(ReplayError::OutcomeBeforeRoute(o.fix_timestamp_ms));
                    }
                    (None, Some(o))
                }
                _ => continue,
            };
            let fix = if let Some(id) = route
                .and_then(|r| r.fix_id)
                .or_else(|| recorded.and_then(|o| o.fix_id))
            {
                let index = *ids.get(&id).ok_or(ReplayError::UnknownFixId(id))?;
                if recorded.is_some_and(|o| {
                    o.fix_id != Some(id) || o.fix_timestamp_ms != plan.inputs[index].1.timestamp_ms
                }) {
                    return Err(ReplayError::InconsistentFix);
                }
                index
            } else if let Some(o) = recorded {
                let time = o.fix_timestamp_ms;
                legacy
                    .get_mut(&time)
                    .and_then(VecDeque::pop_front)
                    .or_else(|| {
                        // No new fix between the old route's update and the reroute.
                        let previous = plan.calls.last()?.fix;
                        (route.is_some_and(|r| r.reason == Reason::Reroute as i32)
                            && plan.inputs[previous].1.timestamp_ms == time)
                            .then_some(previous)
                    })
                    .ok_or(ReplayError::UnknownFix(time))?
            } else {
                // Only an old route without an outcome (e.g. a torn tail) gives
                // no explicit reference. Never substitute for a missing named fix.
                plan.inputs
                    .len()
                    .checked_sub(1)
                    .ok_or(ReplayError::RouteBeforeFix)?
            };
            plan.calls.push(Call {
                fix,
                route,
                recorded,
            });
        }
        Ok(plan)
    }

    /// Schedule route changes at their input fixes, not at the later point where
    /// serialization completed. Stable ordering preserves both calls when a fix
    /// updates the previous route and then starts the next one.
    fn schedule(&mut self, mode: Fixes) -> usize {
        let Some(first) = self.calls.first().map(|call| call.fix) else {
            return 0;
        };
        let mut used = vec![false; self.inputs.len()];
        for call in &self.calls {
            used[call.fix] = true;
        }
        if mode == Fixes::Recorded {
            return used.into_iter().filter(|&used| used).count();
        }
        for (fix, used) in used.into_iter().enumerate().skip(first) {
            if !used {
                self.calls.push(Call {
                    fix,
                    route: None,
                    recorded: None,
                });
            }
        }
        self.calls.sort_by_key(|call| call.fix);
        self.inputs.len() - first
    }
}

/// Replays the recorded calls in navigation order, or every arrival from the
/// initial route's origin on. Skipped fixes still contribute to match windows.
/// A torn final record is left out and reported by [`Replay::truncated`].
pub fn replay<R: std::io::Read>(
    mut reader: SessionReader<R>,
    matcher: &mut dyn Matcher,
    fixes: Fixes,
) -> Result<Replay, ReplayError> {
    let records = reader.by_ref().collect::<Result<Vec<_>, _>>()?;
    let Some(Payload::Header(header)) = records.first().and_then(|r| r.payload.as_ref()) else {
        return Err(ReplayError::MissingHeader);
    };
    let mode = navigation_mode(header.mode)?;
    let mut plan = Plan::build(&records)?;
    let fix_count = plan.schedule(fixes);
    let mut results = Vec::with_capacity(plan.calls.len());
    let mut window = MatchWindow::default();
    let mut next = 0;
    let mut session: Option<NavigationSession> = None;
    let mut routes = 0;
    for call in plan.calls {
        let (elapsed_us, fix) = plan.inputs[call.fix];
        let at = location(fix);
        let (update, matched, active) = if let Some(route) = call.route {
            let reason = Reason::try_from(route.reason)
                .map_err(|_| ReplayError::UnknownRouteReason(route.reason))?;
            if reason == Reason::Unspecified {
                return Err(ReplayError::UnknownRouteReason(route.reason));
            }
            let navigable =
                NavigableRoute::from_log_json(&route.navigable).map_err(ReplayError::BadRoute)?;
            let context = matcher.route_context(&navigable, mode, header.wheelchair);
            let update = if reason == Reason::Reroute {
                session
                    .as_mut()
                    .ok_or(ReplayError::RerouteBeforeInitial)?
                    .replace_route(&navigable, at, context)
            } else {
                // A replay must never append to a live trip in the same process.
                let start =
                    NavigationSession::start_recorded(&navigable, mode, at, context, false, None);
                let update = start.current();
                session = Some(start);
                update
            };
            routes += 1;
            (update, None, None)
        } else {
            let session = session
                .as_mut()
                .ok_or(ReplayError::OutcomeBeforeRoute(at.timestamp_ms))?;
            // Advance only to this input. The next fix may already have arrived
            // when the outcome was written. Keep one window rather than a copy
            // for every fix in a long recording.
            if next > call.fix + 1 {
                window = MatchWindow::default();
                next = 0;
            }
            while next <= call.fix {
                window.add(location(plan.inputs[next].1));
                next += 1;
            }
            // Unprocessed arrivals keep the setting from the previous update.
            if let Some(outcome) = call.recorded {
                session.set_estimate_decides(outcome.estimate_decides);
            }
            let matched = matcher.match_position(mode, header.wheelchair, window.fixes());
            (
                session.update_location(at, matched),
                matched,
                Some(&*session),
            )
        };
        results.push(FixResult {
            elapsed_us,
            fix: *fix,
            route_index: routes - 1,
            starts_route: call.route.is_some(),
            matched,
            replayed: outcome(at, matched, &update, active),
            recorded: call.recorded.cloned(),
        });
    }
    Ok(Replay {
        header: header.clone(),
        fix_count,
        results,
        routes,
        truncated: reader.truncated(),
    })
}
