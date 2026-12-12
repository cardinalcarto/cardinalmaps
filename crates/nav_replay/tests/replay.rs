//! Replays of genuine recordings: sessions recorded by `routing_flutter`'s own session log,
//! made by navigating captured router answers, so a replay must reproduce them exactly.
//!
//! `routing_flutter`'s session log is one static for the whole process, and navigation
//! writes into it whenever it is active. Recording tests hold [`lock`] throughout so
//! records from parallel tests cannot mix.

use nav_log::proto::{self, fix_outcome, record::Payload, route::Reason};
use nav_log::{SessionReader, SessionWriter};
use nav_replay::{
    EstimateComparison, Fixes, Matcher, NoMatcher, Replay, ReplayError, agrees, compare_estimates,
    replay,
};
use routing_flutter::api::directions::{
    DirectionsAdapter, DirectionsPoint, DistanceUnits, NavigableRoute,
};
use routing_flutter::api::matching::{MatchKind, MatchedPosition};
use routing_flutter::api::navigation::{
    LocationSimulation, NavLocation, NavigationMode, NavigationSession, SimulationBias,
};
use routing_flutter::api::route_context::{RouteContext, RouteEdge};
use routing_flutter::api::session_log::{
    SessionLogHeader, session_log_end, session_log_finished, session_log_fix, session_log_start,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

static LOCK: Mutex<()> = Mutex::new(());

/// Held by every test that records or navigates; see the module's comment.
fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The time of the first fix of every recording.
const T0: i64 = 1_765_395_045_000;

/// The route in a capture of mainline Valhalla's answer to Ferrostar's request, read as the
/// app reads it, as `routing_flutter`'s own navigation tests do.
fn capture(name: &str) -> NavigableRoute {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../valinor/valinor-tyr/fixtures/captures/andorra")
        .join(name)
        .join("osrm/response.json");
    let response: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let body = serde_json::to_vec(&response["body"]).unwrap();
    let adapter = DirectionsAdapter::valhalla(
        "http://router/route".into(),
        "auto".into(),
        0,
        "pt-PT".into(),
        DistanceUnits::Miles,
        false,
    )
    .unwrap();
    adapter.parse(body).unwrap().swap_remove(0).navigable
}

/// Good fixes along `route`, `spacing` meters apart, a second apart from `from_ms`: `count`
/// of them, or as many as there are to the route's end if that is fewer.
fn along(route: &NavigableRoute, spacing: f64, count: usize, from_ms: i64) -> Vec<NavLocation> {
    let mut simulation =
        LocationSimulation::new(route, Some(spacing), SimulationBias::None, 0.0).unwrap();
    let mut fixes = vec![simulation.current()];
    while fixes.len() < count {
        let next = simulation.advance();
        if simulation.is_finished() {
            break;
        }
        fixes.push(next);
    }
    for (i, fix) in fixes.iter_mut().enumerate() {
        fix.timestamp_ms = from_ms + 1_000 * i as i64;
        fix.horizontal_accuracy = 5.0;
    }
    fixes
}

fn header(mode: NavigationMode) -> SessionLogHeader {
    SessionLogHeader {
        started_unix_ms: T0,
        app_version: "0.5.0".into(),
        build_number: "42".into(),
        package_name: "co.cardinalmaps.test".into(),
        platform: "linux".into(),
        os_version: "test".into(),
        routing_release: String::new(),
        mode,
        wheelchair: false,
        simulated: true,
    }
}

/// Records a session in which `navigate` navigates, and gives back the file's bytes.
/// The caller holds [`lock`].
fn record(mode: NavigationMode, navigate: impl FnOnce()) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = session_log_start(dir.path().to_string_lossy().into_owned(), 3, header(mode));
    navigate();
    session_log_end();
    assert!(session_log_finished(path.clone()));
    std::fs::read(path).unwrap()
}

/// The session's records after its header.
fn payloads(bytes: &[u8]) -> Vec<Payload> {
    let mut reader = SessionReader::new(bytes).unwrap();
    let payloads: Vec<Payload> = reader
        .by_ref()
        .map(|record| record.unwrap().payload.unwrap())
        .collect();
    assert!(!reader.truncated());
    payloads[1..].to_vec()
}

fn replay_bytes(bytes: &[u8], matcher: &mut dyn Matcher, fixes: Fixes) -> Replay {
    replay(SessionReader::new(bytes).unwrap(), matcher, fixes).unwrap()
}

/// A context for `route` made by hand, as no tiles here can give one: one edge along its
/// whole line, a two-way road with a lane each way and no ways off.
fn context_of(route: &NavigableRoute) -> RouteContext {
    // The route's line, from its steps', which share their ends.
    let mut line: Vec<DirectionsPoint> = Vec::new();
    for step in route.steps() {
        let start = step.geometry_start as usize;
        line.extend(step.geometry.iter().skip(line.len().saturating_sub(start)));
    }
    let length_meters = line
        .windows(2)
        .map(|pair| {
            let (a, b) = (pair[0], pair[1]);
            let cos = a.lat.to_radians().cos();
            ((b.lat - a.lat) * 111_195.0).hypot((b.lng - a.lng) * 111_195.0 * cos)
        })
        .sum();
    RouteContext::new(vec![RouteEdge {
        id: 1,
        begin_shape_index: 0,
        end_shape_index: line.len() as u32 - 1,
        length_meters,
        begin_heading: 0.0,
        end_heading: 0.0,
        road_class: "primary".into(),
        road_use: "road".into(),
        lane_count: Some(1),
        two_way: true,
        branches: Vec::new(),
    }])
}

/// A recorded drive and what went into it.
struct Drive {
    bytes: Vec<u8>,
    /// Every fix logged, in order, each with whether the session processed it.
    fixes: Vec<(NavLocation, bool)>,
    /// The fix the reroute started from.
    reroute_from: NavLocation,
}

/// How far north the fixes that leave the route are moved, in degrees of latitude: about
/// 330 m, far past driving's 50 m for an unmatched fix, and clear of the route's later steps.
const OFF_ROUTE_LAT: f64 = 0.003;

/// A drive that follows a route, leaves it, gets a new route from where it is, and follows
/// that, recorded with no tiles (nothing matched). Every third fix after the start is
/// logged but not processed, as the app skips fixes when they come faster than navigation
/// takes them; the last fix is always processed.
fn drive() -> Drive {
    drive_with(false, false)
}

/// [`drive`], each route navigated with its [`context_of`] if `contexts` is set, so the
/// recording holds the off-route detector's estimates, and with experimental off-route
/// detection on if `decides` is, so that those estimates say when the drive is off the
/// route.
fn drive_with(contexts: bool, decides: bool) -> Drive {
    let context = |route: &NavigableRoute| contexts.then(|| context_of(route));
    let route = capture("ferrostar_auto");
    let reroute = capture("ferrostar_auto_via");
    let mut first = along(&route, 20.0, 30, T0);
    assert_eq!(first.len(), 30);
    for fix in &mut first[16..] {
        fix.lat += OFF_ROUTE_LAT;
    }
    let second = along(&reroute, 20.0, 20, T0 + 1_000 * first.len() as i64);
    assert_eq!(second.len(), 20);
    let reroute_from = second[0];
    let mut fixes = Vec::new();
    let bytes = record(NavigationMode::Driving, || {
        session_log_fix(first[0]);
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            first[0],
            context(&route),
            decides,
        );
        fixes.push((first[0], true));
        let rest = first[1..].iter().chain(&second[1..]);
        let count = first.len() - 1 + second.len() - 1;
        for (n, fix) in rest.enumerate() {
            if n == first.len() - 1 {
                session_log_fix(reroute_from);
                session.replace_route(&reroute, reroute_from, context(&reroute));
                fixes.push((reroute_from, true));
            }
            session_log_fix(*fix);
            let processed = n % 3 != 2 || n == count - 1;
            if processed {
                session.update_location(*fix, None);
            }
            fixes.push((*fix, processed));
        }
    });
    Drive {
        bytes,
        fixes,
        reroute_from,
    }
}

