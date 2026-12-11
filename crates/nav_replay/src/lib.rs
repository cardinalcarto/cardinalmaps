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
//! has no tiles. Routes start and change where the log says they did. There is no clock: a
//! replay only puts events in their recorded order, so it runs as fast as navigation can.
//!
//! A replay never records a session log of its own. It never starts one, so the navigation
//! code's own logging stays off, as long as nothing else in the process has started one.

use nav_log::proto::{self, fix_outcome, record::Payload, route::Reason};
use nav_log::{ReadError, SessionReader};
use routing_flutter::api::directions::NavigableRoute;
use routing_flutter::api::matching::MatchedPosition;
use routing_flutter::api::navigation::{NavLocation, NavUpdate, NavigationMode, NavigationSession};
use routing_flutter::api::router::OfflineRouter;
use std::collections::{HashMap, HashSet, VecDeque};

// The three rules for which recent fixes are matched with each new one. They are the app's,
// in `flutter/cardinal/lib/navigation/road_matcher.dart` (`matchGap`, `matchWindow` and
// `maxMatchFixes`), which is the source of truth: these must be kept in step with it, or a
// replay matches different windows than the app did.

/// How long fixes may stop, in milliseconds, before the window starts over (`matchGap`).
const MATCH_GAP_MS: i64 = 10_000;

/// How far back the fixes matched with each new one go, in milliseconds (`matchWindow`).
const MATCH_WINDOW_MS: i64 = 30_000;

/// The most fixes matched together (`maxMatchFixes`).
const MAX_MATCH_FIXES: usize = 30;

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
}

/// No tiles: nothing is ever matched, so navigation follows the raw fixes, as the app does
/// where it has no routing tiles for the trip.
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
    /// Where the matcher put the fix, given to navigation with it; none where it couldn't
    /// be matched, and for a fix a route was started from, which navigation takes as it
    /// came, as the app does.
    pub matched: Option<MatchedPosition>,
    /// What navigation made of the fix in the replay, as the app would have recorded it.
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
    /// them: the fixes in file order, a route's start where its route record is.
    pub results: Vec<FixResult>,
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
}

/// The recent fixes, which each new one is matched with: those within [`MATCH_WINDOW_MS`]
/// of the newest, at most [`MAX_MATCH_FIXES`], starting over after a [`MATCH_GAP_MS`]. A
/// port of the app's `MatchWindow`, rule for rule.
#[derive(Debug, Default)]
struct MatchWindow {
    fixes: Vec<NavLocation>,
}

impl MatchWindow {
    fn add(&mut self, fix: NavLocation) {
        let at = fix.timestamp_ms;
        if let Some(last) = self.fixes.last()
            && at - last.timestamp_ms > MATCH_GAP_MS
        {
            self.fixes.clear();
        }
        self.fixes.push(fix);
        self.fixes
            .retain(|old| at - old.timestamp_ms <= MATCH_WINDOW_MS);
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
        timestamp_ms: fix.timestamp_ms,
    }
}

/// The outcome the app records for `update`, what navigation made of the fix taken at
/// `fix_timestamp_ms`, given `matched`.
///
/// The same mapping as `routing_flutter`'s own (`session_log::outcome`, which isn't public),
/// through the same conversions, which are.
fn outcome(
    fix_timestamp_ms: i64,
    matched: Option<MatchedPosition>,
    update: &NavUpdate,
) -> proto::FixOutcome {
    proto::FixOutcome {
        fix_timestamp_ms,
        matched: matched.map(Into::into),
        followed_match: update.matched,
        effective: update.effective_location.map(Into::into),
        status: fix_outcome::Status::from(update.status) as i32,
        deviation: fix_outcome::Deviation::from(update.deviation) as i32,
        deviation_meters: update.deviation_meters,
        step_index: update.step_index,
        geometry_index: update.geometry_index,
        distance_remaining: update.progress.map(|p| p.distance_remaining),
        duration_remaining: update.progress.map(|p| p.duration_remaining),
    }
}

/// How far apart two outcomes' `deviation_meters` may be and still agree, in meters.
const DEVIATION_TOLERANCE: f64 = 0.01;

