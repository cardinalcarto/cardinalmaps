//! Served windows: mapped from a cache directory, refused outside, and rolled over on a clock.
//!
//! Two feeds in different time zones, with service every day of June 2026. The clock starts on
//! Monday 15 June at 08:10 Pacific (11:10 Eastern): both feeds are on the 15th, so the window
//! is the 14th to the 16th. It stops covering the present at midnight Eastern, when the Eastern
//! feed's tomorrow becomes the 17th.

use core::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use serde_json::Value;
use valinor_gtfs::{FeedId as CompileId, FeedInput, InMemorySource, LatLon, LoadedTimetable};
use valinor_gtfs::{TimetableSet, compile};
use valinor_transit::Router;

use crate::departures::{DeparturesRequest, departures};
use crate::error::{PlanError, StateError};
use crate::json::state_error;
use crate::nearby::{NearbyRequest, RouteDetailRequest, nearby, route_detail};
use crate::plan::{DepartureRange, TransitOptions, TransitRequest, TravelMode, plan};
use crate::plan_from_ride::{RideOrigin, RidePlanRequest, plan_from_ride};
use crate::response::PlanResponse;
use crate::ride::{RideRequest, ride};
use crate::state::{NEXT_WINDOW_LEAD_SECONDS, RETRY_FIRST_SECONDS, StateConfig, TransitState};
use crate::stop_departures::{StopDeparturesRequest, stop_departures};
use crate::testing::{StraightLineAccess, StraightLineTransfers};
use crate::window_cache::{WallClock, WindowCache};

const PACIFIC_FEED: &str = "pacific";
const EASTERN_FEED: &str = "eastern";
/// 2026-06-15 08:10 PDT.
const START: i64 = 1_781_535_000;
/// 2026-06-16 00:00 EDT: the Eastern feed's 16th begins, and its tomorrow isn't in the window.
const EASTERN_MIDNIGHT: i64 = 1_781_582_400;
const HOUR: i64 = 3600;
const DAY: i64 = 86_400;

/// A clock tests move by hand.
#[derive(Debug)]
struct ManualClock {
    now: Mutex<i64>,
    moved: Condvar,
}

impl ManualClock {
    fn at(now: i64) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(now),
            moved: Condvar::new(),
        })
    }

    fn set(&self, now: i64) {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) = now;
        self.moved.notify_all();
    }
}