/// The outcomes a recording holds, in order.
fn outcomes(bytes: &[u8]) -> Vec<proto::FixOutcome> {
    payloads(bytes)
        .into_iter()
        .filter_map(|payload| match payload {
            Payload::Outcome(outcome) => Some(outcome),
            _ => None,
        })
        .collect()
}

fn off_route(outcome: &proto::FixOutcome) -> bool {
    outcome.deviation == fix_outcome::Deviation::OffRoute as i32
}

#[test]
fn a_recorded_replay_reproduces_the_recording_exactly() {
    let _lock = lock();
    let drive = drive();
    let recorded = outcomes(&drive.bytes);
    assert!(
        recorded.iter().any(off_route),
        "the drive goes off the route: {recorded:#?}"
    );
    assert!(drive.fixes.iter().any(|(_, processed)| !processed));

    let replayed = replay_bytes(&drive.bytes, &mut NoMatcher, Fixes::Recorded);
    assert!(!replayed.truncated);
    assert_eq!(replayed.routes, 2);
    assert_eq!(replayed.header.mode, proto::TravelMode::Driving as i32);
    assert_eq!(replayed.results.len(), recorded.len());
    for (result, outcome) in replayed.results.iter().zip(&recorded) {
        assert_eq!(result.recorded.as_ref(), Some(outcome));
        assert_eq!(&result.replayed, outcome, "at {}", result.fix.timestamp_ms);
        assert_eq!(result.fix.timestamp_ms, outcome.fix_timestamp_ms);
        assert_eq!(result.matched, None);
    }
    // The processed fixes, in order, and the route each was on.
    let processed: Vec<i64> = drive
        .fixes
        .iter()
        .filter(|(_, processed)| *processed)
        .map(|(fix, _)| fix.timestamp_ms)
        .collect();
    let times: Vec<i64> = replayed
        .results
        .iter()
        .map(|r| r.fix.timestamp_ms)
        .collect();
    assert_eq!(times, processed);
    for result in &replayed.results {
        let on_second = result.fix.timestamp_ms >= drive.reroute_from.timestamp_ms;
        assert_eq!(result.route_index, usize::from(on_second));
    }
}

#[test]
fn an_all_fixes_replay_gives_every_fix_in_file_order() {
    let _lock = lock();
    let drive = drive();
    let replayed = replay_bytes(&drive.bytes, &mut NoMatcher, Fixes::All);
    assert_eq!(replayed.results.len(), drive.fixes.len());
    for (result, (fix, processed)) in replayed.results.iter().zip(&drive.fixes) {
        assert_eq!(result.fix, proto::Fix::from(*fix));
        assert_eq!(
            result.recorded.is_some(),
            *processed,
            "at {}",
            fix.timestamp_ms
        );
        if let Some(recorded) = &result.recorded {
            assert_eq!(recorded.fix_timestamp_ms, fix.timestamp_ms);
        }
    }
    assert!(replayed.results.windows(2).all(
        |w| w[0].elapsed_us <= w[1].elapsed_us && w[0].fix.timestamp_ms < w[1].fix.timestamp_ms
    ));
    let steps: Vec<usize> = replayed.results.iter().map(|r| r.route_index).collect();
    let at = steps.iter().position(|&i| i == 1).unwrap();
    assert!(steps[..at].iter().all(|&i| i == 0));
    assert!(steps[at..].iter().all(|&i| i == 1));
    assert_eq!(replayed.results[at].fix, drive.reroute_from.into());
    // The fixes the app skipped are replayed too, so the replay goes off the route as well.
    assert!(replayed.results.iter().any(|r| off_route(&r.replayed)));
}

/// A matcher that keeps the windows it is given, by their fixes' times, and matches
/// nothing; or, with `nudge`, puts each window's last fix that many degrees north. With
/// `contexts`, each route's context is its [`context_of`].
#[derive(Default)]
struct Recording {
    windows: Vec<Vec<i64>>,
    nudge: Option<f64>,
    contexts: bool,
}

impl Matcher for Recording {
    fn match_position(
        &mut self,
        mode: NavigationMode,
        wheelchair: bool,
        window: &[NavLocation],
    ) -> Option<MatchedPosition> {
        assert_eq!(mode, NavigationMode::Driving);
        assert!(!wheelchair);
        self.windows
            .push(window.iter().map(|fix| fix.timestamp_ms).collect());
        let last = window.last()?;
        self.nudge.map(|nudge| MatchedPosition {
            lat: last.lat + nudge,
            lng: last.lng,
            kind: MatchKind::Interpolated,
            heading: Some(90.0),
            edge_id: None,
            distance_along_edge: None,
        })
    }

    fn route_context(
        &mut self,
        route: &NavigableRoute,
        mode: NavigationMode,
        wheelchair: bool,
    ) -> Option<RouteContext> {
        assert_eq!(mode, NavigationMode::Driving);
        assert!(!wheelchair);
        self.contexts.then(|| context_of(route))
    }
}

/// The bytes of a genuine route record's route, as the app logs it.
fn logged_route() -> (Vec<u8>, NavLocation) {
    let route = capture("ferrostar_auto");
    let start = along(&route, 20.0, 1, T0)[0];
    let bytes = record(NavigationMode::Driving, || {
        NavigationSession::start(&route, NavigationMode::Driving, start, None, false);
    });
    let navigable = payloads(&bytes)
        .into_iter()
        .find_map(|payload| match payload {
            Payload::Route(route) => Some(route.navigable),
            _ => None,
        })
        .unwrap();
    (navigable, start)
}

fn proto_header(mode: proto::TravelMode) -> proto::SessionHeader {
    proto::SessionHeader {
        started_unix_ms: T0,
        mode: mode as i32,
        ..Default::default()
    }
}

/// A session file holding `payloads` after a driving header, a millisecond apart.
fn session(payloads: Vec<Payload>) -> Vec<u8> {
    let mut writer =
        SessionWriter::new(Vec::new(), proto_header(proto::TravelMode::Driving)).unwrap();
    for (i, payload) in payloads.into_iter().enumerate() {
        writer.append(1_000 * (i as u64 + 1), payload).unwrap();
    }
    writer.into_inner()
}

fn route_record(reason: Reason, navigable: &[u8]) -> Payload {
    Payload::Route(proto::Route {
        fix_id: None,
        reason: reason as i32,
        navigable: navigable.to_vec(),
    })
}