/// Whether two outcomes for a fix say the same about where navigation stood: the same
/// status, deviation, step, point on the route's line and choice to follow the match, and
/// deviation distances within a centimeter of each other. Positions, the match itself and
/// the progress figures aren't compared.
pub fn agrees(a: &proto::FixOutcome, b: &proto::FixOutcome) -> bool {
    a.status == b.status
        && a.deviation == b.deviation
        && a.step_index == b.step_index
        && a.geometry_index == b.geometry_index
        && a.followed_match == b.followed_match
        && (a.deviation_meters - b.deviation_meters).abs() <= DEVIATION_TOLERANCE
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

/// What the log says of one route record, found before the replay starts.
#[derive(Debug, Clone, Copy)]
struct RouteStart {
    /// The index of the fix record the route was started from, if there was any fix.
    fix: Option<usize>,
    /// The index of the outcome the app wrote for it, if the log holds it.
    outcome: Option<usize>,
}

/// What the replay needs to know ahead of each record: which fix each route started from,
/// and which outcomes navigation wrote for which fixes.
#[derive(Debug, Default)]
struct Plan {
    /// For each route record, by its index.
    routes: HashMap<usize, RouteStart>,
    /// The outcome records written when a route started, rather than by a fix's update.
    route_outcomes: HashSet<usize>,
    /// The fix records a route started from.
    route_fixes: HashSet<usize>,
    /// The outcome records written by fixes' updates, by the fix's time, in file order.
    update_outcomes: HashMap<i64, VecDeque<usize>>,
}

impl Plan {
    /// Reads `records` ahead of the replay.
    ///
    /// Each route record's outcome is the next outcome after it, unless another route comes
    /// first: the app makes its navigation calls one at a time and each writes its outcome
    /// inside the call, so nothing else navigation wrote can come between the two. The
    /// outcome names the fix by its time, and the fix is the latest of that time before
    /// the route; without such an outcome or fix, the latest fix before the route.
    fn of(records: &[proto::Record]) -> Self {
        let mut plan = Plan::default();
        let mut latest_fix = None;
        let mut fix_by_time: HashMap<i64, usize> = HashMap::new();
        for (i, record) in records.iter().enumerate() {
            match &record.payload {
                Some(Payload::Fix(fix)) => {
                    latest_fix = Some(i);
                    fix_by_time.insert(fix.timestamp_ms, i);
                }
                Some(Payload::Route(_)) => {
                    let outcome = records[i + 1..]
                        .iter()
                        .enumerate()
                        .find_map(|(j, later)| match &later.payload {
                            Some(Payload::Outcome(outcome)) => Some(Some((i + 1 + j, outcome))),
                            Some(Payload::Route(_)) => Some(None),
                            _ => None,
                        })
                        .flatten();
                    let named = outcome.and_then(|(_, o)| fix_by_time.get(&o.fix_timestamp_ms));
                    let fix = named.copied().or(latest_fix);
                    if let Some((index, _)) = outcome {
                        plan.route_outcomes.insert(index);
                    }
                    if let Some(fix) = fix {
                        plan.route_fixes.insert(fix);
                    }
                    plan.routes.insert(
                        i,
                        RouteStart {
                            fix,
                            outcome: outcome.map(|(index, _)| index),
                        },
                    );
                }
                _ => {}
            }
        }
        for (i, record) in records.iter().enumerate() {
            if let Some(Payload::Outcome(outcome)) = &record.payload
                && !plan.route_outcomes.contains(&i)
            {
                plan.update_outcomes
                    .entry(outcome.fix_timestamp_ms)
                    .or_default()
                    .push_back(i);
            }
        }
        plan
    }
}

/// A fix the replay has seen, as it stood when it came.
#[derive(Debug, Clone)]
struct Seen {
    elapsed_us: u64,
    fix: proto::Fix,
    /// The match window as it stood once the fix was added, ending with it.
    window: Vec<NavLocation>,
}

/// The replay in progress.
struct Replayer<'a> {
    records: &'a [proto::Record],
    plan: Plan,
    matcher: &'a mut dyn Matcher,
    fixes: Fixes,
    mode: NavigationMode,
    wheelchair: bool,
    window: MatchWindow,
    /// Each fix record seen so far, by its index.
    seen: HashMap<usize, Seen>,
    /// The index of the latest fix record seen with each time.
    seen_by_time: HashMap<i64, usize>,
    session: Option<NavigationSession>,
    routes: usize,
    results: Vec<FixResult>,
}