impl WallClock for ManualClock {
    fn now(&self) -> i64 {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sleep_until(&self, unix: i64) {
        let now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        if *now < unix {
            // Wakes when moved, or soon anyway, so the thread notices it's no longer needed.
            let _ = self
                .moved
                .wait_timeout(now, core::time::Duration::from_millis(20));
        }
    }
}

fn source(tz: &str, lat: f64, trips: &[(&str, &str, &str)]) -> InMemorySource {
    let stops = format!(
        "stop_id,stop_name,stop_lat,stop_lon\nS1,First,{lat},-122.33\nS2,Second,{},-122.33\n",
        lat + 0.02
    );
    let mut trips_csv = String::from("route_id,service_id,trip_id,direction_id\n");
    let mut times = String::from("trip_id,arrival_time,departure_time,stop_id,stop_sequence\n");
    for (id, depart, arrive) in trips {
        writeln!(trips_csv, "R1,DAILY,{id},0").expect("to a string");
        write!(
            times,
            "{id},{depart},{depart},S1,1\n{id},{arrive},{arrive},S2,2\n"
        )
        .expect("to a string");
    }
    InMemorySource::new()
        .with(
            "agency.txt",
            &format!(
                "agency_id,agency_name,agency_timezone,agency_url\nAG,Agency,{tz},https://a.test\n"
            ),
        )
        .with(
            "routes.txt",
            "route_id,agency_id,route_short_name,route_type\nR1,AG,1,3\n",
        )
        .with("stops.txt", &stops)
        .with(
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,\
             start_date,end_date\nDAILY,1,1,1,1,1,1,1,20260601,20260630\n",
        )
        .with("trips.txt", &trips_csv)
        .with("stop_times.txt", &times)
}

fn loaded(id: &str, source: InMemorySource) -> LoadedTimetable {
    let compiled = compile(vec![FeedInput {
        id: CompileId::try_new(id.to_owned()).expect("valid id"),
        source: Box::new(source),
    }])
    .expect("compiles");
    LoadedTimetable::from_bytes(compiled.bytes).expect("loads")
}

/// The Pacific feed's line ends steps from the Eastern feed's, whose trips are on its clock.
fn set() -> TimetableSet {
    TimetableSet::new(vec![
        loaded(
            PACIFIC_FEED,
            source(
                "America/Los_Angeles",
                47.60,
                &[
                    ("P1", "08:00:00", "08:20:00"),
                    ("P2", "08:30:00", "08:50:00"),
                    ("P3", "23:30:00", "24:10:00"),
                ],
            ),
        ),
        loaded(
            EASTERN_FEED,
            source(
                "America/New_York",
                47.6204,
                // 11:40 and 12:40 Eastern are 08:40 and 09:40 Pacific.
                &[
                    ("E1", "11:40:00", "12:00:00"),
                    ("E2", "12:40:00", "13:00:00"),
                ],
            ),
        ),
    ])
    .expect("set")
}

fn heap_state() -> TransitState {
    TransitState::from_set(set(), StateConfig::default()).expect("state")
}

fn served_state(directory: &Path, clock: &Arc<ManualClock>) -> TransitState {
    let mut state = heap_state();
    let cache = WindowCache::open(directory, 0x1234, state.timetables()).expect("cache opens");
    state
        .serve_windows(cache, Arc::clone(clock) as Arc<dyn WallClock>)
        .expect("window built");
    state
}

/// The window files in a directory, by name.
fn window_files(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .expect("listable")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("window-"))
        .collect();
    names.sort();
    names
}

fn origin() -> LatLon {
    LatLon {
        lat: 47.5995,
        lon: -122.33,
    }
}

/// The end of the Eastern feed's line, which the Pacific line feeds.
fn eastern_end() -> LatLon {
    LatLon {
        lat: 47.6404,
        lon: -122.33,
    }
}

fn run(state: &TransitState, request: &TransitRequest) -> Result<PlanResponse, StateError> {
    let snapshot = state.pin(request.now)?;
    let mut router = Router::new(StraightLineTransfers::new(
        snapshot.stop_locations(),
        500.0,
        1.33,
    ));
    plan(
        state,
        &mut router,
        &mut StraightLineAccess::default(),
        request,
        &|| false,
    )
    .map_err(|error| match error {
        PlanError::State(state) => state,
        other => panic!("plan failed: {other}"),
    })
}

fn comparable(response: &PlanResponse) -> Value {
    let mut value = serde_json::to_value(response).expect("serializable");
    value.as_object_mut().expect("an object").remove("realtime");
    value
}

#[test]
fn a_mapped_window_plans_as_one_on_the_heap() {
    let directory = tempfile::tempdir().expect("directory");
    let clock = ManualClock::at(START);
    let served = served_state(directory.path(), &clock);
    let heap = heap_state();
    let window = served.served_window().expect("served");
    assert!(window.file.is_some());
    assert_eq!(window_files(directory.path()).len(), 1);

    let mut journeys = 0;
    // Today and tomorrow, from both clocks' trips, early and late.
    for departure in [
        START - 15 * 60,
        START + 20 * 60,
        START + DAY - 15 * 60,
        START + 15 * HOUR,
    ] {
        for to in [
            eastern_end(),
            LatLon {
                lat: 47.62,
                lon: -122.3302,
            },
        ] {
            let request = TransitRequest::new(origin(), to, departure, START);
            let mapped = run(&served, &request).expect("plans");
            let expected = run(&heap, &request).expect("plans");
            journeys += mapped.journeys.len();
            assert_eq!(comparable(&mapped), comparable(&expected));
        }
    }
    assert!(journeys > 4, "the comparison saw journeys: {journeys}");
    let request = TransitRequest::new(origin(), eastern_end(), START - 15 * 60, START);
    let across = run(&served, &request).expect("plans");
    assert!(
        across.journeys.iter().any(|journey| journey.trips == 2),
        "a journey boards both feeds, on their own clocks"
    );
}