/// A session that starts the logged route from a fix at `start`, then has fixes at `start`'s
/// place at each of `times`; replayed with every fix, the windows the matcher was given.
fn windows(times: &[i64]) -> Vec<Vec<i64>> {
    let (navigable, start) = logged_route();
    let mut records = vec![
        Payload::Fix(start.into()),
        route_record(Reason::Initial, &navigable),
        Payload::Outcome(proto::FixOutcome {
            fix_timestamp_ms: start.timestamp_ms,
            ..Default::default()
        }),
    ];
    for &time in times {
        records.push(Payload::Fix(
            NavLocation {
                timestamp_ms: time,
                ..start
            }
            .into(),
        ));
    }
    let mut matcher = Recording::default();
    let replayed = replay_bytes(&session(records), &mut matcher, Fixes::All);
    assert_eq!(replayed.results.len(), times.len() + 1);
    assert_eq!(matcher.windows.len(), times.len());
    matcher.windows
}

#[test]
fn the_window_starts_over_after_a_gap_of_more_than_ten_seconds() {
    let _lock = lock();
    let windows = windows(&[T0 + 1_000, T0 + 2_000, T0 + 12_001, T0 + 22_001]);
    assert_eq!(windows[0], [T0, T0 + 1_000]);
    assert_eq!(windows[1], [T0, T0 + 1_000, T0 + 2_000]);
    // 10,001 ms after the last: a fresh window.
    assert_eq!(windows[2], [T0 + 12_001]);
    // Exactly 10,000 ms after the last: the window carries on.
    assert_eq!(windows[3], [T0 + 12_001, T0 + 22_001]);
}

#[test]
fn the_window_samples_older_fixes_in_stable_intervals() {
    let _lock = lock();
    let times: Vec<_> = (1..=310).map(|i| T0 + 1000 * i).collect();
    let windows = windows(&times);
    let expected: Vec<_> = (10..290)
        .step_by(5)
        .chain(290..310)
        .map(|i| T0 + 1000 * i)
        .collect();
    assert_eq!(windows[308], expected);
    assert_eq!(windows[309][0], T0 + 15_000);
    assert_eq!(windows[309].len(), 76);
}

#[test]
fn sampling_follows_time_even_with_irregular_arrivals() {
    let _lock = lock();
    let times = [4, 5, 9, 12, 20, 24, 25, 26, 29].map(|s| T0 + 1000 * s);
    let windows = windows(&times);
    assert_eq!(
        windows.last().unwrap(),
        &[0, 5, 12, 20, 24, 25, 26, 29].map(|s| T0 + 1000 * s)
    );
}

#[test]
fn a_burst_cannot_exceed_the_match_limit() {
    let _lock = lock();
    let windows = windows(&(1..=300).map(|i| T0 + i).collect::<Vec<_>>());
    assert_eq!(windows[299], (T0 + 1..=T0 + 300).collect::<Vec<_>>());
}

#[test]
fn matches_reach_navigation_and_the_results() {
    let _lock = lock();
    let drive = drive();
    // A metre north of each fix: plausible, so navigation follows it.
    let nudge = 0.000_01;
    let mut matcher = Recording {
        nudge: Some(nudge),
        ..Default::default()
    };
    let replayed = replay_bytes(&drive.bytes, &mut matcher, Fixes::All);
    let mut updates = 0;
    for result in &replayed.results {
        let route_start = result.fix.timestamp_ms == T0 || result.fix == drive.reroute_from.into();
        if route_start {
            assert_eq!(result.matched, None);
            assert!(!result.replayed.followed_match);
            continue;
        }
        updates += 1;
        let matched = result.matched.unwrap();
        assert_eq!(matched.lat, result.fix.lat + nudge);
        assert_eq!(result.replayed.matched, Some(matched.into()));
        assert!(
            result.replayed.followed_match,
            "at {}",
            result.fix.timestamp_ms
        );
        let effective = result.replayed.effective.as_ref().unwrap();
        assert_eq!((effective.lat, effective.lng), (matched.lat, matched.lng));
        assert_eq!(effective.course, Some(90.0));
    }
    assert_eq!(updates, matcher.windows.len());
    assert_eq!(updates, drive.fixes.len() - 2);
}

fn replay_error(bytes: &[u8]) -> ReplayError {
    replay(
        SessionReader::new(bytes).unwrap(),
        &mut NoMatcher,
        Fixes::All,
    )
    .unwrap_err()
}

#[test]
fn sessions_that_cannot_be_replayed_are_errors() {
    let _lock = lock();
    let (navigable, start) = logged_route();

    let mut empty = nav_log::MAGIC.to_vec();
    empty.push(nav_log::FORMAT_VERSION);
    assert!(matches!(replay_error(&empty), ReplayError::MissingHeader));

    let unspecified = SessionWriter::new(Vec::new(), proto_header(proto::TravelMode::Unspecified))
        .unwrap()
        .into_inner();
    assert!(matches!(
        replay_error(&unspecified),
        ReplayError::UnknownMode(0)
    ));

    let not_a_route = session(vec![
        Payload::Fix(start.into()),
        route_record(Reason::Initial, b"{\"geometry\": []}"),
    ]);
    match replay_error(&not_a_route) {
        ReplayError::BadRoute(message) => {
            assert!(message.contains("not a logged route"), "{message}")
        }
        other => panic!("expected BadRoute, got {other:?}"),
    }

    let reroute_first = session(vec![
        Payload::Fix(start.into()),
        route_record(Reason::Reroute, &navigable),
    ]);
    assert!(matches!(
        replay_error(&reroute_first),
        ReplayError::RerouteBeforeInitial
    ));

    let route_first = session(vec![
        route_record(Reason::Initial, &navigable),
        Payload::Fix(start.into()),
    ]);
    assert!(matches!(
        replay_error(&route_first),
        ReplayError::RouteBeforeFix
    ));

    let mut corrupt = session(vec![Payload::Fix(start.into())]);
    // A record whose four bytes don't decode: a key with field 0 and wire type 7.
    corrupt.extend_from_slice(&[4, 0x07, 0xff, 0xff, 0xff]);
    assert!(matches!(
        replay_error(&corrupt),
        ReplayError::Read(nav_log::ReadError::Corrupt { .. })
    ));
}

#[test]
fn a_torn_tail_replays_up_to_the_torn_record() {
    let _lock = lock();
    let drive = drive();
    assert!(matches!(
        payloads(&drive.bytes).last(),
        Some(Payload::Outcome(_))
    ));
    let whole = replay_bytes(&drive.bytes, &mut NoMatcher, Fixes::Recorded);
    let torn = replay_bytes(
        &drive.bytes[..drive.bytes.len() - 1],
        &mut NoMatcher,
        Fixes::Recorded,
    );
    assert!(!whole.truncated);
    assert!(torn.truncated);
    assert_eq!(torn.results[..], whole.results[..whole.results.len() - 1]);
}

