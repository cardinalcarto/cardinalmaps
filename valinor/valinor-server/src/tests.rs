use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};
use tower::ServiceExt;
use valinor_sif::SpeedProfile;

mod congestion;
mod route_timings;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures")
}

fn state(workers: usize, timeout: Duration) -> Arc<app::AppState> {
    let router = Router::open(
        RouterConfig {
            workspaces: NonZeroUsize::new(workers).unwrap(),
            ..RouterConfig::default()
        },
        &[fixtures().join("andorra-tiles.tar")],
    )
    .unwrap();
    Arc::new(app::AppState::new(router, workers, timeout))
}

async fn send(
    state: &Arc<app::AppState>,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app::app(state.clone(), 1 << 20)
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, body.to_vec())
}

fn request(method: &str, uri: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body.to_owned()))
        .unwrap()
}

const ROUTE: &str = r#"{"costing": "auto", "locations": [{"lat": 42.5078, "lon": 1.5211}, {"lat": 42.5355, "lon": 1.583}]}"#;

#[tokio::test]
async fn serves_valhalla_paths_as_mainline_does() {
    let state = state(2, Duration::from_secs(30));

    let (status, headers, body) = send(&state, request("GET", "/status", "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    assert_eq!(headers["access-control-allow-origin"], "*");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["version"], "3.9.1");

    let (status, _, body) = send(&state, request("POST", "/route", ROUTE)).await;
    assert_eq!(status, StatusCode::OK);
    let posted: Value = serde_json::from_slice(&body).unwrap();
    assert!(posted["trip"]["legs"][0]["maneuvers"].is_array());

    // The same request as GET ?json= (curl-style percent-encoding).
    let query: String = ROUTE
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let (status, _, body) = send(&state, request("GET", &format!("/route?json={query}"), "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), posted);

    // GPX is an attachment.
    let gpx = ROUTE.replacen('{', r#"{"format": "gpx", "#, 1);
    let (status, headers, _) = send(&state, request("POST", "/route", &gpx)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/gpx+xml;charset=utf-8");
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=route.gpx"
    );
}

#[tokio::test]
async fn answers_bad_methods_and_paths_as_mainline_does() {
    let state = state(1, Duration::from_secs(30));
    for method in ["PUT", "DELETE", "OPTIONS", "TRACE"] {
        let (status, headers, body) = send(&state, request(method, "/route", ROUTE)).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert_eq!(headers["access-control-allow-origin"], "*");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error_code"], 101, "{method}");
    }
    let (status, headers, body) = send(&state, request("PATCH", "/route", ROUTE)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert_eq!(body, b"The HTTP request method is not supported");
    assert!(!headers.contains_key("content-type"));

    for path in ["/", "/spaceship", "/route/extra"] {
        let (status, _, body) = send(&state, request("GET", path, "")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error_code"], 106, "{path}");
    }
}

#[tokio::test]
async fn limits_bodies() {
    let state = state(1, Duration::from_secs(30));
    let large = format!("{ROUTE}{}", " ".repeat(2 << 20));
    let (status, headers, _) = send(&state, request("POST", "/route", &large)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(headers["access-control-allow-origin"], "*");
}

#[tokio::test]
async fn times_out_waiting_for_a_worker_but_not_for_status() {
    let state = state(1, Duration::from_millis(50));
    // Every worker is busy.
    let _busy = state.workers().clone().acquire_owned().await.unwrap();
    let (status, headers, _) = send(&state, request("POST", "/route", ROUTE)).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(headers["access-control-allow-origin"], "*");
    // The health check doesn't wait for one.
    let (status, _, _) = send(&state, request("GET", "/status", "")).await;
    assert_eq!(status, StatusCode::OK);
}

fn cli(args: &[&str]) -> Cli {
    Cli::try_parse_from(core::iter::once("valinor-server").chain(args.iter().copied())).unwrap()
}

#[test]
fn takes_tiles_from_the_command_line_or_the_config() {
    let config =
        RouterConfig::from_valhalla_json(r#"{"mjolnir": {"tile_extract": "tiles.tar"}}"#).unwrap();
    // As the deployment passes them.
    let given = cli(&[
        "--config=/releases/1/routing/valhalla.json",
        "--tiles=/releases/1/routing/tiles.tar",
        "--listen=0.0.0.0:8002",
    ]);
    assert_eq!(
        tile_sets(&given, &config).unwrap(),
        vec![PathBuf::from("/releases/1/routing/tiles.tar")]
    );
    assert_eq!(given.listen, "0.0.0.0:8002".parse().unwrap());
    let several = cli(&[
        "--config", "c.json", "--tiles", "a.tar", "b", "--tiles", "c.tar",
    ]);
    assert_eq!(several.tiles.len(), 3);

    // Without --tiles, the config's extract next to the config.
    let fallback = cli(&["--config", "/releases/1/routing/valhalla.json"]);
    assert_eq!(
        tile_sets(&fallback, &config).unwrap(),
        vec![PathBuf::from("/releases/1/routing/tiles.tar")]
    );
    assert_eq!(fallback.listen, "0.0.0.0:8002".parse().unwrap());
    let bare = cli(&["--config", "valhalla.json"]);
    assert_eq!(
        tile_sets(&bare, &config).unwrap(),
        vec![PathBuf::from("tiles.tar")]
    );
    assert!(tile_sets(&fallback, &RouterConfig::default()).is_err());
    assert!(Cli::try_parse_from(["valinor-server"]).is_err());
}

#[test]
fn opens_the_configured_tiles() {
    let dir = fixtures();
    let config =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures/x.json");
    let given = cli(&[
        "--config",
        config.to_str().unwrap(),
        "--tiles",
        dir.join("andorra-tiles.tar").to_str().unwrap(),
    ]);
    // The config file doesn't exist.
    assert!(open(&given).is_err());
}

/// A small synthetic feed over the Andorra fixture, with service every day for years,
/// so that the server's real clock always falls inside its coverage.
const TRANSIT_FEED: [(&str, &str); 6] = [
    (
        "agency.txt",
        "agency_name,agency_timezone,agency_url\nAndorra Bus,Europe/Andorra,https://b.test\n",
    ),
    (
        "routes.txt",
        "route_id,route_short_name,route_type\nL1,1,3\n",
    ),
    (
        "stops.txt",
        "stop_id,stop_name,stop_lat,stop_lon\nA,Plaça,42.5078,1.5211\nB,Meritxell,42.5095,1.5345\n",
    ),
    (
        "calendar.txt",
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
         DAILY,1,1,1,1,1,1,1,20260101,20361231\n",
    ),
    ("trips.txt", "route_id,service_id,trip_id\nL1,DAILY,T1\n"),
    (
        "stop_times.txt",
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nT1,09:00:00,09:00:00,A,1\nT1,09:08:00,09:08:00,B,2\n",
    ),
];

/// [`TRANSIT_FEED`], compiled with its walks built in memory, as a phone's is.
fn transit_state(token: Option<&str>) -> Arc<app::AppState> {
    let source = TRANSIT_FEED.iter().fold(
        valinor_gtfs::InMemorySource::new(),
        |source, (name, text)| source.with(name, text),
    );
    let compiled = valinor_gtfs::compile(vec![valinor_gtfs::FeedInput {
        id: valinor_gtfs::FeedId::try_new("bus".to_owned()).unwrap(),
        source: Box::new(source),
    }])
    .unwrap();
    let timetable = valinor_gtfs::LoadedTimetable::from_bytes(compiled.bytes).unwrap();
    let planner = valinor_transit_plan::StreetPlanner::open_with_built_transfers(
        valinor_gtfs::TimetableSet::single(timetable).unwrap(),
        &[fixtures().join("andorra-tiles.tar")],
        valinor_transit_plan::StreetConfig::default(),
    )
    .unwrap();
    transit_state_with(planner, token)
}

/// [`TRANSIT_FEED`] built into `build` by `valinor-transit-build`'s stages, and served with its
/// service window in files in `cache`, as a server's is.
fn transit_state_in(build: &Path, cache: &Path) -> Arc<app::AppState> {
    transit_state_served(
        build,
        cache,
        None,
        valinor_transit_plan::StateConfig::default(),
    )
}

/// [`transit_state_in`], with an ingest token and `state` for its timetable state.
fn transit_state_served(
    build: &Path,
    cache: &Path,
    token: Option<&str>,
    state: valinor_transit_plan::StateConfig,
) -> Arc<app::AppState> {
    use std::io::Write as _;
    use std::num::NonZeroUsize;
    use valinor_transit_build::{compile, feeds, transfers};

    let input = tempfile::tempdir().unwrap();
    std::fs::create_dir(input.path().join("feeds")).unwrap();
    let archive = input.path().join("feeds/bus.gtfs.zip");
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        for (name, text) in TRANSIT_FEED {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }
    let (sha256, bytes) = feeds::sha256_of_file(&archive).unwrap();
    let document = serde_json::json!({
        "transitous_commit": "test",
        "fetched_at": "2026-01-01T00:00:00Z",
        "feeds": [{
            "id": "bus",
            "region": "ad",
            "name": "bus",
            "file": "feeds/bus.gtfs.zip",
            "sha256": sha256,
            "bytes": bytes,
            "license": {"spdx": "CC0-1.0"},
            "source": {"name": "bus", "kind": "test"},
        }],
    });
    std::fs::write(
        input.path().join(feeds::FEEDS_FILE),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    let one = NonZeroUsize::new(1).unwrap();
    compile::run(&compile::CompileOptions {
        input: input.path().to_path_buf(),
        output: build.to_path_buf(),
        threads: one,
        retry_failed: false,
        seated_wait_seconds: valinor_gtfs::DEFAULT_SEATED_WAIT_SECONDS,
    })
    .unwrap();
    transfers::run(&transfers::TransferOptions {
        compiled: build.to_path_buf(),
        street_tiles: fixtures().join("andorra-tiles.tar"),
        output: build.to_path_buf(),
        threads: one,
        max_seconds_walking: 900,
        max_seconds_cycling: 900,
        max_seconds_wheelchair: 900,
        zstd_level: 3,
        modes: valinor_walk::transfer_tile::TransferMode::ALL.to_vec(),
        snap: valinor_walk::SnapConfig::default(),
        prune_dominated: false,
    })
    .unwrap();
    let planner = valinor_transit_plan::StreetPlanner::from_build(
        valinor_transit_plan::TransitBuild::load(build, None).unwrap(),
        &[fixtures().join("andorra-tiles.tar")],
        valinor_transit_plan::StreetConfig {
            window_cache: Some(cache.to_path_buf()),
            state,
            ..valinor_transit_plan::StreetConfig::default()
        },
    )
    .unwrap();
    transit_state_with(planner, token)
}

/// The largest feed the test servers take: more than the 1 MiB other bodies are held to.
const TEST_MAX_FEED_BYTES: usize = 3 << 20;

/// A server with Andorra's streets and `planner`'s transit.
fn transit_state_with(
    planner: valinor_transit_plan::StreetPlanner,
    token: Option<&str>,
) -> Arc<app::AppState> {
    let router = Router::open(
        RouterConfig::default(),
        &[fixtures().join("andorra-tiles.tar")],
    )
    .unwrap();
    Arc::new(
        app::AppState::new(router, 2, Duration::from_secs(30)).with_transit(Some(
            transit::Transit::new(
                planner,
                transit::Ingest {
                    token: token.map(str::to_owned),
                    max_feed_bytes: TEST_MAX_FEED_BYTES,
                    concurrency: std::num::NonZeroUsize::MIN,
                },
            ),
        )),
    )
}

const PLAN: &str =
    r#"{"origin":{"lat":42.5078,"lon":1.5205},"destination":{"lat":42.5100,"lon":1.5350}}"#;

#[tokio::test]
async fn plans_transit_on_its_own_path() {
    let state = transit_state(Some("secret"));
    let (status, headers, body) = send(&state, request("POST", "/transit/plan", PLAN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body["journeys"].is_array());
    assert_eq!(body["realtime"]["level"], "schedule");

    // Malformed plans are 400s in transit's own error format.
    let (status, _, body) = send(&state, request("POST", "/transit/plan", "{nope")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "invalid_request");

    // Valhalla's paths still answer alongside it.
    let (status, ..) = send(&state, request("GET", "/status", "")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn transit_serves_its_window_from_its_cache_and_refuses_departures_outside_it() {
    let build = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let state = transit_state_in(build.path(), cache.path());
    // The window was built when the planner opened, into the cache directory. Within two hours
    // of the feed's midnight the next window is built at once too, so there can be two.
    let windows = std::fs::read_dir(cache.path())
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            let name = name.to_string_lossy();
            name.starts_with("window-") && name.ends_with(".bin")
        })
        .count();
    assert!((1..=2).contains(&windows), "{windows} window files");

    let (status, _, body) = send(&state, request("GET", "/transit/ready", "")).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["ready"], true);

    let (status, _, _) = send(&state, request("POST", "/transit/plan", PLAN)).await;
    assert_eq!(status, StatusCode::OK);
    let next_week = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 7 * 86_400;
    let late = format!(
        r#"{{"origin":{{"lat":42.5078,"lon":1.5205}},"destination":{{"lat":42.5100,"lon":1.5350}},"departure":{next_week}}}"#
    );
    let (status, _, body) = send(&state, request("POST", "/transit/plan", &late)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "out_of_window");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("transit plans from yesterday up to tomorrow")
    );
}

#[test]
fn transit_needs_a_cache_directory() {
    let cli = Cli::try_parse_from([
        "valinor-server",
        "--config",
        "valhalla.json",
        "--transit-build",
        "/nonexistent/build",
    ])
    .unwrap();
    let error = open_transit(&cli, &[]).err().expect("refused").to_string();
    assert!(error.contains("--transit-cache"), "{error}");
}

/// 2030-06-03 08:55 in Andorra, five minutes before the fixture's daily trip leaves `A`.
const BEFORE_THE_TRIP: i64 = 1_906_700_100;

#[tokio::test]
async fn finds_nearby_departures_and_a_routes_detail_on_their_own_paths() {
    let state = transit_state(None);
    let nearby = format!(
        r#"{{"location":{{"lat":42.5078,"lon":1.5205}},"time":{BEFORE_THE_TRIP},"max_walk_seconds":600}}"#
    );
    let (status, headers, body) = send(&state, request("POST", "/transit/nearby", &nearby)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    let body: Value = serde_json::from_slice(&body).unwrap();
    let page = &body["routes"][0]["pages"][0];
    assert_eq!(body["routes"][0]["route"]["route_id"], "L1");
    assert_eq!(page["stop"]["stop_id"], "A");
    assert_eq!(page["departures"][0]["trip_id"], "T1");
    assert_eq!(body["realtime"]["level"], "schedule");

    // The detail takes the identifiers the row's page gave.
    let route = format!(
        r#"{{"feed":"bus","route_id":"L1","headsigns":{},"stop_id":"A","time":{BEFORE_THE_TRIP},"walk_seconds":{}}}"#,
        page.get("headsigns").unwrap_or(&Value::Array(Vec::new())),
        page["walk_seconds"]
    );
    let (status, _, body) = send(&state, request("POST", "/transit/route", &route)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["departures"][0]["trip_id"], "T1");
    assert_eq!(body["ride"]["stops"][1]["stop_id"], "B");

    // What isn't there is a 404 in transit's own error format, and a bad body a 400.
    let unknown = format!(
        r#"{{"feed":"bus","route_id":"L9","headsigns":[],"stop_id":"A","time":{BEFORE_THE_TRIP}}}"#
    );
    let (status, _, body) = send(&state, request("POST", "/transit/route", &unknown)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "unknown_route");
    // A route is asked for by a page's headsigns, not by a direction.
    let old = format!(
        r#"{{"feed":"bus","route_id":"L1","direction_id":0,"stop_id":"A","time":{BEFORE_THE_TRIP}}}"#
    );
    let (status, _, body) = send(&state, request("POST", "/transit/route", &old)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "invalid_request");
    let (status, _, body) = send(&state, request("POST", "/transit/nearby", "{}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "invalid_request");
}

#[tokio::test]
async fn looks_up_one_of_a_rides_departures_on_its_own_path() {
    let state = transit_state(Some("secret"));
    let plan = format!(
        r#"{{"origin":{{"lat":42.5078,"lon":1.5205}},"destination":{{"lat":42.5100,"lon":1.5350}},"departure":{BEFORE_THE_TRIP}}}"#
    );
    let (status, _, body) = send(&state, request("POST", "/transit/plan", &plan)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let leg = body["journeys"][0]["legs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|leg| leg["type"] == "transit")
        .expect("a ride")
        .clone();
    let departure = &leg["departures"][0];
    assert_eq!(departure["trip_id"], "T1");

    // The lookup takes the identifiers the leg and its departure gave.
    let ride = format!(
        r#"{{"feed":"bus","board_stop_id":"A","alight_stop_id":"B","trip_id":"T1","start_date":{},"departure":{}}}"#,
        leg["trip"]["start_date"], departure["departure"]
    );
    let (status, headers, body) = send(&state, request("POST", "/transit/ride", &ride)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["realtime"]["level"], "schedule");
    // The plan's own leg, less what only the plan knows.
    let mut expected = leg;
    let fields = expected.as_object_mut().unwrap();
    for planned in ["type", "departures", "departure_alerts", "transfer_seconds"] {
        fields.remove(planned);
    }
    fields.insert("wait_seconds".to_owned(), Value::from(0));
    assert_eq!(body["ride"], expected);

    // What isn't there is a 404, and a bad date a 400.
    let unknown = ride.replace(r#""trip_id":"T1""#, r#""trip_id":"T9""#);
    let (status, _, body) = send(&state, request("POST", "/transit/ride", &unknown)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "unknown_trip");
    let undated = r#"{"feed":"bus","board_stop_id":"A","alight_stop_id":"B","trip_id":"T1","start_date":"2030-06-03"}"#;
    let (status, _, body) = send(&state, request("POST", "/transit/ride", undated)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "invalid_request");

    // Once real-time data cancels it, it's refused rather than described as running.
    let start_date = body_date(&ride);
    let cancel = valinor_gtfs_rt::proto::FeedMessage {
        header: valinor_gtfs_rt::proto::FeedHeader {
            gtfs_realtime_version: "2.0".to_owned(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|elapsed| elapsed.as_secs()),
            ..Default::default()
        },
        entity: vec![valinor_gtfs_rt::proto::FeedEntity {
            id: "cancel".to_owned(),
            trip_update: Some(valinor_gtfs_rt::proto::TripUpdate {
                trip: valinor_gtfs_rt::proto::TripDescriptor {
                    trip_id: Some("T1".to_owned()),
                    start_date: Some(start_date),
                    schedule_relationship: Some(
                        valinor_gtfs_rt::proto::trip_descriptor::ScheduleRelationship::Canceled
                            as i32,
                    ),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        }],
    };
    let bytes = prost::Message::encode_to_vec(&cancel);
    let ingest = Request::builder()
        .method("PUT")
        .uri("/transit/feeds/bus/trip_updates")
        .header("authorization", "Bearer secret")
        .body(Body::from(bytes))
        .unwrap();
    let (status, _, body) = send(&state, ingest).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["outcome"], "accepted");
    let (status, _, body) = send(&state, request("POST", "/transit/ride", &ride)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "departure_canceled");
}

/// As a server runs, with served windows: an ingest is only stored, queries serve the overlay
/// behind it,
/// and the refresh thread applies it.
#[tokio::test]
async fn the_refresh_thread_applies_an_ingest() {
    let build = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let state = transit_state_served(
        build.path(),
        cache.path(),
        Some("secret"),
        valinor_transit_plan::StateConfig {
            max_feed_lag: Some(3600),
            ..valinor_transit_plan::StateConfig::default()
        },
    );
    // Tomorrow's trip, which is in the served window. It leaves at 09:00 in Andorra, so plan
    // from half an hour before that in winter (07:30 UTC) or in summer (06:30 UTC).
    let today = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400;
    let mut leg = None;
    for hour in [6, 7] {
        let departure = (today + 1) * 86_400 + hour * 3600 + 1800;
        let plan = format!(
            r#"{{"origin":{{"lat":42.5078,"lon":1.5205}},"destination":{{"lat":42.5100,"lon":1.5350}},"departure":{departure}}}"#
        );
        let (status, _, body) = send(&state, request("POST", "/transit/plan", &plan)).await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&body).unwrap();
        leg = body["journeys"][0]["legs"]
            .as_array()
            .and_then(|legs| legs.iter().find(|leg| leg["type"] == "transit").cloned());
        if leg.is_some() {
            break;
        }
    }
    let leg = leg.expect("a ride");
    let ride = format!(
        r#"{{"feed":"bus","board_stop_id":"A","alight_stop_id":"B","trip_id":"T1","start_date":{},"departure":{}}}"#,
        leg["trip"]["start_date"], leg["departures"][0]["departure"]
    );
    let cancel = valinor_gtfs_rt::proto::FeedMessage {
        header: valinor_gtfs_rt::proto::FeedHeader {
            gtfs_realtime_version: "2.0".to_owned(),
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|elapsed| elapsed.as_secs()),
            ..Default::default()
        },
        entity: vec![valinor_gtfs_rt::proto::FeedEntity {
            id: "cancel".to_owned(),
            trip_update: Some(valinor_gtfs_rt::proto::TripUpdate {
                trip: valinor_gtfs_rt::proto::TripDescriptor {
                    trip_id: Some("T1".to_owned()),
                    start_date: Some(body_date(&ride)),
                    schedule_relationship: Some(
                        valinor_gtfs_rt::proto::trip_descriptor::ScheduleRelationship::Canceled
                            as i32,
                    ),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        }],
    };
    let ingest = Request::builder()
        .method("PUT")
        .uri("/transit/feeds/bus/trip_updates")
        .header("authorization", "Bearer secret")
        .body(Body::from(prost::Message::encode_to_vec(&cancel)))
        .unwrap();
    let (status, _, body) = send(&state, ingest).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["outcome"], "accepted");

    // Stored, not yet applied: a query serves the overlay it has.
    let (status, ..) = send(&state, request("POST", "/transit/ride", &ride)).await;
    assert_eq!(status, StatusCode::OK);

    state
        .transit()
        .unwrap()
        .spawn_refresh_thread(Duration::from_millis(100))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (status, _, body) = send(&state, request("POST", "/transit/ride", &ride)).await;
        if status == StatusCode::CONFLICT {
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["kind"], "departure_canceled");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the refresh thread never applied the cancellation"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn lists_the_departures_between_two_stops_on_their_own_path() {
    let state = transit_state(Some("secret"));
    let plan = format!(
        r#"{{"origin":{{"lat":42.5078,"lon":1.5205}},"destination":{{"lat":42.5100,"lon":1.5350}},"departure":{BEFORE_THE_TRIP}}}"#
    );
    let (status, _, body) = send(&state, request("POST", "/transit/plan", &plan)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let leg = body["journeys"][0]["legs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|leg| leg["type"] == "transit")
        .expect("a ride")
        .clone();
    let own = &leg["departures"][0];
    assert_eq!(own["trip_id"], "T1");
    assert_eq!(own["suggested"], true);

    // The lookup takes the leg's feed and stops, and a time to list around.
    let lookup = |extra: &str| {
        format!(
            r#"{{"feed":"bus","board_stop_id":"A","alight_stop_id":"B","around":{}{extra}}}"#,
            leg["departure"]
        )
    };
    let (status, headers, body) =
        send(&state, request("POST", "/transit/departures", &lookup(""))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["realtime"]["level"], "schedule");
    assert!(body["generated_at"].is_i64());
    assert!(body.get("alerts").is_none());
    // The leg's own departure, saying what the leg said for it, and nobody's own.
    let mut expected = own.clone();
    let fields = expected.as_object_mut().unwrap();
    fields.remove("suggested");
    fields.insert("start_date".to_owned(), leg["trip"]["start_date"].clone());
    fields.insert("route".to_owned(), leg["route"].clone());
    assert_eq!(body["departures"], Value::Array(vec![expected]));
    assert_eq!(body["departures"][0]["last_of_day"], true);

    // It is missed by a rider who is ready after it leaves, and before `around` there is none.
    let late = lookup(&format!(
        r#","ready":{}"#,
        leg["departure"].as_i64().unwrap() + 1
    ));
    let (status, _, body) = send(&state, request("POST", "/transit/departures", &late)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["departures"][0]["missed"], true);
    let before = lookup(r#","departures_before":3,"departures_after":0"#);
    let (status, _, body) = send(&state, request("POST", "/transit/departures", &before)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["departures"], Value::Array(Vec::new()));
    // Nothing runs back from `B` to `A`: a list of nothing, not an error.
    let back = lookup("").replace(
        r#""board_stop_id":"A","alight_stop_id":"B""#,
        r#""board_stop_id":"B","alight_stop_id":"A""#,
    );
    let (status, _, body) = send(&state, request("POST", "/transit/departures", &back)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["departures"], Value::Array(Vec::new()));

    // What isn't there is a 404, and what can't be asked a 400.
    let not_found = [
        (
            lookup("").replace(r#""feed":"bus""#, r#""feed":"tram""#),
            "unknown_feed",
        ),
        (
            lookup("").replace(r#""alight_stop_id":"B""#, r#""alight_stop_id":"Z""#),
            "unknown_stop",
        ),
        (
            r#"{"feed":"bus","board_stop_id":"A","alight_stop_id":"B","around":1000000000}"#
                .to_owned(),
            "date_not_covered",
        ),
    ];
    for (body, kind) in not_found {
        let (status, _, answer) = send(&state, request("POST", "/transit/departures", &body)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["kind"], kind, "{body}");
    }
    let invalid = [
        lookup(r#","departures_before":0,"departures_after":0"#),
        lookup(r#","departures_after":11"#),
        lookup(r#","mode":"flying""#),
        r#"{"feed":"bus","board_stop_id":"A","alight_stop_id":"B"}"#.to_owned(),
        "{nope".to_owned(),
    ];
    for body in invalid {
        let (status, _, answer) = send(&state, request("POST", "/transit/departures", &body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["kind"], "invalid_request", "{body}");
    }
}

#[tokio::test]
async fn lists_a_stops_departures_and_rides_on_past_a_stop_on_their_own_paths() {
    let state = transit_state(None);
    // From five minutes before the trip leaves `A` (which may be in the past) to five after.
    let lookup = |stop: &str, extra: &str| {
        format!(
            r#"{{"feed":"bus","stop_id":"{stop}","from":{},"to":{}{extra}}}"#,
            BEFORE_THE_TRIP,
            BEFORE_THE_TRIP + 600
        )
    };
    let (status, headers, body) = send(
        &state,
        request("POST", "/transit/stop_departures", &lookup("A", "")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["realtime"]["level"], "schedule");
    let departure = &body["departures"][0];
    assert_eq!(departure["trip_id"], "T1");
    assert_eq!(departure["route"]["route_id"], "L1");
    assert_eq!(departure["departure"], BEFORE_THE_TRIP + 300);
    assert!(departure.get("arrival").is_none());
    // With a later stop, when it gets there.
    let (status, _, body) = send(
        &state,
        request(
            "POST",
            "/transit/stop_departures",
            &lookup("A", r#","alight_stop_id":"B""#),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["departures"][0]["arrival"], BEFORE_THE_TRIP + 780);
    let start_date = body["departures"][0]["start_date"].clone();
    for (body, status, kind) in [
        (lookup("Z", ""), StatusCode::NOT_FOUND, "unknown_stop"),
        (
            lookup("A", r#","mode":"flying""#),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            format!(
                r#"{{"feed":"bus","stop_id":"A","from":{BEFORE_THE_TRIP},"to":{}}}"#,
                BEFORE_THE_TRIP + 7201
            ),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
    ] {
        let (got, _, answer) =
            send(&state, request("POST", "/transit/stop_departures", &body)).await;
        assert_eq!(got, status, "{body}");
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["kind"], kind, "{body}");
    }

    // A ride lookup without an alighting stop rides on to the end of the trip.
    let ride =
        format!(r#"{{"feed":"bus","board_stop_id":"A","trip_id":"T1","start_date":{start_date}}}"#);
    let (status, _, body) = send(&state, request("POST", "/transit/ride", &ride)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let stops: Vec<&str> = body["ride"]["stops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stop| stop["stop_id"].as_str().unwrap())
        .collect();
    assert_eq!(stops, ["A", "B"]);
}

#[tokio::test]
async fn plans_from_a_ride_on_the_plan_path() {
    let state = transit_state(None);
    // The trip that left `A` at 09:00, about to reach `B`; its start date as a plan gives it.
    let plan = format!(
        r#"{{"origin":{{"lat":42.5078,"lon":1.5205}},"destination":{{"lat":42.5100,"lon":1.5350}},"departure":{BEFORE_THE_TRIP}}}"#
    );
    let (status, _, body) = send(&state, request("POST", "/transit/plan", &plan)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let start_date = body["journeys"][0]["legs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|leg| leg["type"] == "transit")
        .expect("a ride")["trip"]["start_date"]
        .clone();
    let from_ride = |trip: &str, extra: &str| {
        format!(
            r#"{{"from_ride":{{"feed":"bus","trip_id":"{trip}","start_date":{start_date},"next_stop_id":"B","next_stop_arrival":{}}},"destination":{{"lat":42.5100,"lon":1.5350}}{extra}}}"#,
            BEFORE_THE_TRIP + 780
        )
    };
    let (status, headers, body) = send(
        &state,
        request("POST", "/transit/plan", &from_ride("T1", "")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/json;charset=utf-8");
    let body: Value = serde_json::from_slice(&body).unwrap();
    let journey = &body["journeys"][0];
    assert_eq!(journey["trips"], 1);
    // A plan's journey, beginning with the ride the rider is on.
    let ride = &journey["legs"][0];
    assert_eq!(ride["type"], "transit");
    assert_eq!(ride["trip"]["trip_id"], "T1");
    assert_eq!(ride["stops"][0]["stop_id"], "A");
    assert_eq!(ride["stops"][1]["stop_id"], "B");
    assert!(ride.get("departures").is_none());
    assert_eq!(journey["departure"], BEFORE_THE_TRIP + 300);
    assert_eq!(body["window"]["earliest"], BEFORE_THE_TRIP + 300);
    assert_eq!(body["direct"]["status"], "not_searched");

    for (body, status, kind) in [
        (from_ride("T9", ""), StatusCode::NOT_FOUND, "unknown_trip"),
        (
            from_ride("T1", r#","origin":{"lat":42.5078,"lon":1.5205}"#),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            from_ride("T1", &format!(r#","departure":{BEFORE_THE_TRIP}"#)),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            r#"{"destination":{"lat":42.5100,"lon":1.5350}}"#.to_owned(),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
    ] {
        let (got, _, answer) = send(&state, request("POST", "/transit/plan", &body)).await;
        assert_eq!(got, status, "{body}");
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["kind"], kind, "{body}");
    }
}

/// The `start_date` of a ride lookup's body.
fn body_date(body: &str) -> String {
    let body: Value = serde_json::from_str(body).unwrap();
    body["start_date"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn transit_paths_are_unknown_when_it_is_not_configured() {
    let state = state(1, Duration::from_secs(30));
    for path in [
        "/transit/plan",
        "/transit/nearby",
        "/transit/route",
        "/transit/ride",
        "/transit/departures",
        "/transit/stop_departures",
    ] {
        let (status, ..) = send(&state, request("POST", path, PLAN)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn looks_up_vehicles_by_id() {
    let state = transit_state(Some("secret"));
    let (status, _, body) = send(
        &state,
        request("GET", "/transit/vehicle/bus/does-not-exist", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body["vehicle"].is_null());
}

fn ingest_request(token: Option<&str>, kind: &str, body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("PUT")
        .uri(format!("/transit/feeds/bus/{kind}"));
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder.body(Body::from(body.to_owned())).unwrap()
}

#[tokio::test]
async fn ingest_needs_the_shared_secret() {
    let state = transit_state(Some("secret"));
    let (status, ..) = send(&state, ingest_request(None, "alerts", "x")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = send(&state, ingest_request(Some("wrong"), "alerts", "x")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = send(&state, ingest_request(Some("secret"), "nonsense", "x")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Bytes that aren't GTFS-RT degrade to the schedule and are reported.
    let (status, _, body) = send(
        &state,
        ingest_request(Some("secret"), "alerts", "not a feed"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["outcome"], "undecodable");

    // An empty body clears the feed.
    let (status, _, body) = send(&state, ingest_request(Some("secret"), "alerts", "")).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["outcome"], "cleared");
}

/// A feed is held to its own size limit, not to the one on other bodies (1 MiB here).
#[tokio::test]
async fn ingest_takes_a_feed_larger_than_other_bodies_may_be() {
    let state = transit_state(Some("secret"));
    let large = "x".repeat(2 << 20);
    let (status, _, body) = send(&state, ingest_request(Some("secret"), "alerts", &large)).await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["outcome"], "undecodable");
    let (status, ..) = send(&state, request("POST", "/transit/plan", &large)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let over = "x".repeat(TEST_MAX_FEED_BYTES + 1);
    let (status, ..) = send(&state, ingest_request(Some("secret"), "alerts", &over)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

/// The test servers ingest one feed at a time: another waits, its body unread, until the
/// first is done.
#[tokio::test]
async fn ingest_waits_for_a_slot() {
    let state = transit_state(Some("secret"));
    let slots = Arc::clone(&state.transit().unwrap().ingest_slots);
    let held = slots.acquire_owned().await.unwrap();
    let mut waiting = Box::pin(send(&state, ingest_request(Some("secret"), "alerts", "x")));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut waiting)
            .await
            .is_err(),
        "ingested with no slot free"
    );
    // A stranger is turned away without waiting for one.
    let (status, ..) = send(&state, ingest_request(None, "alerts", "x")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    drop(held);
    let (status, ..) = waiting.await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn ingest_is_refused_without_a_configured_token() {
    let state = transit_state(None);
    let (status, ..) = send(&state, ingest_request(Some("x"), "alerts", "x")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn review_ingest_reads_the_body_before_checking_the_token() {
    let state = transit_state(Some("secret"));
    let large = "x".repeat(2 << 20);
    // No token at all: an unauthenticated client should get 401, not have its body buffered.
    let (status, ..) = send(&state, ingest_request(None, "alerts", &large)).await;
    println!("unauthenticated 2 MiB PUT: {status}");
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn review_an_empty_configured_token_refuses_ingest() {
    let parsed = cli(&["--config", "c.json", "--transit-ingest-token", ""]);
    println!("empty flag parses as {:?}", parsed.transit_ingest_token);
    let state = transit_state(Some(""));
    let request = Request::builder()
        .method("PUT")
        .uri("/transit/feeds/bus/alerts")
        .header("authorization", "Bearer ")
        .body(Body::from(""))
        .unwrap();
    let (status, ..) = send(&state, request).await;
    println!("empty token, header 'Bearer ': {status}");
    assert_ne!(status, StatusCode::OK);
}

/// An empty environment variable must behave like an unset one.
#[test]
fn an_empty_transit_feeds_variable_is_no_subset() {
    // SAFETY: this test binary reads no other environment concurrently for this variable.
    unsafe { std::env::set_var("TRANSIT_FEEDS", "") };
    let cli = Cli::try_parse_from(["valinor-server", "--config", "x"]).expect("parses");
    unsafe { std::env::remove_var("TRANSIT_FEEDS") };
    assert!(
        cli.transit_feeds.is_empty(),
        "an empty TRANSIT_FEEDS parsed as {:?}, which then fails with unknown feed",
        cli.transit_feeds
    );
}

/// A trace from mainline's captures (`valinor-tyr/fixtures/traces`), as a request body.
fn trace(case: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../valinor-tyr/fixtures/traces/andorra")
        .join(case)
        .join("request.json");
    let recorded: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    recorded["request"].clone()
}

#[tokio::test]
async fn serves_map_matching() {
    let state = state(2, Duration::from_secs(30));
    let mut body = trace("andorra-0000-clean");
    body["format"] = "osrm".into();
    let body = body.to_string();

    let (status, headers, response) = send(&state, request("POST", "/trace_route", &body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["access-control-allow-origin"], "*");
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["code"], "Ok");
    assert!(!response["matchings"].as_array().unwrap().is_empty());
    assert!(response["tracepoints"].is_array());

    let (status, _, response) = send(
        &state,
        request(
            "POST",
            "/trace_attributes",
            &trace("andorra-0000-clean").to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert!(!response["edges"].as_array().unwrap().is_empty());
    assert!(response["matched_points"].is_array());
}

/// A speed profile over a rectangle (no taper) that doubles every class's time, but service
/// roads', at every hour, untimed, and at free flow.
fn doubling_profile(west: f64, south: f64, east: f64, north: f64) -> Arc<SpeedProfile> {
    doubling_profile_of_version(1, [west, south, east, north])
}

/// [`doubling_profile`] in a file of a version (version 2 also doubles motorway ramps').
fn doubling_profile_of_version(version: u32, bounds: [f64; 4]) -> Arc<SpeedProfile> {
    profile_of_version_times(version, bounds, 2.0)
}

/// [`doubling_profile_of_version`], multiplying times by `factor`.
fn profile_of_version_times(version: u32, bounds: [f64; 4], factor: f64) -> Arc<SpeedProfile> {
    let [west, south, east, north] = bounds;
    let mut class = serde_json::json!({
        "weekday": vec![factor; 24],
        "saturday": vec![factor; 24],
        "sunday": vec![factor; 24],
        "untimed": factor,
        "free_flow": factor,
    });
    let mut rows = vec![
        "motorway",
        "trunk",
        "primary",
        "secondary",
        "tertiary",
        "unclassified",
        "residential",
    ];
    if version >= 2 {
        class["kind"] = "hourly".into();
        rows.push("motorway_ramp");
    }
    let classes: serde_json::Map<String, Value> = rows
        .into_iter()
        .map(|c| (c.to_owned(), class.clone()))
        .collect();
    let profile = serde_json::json!({
        "format": "valinor_speed_profile",
        "version": version,
        "regions": [{
            "name": "test",
            "area": {"type": "Polygon", "coordinates": [[
                [west, south], [east, south], [east, north], [west, north], [west, south]
            ]]},
            "taper_m": 0,
            "classes": classes,
            "keep_default": ["service_other"],
        }],
    });
    Arc::new(SpeedProfile::from_json(&profile.to_string()).unwrap())
}

fn router_with(profile: Option<Arc<SpeedProfile>>) -> Router {
    let mut config = RouterConfig {
        workspaces: NonZeroUsize::new(1).unwrap(),
        ..RouterConfig::default()
    };
    config.thor.speed_profile = profile.into();
    Router::open(config, &[fixtures().join("andorra-tiles.tar")]).unwrap()
}

/// Requests through every kind of search: depart at (time-dependent forward), arrive by
/// (time-dependent reverse), no time (bidirectional, then recosted), and map matching.
fn speed_profile_requests(router: &Router) -> Vec<(String, Value)> {
    let route = |date_time: &str| {
        let body = ROUTE.replacen('{', &format!(r"{{{date_time}"), 1);
        let response = router.route(body.as_bytes());
        assert_eq!(response.status, StatusCode::OK, "{body}");
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    let depart = route(r#""date_time": {"type": 1, "value": "2026-12-01T08:00"}, "#);
    let arrive = route(r#""date_time": {"type": 2, "value": "2026-12-01T09:00"}, "#);
    let untimed = route("");
    let shape = untimed["trip"]["legs"][0]["shape"]
        .as_str()
        .unwrap()
        .to_owned();
    let trace = serde_json::json!({
        "encoded_polyline": shape,
        "costing": "auto",
        "shape_match": "map_snap",
        "date_time": {"type": 1, "value": "2026-12-01T08:00"},
        "filters": {"attributes": ["edge.speed", "node.elapsed_time"], "action": "include"},
    });
    let response = router.trace_attributes(trace.to_string().as_bytes());
    assert_eq!(response.status, StatusCode::OK);
    let traced = serde_json::from_slice::<Value>(&response.body).unwrap();
    vec![
        ("depart_at".to_owned(), depart),
        ("arrive_by".to_owned(), arrive),
        ("untimed".to_owned(), untimed),
        ("trace_attributes".to_owned(), traced),
    ]
}

/// A response's duration: a route's summary time, or a trace's last elapsed time.
fn duration(response: &Value) -> f64 {
    response["trip"]["summary"]["time"]
        .as_f64()
        .unwrap_or_else(|| {
            let edges = response["edges"].as_array().unwrap();
            edges.last().unwrap()["end_node"]["elapsed_time"]
                .as_f64()
                .unwrap()
        })
}

#[test]
fn a_speed_profile_away_from_the_tiles_changes_no_response() {
    // A region in Washington State: no Andorra edge is in it.
    let mainline = speed_profile_requests(&router_with(None));
    let far = speed_profile_requests(&router_with(Some(doubling_profile(
        -122.5, 47.2, -121.8, 47.9,
    ))));
    assert_eq!(mainline, far);
}

#[test]
fn a_speed_profile_slows_every_kind_of_search() {
    let mainline = speed_profile_requests(&router_with(None));
    for version in [1, 2] {
        let doubled = speed_profile_requests(&router_with(Some(doubling_profile_of_version(
            version,
            [0.0, 41.0, 3.0, 44.0],
        ))));
        for ((kind, plain), (_, slow)) in mainline.iter().zip(&doubled) {
            let (plain, slow) = (duration(plain), duration(slow));
            // Running time doubles; turn and signal time doesn't, and the route may change.
            assert!(
                slow > 1.5 * plain && slow < 2.1 * plain,
                "version {version} {kind}: {plain} s without the profile, {slow} s with it"
            );
        }
    }
}

/// A version 4 profile of a grid alone that doubles every class's time in the curve region
/// (the 4° square) around a point, at every hour, untimed, and at free flow; with `regions`,
/// a version 1 or 2 file's regions beside it.
fn doubling_grid(lon: f64, lat: f64, regions: Option<&SpeedProfile>) -> Arc<SpeedProfile> {
    // The curve region: the 4° level 0 tile, as `valinor_trace_report::CurveRegion` numbers
    // them.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "on the grid"
    )]
    let region = ((lat + 90.0) / 4.0) as u32 * 90 + ((lon + 180.0) / 4.0) as u32;
    let groups = ["motorway", "arterial", "local"];
    let classes = [
        "motorway",
        "trunk",
        "primary",
        "secondary",
        "tertiary",
        "unclassified",
        "residential",
        "service_other",
    ];
    let depths = serde_json::json!({"weekday_am": 0.0, "weekday_pm": 0.0, "weekend": 0.0});
    let mut profile = serde_json::json!({
        "format": "valinor_speed_profile",
        "version": 4,
        "published": "2026-11-29",
        "grid": {
            "curves": groups.iter().map(|g| serde_json::json!({
                "region": region, "group": g, "hours": vec![0.0; 168],
            })).collect::<Vec<_>>(),
            "regions": classes.iter().map(|c| serde_json::json!({
                "region": region, "class": c, "level": 2.0, "depths": depths,
            })).collect::<Vec<_>>(),
        },
    });
    if let Some(regions) = regions {
        let written: Value = serde_json::from_str(&regions.to_json().unwrap()).unwrap();
        let mut regions = written["regions"].clone();
        // Version 4 regions are version 2's: tagged rows, and a word on motorway ramps.
        for region in regions.as_array_mut().unwrap() {
            for class in region["classes"].as_object_mut().unwrap().values_mut() {
                class["kind"] = "hourly".into();
            }
            if region["classes"].get("motorway_ramp").is_none() {
                region["keep_default"]
                    .as_array_mut()
                    .unwrap()
                    .push("motorway_ramp".into());
            }
        }
        profile["regions"] = regions;
    }
    Arc::new(SpeedProfile::from_json(&profile.to_string()).unwrap())
}

#[test]
fn a_version_4_grid_slows_every_kind_of_search() {
    let mainline = speed_profile_requests(&router_with(None));
    let doubled = speed_profile_requests(&router_with(Some(doubling_grid(1.5, 42.5, None))));
    for ((kind, plain), (_, slow)) in mainline.iter().zip(&doubled) {
        let (plain, slow) = (duration(plain), duration(slow));
        assert!(
            slow > 1.5 * plain && slow < 2.1 * plain,
            "{kind}: {plain} s without the grid, {slow} s with it"
        );
    }
    // The grid takes precedence over a region that would slow the roads more.
    let tripling = profile_of_version_times(2, [0.0, 41.0, 3.0, 44.0], 3.0);
    let both = speed_profile_requests(&router_with(Some(doubling_grid(
        1.5,
        42.5,
        Some(&tripling),
    ))));
    assert_eq!(both, doubled);
}

#[test]
fn a_grid_elsewhere_leaves_version_1_and_2_regions_exactly_as_they_were() {
    // Seattle's grid, beside Andorra's regions.
    for version in [1, 2] {
        let regions = doubling_profile_of_version(version, [0.0, 41.0, 3.0, 44.0]);
        let alone = speed_profile_requests(&router_with(Some(Arc::clone(&regions))));
        let beside = speed_profile_requests(&router_with(Some(doubling_grid(
            -122.3,
            47.6,
            Some(&regions),
        ))));
        // Version 4's regions are version 2's, which interpolate time where version 1
        // interpolates speed; with factors flat over the week, both give the same speeds.
        assert_eq!(beside, alone, "version {version}");
    }
    let mainline = speed_profile_requests(&router_with(None));
    let far = speed_profile_requests(&router_with(Some(doubling_grid(-122.3, 47.6, None))));
    assert_eq!(far, mainline);
}

#[test]
fn a_speed_profile_is_a_path_or_a_url_and_is_not_reloaded() {
    let given = cli(&[
        "--config",
        "valhalla.json",
        "--speed-profile",
        "https://bucket.example/priors/latest.json",
    ]);
    assert_eq!(
        given.speed_profile,
        Some(profile_source::Location::Url(
            "https://bucket.example/priors/latest.json".to_owned()
        ))
    );
    assert_eq!(given.speed_profile_max_bytes, 256 << 20);
    let parse = |args: &[&str]| {
        Cli::try_parse_from(core::iter::once("valinor-server").chain(args.iter().copied()))
    };
    assert!(parse(&["--config", "c.json", "--speed-profile", "https://"]).is_err());
    // There is no reload: a new profile is rolled out by restarting the server. A server
    // still set to reload says so instead of starting.
    let Err(refused) = parse(&[
        "--config",
        "c.json",
        "--speed-profile",
        "a.json",
        "--speed-profile-reload-secs",
        "60",
    ]) else {
        panic!("a server set to reload started");
    };
    let refused = refused.to_string();
    assert!(refused.contains("no longer reloaded"), "{refused}");
    assert!(refused.contains("restart the server"), "{refused}");
}

/// The command line for the Andorra tiles with a speed profile.
fn andorra_with_profile(profile: &Path) -> Cli {
    let config =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valinor-loki/fixtures/valhalla.json");
    cli(&[
        "--config",
        config.to_str().unwrap(),
        "--tiles",
        fixtures().join("andorra-tiles.tar").to_str().unwrap(),
        "--speed-profile",
        profile.to_str().unwrap(),
    ])
}

#[test]
fn starts_from_a_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let profile = doubling_profile(0.0, 41.0, 3.0, 44.0);
    std::fs::write(
        dir.path().join("2026-11-29.json"),
        profile.to_json().unwrap(),
    )
    .unwrap();
    let pointer = valinor_sif::speed_profile::SpeedProfilePointer::new("2026-11-29.json").unwrap();
    std::fs::write(dir.path().join("latest.json"), pointer.to_json().unwrap()).unwrap();
    let (router, ..) = open(&andorra_with_profile(&dir.path().join("latest.json"))).unwrap();
    // The router costs with the profile the pointer names.
    let plain = speed_profile_requests(&router);
    let without = speed_profile_requests(&router_with(None));
    for ((kind, slow), (_, fast)) in plain.iter().zip(&without) {
        assert!(duration(slow) > 1.5 * duration(fast), "{kind}");
    }
}

#[test]
fn starts_from_a_published_priors_image() {
    // A release as `cardinal-publish schedule-priors` lays it out: the packed image in its
    // dated directory, and the pointer beside the releases. The image is one file per region:
    // Andorra's curve region and the one north of it, each with a rim of the other's values.
    let dir = tempfile::tempdir().unwrap();
    let grid = doubling_grid(1.5, 42.5, None);
    let north = doubling_grid(1.5, 46.5, None);
    let mut both: Value = serde_json::from_str(&grid.to_json().unwrap()).unwrap();
    let other: Value = serde_json::from_str(&north.to_json().unwrap()).unwrap();
    for rows in ["curves", "regions"] {
        let more = other["grid"][rows].as_array().unwrap().clone();
        both["grid"][rows].as_array_mut().unwrap().extend(more);
    }
    let both = SpeedProfile::from_json(&both.to_string()).unwrap();
    let day = both.published().unwrap();
    let files = valinor_sif::speed_profile::split(both.grid().unwrap()).unwrap();
    assert_eq!(files.len(), 2);
    let manifest =
        valinor_sif::speed_profile::ImageManifest::new(day, None, None, files.keys().copied());
    let mut tree: Vec<(String, Vec<u8>)> = files
        .into_iter()
        .map(|(region, g)| {
            let json = SpeedProfile::from_grid(day, None, None, g)
                .to_json_pretty()
                .unwrap();
            (
                valinor_sif::speed_profile::region_file_name(region),
                json.into_bytes(),
            )
        })
        .collect();
    tree.push((
        valinor_sif::speed_profile::MANIFEST_FILE.to_owned(),
        manifest.to_json_pretty().unwrap().into_bytes(),
    ));
    let release = dir.path().join("schedule-priors/2026-12-11");
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(
        release.join("priors.sqfs"),
        profile_source::tests::pack(&tree),
    )
    .unwrap();
    let latest = dir.path().join("schedule-priors/latest.json");
    let pointer =
        valinor_sif::speed_profile::SpeedProfilePointer::new("2026-12-11/priors.sqfs").unwrap();
    std::fs::write(&latest, pointer.to_json().unwrap()).unwrap();

    // Costing sees the grid the files make together: the same answers as from one file.
    let (router, ..) = open(&andorra_with_profile(&latest)).unwrap();
    let from_image = speed_profile_requests(&router);
    assert_eq!(from_image, speed_profile_requests(&router_with(Some(grid))));
    let without = speed_profile_requests(&router_with(None));
    for ((kind, slow), (_, fast)) in from_image.iter().zip(&without) {
        assert!(duration(slow) > 1.5 * duration(fast), "{kind}");
    }

    // An image that fails a check fails start-up: here, one cut short.
    let packed = std::fs::read(release.join("priors.sqfs")).unwrap();
    std::fs::write(
        release.join("priors.sqfs"),
        profile_source::tests::cut_short(&packed, false),
    )
    .unwrap();
    let error = open(&andorra_with_profile(&latest))
        .err()
        .expect("an error");
    assert!(
        format!("{error:#}").contains("load the speed profile"),
        "{error:#}"
    );
}

#[test]
fn takes_a_speed_profile_from_the_command_line() {
    let given = cli(&["--config", "valhalla.json", "--speed-profile", "kcm.json"]);
    assert_eq!(
        given.speed_profile,
        Some(profile_source::Location::Path(PathBuf::from("kcm.json")))
    );
    assert_eq!(cli(&["--config", "valhalla.json"]).speed_profile, None);
    // A profile that can't be read fails start-up rather than serving without it.
    let config =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valinor-loki/fixtures/valhalla.json");
    let missing = cli(&[
        "--config",
        config.to_str().unwrap(),
        "--tiles",
        fixtures().join("andorra-tiles.tar").to_str().unwrap(),
        "--speed-profile",
        "/nonexistent/speed-profile.json",
    ]);
    let error = open(&missing).err().expect("an error");
    assert!(
        format!("{error:#}").contains("load the speed profile"),
        "{error:#}"
    );
}

/// A control-scales file for the Andorra fixture: every controlled approach (cars or buses drive
/// along it, not a shortcut) at `scale` in every slot.
fn andorra_scales(scale: f32, build_id: u64) -> String {
    use valhalla_graphtile::graph_tile::{GraphTile, NodeInfo};
    use valhalla_graphtile::tile_provider::GraphTileProvider;
    use valhalla_graphtile::{Access, GraphId};

    let router = router_with(None);
    let tiles = router.tiles();
    let mut approaches = Vec::new();
    let mut ids: Vec<GraphId> = tiles.tile_ids().collect();
    ids.sort_unstable();
    for tile_id in ids {
        let edges = tiles
            .with_tile_containing(tile_id, |t| {
                t.directed_edges()
                    .iter()
                    .enumerate()
                    .map(|(j, e)| (j, e.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap();
        for (j, e) in edges {
            if e.is_shortcut() || e.forward_access().is_disjoint(Access::Auto | Access::Bus) {
                continue;
            }
            let end = e.end_node_id();
            let signal = tiles
                .with_tile_containing(end, |t| {
                    t.get_node(end).is_ok_and(NodeInfo::is_traffic_signal)
                })
                .unwrap();
            if signal || e.has_traffic_signal() || e.has_stop_sign() {
                approaches.push(serde_json::json!({
                    "edge_id": tile_id.with_feature_index(j as u64).unwrap().value(),
                    "end_node_id": end.value(),
                    "opposing_local_index": e.opposing_local_index(),
                    "scales": vec![scale; 11],
                }));
            }
        }
    }
    assert!(!approaches.is_empty());
    serde_json::json!({
        "format": "valinor_control_scales",
        "version": 1,
        "tile_build_id": build_id,
        "slots": valinor_sif::control_scales::SLOT_NAMES,
        "approaches": approaches,
    })
    .to_string()
}

fn andorra_build_id() -> u64 {
    u64::from(router_with(None).tiles().build_id().value())
}

fn router_with_scales(scales: Option<Arc<ControlScales>>) -> Router {
    router_with_profile_and_scales(None, scales)
}

fn router_with_profile_and_scales(
    profile: Option<Arc<SpeedProfile>>,
    scales: Option<Arc<ControlScales>>,
) -> Router {
    let mut config = RouterConfig {
        workspaces: NonZeroUsize::new(1).unwrap(),
        ..RouterConfig::default()
    };
    config.thor.speed_profile = profile.into();
    config.thor.control_scales = scales;
    Router::open(config, &[fixtures().join("andorra-tiles.tar")]).unwrap()
}

/// A router whose requests get `control_delays` where they name no mode of their own.
fn router_with_control_delays(control_delays: ValinorControlDelays) -> Router {
    let config = RouterConfig {
        workspaces: NonZeroUsize::new(1).unwrap(),
        control_delays,
        ..RouterConfig::default()
    };
    Router::open(config, &[fixtures().join("andorra-tiles.tar")]).unwrap()
}

/// Raw response bodies through every kind of search (depart at, arrive by, untimed and
/// recosted, map matching), with the given auto costing options.
fn control_requests(router: &Router, options: &str) -> Vec<(String, Vec<u8>)> {
    let with_options = |body: &str| {
        let mut v: Value = serde_json::from_str(body).unwrap();
        v["costing_options"] =
            serde_json::json!({"auto": serde_json::from_str::<Value>(options).unwrap()});
        v
    };
    let route = |date_time: Option<Value>| {
        let mut body = with_options(ROUTE);
        if let Some(t) = date_time {
            body["date_time"] = t;
        }
        // Recost with the same costing, so recosting is covered too.
        let mut recosting = serde_json::from_str::<Value>(options).unwrap();
        recosting["costing"] = "auto".into();
        recosting["name"] = "again".into();
        body["recostings"] = serde_json::json!([recosting]);
        let response = router.route(body.to_string().as_bytes());
        assert_eq!(response.status, StatusCode::OK, "{body}");
        response.body.clone()
    };
    let depart = route(Some(
        serde_json::json!({"type": 1, "value": "2026-12-01T08:00"}),
    ));
    let arrive = route(Some(
        serde_json::json!({"type": 2, "value": "2026-12-05T09:00"}),
    ));
    let untimed = route(None);
    let shape = serde_json::from_slice::<Value>(&untimed).unwrap()["trip"]["legs"][0]["shape"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut trace = with_options("{}");
    trace["encoded_polyline"] = shape.into();
    trace["costing"] = "auto".into();
    trace["shape_match"] = "map_snap".into();
    trace["date_time"] = serde_json::json!({"type": 1, "value": "2026-12-01T17:00"});
    trace["filters"] =
        serde_json::json!({"attributes": ["edge.id", "node.elapsed_time"], "action": "include"});
    let response = router.trace_attributes(trace.to_string().as_bytes());
    assert_eq!(response.status, StatusCode::OK);
    vec![
        ("depart_at".to_owned(), depart),
        ("arrive_by".to_owned(), arrive),
        ("untimed".to_owned(), untimed),
        ("trace_attributes".to_owned(), response.body.clone()),
    ]
}

const BY_MOVEMENT: &str = r#"{"valinor_control_delays": "by_movement"}"#;
const STRAIGHT_THROUGH: &str = r#"{"valinor_control_delays": "straight_through"}"#;
const OFF: &str = r#"{"valinor_control_delays": "off"}"#;
/// Auto options that name no mode: the router's default applies.
const UNSAID: &str = "{}";

/// A request that names no mode is charged by movement, in every search and in its
/// recostings, unless the router is set otherwise; a request that names a mode, `off`
/// included, gets that mode whatever the router's default.
#[test]
fn a_request_that_names_no_mode_gets_the_routers_default_and_one_that_does_gets_its_own() {
    let by_default = router_with_scales(None);
    let by_movement = control_requests(&by_default, BY_MOVEMENT);
    let straight_through = control_requests(&by_default, STRAIGHT_THROUGH);
    let off = control_requests(&by_default, OFF);
    // The three modes differ on this route, so equality below means the mode was taken.
    assert_ne!(by_movement, off);
    assert_ne!(by_movement, straight_through);
    assert_ne!(straight_through, off);
    assert_eq!(control_requests(&by_default, UNSAID), by_movement);

    for (default, unsaid) in [
        (ValinorControlDelays::ByMovement, &by_movement),
        (ValinorControlDelays::StraightThrough, &straight_through),
        (ValinorControlDelays::Off, &off),
    ] {
        let router = router_with_control_delays(default);
        assert_eq!(&control_requests(&router, UNSAID), unsaid, "{default:?}");
        assert_eq!(control_requests(&router, BY_MOVEMENT), by_movement);
        assert_eq!(
            control_requests(&router, STRAIGHT_THROUGH),
            straight_through
        );
        assert_eq!(control_requests(&router, OFF), off);
    }
    // A router that costs as mainline does is one whose default is off.
    let mainline = Router::open(
        RouterConfig {
            workspaces: NonZeroUsize::new(1).unwrap(),
            ..RouterConfig::mainline()
        },
        &[fixtures().join("andorra-tiles.tar")],
    )
    .unwrap();
    assert_eq!(control_requests(&mainline, UNSAID), off);
}

#[test]
fn takes_the_default_control_delays_from_the_command_line() {
    let default = cli(&["--config", "valhalla.json"]);
    assert_eq!(default.control_delays, ValinorControlDelays::ByMovement);
    for (name, mode) in [
        ("off", ValinorControlDelays::Off),
        ("by_movement", ValinorControlDelays::ByMovement),
        ("straight_through", ValinorControlDelays::StraightThrough),
    ] {
        let given = cli(&["--config", "valhalla.json", "--control-delays", name]);
        assert_eq!(given.control_delays, mode);
    }
    // Not a mode: start-up fails, and never falls back to a default.
    for name in ["on", "true", "by-movement", ""] {
        let args = [
            "valinor-server",
            "--config",
            "c.json",
            "--control-delays",
            name,
        ];
        assert!(Cli::try_parse_from(args).is_err(), "{name:?}");
    }
    // What the command line names is what requests that name no mode get.
    let config =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valinor-loki/fixtures/valhalla.json");
    let tiles = fixtures().join("andorra-tiles.tar");
    let start = |more: &[&str]| {
        let mut args = vec![
            "--config",
            config.to_str().unwrap(),
            "--tiles",
            tiles.to_str().unwrap(),
            "--workers",
            "1",
        ];
        args.extend_from_slice(more);
        open(&cli(&args)).expect("the server opens").0
    };
    let by_default = start(&[]);
    let off = start(&["--control-delays", "off"]);
    assert_eq!(
        control_requests(&by_default, UNSAID),
        control_requests(&by_default, BY_MOVEMENT)
    );
    assert_eq!(
        control_requests(&off, UNSAID),
        control_requests(&by_default, OFF)
    );
}

#[test]
fn control_scales_of_one_or_with_the_option_off_change_no_byte() {
    let build = andorra_build_id();
    let plain = router_with_scales(None);
    let ones = Arc::new(ControlScales::from_json(&andorra_scales(1.0, build)).unwrap());
    let zeros = Arc::new(ControlScales::from_json(&andorra_scales(0.0, build)).unwrap());
    let (with_ones, with_zeros) = (
        router_with_scales(Some(ones)),
        router_with_scales(Some(zeros)),
    );
    for options in [BY_MOVEMENT, STRAIGHT_THROUGH] {
        assert_eq!(
            control_requests(&plain, options),
            control_requests(&with_ones, options)
        );
    }
    // Scales change nothing with the option off, even scales of 0.
    assert_eq!(
        control_requests(&plain, OFF),
        control_requests(&with_zeros, OFF)
    );
}

#[test]
fn control_scales_of_zero_and_two_take_off_and_add_delay_in_every_search() {
    let build = andorra_build_id();
    let plain = router_with_scales(None);
    let scaled = |s: f32| {
        router_with_scales(Some(Arc::new(
            ControlScales::from_json(&andorra_scales(s, build)).unwrap(),
        )))
    };
    let (zero, two) = (scaled(0.0), scaled(2.0));
    for options in [BY_MOVEMENT, STRAIGHT_THROUGH] {
        let base = control_requests(&plain, options);
        for ((kind, a), ((_, z), (_, t))) in base.iter().zip(
            control_requests(&zero, options)
                .iter()
                .zip(&control_requests(&two, options)),
        ) {
            let d = |b: &[u8]| duration(&serde_json::from_slice::<Value>(b).unwrap());
            let (a, z, t) = (d(a), d(z), d(t));
            // The route may change, so only the order is certain.
            assert!(
                z < a && a < t,
                "{options} {kind}: {z} s at 0, {a} s at 1, {t} s at 2"
            );
        }
    }
}

/// A version 2 profile over all of Andorra that keeps every speed at its default and carries
/// the compiled-in control delays, each mapped by `f` (none at all with `None`).
fn control_delay_profile(f: Option<fn(f32) -> f32>) -> Arc<SpeedProfile> {
    use valinor_sif::control_delay::CONTROL_DELAYS;
    use valinor_sif::speed_profile::{CONTROL_DELAY_GROUPS, CONTROL_DELAY_SLOTS, Row};

    let mut region = serde_json::json!({
        "name": "andorra",
        "area": {"type": "Polygon", "coordinates": [[
            [0.0, 41.0], [3.0, 41.0], [3.0, 44.0], [0.0, 44.0], [0.0, 41.0]
        ]]},
        "taper_m": 10_000,
        "classes": {},
        "keep_default": Row::ALL.iter().map(|r| r.name()).collect::<Vec<_>>(),
    });
    if let Some(f) = f {
        let mut slots = serde_json::Map::new();
        for (slot, s) in CONTROL_DELAY_SLOTS.iter().zip(&CONTROL_DELAYS.slots) {
            let cells = s
                .signal
                .iter()
                .flatten()
                .chain(s.stop_sign.iter().flatten());
            let groups: serde_json::Map<String, Value> = CONTROL_DELAY_GROUPS
                .iter()
                .zip(cells)
                .map(|(g, x)| {
                    // The shortest decimal for the `f32`, as a converter writes it.
                    let x: f64 = f(*x).to_string().parse().unwrap();
                    ((*g).to_owned(), x.into())
                })
                .collect();
            slots.insert((*slot).to_owned(), Value::Object(groups));
        }
        region["control_delays"] = Value::Object(slots);
    }
    let profile = serde_json::json!({
        "format": "valinor_speed_profile",
        "version": 2,
        "regions": [region],
    });
    Arc::new(SpeedProfile::from_json(&profile.to_string()).unwrap())
}

#[test]
fn a_profile_carrying_the_compiled_control_delays_changes_no_byte() {
    let build = andorra_build_id();
    let ones = Arc::new(ControlScales::from_json(&andorra_scales(1.0, build)).unwrap());
    let halves = Arc::new(ControlScales::from_json(&andorra_scales(0.5, build)).unwrap());
    for scales in [None, Some(ones), Some(halves)] {
        let plain = router_with_profile_and_scales(None, scales.clone());
        let same = router_with_profile_and_scales(
            Some(control_delay_profile(Some(|x| x))),
            scales.clone(),
        );
        let without = router_with_profile_and_scales(Some(control_delay_profile(None)), scales);
        for options in [UNSAID, OFF, BY_MOVEMENT, STRAIGHT_THROUGH] {
            let base = control_requests(&plain, options);
            assert_eq!(base, control_requests(&same, options), "{options}");
            assert_eq!(base, control_requests(&without, options), "{options}");
        }
    }
}

#[test]
fn a_region_s_control_delays_apply_in_every_search_and_scales_multiply_them() {
    let build = andorra_build_id();
    let none: fn(f32) -> f32 = |_| 0.0;
    let doubled: fn(f32) -> f32 = |x| 2.0 * x;
    let plain = router_with_scales(None);
    let (zero, two) = (
        router_with_profile_and_scales(Some(control_delay_profile(Some(none))), None),
        router_with_profile_and_scales(Some(control_delay_profile(Some(doubled))), None),
    );
    for options in [BY_MOVEMENT, STRAIGHT_THROUGH] {
        let base = control_requests(&plain, options);
        for ((kind, a), ((_, z), (_, t))) in base.iter().zip(
            control_requests(&zero, options)
                .iter()
                .zip(&control_requests(&two, options)),
        ) {
            let d = |b: &[u8]| duration(&serde_json::from_slice::<Value>(b).unwrap());
            let (a, z, t) = (d(a), d(z), d(t));
            // The route may change, so only the order is certain.
            assert!(
                z < a && a < t,
                "{options} {kind}: {z} s without delays, {a} s compiled, {t} s doubled"
            );
        }
        // The regional table changes nothing with the option off.
        assert_eq!(control_requests(&plain, OFF), control_requests(&two, OFF));
    }
    // Scales of 0 take off whatever table applies: the region's doubled one too.
    let zeros = Arc::new(ControlScales::from_json(&andorra_scales(0.0, build)).unwrap());
    let (plain_zero, two_zero) = (
        router_with_profile_and_scales(None, Some(Arc::clone(&zeros))),
        router_with_profile_and_scales(Some(control_delay_profile(Some(doubled))), Some(zeros)),
    );
    for options in [BY_MOVEMENT, STRAIGHT_THROUGH] {
        assert_eq!(
            control_requests(&plain_zero, options),
            control_requests(&two_zero, options)
        );
    }
}

#[test]
fn takes_control_scales_from_the_command_line_and_checks_them_against_the_tiles() {
    let given = cli(&[
        "--config",
        "valhalla.json",
        "--control-scales",
        "scales.json",
    ]);
    assert_eq!(given.control_scales, Some(PathBuf::from("scales.json")));
    assert_eq!(cli(&["--config", "valhalla.json"]).control_scales, None);
    let config =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valinor-loki/fixtures/valhalla.json");
    let dir = std::env::temp_dir().join(format!("valinor-server-scales-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let start = |scales: &Path| {
        open(&cli(&[
            "--config",
            config.to_str().unwrap(),
            "--tiles",
            fixtures().join("andorra-tiles.tar").to_str().unwrap(),
            "--control-scales",
            scales.to_str().unwrap(),
        ]))
    };
    let good = dir.join("good.json");
    std::fs::write(&good, andorra_scales(0.5, andorra_build_id())).unwrap();
    start(&good).expect("scales for these tiles");
    // Another build's scales, and a file that can't be read, fail start-up.
    let other = dir.join("other.json");
    std::fs::write(&other, andorra_scales(0.5, andorra_build_id() + 1)).unwrap();
    let error = start(&other).err().expect("an error");
    assert!(
        format!("{error:#}").contains("check the control scales against the tiles"),
        "{error:#}"
    );
    let error = start(&dir.join("missing.json")).err().expect("an error");
    assert!(
        format!("{error:#}").contains("load the control scales"),
        "{error:#}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn takes_the_traffic_extract_from_the_command_line_or_the_config() {
    let dir = std::env::temp_dir().join(format!("valinor-server-traffic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let json = dir.join("valhalla.json");
    std::fs::write(
        &json,
        r#"{"mjolnir": {"traffic_extract": "traffic.tar", "valinor_traffic_max_age_secs": 90}}"#,
    )
    .unwrap();
    let tiles = fixtures().join("andorra-tiles.tar");
    let traffic = fixtures().join("andorra-traffic.tar");
    let start = |more: &[&str]| {
        let mut args = vec![
            "--config",
            json.to_str().unwrap(),
            "--tiles",
            tiles.to_str().unwrap(),
        ];
        args.extend_from_slice(more);
        open(&cli(&args)).map(|(router, ..)| router.tiles().has_live_traffic())
    };

    // The config names an extract that isn't there, as mainline's own configs do:
    // no live traffic, and no error.
    assert!(!start(&[]).unwrap());
    // Once it is there, it is opened.
    std::fs::copy(&traffic, dir.join("traffic.tar")).unwrap();
    assert!(start(&[]).unwrap());
    // The flag wins, and an extract it names must open.
    assert!(start(&["--traffic-extract", traffic.to_str().unwrap()]).unwrap());
    let missing = dir.join("missing.tar");
    let error = start(&["--traffic-extract", missing.to_str().unwrap()]).expect_err("an error");
    assert!(format!("{error:#}").contains("open the tiles"), "{error:#}");

    let config =
        RouterConfig::from_valhalla_json(&std::fs::read_to_string(&json).unwrap()).unwrap();
    assert_eq!(config.traffic_max_age_secs, Some(90));
    let given = cli(&["--config", "c.json", "--traffic-max-age-secs", "30"]);
    assert_eq!(given.traffic_max_age_secs, Some(30));
    std::fs::remove_dir_all(&dir).unwrap();
}