#[test]
fn an_unusable_cache_directory_is_refused_readably() {
    let directory = tempfile::tempdir().expect("directory");
    let set = set();
    let missing = directory.path().join("missing");
    let error = WindowCache::open(&missing, 1, &set).expect_err("refused");
    let message = error.to_string();
    assert!(
        message.contains("transit cache directory") && message.contains("missing"),
        "{message}"
    );
    let file = directory.path().join("file");
    std::fs::write(&file, b"not a directory").expect("written");
    assert!(WindowCache::open(&file, 1, &set).is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let locked = directory.path().join("locked");
        std::fs::create_dir(&locked).expect("created");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        // Root can write anywhere, so only check where permissions bind.
        if std::fs::write(locked.join("probe"), b"").is_err() {
            let error = WindowCache::open(&locked, 1, &set).expect_err("refused");
            assert!(
                matches!(error, StateError::CacheDirectory { .. }),
                "{error}"
            );
        }
    }
}

#[test]
fn files_of_other_builds_and_feed_sets_are_removed_at_start() {
    let directory = tempfile::tempdir().expect("directory");
    let other_build = "window-00000000000000ff-0011223344556677-20260615-0011223344556677.bin";
    let leftover = ".window-0000000000001234-aa-20260615-bb.bin.x1y2.tmp";
    for name in [other_build, leftover, "notes.txt"] {
        std::fs::write(directory.path().join(name), b"old").expect("written");
    }
    let clock = ManualClock::at(START);
    let state = served_state(directory.path(), &clock);
    let names: Vec<String> = std::fs::read_dir(directory.path())
        .expect("listable")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    assert!(!names.iter().any(|name| name == other_build), "{names:?}");
    assert!(!names.iter().any(|name| name == leftover), "{names:?}");
    assert!(names.iter().any(|name| name == "notes.txt"), "{names:?}");
    assert_eq!(window_files(directory.path()).len(), 1);

    // Another feed set's files go too, once it opens the directory.
    drop(state);
    let mut pacific_only = TransitState::from_set(
        TimetableSet::new(vec![loaded(
            PACIFIC_FEED,
            source(
                "America/Los_Angeles",
                47.60,
                &[("P1", "08:00:00", "08:20:00")],
            ),
        )])
        .expect("set"),
        StateConfig::default(),
    )
    .expect("state");
    let before = window_files(directory.path());
    let cache = WindowCache::open(directory.path(), 0x1234, pacific_only.timetables())
        .expect("cache opens");
    assert!(window_files(directory.path()).is_empty(), "{before:?}");
    pacific_only
        .serve_windows(cache, clock)
        .expect("window built");
    assert_eq!(window_files(directory.path()).len(), 1);
}

#[cfg(unix)]
fn inode(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).expect("there").ino()
}

#[cfg(unix)]
#[test]
fn a_matching_file_is_reused_without_rebuilding() {
    let directory = tempfile::tempdir().expect("directory");
    let clock = ManualClock::at(START);
    let first = served_state(directory.path(), &clock);
    let names = window_files(directory.path());
    let path = directory.path().join(&names[0]);
    let built = inode(&path);
    let expected = run(
        &first,
        &TransitRequest::new(origin(), eastern_end(), START - 15 * 60, START),
    )
    .expect("plans");
    drop(first);
    // The window in service when its state went away keeps its file, for the next start.
    assert_eq!(window_files(directory.path()), names);

    let second = served_state(directory.path(), &clock);
    assert_eq!(window_files(directory.path()), names);
    assert_eq!(inode(&path), built, "mapped, not written again");
    let again = run(
        &second,
        &TransitRequest::new(origin(), eastern_end(), START - 15 * 60, START),
    )
    .expect("plans");
    assert_eq!(comparable(&again), comparable(&expected));

    // A damaged file of that name is replaced, not trusted.
    drop(second);
    let length = std::fs::metadata(&path).expect("there").len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_len(length - 8))
        .expect("cut short");
    let third = served_state(directory.path(), &clock);
    assert_ne!(inode(&path), built, "rebuilt");
    assert!(
        run(
            &third,
            &TransitRequest::new(origin(), eastern_end(), START - 15 * 60, START),
        )
        .is_ok()
    );
}