#[test]
fn agreement_allows_a_centimetre_of_deviation() {
    let a = proto::FixOutcome {
        fix_timestamp_ms: T0,
        status: fix_outcome::Status::Navigating as i32,
        deviation: fix_outcome::Deviation::OnRoute as i32,
        deviation_meters: 0.0,
        step_index: 2,
        geometry_index: 17,
        followed_match: true,
        ..Default::default()
    };
    let with = |change: &dyn Fn(&mut proto::FixOutcome)| {
        let mut b = a.clone();
        change(&mut b);
        b
    };
    assert!(agrees(&a, &a));
    // From 0, so the differences are exactly these numbers.
    assert!(agrees(&a, &with(&|b| b.deviation_meters = 0.01)));
    assert!(agrees(&a, &with(&|b| b.deviation_meters = -0.01)));
    assert!(!agrees(&a, &with(&|b| b.deviation_meters = 0.0101)));
    assert!(!agrees(&a, &with(&|b| b.deviation_meters = -0.0101)));
    // What isn't compared.
    assert!(agrees(
        &a,
        &with(&|b| {
            b.fix_timestamp_ms += 1;
            b.distance_remaining = Some(5.0);
            b.effective = Some(proto::Fix::default());
        })
    ));
    let changes: [&dyn Fn(&mut proto::FixOutcome); 5] = [
        &|b: &mut proto::FixOutcome| b.status = fix_outcome::Status::Complete as i32,
        &|b: &mut proto::FixOutcome| b.deviation = fix_outcome::Deviation::OffStep as i32,
        &|b: &mut proto::FixOutcome| b.step_index = 3,
        &|b: &mut proto::FixOutcome| b.geometry_index = 18,
        &|b: &mut proto::FixOutcome| b.followed_match = false,
    ];
    for change in changes {
        assert!(!agrees(&a, &with(change)));
    }
}

const KEYS: [&str; 22] = [
    "fix_id",
    "starts_route",
    "elapsed_s",
    "timestamp_ms",
    "lat",
    "lng",
    "accuracy",
    "speed",
    "course",
    "route_index",
    "matched",
    "followed_match",
    "status",
    "deviation",
    "deviation_meters",
    "step_index",
    "off_route",
    "estimate_retained",
    "estimate_decides",
    "recorded",
    "recorded_probability",
    "agrees",
];

fn nav_replay(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nav-replay"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn the_command_writes_a_line_per_fix_and_a_summary() {
    let drive = {
        let _lock = lock();
        drive()
    };
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("drive.cnavlog");
    std::fs::write(&log, &drive.bytes).unwrap();
    let log = log.to_str().unwrap();

    let output = nav_replay(&[log]);
    assert_eq!(
        output.stdout,
        nav_replay(&[log, "--fixes", "recorded"]).stdout
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    let lines: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recorded = outcomes(&drive.bytes);
    assert_eq!(lines.len(), recorded.len());
    for (line, outcome) in lines.iter().zip(&recorded) {
        let object = line.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut expected = KEYS.to_vec();
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert_eq!(line["timestamp_ms"], outcome.fix_timestamp_ms);
        assert_eq!(line["agrees"], true);
        assert_eq!(line["matched"], serde_json::Value::Null);
        assert!(line["elapsed_s"].is_f64() || line["elapsed_s"].is_u64());
        assert!(["navigating", "complete", "idle"].contains(&line["status"].as_str().unwrap()));
        let deviation = line["deviation"].as_str().unwrap();
        assert!(["on_route", "off_step", "off_route"].contains(&deviation));
        assert_eq!(line["recorded"]["deviation"], deviation);
        // Recorded with experimental off-route detection off, and no estimates to judge
        // by in any case.
        assert_eq!(line["estimate_decides"], false);
        assert_eq!(line["recorded"]["estimate_decides"], false);
    }
    assert!(lines.iter().any(|line| line["deviation"] == "off_route"));
    assert!(stderr.contains("no --tiles"), "{stderr}");
    assert!(
        stderr.contains("mode: driving, platform: linux, app version: 0.5.0 (42)"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("fixes replayed: {}", recorded.len())),
        "{stderr}"
    );
    assert!(stderr.contains("routes: 2"), "{stderr}");
    assert!(stderr.contains("disagreeing: 0"), "{stderr}");
    assert!(stderr.contains("first disagreement: none"), "{stderr}");
    assert!(
        stderr.contains("off-route estimates, replay: 0 fixes, highest probability none"),
        "{stderr}"
    );
    assert!(
        stderr.contains("estimates on one side only: 0, of other models: 0"),
        "{stderr}"
    );
    assert!(stderr.contains("truncated: no"), "{stderr}");

    // Every fix, into a file.
    let out = dir.path().join("all.jsonl");
    let output = nav_replay(&[log, "--fixes", "all", "--out", out.to_str().unwrap()]);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let all = std::fs::read_to_string(&out).unwrap();
    assert_eq!(all.lines().count(), drive.fixes.len());
    let skipped = all
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["recorded"].is_null() && line["agrees"].is_null())
        .count();
    assert_eq!(skipped, drive.fixes.iter().filter(|(_, p)| !p).count());
}