impl Replayer<'_> {
    fn run(&mut self) -> Result<(), ReplayError> {
        let records = self.records;
        for (i, record) in records.iter().enumerate().skip(1) {
            match &record.payload {
                Some(Payload::Fix(fix)) => {
                    self.window.add(location(fix));
                    self.seen.insert(
                        i,
                        Seen {
                            elapsed_us: record.elapsed_us,
                            fix: *fix,
                            window: self.window.fixes.clone(),
                        },
                    );
                    self.seen_by_time.insert(fix.timestamp_ms, i);
                    if self.fixes == Fixes::All
                        && self.session.is_some()
                        && !self.plan.route_fixes.contains(&i)
                    {
                        let recorded = self
                            .plan
                            .update_outcomes
                            .get_mut(&fix.timestamp_ms)
                            .and_then(VecDeque::pop_front);
                        self.update(i, recorded)?;
                    }
                }
                Some(Payload::Route(route)) => self.route(i, route)?,
                Some(Payload::Outcome(outcome))
                    if self.fixes == Fixes::Recorded && !self.plan.route_outcomes.contains(&i) =>
                {
                    let time = outcome.fix_timestamp_ms;
                    let fix = *self
                        .seen_by_time
                        .get(&time)
                        .ok_or(ReplayError::UnknownFix(time))?;
                    self.update(fix, Some(i))?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The outcome record at `index`, if there is one.
    fn recorded(&self, index: Option<usize>) -> Option<proto::FixOutcome> {
        // Every index the plan holds is of one of these records.
        match &self.records[index?].payload {
            Some(Payload::Outcome(outcome)) => Some(*outcome),
            _ => None,
        }
    }

    /// Starts or changes the route as the route record at `index` says.
    fn route(&mut self, index: usize, route: &proto::Route) -> Result<(), ReplayError> {
        let reason = Reason::try_from(route.reason)
            .ok()
            .filter(|reason| *reason != Reason::Unspecified)
            .ok_or(ReplayError::UnknownRouteReason(route.reason))?;
        if reason == Reason::Reroute && self.session.is_none() {
            return Err(ReplayError::RerouteBeforeInitial);
        }
        // The plan has every route record.
        let start = self.plan.routes[&index];
        let fix = start.fix.ok_or(ReplayError::RouteBeforeFix)?;
        let navigable =
            NavigableRoute::from_log_json(&route.navigable).map_err(ReplayError::BadRoute)?;
        // The fix a route starts from comes before it, so the replay has seen it.
        let Seen {
            elapsed_us, fix, ..
        } = &self.seen[&fix];
        let (elapsed_us, fix) = (*elapsed_us, *fix);
        let at = location(&fix);
        let update = match (&mut self.session, reason) {
            (Some(session), Reason::Reroute) => session.replace_route(&navigable, at),
            _ => {
                let session = NavigationSession::start(&navigable, self.mode, at);
                let update = session.current();
                self.session = Some(session);
                update
            }
        };
        self.routes += 1;
        self.results.push(FixResult {
            elapsed_us,
            fix,
            route_index: self.routes - 1,
            matched: None,
            replayed: outcome(at.timestamp_ms, None, &update),
            recorded: self.recorded(start.outcome),
        });
        Ok(())
    }

    /// Gives navigation the fix record at `fix`, matched with the window it came with;
    /// `recorded` is the index of the app's outcome for it, if any.
    fn update(&mut self, fix: usize, recorded: Option<usize>) -> Result<(), ReplayError> {
        // Fixes are given to navigation once their records have been read.
        let seen = &self.seen[&fix];
        let at = location(&seen.fix);
        let Some(session) = self.session.as_mut() else {
            return Err(ReplayError::OutcomeBeforeRoute(at.timestamp_ms));
        };
        let matched = self
            .matcher
            .match_position(self.mode, self.wheelchair, &seen.window);
        let update = session.update_location(at, matched);
        let result = FixResult {
            elapsed_us: seen.elapsed_us,
            fix: seen.fix,
            route_index: self.routes.saturating_sub(1),
            matched,
            replayed: outcome(at.timestamp_ms, matched, &update),
            recorded: self.recorded(recorded),
        };
        self.results.push(result);
        Ok(())
    }
}

/// Replays the session `reader` reads, through this build's navigation, matching each fix
/// with `matcher`, giving navigation the fixes `fixes` says.
///
/// The whole session is read first, since a route's start is named by the outcome recorded
/// after it. Then records are taken in file order, which is the order navigation saw them
/// in: every fix goes into the match window as it comes; a first route starts navigation
/// and a reroute replaces the route, each from the fix the app started it from; and fixes
/// go to navigation, with their matches, where the app processed them
/// ([`Fixes::Recorded`]: at their outcomes) or as they come ([`Fixes::All`]). Other records
/// are left out.
///
/// A torn last record isn't an error: the replay covers what comes before it and says so
/// ([`Replay::truncated`]). Anything that keeps the session from being replayed as the app
/// navigated it is.
pub fn replay<R: std::io::Read>(
    mut reader: SessionReader<R>,
    matcher: &mut dyn Matcher,
    fixes: Fixes,
) -> Result<Replay, ReplayError> {
    let records = reader.by_ref().collect::<Result<Vec<_>, _>>()?;
    let truncated = reader.truncated();
    let Some(Payload::Header(header)) = records.first().and_then(|r| r.payload.clone()) else {
        return Err(ReplayError::MissingHeader);
    };
    let mode = navigation_mode(header.mode)?;
    let mut replayer = Replayer {
        records: &records,
        plan: Plan::of(&records),
        matcher,
        fixes,
        mode,
        wheelchair: header.wheelchair,
        window: MatchWindow::default(),
        seen: HashMap::new(),
        seen_by_time: HashMap::new(),
        session: None,
        routes: 0,
        results: Vec::new(),
    };
    replayer.run()?;
    Ok(Replay {
        header,
        routes: replayer.routes,
        results: replayer.results,
        truncated,
    })
}