/// What each path that pins a date answers for a departure at `at`, as its error's JSON kind,
/// or `"ok"`.
#[expect(clippy::too_many_lines, reason = "one call for each path")]
fn kinds_at(state: &TransitState, at: i64, date: &str) -> Vec<(&'static str, String)> {
    fn kind<R, T: core::error::Error, A: core::error::Error>(
        result: Result<R, PlanError<T, A>>,
    ) -> String {
        match result {
            Ok(_) => "ok".to_owned(),
            Err(PlanError::State(error)) => {
                let body: Value = serde_json::from_slice(&state_error(&error).body).expect("json");
                body["kind"].as_str().unwrap_or_default().to_owned()
            }
            Err(other) => format!("other: {other}"),
        }
    }
    let snapshot = state.pin(START).ok();
    let mut router = Router::new(StraightLineTransfers::new(
        snapshot.iter().flat_map(|s| s.stop_locations()),
        500.0,
        1.33,
    ));
    let plan_request = TransitRequest::new(origin(), eastern_end(), at, START);
    let range = DepartureRange::default();
    let ride_origin = RideOrigin {
        feed: PACIFIC_FEED.to_owned(),
        trip_id: "P1".to_owned(),
        start_date: date.to_owned(),
        next_stop_id: "S2".to_owned(),
        next_stop_arrival: None,
    };
    vec![
        (
            "plan",
            kind(plan(
                state,
                &mut router,
                &mut StraightLineAccess::default(),
                &plan_request,
                &|| false,
            )),
        ),
        (
            "plan_from_ride",
            kind(plan_from_ride(
                state,
                &mut router,
                &mut StraightLineAccess::default(),
                &RidePlanRequest {
                    ride: ride_origin,
                    destination: eastern_end(),
                    options: TransitOptions::default(),
                    mode: TravelMode::Walking,
                    now: START,
                },
                &|| false,
            )),
        ),
        (
            "nearby",
            kind(nearby::<core::convert::Infallible, _>(
                state,
                &mut StraightLineAccess::default(),
                &NearbyRequest::new(origin(), at, START),
                &|| false,
            )),
        ),
        (
            "route",
            kind(route_detail::<
                core::convert::Infallible,
                core::convert::Infallible,
            >(
                state,
                &RouteDetailRequest {
                    feed: PACIFIC_FEED.to_owned(),
                    route_id: "R1".to_owned(),
                    headsigns: Vec::new(),
                    stop_id: "S1".to_owned(),
                    time: at,
                    now: START,
                    mode: TravelMode::Walking,
                    include_inaccessible: false,
                    walk_seconds: 0,
                    horizon_seconds: 3600,
                    max_departures: 3,
                    trip: None,
                },
                &|| false,
            )),
        ),
        (
            "ride",
            kind(
                ride::<core::convert::Infallible, core::convert::Infallible>(
                    state,
                    &RideRequest {
                        feed: PACIFIC_FEED.to_owned(),
                        board_stop_id: "S1".to_owned(),
                        alight_stop_id: Some("S2".to_owned()),
                        trip_id: "P1".to_owned(),
                        start_date: date.to_owned(),
                        departure: None,
                        mode: TravelMode::Walking,
                        now: START,
                    },
                    &|| false,
                ),
            ),
        ),
        (
            "departures",
            kind(departures::<
                core::convert::Infallible,
                core::convert::Infallible,
            >(
                state,
                &DeparturesRequest {
                    feed: PACIFIC_FEED.to_owned(),
                    board_stop_id: "S1".to_owned(),
                    alight_stop_id: "S2".to_owned(),
                    around: at,
                    range,
                    ready: None,
                    mode: TravelMode::Walking,
                    now: START,
                },
                &|| false,
            )),
        ),
        (
            "stop_departures",
            kind(stop_departures::<
                core::convert::Infallible,
                core::convert::Infallible,
            >(
                state,
                &StopDeparturesRequest {
                    feed: PACIFIC_FEED.to_owned(),
                    stop_id: "S1".to_owned(),
                    from: at,
                    to: at + 3600,
                    alight_stop_id: None,
                    mode: TravelMode::Walking,
                    now: START,
                },
                &|| false,
            )),
        ),
    ]
}