#[test]
fn the_command_refuses_bad_arguments_and_missing_files() {
    for args in [
        &[][..],
        &["a.cnavlog", "b.cnavlog"],
        &["a.cnavlog", "--fixes", "some"],
        &["a.cnavlog", "--fixes"],
        &["a.cnavlog", "--tiles"],
        &["a.cnavlog", "--out", "a", "--out", "b"],
        &["a.cnavlog", "--verbose"],
    ] {
        let output = nav_replay(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("usage: nav-replay "), "{stderr}");
    }
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.cnavlog");
    let output = nav_replay(&[missing.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!String::from_utf8(output.stderr).unwrap().is_empty());

    let not_a_log = dir.path().join("not.cnavlog");
    std::fs::write(&not_a_log, b"hello").unwrap();
    let output = nav_replay(&[not_a_log.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));

    let mut header_only = nav_log::MAGIC.to_vec();
    header_only.push(nav_log::FORMAT_VERSION);
    let empty = dir.path().join("empty.cnavlog");
    std::fs::write(&empty, header_only).unwrap();
    let missing_tiles = dir.path().join("missing.tar");
    let output = nav_replay(&[
        empty.to_str().unwrap(),
        "--tiles",
        missing_tiles.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("tiles"), "{stderr}");
}

/// A drive across downtown Seattle over real tiles, matched as the app matches, and
/// replayed with a fresh matcher: every outcome reproduced, most fixes matched.
#[test]
#[ignore = "needs CARDINAL_SEATTLE_TILES"]
fn a_drive_matched_over_seattle_replays_exactly() {
    use routing_flutter::api::router::OfflineRouter;

    let _lock = lock();
    let tiles = std::env::var("CARDINAL_SEATTLE_TILES").expect("CARDINAL_SEATTLE_TILES");
    let adapter = DirectionsAdapter::valhalla(
        "http://router/route".into(),
        "auto".into(),
        0,
        "en-US".into(),
        DistanceUnits::Miles,
        false,
    )
    .unwrap();
    // Pioneer Square to South Lake Union.
    let request = adapter
        .request(
            DirectionsPoint {
                lat: 47.6016,
                lng: -122.3343,
            },
            DirectionsPoint {
                lat: 47.6250,
                lng: -122.3370,
            },
        )
        .unwrap();
    let router = OfflineRouter::open(vec![tiles.clone()], None)
        .ok()
        .expect("the tiles open");
    let response = router.route(request.body);
    assert_eq!(response.status, 200);
    let route = adapter
        .parse(response.body)
        .unwrap()
        .swap_remove(0)
        .navigable;
    drop(router);

    // About 54 km/h, a fix a second.
    let fixes = along(&route, 15.0, usize::MAX, T0);
    let mut matcher = nav_replay::TileMatcher::open(vec![tiles.clone()]).unwrap();
    let bytes = record(NavigationMode::Driving, || {
        session_log_fix(fixes[0]);
        let mut session =
            NavigationSession::start(&route, NavigationMode::Driving, fixes[0], None, false);
        let mut window = nav_replay::MatchWindow::default();
        window.add(fixes[0]);
        for fix in &fixes[1..] {
            session_log_fix(*fix);
            window.add(*fix);
            let matched = matcher.match_position(NavigationMode::Driving, false, window.fixes());
            session.update_location(*fix, matched);
        }
    });

    let mut fresh = nav_replay::TileMatcher::open(vec![tiles]).unwrap();
    let replayed = replay_bytes(&bytes, &mut fresh, Fixes::Recorded);
    let recorded = outcomes(&bytes);
    assert_eq!(replayed.results.len(), recorded.len());
    for (i, (result, outcome)) in replayed.results.iter().zip(&recorded).enumerate() {
        // Recorded without the route's context, the replay's tiles give it one: only the
        // replay has estimates, which isn't a disagreement. All else is as recorded.
        assert_eq!(outcome.off_route, None);
        assert_eq!(result.replayed.off_route.is_some(), i > 0);
        assert!(agrees(&result.replayed, outcome));
        let replayed = proto::FixOutcome {
            off_route: None,
            ..result.replayed.clone()
        };
        assert_eq!(&replayed, outcome, "at {}", result.fix.timestamp_ms);
    }
    let matched = replayed
        .results
        .iter()
        .filter(|r| r.matched.is_some())
        .count();
    eprintln!("{} fixes, {matched} matched", replayed.results.len());
    assert!(
        matched * 10 >= (replayed.results.len() - 1) * 8,
        "{matched} of {}",
        replayed.results.len()
    );
}

/// The controller logs arrivals immediately, while navigation writes on workers.
/// Exercise both the timestamp-only format and the IDs used by new recordings.
fn numbered_drive(numbered: bool) -> (NavigableRoute, Vec<NavLocation>) {
    let route = capture("ferrostar_auto");
    let mut fixes = along(&route, 20.0, 30, T0);
    if numbered {
        for (i, fix) in fixes.iter_mut().enumerate() {
            fix.fix_id = Some(i as u32 + 1);
        }
    }
    (route, fixes)
}

#[test]
fn arrivals_during_initialization_and_replacement_follow_the_new_route() {
    let _lock = lock();
    for numbered in [false, true] {
        let (route, f) = numbered_drive(numbered);
        let replacement = capture("ferrostar_auto_via");
        let bytes = record(NavigationMode::Driving, || {
            session_log_fix(f[0]);
            session_log_fix(f[1]);
            let mut nav =
                NavigationSession::start(&route, NavigationMode::Driving, f[0], None, false);
            nav.update_location(f[1], None);
            session_log_fix(f[2]);
            session_log_fix(f[3]);
            nav.replace_route(&replacement, f[2], None);
            nav.update_location(f[3], None);
        });
        for mode in [Fixes::All, Fixes::Recorded] {
            let mut matcher = Recording::default();
            let replayed = replay_bytes(&bytes, &mut matcher, mode);
            assert_eq!(replayed.results.len(), 4);
            for (i, result) in replayed.results.iter().enumerate() {
                assert_eq!(result.fix, f[i].into());
                assert_eq!(result.route_index, i / 2);
                assert_eq!(result.starts_route, i % 2 == 0);
                assert_eq!(result.recorded.as_ref(), Some(&result.replayed));
            }
            assert_eq!(
                matcher.windows,
                [
                    vec![T0, T0 + 1000],
                    vec![T0, T0 + 1000, T0 + 2000, T0 + 3000]
                ]
            );
        }
    }
}

#[test]
fn the_off_route_update_and_the_reroute_can_share_a_fix() {
    let _lock = lock();
    for numbered in [false, true] {
        let (route, mut f) = numbered_drive(numbered);
        for fix in &mut f[16..] {
            fix.lat += OFF_ROUTE_LAT;
        }
        let bytes = record(NavigationMode::Driving, || {
            session_log_fix(f[0]);
            let mut nav =
                NavigationSession::start(&route, NavigationMode::Driving, f[0], None, false);
            for &fix in &f[1..] {
                session_log_fix(fix);
                nav.update_location(fix, None);
            }
            nav.replace_route(&route, *f.last().unwrap(), None);
        });
        for mode in [Fixes::All, Fixes::Recorded] {
            let replayed = replay_bytes(&bytes, &mut NoMatcher, mode);
            assert_eq!(replayed.fix_count, f.len());
            let results = replayed.results;
            assert_eq!(results.len(), f.len() + 1);
            let old = &results[f.len() - 1];
            let new = &results[f.len()];
            assert_eq!(old.fix, new.fix);
            assert_eq!((old.route_index, new.route_index), (0, 1));
            assert!(off_route(&old.replayed));
            assert!(
                results
                    .iter()
                    .all(|r| r.recorded.as_ref() == Some(&r.replayed))
            );
        }
    }
}

#[test]
fn explicit_references_never_fall_back_to_the_last_arrival() {
    let _lock = lock();
    for numbered in [false, true] {
        let (route, f) = numbered_drive(numbered);
        for reroute in [true, false] {
            let bytes = record(NavigationMode::Driving, || {
                session_log_fix(f[0]);
                let mut nav =
                    NavigationSession::start(&route, NavigationMode::Driving, f[0], None, false);
                // The writer dropped f[1], but the outcome made it to disk.
                if reroute {
                    nav.replace_route(&route, f[1], None);
                } else {
                    nav.update_location(f[1], None);
                }
            });
            for mode in [Fixes::Recorded, Fixes::All] {
                let error = replay(
                    SessionReader::new(bytes.as_slice()).unwrap(),
                    &mut NoMatcher,
                    mode,
                )
                .unwrap_err();
                if numbered {
                    assert!(matches!(error, ReplayError::UnknownFixId(2)));
                } else {
                    assert!(matches!(error, ReplayError::UnknownFix(t) if t == T0 + 1000));
                }
            }
        }
    }
}

#[test]
fn equal_timestamps_use_ids_or_legacy_arrival_order() {
    let _lock = lock();
    for numbered in [false, true] {
        let (route, mut f) = numbered_drive(numbered);
        for fix in &mut f {
            fix.timestamp_ms = T0;
        }
        let bytes = record(NavigationMode::Driving, || {
            session_log_fix(f[0]);
            let mut nav =
                NavigationSession::start(&route, NavigationMode::Driving, f[0], None, false);
            session_log_fix(f[1]);
            session_log_fix(f[2]);
            // Only IDs can distinguish a skipped arrival with the same timestamp.
            if !numbered {
                nav.update_location(f[1], None);
            }
            nav.update_location(f[2], None);
        });
        let recorded = replay_bytes(&bytes, &mut NoMatcher, Fixes::Recorded).results;
        assert_eq!(recorded.len(), if numbered { 2 } else { 3 });
        assert_eq!(recorded.last().unwrap().fix, f[2].into());
        assert!(
            recorded
                .iter()
                .all(|r| r.recorded.as_ref() == Some(&r.replayed))
        );
        let all = replay_bytes(&bytes, &mut NoMatcher, Fixes::All).results;
        assert_eq!(all.len(), 3);
        assert_eq!(all[1].fix, f[1].into());
        assert_eq!(all[1].recorded.is_none(), numbered);
        assert_eq!(all[2].recorded.as_ref().unwrap().fix_id, f[2].fix_id);
    }
}

#[test]
fn missing_route_outcome_does_not_steal_the_next_update() {
    let _lock = lock();
    let (route, f) = numbered_drive(true);
    let bytes = record(NavigationMode::Driving, || {
        session_log_fix(f[0]);
        session_log_fix(f[1]);
        let mut nav = NavigationSession::start(&route, NavigationMode::Driving, f[0], None, false);
        nav.update_location(f[1], None);
    });
    let mut events = payloads(&bytes);
    events.retain(|event| !matches!(event, Payload::Outcome(outcome) if outcome.starts_route));
    let bytes = session(events);
    for mode in [Fixes::Recorded, Fixes::All] {
        let results = replay_bytes(&bytes, &mut NoMatcher, mode).results;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].fix, f[0].into());
        assert!(results[0].recorded.is_none());
        assert_eq!(results[1].recorded.as_ref(), Some(&results[1].replayed));
    }
}

#[test]
fn a_recording_with_estimates_replays_to_the_same_estimates() {
    let _lock = lock();
    let drive = drive_with(true, false);
    let recorded = outcomes(&drive.bytes);
    // Every fix navigation was given has an estimate; the fixes routes started from don't.
    let starts = [T0, drive.reroute_from.timestamp_ms];
    for outcome in &recorded {
        let start = starts.contains(&outcome.fix_timestamp_ms) && outcome.off_route.is_none();
        assert!(start || outcome.off_route.is_some(), "{outcome:?}");
    }
    assert_eq!(
        recorded.iter().filter(|o| o.off_route.is_some()).count(),
        recorded.len() - 2
    );
    assert!(
        recorded
            .iter()
            .filter_map(|o| o.off_route.as_ref())
            .any(|e| e.probability > 0.5),
        "the drive leaves the route, and the detector sees it"
    );

    let mut matcher = Recording {
        contexts: true,
        ..Default::default()
    };
    let replayed = replay_bytes(&drive.bytes, &mut matcher, Fixes::Recorded);
    assert_eq!(replayed.results.len(), recorded.len());
    for (result, outcome) in replayed.results.iter().zip(&recorded) {
        assert_eq!(&result.replayed, outcome, "at {}", result.fix.timestamp_ms);
        assert!(agrees(&result.replayed, outcome));
        let comparison = compare_estimates(&result.replayed, outcome);
        if outcome.off_route.is_some() {
            assert_eq!(
                comparison,
                EstimateComparison::Compared {
                    probability_difference: 0.0,
                    agree: true
                }
            );
        } else {
            assert_eq!(comparison, EstimateComparison::Neither);
        }
    }

    // Without contexts, the replay has no estimates: each recorded one is on one side only,
    // and none is a disagreement.
    let bare = replay_bytes(&drive.bytes, &mut NoMatcher, Fixes::Recorded);
    for (result, outcome) in bare.results.iter().zip(&recorded) {
        assert_eq!(result.replayed.off_route, None);
        assert!(agrees(&result.replayed, outcome));
        let expected = if outcome.off_route.is_some() {
            EstimateComparison::OneSide
        } else {
            EstimateComparison::Neither
        };
        assert_eq!(compare_estimates(&result.replayed, outcome), expected);
    }
}

#[test]
fn skipped_observations_retain_state_without_repeating_evidence() {
    let _lock = lock();
    let (route, mut f) = numbered_drive(true);
    f[2].timestamp_ms = f[1].timestamp_ms;
    f[3].timestamp_ms = f[0].timestamp_ms;
    let bytes = record(NavigationMode::Driving, || {
        session_log_fix(f[0]);
        let mut nav = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            f[0],
            Some(context_of(&route)),
            true,
        );
        for fix in &f[1..=4] {
            session_log_fix(*fix);
            nav.update_location(*fix, None);
        }
    });
    let mut matcher = Recording {
        contexts: true,
        ..Default::default()
    };
    let results = replay_bytes(&bytes, &mut matcher, Fixes::Recorded).results;
    assert_eq!(results.len(), 5);
    for (i, result) in results.iter().enumerate() {
        assert_eq!(result.recorded.as_ref(), Some(&result.replayed));
        assert_eq!(result.replayed.estimate_decides, i > 0);
        assert_eq!(result.replayed.estimate_retained, matches!(i, 2 | 3));
        if matches!(i, 2 | 3) {
            assert_eq!(result.replayed.effective, results[1].replayed.effective);
        }
        assert_eq!(result.replayed.off_route.is_some(), matches!(i, 1 | 4));
    }
}

#[test]
fn estimates_agree_within_a_millionth_and_only_of_the_same_model() {
    use proto::off_route_estimate::Level;
    let estimate = proto::OffRouteEstimate {
        model: 2,
        probability: 0.0,
        level: Level::OnRoute as i32,
        lateral_term: 0.0,
        heading_term: Some(0.0),
        identity_term: Some(0.0),
        matched_term: None,
        ..Default::default()
    };
    let a = proto::FixOutcome {
        fix_timestamp_ms: T0,
        status: fix_outcome::Status::Navigating as i32,
        deviation: fix_outcome::Deviation::OnRoute as i32,
        off_route: Some(Box::new(estimate)),
        ..Default::default()
    };
    let with = |change: &dyn Fn(&mut proto::OffRouteEstimate)| {
        let mut b = a.clone();
        change(b.off_route.as_mut().unwrap());
        b
    };
    assert!(agrees(&a, &a));
    // From 0, so the differences are exactly these numbers.
    let near = with(&|e| e.probability = 1e-6);
    assert!(agrees(&a, &near));
    assert_eq!(
        compare_estimates(&a, &near),
        EstimateComparison::Compared {
            probability_difference: 1e-6,
            agree: true
        }
    );
    let changes: [&dyn Fn(&mut proto::OffRouteEstimate); 7] = [
        &|e| e.probability = 2e-6,
        &|e| e.lateral_term = -2e-6,
        &|e| e.heading_term = Some(2e-6),
        &|e| e.identity_term = Some(-2e-6),
        &|e| e.matched_term = Some(0.0),
        &|e| e.heading_term = None,
        &|e| e.identity_term = None,
    ];
    for change in changes {
        let b = with(change);
        assert!(!agrees(&a, &b), "{:?}", b.off_route);
        assert!(matches!(
            compare_estimates(&a, &b),
            EstimateComparison::Compared { agree: false, .. }
        ));
    }
    // A tiny probability difference can change the classification.
    let below = with(&|e| {
        e.probability = 0.9499999;
        e.level = Level::Suspect as i32;
    });
    let above = with(&|e| {
        e.probability = 0.9500001;
        e.level = Level::OffRoute as i32;
    });
    assert!(!agrees(&below, &above));
    assert!(matches!(
        compare_estimates(&below, &above),
        EstimateComparison::Compared { agree: false, .. }
    ));
    // The figures behind the terms are still diagnostic only.
    assert!(agrees(
        &a,
        &with(&|e| {
            e.prior = 0.5;
            e.distance_meters = 3.0;
        })
    ));

    // Another model's estimate, however different, isn't compared.
    let other = with(&|e| {
        e.model = 3;
        e.probability = 0.9;
    });
    assert!(agrees(&a, &other));
    assert_eq!(
        compare_estimates(&a, &other),
        EstimateComparison::OtherModels
    );
    // Nor is an estimate on one side only a disagreement.
    let none = proto::FixOutcome {
        off_route: None,
        ..a.clone()
    };
    assert!(agrees(&a, &none) && agrees(&none, &a));
    assert_eq!(compare_estimates(&a, &none), EstimateComparison::OneSide);
    assert_eq!(compare_estimates(&none, &a), EstimateComparison::OneSide);
    assert_eq!(compare_estimates(&none, &none), EstimateComparison::Neither);
    // And an estimate that agrees doesn't make other differences agree.
    let moved = proto::FixOutcome {
        step_index: 1,
        ..a.clone()
    };
    assert!(!agrees(&a, &moved));
}