#[test]
fn every_path_refuses_a_departure_outside_the_window() {
    let directory = tempfile::tempdir().expect("directory");
    let clock = ManualClock::at(START);
    let state = served_state(directory.path(), &clock);
    let window = state.served_window().expect("served");
    // Three days on: the 18th in both feeds.
    for (path, kind) in kinds_at(&state, START + 3 * DAY, "20260618") {
        assert_eq!(kind, "out_of_window", "{path}");
    }
    // The day before yesterday.
    for (path, kind) in kinds_at(&state, START - 2 * DAY, "20260613") {
        assert_eq!(kind, "out_of_window", "{path}");
    }
    // Yesterday, today, and tomorrow are served, from the window already built.
    for (at, date) in [
        (START - DAY, "20260614"),
        (START, "20260615"),
        (START + DAY, "20260616"),
    ] {
        for (path, kind) in kinds_at(&state, at, date) {
            assert_eq!(kind, "ok", "{path} on {date}");
        }
    }
    assert!(Arc::ptr_eq(
        &state.served_window().expect("served"),
        &window
    ));
    assert_eq!(window_files(directory.path()).len(), 1, "no window built");

    let error = state
        .pin_for_departure(START, START + 3 * DAY, START + 3 * DAY)
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "plan on service date 2026-06-18: transit plans from yesterday up to tomorrow"
    );
    let answer = state_error(&error);
    assert_eq!(answer.status, 400);

    // Without a cache directory, a phone still plans for any date its feeds have.
    let heap = heap_state();
    for (path, kind) in kinds_at(&heap, START + 3 * DAY, "20260618") {
        assert_eq!(kind, "ok", "{path}");
    }
}

#[test]
fn a_departure_is_judged_on_its_own_feeds_clock() {
    let directory = tempfile::tempdir().expect("directory");
    let clock = ManualClock::at(START);
    let state = served_state(directory.path(), &clock);
    // 22:30 Pacific on the 16th is 01:30 Eastern on the 17th: the Pacific feed's tomorrow,
    // past the Eastern feed's.
    let late = START + DAY + 14 * HOUR + 20 * 60;
    let lookup = |feed: &str| {
        departures::<core::convert::Infallible, core::convert::Infallible>(
            &state,
            &DeparturesRequest {
                feed: feed.to_owned(),
                board_stop_id: "S1".to_owned(),
                alight_stop_id: "S2".to_owned(),
                around: late,
                range: DepartureRange::default(),
                ready: None,
                mode: TravelMode::Walking,
                now: START,
            },
            &|| false,
        )
    };
    assert!(lookup(PACIFIC_FEED).is_ok());
    assert!(matches!(
        lookup(EASTERN_FEED),
        Err(PlanError::State(StateError::OutOfWindow(_)))
    ));
}