#[test]
fn the_command_counts_recorded_estimates_it_could_not_replay() {
    let drive = {
        let _lock = lock();
        drive_with(true, false)
    };
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("drive.cnavlog");
    std::fs::write(&log, &drive.bytes).unwrap();
    let output = nav_replay(&[log.to_str().unwrap(), "--fixes", "recorded"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    let lines: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recorded = outcomes(&drive.bytes);
    assert_eq!(lines.len(), recorded.len());
    for (line, outcome) in lines.iter().zip(&recorded) {
        // No tiles, so no context and no estimate in the replay.
        assert_eq!(line["off_route"], serde_json::Value::Null);
        match &outcome.off_route {
            Some(estimate) => assert_eq!(line["recorded_probability"], estimate.probability),
            None => assert_eq!(line["recorded_probability"], serde_json::Value::Null),
        }
        assert_eq!(line["agrees"], true);
    }
    let one_sided = recorded.iter().filter(|o| o.off_route.is_some()).count();
    assert!(
        stderr.contains("off-route estimates, replay: 0 fixes, highest probability none"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "estimates compared with the recording: 0, largest probability difference: none"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "estimates on one side only: {one_sided}, of other models: 0"
        )),
        "{stderr}"
    );
    assert!(stderr.contains("disagreeing: 0"), "{stderr}");
}

/// The router's first driving route from `from` to `to`, asked for as the app asks.
fn seattle_route(
    router: &routing_flutter::api::router::OfflineRouter,
    from: (f64, f64),
    to: (f64, f64),
) -> NavigableRoute {
    let adapter = DirectionsAdapter::valhalla(
        "http://router/route".into(),
        "auto".into(),
        0,
        "en-US".into(),
        DistanceUnits::Miles,
        false,
    )
    .unwrap();
    let point = |(lat, lng)| DirectionsPoint { lat, lng };
    let request = adapter.request(point(from), point(to)).unwrap();
    let response = router.route(request.body);
    assert_eq!(response.status, 200);
    adapter
        .parse(response.body)
        .unwrap()
        .swap_remove(0)
        .navigable
}

/// Records a drive along `driven`'s line while navigating `navigated`, with its context
/// from the tiles, each fix matched as the app matches it: about 54 km/h, a fix a second.
/// Experimental off-route detection is on if `decides` is.
fn record_seattle_drive(
    tiles: &str,
    navigated: &NavigableRoute,
    driven: &NavigableRoute,
    decides: bool,
) -> Vec<u8> {
    let router = routing_flutter::api::router::OfflineRouter::open(vec![tiles.to_owned()], None)
        .ok()
        .expect("the tiles open");
    let context = router.route_context(navigated, NavigationMode::Driving, false);
    let edges = context.as_ref().map(RouteContext::edge_count);
    eprintln!("navigated route's context: {edges:?} edges");
    assert!(context.is_some(), "the router's own route has a context");
    let fixes = along(driven, 15.0, usize::MAX, T0);
    let mut matcher = nav_replay::TileMatcher::open(vec![tiles.to_owned()]).unwrap();
    record(NavigationMode::Driving, || {
        session_log_fix(fixes[0]);
        let mut session = NavigationSession::start(
            navigated,
            NavigationMode::Driving,
            fixes[0],
            context,
            decides,
        );
        let mut window = nav_replay::MatchWindow::default();
        window.add(fixes[0]);
        for fix in &fixes[1..] {
            session_log_fix(*fix);
            window.add(*fix);
            let matched = matcher.match_position(NavigationMode::Driving, false, window.fixes());
            session.update_location(*fix, matched);
        }
    })
}

/// Replays `bytes` with a fresh matcher over `tiles`: every outcome, estimates included, as
/// recorded. Then prints the command's summary of the same log.
fn replay_seattle_drive(tiles: &str, bytes: &[u8]) -> Replay {
    let mut fresh = nav_replay::TileMatcher::open(vec![tiles.to_owned()]).unwrap();
    let replayed = replay_bytes(bytes, &mut fresh, Fixes::Recorded);
    let recorded = outcomes(bytes);
    assert_eq!(replayed.results.len(), recorded.len());
    for (i, (result, outcome)) in replayed.results.iter().zip(&recorded).enumerate() {
        assert!(
            agrees(&result.replayed, outcome),
            "at {}",
            result.fix.timestamp_ms
        );
        // The start has no estimate; every fix after it has one, on either side.
        assert_eq!(result.replayed.off_route.is_some(), i > 0);
        assert_eq!(outcome.off_route.is_some(), i > 0);
        assert!(matches!(
            compare_estimates(&result.replayed, outcome),
            EstimateComparison::Neither | EstimateComparison::Compared { agree: true, .. }
        ));
    }
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("drive.cnavlog");
    std::fs::write(&log, bytes).unwrap();
    let output = nav_replay(&[
        log.to_str().unwrap(),
        "--tiles",
        tiles,
        "--fixes",
        "recorded",
        "--out",
        dir.path().join("lines.jsonl").to_str().unwrap(),
    ]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("disagreeing: 0"), "{stderr}");
    eprintln!(
        "nav-replay's summary (elapsed_s is the recording's clock, not the fixes'):\n{stderr}"
    );
    replayed
}

/// Seconds from the drive's first fix to the fix of `result`: the fixes are a second apart,
/// while the records' own times are only how fast the test wrote them.
fn drive_seconds(result: &nav_replay::FixResult) -> f64 {
    (result.fix.timestamp_ms - T0) as f64 / 1000.0
}

/// A drive along a Seattle route over real tiles, navigating it with its context from the
/// router, recorded and replayed: every fix has an estimate, and all agree. Then a drive
/// that leaves the route it navigates, for another sharing its start: when today's
/// detector first says it's off the route, and when the estimate first reaches Suspect and
/// OffRoute.
#[test]
#[ignore = "needs CARDINAL_SEATTLE_TILES"]
fn seattle_drives_replay_their_estimates() {
    let _lock = lock();
    let tiles = std::env::var("CARDINAL_SEATTLE_TILES").expect("CARDINAL_SEATTLE_TILES");
    let router = routing_flutter::api::router::OfflineRouter::open(vec![tiles.clone()], None)
        .ok()
        .expect("the tiles open");

    // Pioneer Square to South Lake Union, driven as navigated.
    let route = seattle_route(&router, (47.6016, -122.3343), (47.6250, -122.3370));
    let bytes = record_seattle_drive(&tiles, &route, &route, false);
    let replayed = replay_seattle_drive(&tiles, &bytes);
    let estimates: Vec<&proto::OffRouteEstimate> = replayed
        .results
        .iter()
        .filter_map(|r| r.replayed.off_route.as_deref())
        .collect();
    let peak = estimates.iter().map(|e| e.probability).fold(0.0, f64::max);
    eprintln!(
        "along the route: {} fixes, {} estimated, peak probability {peak:.6}",
        replayed.results.len(),
        estimates.len()
    );

    // Navigating Westlake to Northgate, driving Westlake to the University of Washington.
    let westlake = (47.6114, -122.3375);
    let navigated = seattle_route(&router, westlake, (47.7062, -122.3255));
    let driven = seattle_route(&router, westlake, (47.6553, -122.3035));
    let bytes = record_seattle_drive(&tiles, &navigated, &driven, false);
    let replayed = replay_seattle_drive(&tiles, &bytes);
    let results = &replayed.results;
    let first = |found: &dyn Fn(&nav_replay::FixResult) -> bool| {
        results.iter().find(|r| found(r)).map_or_else(
            || "never".to_owned(),
            |r| format!("{:.0} s", drive_seconds(r)),
        )
    };
    let rank = |r: &nav_replay::FixResult| {
        use proto::off_route_estimate::Level;
        r.replayed
            .off_route
            .as_deref()
            .map_or(0, |e| match Level::try_from(e.level) {
                Ok(Level::Suspect) => 1,
                Ok(Level::OffRoute) => 2,
                _ => 0,
            })
    };
    let away = |meters: f64| {
        move |r: &nav_replay::FixResult| {
            r.replayed
                .off_route
                .as_deref()
                .is_some_and(|e| e.distance_meters > meters)
        }
    };
    eprintln!(
        "leaving the route ({} fixes): first fix 10 m from it {}, 25 m {}; today's first \
         off-route outcome {}; the estimate's first Suspect {}, first OffRoute {}",
        results.len(),
        first(&away(10.0)),
        first(&away(25.0)),
        first(&|r| off_route(&r.replayed)),
        first(&|r| rank(r) >= 1),
        first(&|r| rank(r) >= 2),
    );
    assert!(results.iter().any(|r| off_route(&r.replayed)));
}

#[test]
fn a_recording_with_experimental_detection_on_replays_exactly() {
    let _lock = lock();
    let drive = drive_with(true, true);
    let recorded = outcomes(&drive.bytes);
    let logging_only = outcomes(&drive_with(true, false).bytes);
    // The estimates said when the drive left the route, and that changed what navigation
    // did from the recording with experimental off-route detection off.
    assert!(recorded.iter().any(|o| o.estimate_decides && off_route(o)));
    assert!(logging_only.iter().all(|o| !o.estimate_decides));
    assert_ne!(
        recorded
            .iter()
            .map(|o| (o.deviation, o.step_index, o.geometry_index))
            .collect::<Vec<_>>(),
        logging_only
            .iter()
            .map(|o| (o.deviation, o.step_index, o.geometry_index))
            .collect::<Vec<_>>(),
    );
    // Every fix navigation was given was judged by its estimate; the routes' starts weren't.
    let starts = [T0, drive.reroute_from.timestamp_ms];
    for outcome in &recorded {
        assert_eq!(
            outcome.estimate_decides,
            !starts.contains(&outcome.fix_timestamp_ms),
            "{outcome:?}"
        );
    }

    let mut matcher = Recording {
        contexts: true,
        ..Default::default()
    };
    let replayed = replay_bytes(&drive.bytes, &mut matcher, Fixes::Recorded);
    assert_eq!(replayed.results.len(), recorded.len());
    for (result, outcome) in replayed.results.iter().zip(&recorded) {
        assert_eq!(&result.replayed, outcome, "at {}", result.fix.timestamp_ms);
    }

    // The flag comes from each recorded outcome, so the recording with experimental
    // detection off replays as it was made too, by the same replay.
    let drive = drive_with(true, false);
    let replayed = replay_bytes(&drive.bytes, &mut matcher, Fixes::Recorded);
    for (result, outcome) in replayed.results.iter().zip(&outcomes(&drive.bytes)) {
        assert_eq!(&result.replayed, outcome, "at {}", result.fix.timestamp_ms);
    }
}

#[test]
fn the_command_says_which_fixes_experimental_detection_judged() {
    let drive = {
        let _lock = lock();
        drive_with(true, true)
    };
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("drive.cnavlog");
    std::fs::write(&log, &drive.bytes).unwrap();
    let output = nav_replay(&[log.to_str().unwrap(), "--fixes", "recorded"]);
    assert!(output.status.success());
    let lines: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recorded = outcomes(&drive.bytes);
    assert_eq!(lines.len(), recorded.len());
    for (line, outcome) in lines.iter().zip(&recorded) {
        assert_eq!(
            line["recorded"]["estimate_decides"],
            outcome.estimate_decides
        );
        // No tiles, so no context, no estimate, and nothing for one to judge.
        assert_eq!(line["estimate_decides"], false);
    }
    assert!(
        lines
            .iter()
            .any(|line| line["recorded"]["estimate_decides"] == true)
    );
}

/// The Seattle drive that leaves the route it navigates, recorded with experimental
/// off-route detection on over real tiles and replayed with a fresh matcher: every
/// outcome exactly as recorded, every fix after the start judged by its estimate.
#[test]
#[ignore = "needs CARDINAL_SEATTLE_TILES"]
fn a_seattle_drive_with_experimental_detection_on_replays_exactly() {
    let _lock = lock();
    let tiles = std::env::var("CARDINAL_SEATTLE_TILES").expect("CARDINAL_SEATTLE_TILES");
    let router = routing_flutter::api::router::OfflineRouter::open(vec![tiles.clone()], None)
        .ok()
        .expect("the tiles open");
    // Navigating Westlake to Northgate, driving Westlake to the University of Washington.
    let westlake = (47.6114, -122.3375);
    let navigated = seattle_route(&router, westlake, (47.7062, -122.3255));
    let driven = seattle_route(&router, westlake, (47.6553, -122.3035));
    let bytes = record_seattle_drive(&tiles, &navigated, &driven, true);
    let replayed = replay_seattle_drive(&tiles, &bytes);
    let recorded = outcomes(&bytes);
    for (i, (result, outcome)) in replayed.results.iter().zip(&recorded).enumerate() {
        assert_eq!(outcome.estimate_decides, i > 0);
        assert_eq!(&result.replayed, outcome, "at {}", result.fix.timestamp_ms);
    }
    let first_off = replayed
        .results
        .iter()
        .find(|r| off_route(&r.replayed))
        .map_or_else(
            || "never".to_owned(),
            |r| format!("{:.0} s", drive_seconds(r)),
        );
    eprintln!("with experimental off-route detection on, first off-route outcome {first_off}");
    assert!(replayed.results.iter().any(|r| off_route(&r.replayed)));
}