#[test]
fn the_next_window_is_built_ahead_and_swapped_in_at_the_turn() {
    let directory = tempfile::tempdir().expect("directory");
    let clock = ManualClock::at(START);
    let state = served_state(directory.path(), &clock);
    let first = state.served_window().expect("served");
    let first_path: PathBuf = first.file.as_ref().expect("a file").path().to_owned();
    // Nothing to do until the lead before Eastern midnight.
    assert_eq!(
        state.maintain_windows(),
        Some(EASTERN_MIDNIGHT - NEXT_WINDOW_LEAD_SECONDS)
    );
    assert!(Arc::ptr_eq(&state.served_window().expect("served"), &first));

    // The next window is built ahead, and waits for the turn.
    clock.set(EASTERN_MIDNIGHT - NEXT_WINDOW_LEAD_SECONDS);
    let held = state.pin(clock.now()).expect("pins");
    assert_eq!(state.maintain_windows(), Some(EASTERN_MIDNIGHT));
    assert!(Arc::ptr_eq(&state.served_window().expect("served"), &first));
    assert_eq!(window_files(directory.path()).len(), 2);
    assert!(Arc::ptr_eq(
        &state.pin(clock.now()).expect("pins").window,
        &first
    ));

    // At the turn, it takes over, and covers the Eastern feed's new tomorrow.
    clock.set(EASTERN_MIDNIGHT);
    let next_wake = state.maintain_windows().expect("a next turn");
    assert!(next_wake > EASTERN_MIDNIGHT);
    let second = state.served_window().expect("served");
    assert!(!Arc::ptr_eq(&second, &first));
    assert!(second.covers(&[crate::testing::date("20260617")]));
    assert!(state.is_ready());
    assert!(Arc::ptr_eq(
        &state.pin(clock.now()).expect("pins").window,
        &second
    ));

    // The old window's file stays while a query still holds a snapshot of it.
    drop(first);
    assert!(first_path.exists());
    assert!(!Arc::ptr_eq(
        &held.window,
        &state.served_window().expect("served")
    ));
    drop(held);
    assert!(!first_path.exists(), "deleted once nothing holds it");
    assert_eq!(window_files(directory.path()).len(), 1);
}

#[test]
fn a_failed_build_is_retried_and_readiness_fails_once_the_window_is_out_of_date() {
    let directory = tempfile::tempdir().expect("directory");
    let cache = directory.path().join("cache");
    std::fs::create_dir(&cache).expect("created");
    let clock = ManualClock::at(START);
    let state = served_state(&cache, &clock);
    let first = state.served_window().expect("served");

    // The disk goes away: building fails, is logged, and is tried again later.
    std::fs::remove_dir_all(&cache).expect("removed");
    let lead = EASTERN_MIDNIGHT - NEXT_WINDOW_LEAD_SECONDS;
    clock.set(lead);
    assert_eq!(state.maintain_windows(), Some(lead + RETRY_FIRST_SECONDS));
    assert!(state.is_ready(), "the current window still covers now");
    assert!(state.pin(clock.now()).is_ok());
    // Not before the wait is up; then again, waiting twice as long.
    clock.set(lead + RETRY_FIRST_SECONDS - 1);
    assert_eq!(state.maintain_windows(), Some(lead + RETRY_FIRST_SECONDS));
    clock.set(lead + RETRY_FIRST_SECONDS);
    assert_eq!(
        state.maintain_windows(),
        Some(lead + 3 * RETRY_FIRST_SECONDS)
    );

    // Past the window's end, the planner says it isn't ready rather than answering wrongly.
    clock.set(EASTERN_MIDNIGHT);
    let retry = state.maintain_windows().expect("a retry");
    assert!(!state.is_ready());
    assert!(matches!(state.pin(clock.now()), Err(StateError::NotReady)));
    let answer = state_error(&StateError::NotReady);
    assert_eq!(answer.status, 503);
    assert!(Arc::ptr_eq(&state.served_window().expect("served"), &first));

    // The disk comes back: the next attempt builds the window and swaps it in at once.
    std::fs::create_dir(&cache).expect("created");
    clock.set(retry);
    assert!(state.maintain_windows().is_some());
    assert!(state.is_ready());
    let second = state.served_window().expect("served");
    assert!(!Arc::ptr_eq(&second, &first));
    assert!(state.pin(clock.now()).is_ok());
}

#[test]
fn the_window_thread_swaps_in_the_next_window_on_its_own() {
    let directory = tempfile::tempdir().expect("directory");
    let clock = ManualClock::at(START);
    let state = Arc::new(served_state(directory.path(), &clock));
    let first = state.served_window().expect("served");
    state.spawn_window_thread().expect("started");
    clock.set(EASTERN_MIDNIGHT);
    let deadline = std::time::Instant::now() + core::time::Duration::from_secs(30);
    while Arc::ptr_eq(&state.served_window().expect("served"), &first) {
        assert!(std::time::Instant::now() < deadline, "the thread swapped");
        std::thread::sleep(core::time::Duration::from_millis(10));
    }
    assert!(state.is_ready());
}
