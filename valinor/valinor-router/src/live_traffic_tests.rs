//! Live traffic against mainline: every case in `fixtures/live-traffic`
//! (mainline 3.9.1's answers with a traffic extract, see the README there)
//! is replayed on a traffic extract this test writes with `valhalla-graphtile`'s writer,
//! at the time mainline answered it.
//!
//! Mainline lets every costing read live traffic; Valinor only `auto_traffic`
//! (see "Live traffic" in `docs/routing.md`). So a case that asks mainline for `auto`
//! is sent as `auto_traffic` and must get mainline's answer, and every case as mainline
//! got it (`auto`, another costing, or none) must get the answer of a router without a
//! traffic extract.
//!
//! The extract is a copy of `valhalla-graphtile/fixtures/andorra-traffic.tar`
//! with every record zeroed and each scenario's records written into it,
//! in place, while the router has it open: the router must see each scenario without reopening.

use crate::capture_tests::without_statistics;
use crate::tiles::TileSets;
use crate::{HttpRequest, Method, Router, RouterConfig, ValinorControlDelays};
use serde_json::Value;
use std::path::{Path, PathBuf};
use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::GraphTile;
use valhalla_graphtile::tile_provider::{GraphTileProvider, TrafficTileProvider};
use valhalla_graphtile::traffic_tile::{CongestionValue, SpeedValue, TrafficSpeed};
use valhalla_proto::Api;
use valhalla_proto::prost::Message;

fn graphtile_fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures")
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/live-traffic")
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A copy of the fixture traffic extract with every record zeroed, removed when dropped.
struct Extract {
    directory: PathBuf,
    path: PathBuf,
    writer: TrafficTileProvider<true>,
}

impl Extract {
    fn new(name: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "valinor-live-traffic-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("traffic.tar");
        std::fs::copy(graphtile_fixtures().join("andorra-traffic.tar"), &path).unwrap();
        let writer = TrafficTileProvider::new_mutable(&path).unwrap();
        let extract = Self {
            directory,
            path,
            writer,
        };
        extract.reset();
        extract
    }

    fn tiles(&self) -> Vec<GraphId> {
        self.writer.tile_ids().copied().collect()
    }

    /// Zeroes every record and every tile's `last_update`.
    fn reset(&self) {
        self.fill(TrafficSpeed::from_bits(0.into()), 0);
    }

    /// Writes one record for every edge, and one `last_update` for every tile.
    fn fill(&self, record: TrafficSpeed, last_update: u64) {
        for tile in self.tiles() {
            // SAFETY: Only this test writes the copy, a whole record at a time.
            let count = unsafe { self.writer.tile_header(tile) }
                .unwrap()
                .directed_edge_count();
            for index in 0..count {
                self.set(tile.with_feature_index(u64::from(index)).unwrap(), record);
            }
            self.stamp(tile, last_update);
        }
    }

    fn set(&self, edge: GraphId, record: TrafficSpeed) {
        // SAFETY: Only this test writes the copy, a whole record at a time.
        unsafe { self.writer.update_speed_for_edge(edge, record) }.unwrap();
    }

    fn stamp(&self, tile: GraphId, seconds: u64) {
        // SAFETY: Only this test writes the copy, a whole word at a time.
        unsafe { self.writer.set_last_update(tile, seconds) }.unwrap();
    }

    /// Writes a scenario's records (and its `last_update`, if it has one) over a zeroed extract.
    fn apply(&self, scenario: &Value) {
        self.reset();
        for record in scenario["records"].as_array().unwrap() {
            let bits: u64 = record["value"].as_str().unwrap().parse().unwrap();
            self.set(
                edge_id(record["edge"].as_str().unwrap()),
                TrafficSpeed::from_bits(bits.into()),
            );
        }
        if let Some(seconds) = scenario["last_update"].as_u64() {
            for tile in self.tiles() {
                self.stamp(tile, seconds);
            }
        }
    }
}

impl Drop for Extract {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// `<level>/<tile>/<index>`, as the scenarios name edges.
fn edge_id(name: &str) -> GraphId {
    let parts: Vec<u64> = name.split('/').map(|part| part.parse().unwrap()).collect();
    GraphId::try_from_components(u8::try_from(parts[0]).unwrap(), parts[1], parts[2]).unwrap()
}

fn tiles() -> PathBuf {
    graphtile_fixtures().join("andorra-tiles.tar")
}

/// The config mainline's oracle ran with (its paths are the container's),
/// with control delays off, as mainline costs.
fn config() -> RouterConfig {
    RouterConfig {
        control_delays: ValinorControlDelays::Off,
        ..RouterConfig::from_valhalla_json(
            &std::fs::read_to_string(fixture().join("valhalla.json")).unwrap(),
        )
        .unwrap()
    }
}

/// The router mainline's config describes, over the fixture tiles and an extract.
fn router(extract: &Extract, max_age_secs: Option<u64>) -> Router {
    let mut config = config();
    config.traffic_max_age_secs = max_age_secs;
    Router::open_with_traffic(config, &[tiles()], None, Some(&extract.path)).unwrap()
}

/// The costing a case asks for, if any.
fn costing(case: &Path) -> Option<String> {
    json(&case.join("request.json"))["request"]["costing"]
        .as_str()
        .map(str::to_owned)
}

/// Whether a case's request has no time at all: no `date_time`, on the request or on a
/// location, and no trace times.
fn is_untimed(case: &Path) -> bool {
    let request = &json(&case.join("request.json"))["request"];
    let timed = |list: &str| {
        request[list].as_array().is_some_and(|points| {
            points
                .iter()
                .any(|point| point.get("date_time").is_some() || point.get("time").is_some())
        })
    };
    request.get("date_time").is_none()
        && request.get("durations").is_none()
        && !["locations", "shape", "trace"].into_iter().any(timed)
}

/// Sends a case's request at a time, with the `auto_traffic` costing in place of its own
/// if `traffic` is true, and returns the status and body.
fn send(router: &Router, case: &Path, now: i64, traffic: bool) -> (u16, Vec<u8>) {
    send_edited(router, case, now, |request| {
        if traffic {
            request["costing"] = Value::from("auto_traffic");
        }
    })
}

/// Sends a case's request at a time, after `edit` has changed it.
fn send_edited(
    router: &Router,
    case: &Path,
    now: i64,
    edit: impl FnOnce(&mut Value),
) -> (u16, Vec<u8>) {
    let mut recorded = json(&case.join("request.json"));
    edit(&mut recorded["request"]);
    let target = format!("/{}", recorded["action"].as_str().unwrap());
    let body = serde_json::to_vec(&recorded["request"]).unwrap();
    let response = router
        .handle_at(
            &HttpRequest {
                method: &Method::POST,
                target: target.as_bytes(),
                content_type: None,
                body: &body,
            },
            &|| false,
            jiff::Timestamp::from_second(now).unwrap(),
        )
        .unwrap();
    (response.status.as_u16(), response.body)
}

fn directories(path: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();
    entries
}

/// Verbose `/status` is not implemented (error 107), with or without live traffic.
fn is_verbose_status(case: &Path) -> bool {
    let recorded = json(&case.join("request.json"));
    recorded["action"] == "status" && recorded["request"]["verbose"] == true
}

/// Whether a response is the one mainline gave the case.
fn is_mainlines(case: &Path, status: u16, body: &[u8]) -> bool {
    let meta = json(&case.join("meta.json"));
    if meta["status"].as_u64() != Some(u64::from(status)) {
        return false;
    }
    if case.join("response.bin").exists() {
        let expected =
            Api::decode(std::fs::read(case.join("response.bin")).unwrap().as_slice()).unwrap();
        Api::decode(body).map(without_statistics).ok() == Some(without_statistics(expected))
    } else {
        serde_json::from_slice::<Value>(body).ok() == Some(json(&case.join("response.json")))
    }
}

/// Whether two of the router's responses to a case are the same
/// (PBF bodies as messages, without their latency statistics).
fn same(case: &Path, a: &(u16, Vec<u8>), b: &(u16, Vec<u8>)) -> bool {
    if case.join("response.bin").exists() {
        let message = |body: &[u8]| Api::decode(body).map(without_statistics).ok();
        a.0 == b.0 && message(&a.1) == message(&b.1)
    } else {
        a == b
    }
}

fn scenario(name: &str) -> Value {
    json(&fixture().join("scenarios").join(format!("{name}.json")))
}

#[test]
fn matches_mainline_with_live_traffic() {
    let extract = Extract::new("replay");
    let router = router(&extract, None);
    // The same router without a traffic extract.
    let plain = Router::open(config(), &[tiles()]).unwrap();
    let (mut matched, mut verbose_status) = (0, 0);
    // Cases with another costing than auto, and how many of those mainline's traffic changed.
    let (mut others, mut others_unlike_mainline) = (0, 0);
    // `auto_traffic` requests without a time.
    // (and how many of their answers live traffic changed).
    let (mut untimed, mut untimed_with_traffic) = (0, 0);
    let mut differences = Vec::new();
    for scenario_dir in directories(&fixture().join("cases")) {
        let name = scenario_dir.file_name().unwrap().to_str().unwrap();
        extract.apply(&scenario(name));
        for case in directories(&scenario_dir) {
            let label = format!("{name}/{}", case.file_name().unwrap().to_str().unwrap());
            if is_verbose_status(&case) {
                verbose_status += 1;
                continue;
            }
            let now = json(&case.join("meta.json"))["now"].as_i64().unwrap();

            // As mainline got it, the answer is that of a router without live traffic.
            let unchanged = send(&router, &case, now, false);
            let without_traffic = send(&plain, &case, now, false);
            assert!(
                same(&case, &unchanged, &without_traffic),
                "{label} reads live traffic without asking for it"
            );
            if costing(&case).as_deref() != Some("auto") {
                others += 1;
                if !is_mainlines(&case, unchanged.0, &unchanged.1) {
                    others_unlike_mainline += 1;
                }
                continue;
            }

            // Without a traffic extract, `auto_traffic` is `auto`.
            assert!(
                same(&case, &send(&plain, &case, now, true), &without_traffic),
                "{label} differs between auto and auto_traffic without live traffic"
            );

            // With one, an `auto_traffic` request without a time leaves now
            // (mainline's `auto` without a time reads no live traffic).
            let (status, body) = send(&router, &case, now, true);
            if is_untimed(&case) {
                let leaving_now = send_edited(&router, &case, now, |request| {
                    request["costing"] = Value::from("auto_traffic");
                    request["date_time"] = serde_json::json!({"type": 0});
                });
                assert!(
                    same(&case, &(status, body), &leaving_now),
                    "{label} doesn't leave now"
                );
                untimed += 1;
                if !same(&case, &leaving_now, &without_traffic) {
                    untimed_with_traffic += 1;
                }
                continue;
            }
            // And with a time, `auto_traffic` is mainline's `auto`.
            if is_mainlines(&case, status, &body) {
                matched += 1;
            } else {
                if let Ok(directory) = std::env::var("VALINOR_LIVE_TRAFFIC_DIFFS") {
                    let path = Path::new(&directory).join(label.replace('/', "__"));
                    std::fs::write(path, &body).unwrap();
                }
                differences.push(label);
            }
        }
    }
    eprintln!(
        "{matched} auto_traffic responses match mainline's auto; {} differ; \
         {untimed} without a time leave now ({untimed_with_traffic} see traffic); \
         {others} cases with other costings match a router without live traffic \
         ({others_unlike_mainline} of them differ from mainline, which read it); \
         {verbose_status} are verbose status",
        differences.len()
    );
    assert!(differences.is_empty(), "differences: {differences:#?}");
    assert_eq!(verbose_status, 3);
    assert_eq!(matched, 330);
    assert_eq!(untimed, 47);
    assert!(untimed_with_traffic > 20, "{untimed_with_traffic}");
    assert_eq!(others, 33);
}

/// With any scenario's traffic in the extract (closures included),
/// plain `auto` leaving now gets what mainline answers with no traffic records at all.
#[test]
fn auto_ignores_live_traffic() {
    let extract = Extract::new("auto");
    let router = router(&extract, None);
    let zero = directories(&fixture().join("cases/zero"));
    let mut checked = 0;
    for scenario_dir in directories(&fixture().join("cases")) {
        let name = scenario_dir.file_name().unwrap().to_str().unwrap();
        extract.apply(&scenario(name));
        for case in &zero {
            if costing(case).as_deref() != Some("auto") {
                continue;
            }
            let now = json(&case.join("meta.json"))["now"].as_i64().unwrap();
            let (status, body) = send(&router, case, now, false);
            assert!(
                is_mainlines(case, status, &body),
                "{name}: {} reads live traffic",
                case.display()
            );
            checked += 1;
        }
    }
    eprintln!("{checked} auto responses match mainline's without traffic");
    assert!(checked > 26 * 15, "{checked}");
}

/// A tile handle of the fixture tiles with the extract attached.
fn edge_is_closed(sets: &TileSets, edge: GraphId) -> bool {
    let tile = (&sets).get_handle_for_tile_containing(edge).unwrap();
    tile.live_speed(u32::try_from(edge.feature_index()).unwrap())
        .is_some_and(|live| live.is_completely_closed())
}

#[test]
fn stale_tiles_are_ignored_when_a_maximum_age_is_set() {
    let extract = Extract::new("stale");
    let edge = edge_id("0/3015/1025");
    extract.set(edge, TrafficSpeed::closed());
    let now = 1_796_778_272;

    // Without a maximum age (mainline), a tile is used however old its stamp is, or without one.
    let sets = TileSets::open(&[tiles()])
        .unwrap()
        .with_traffic(&extract.path, None)
        .unwrap();
    sets.set_now(now);
    assert!(edge_is_closed(&sets, edge));
    assert!(sets.has_live_traffic());

    let sets = TileSets::open(&[tiles()])
        .unwrap()
        .with_traffic(&extract.path, Some(600))
        .unwrap();
    sets.set_now(now);
    let tile = (&sets).get_handle_for_tile_containing(edge).unwrap();
    // Never stamped: ignored.
    assert!(!edge_is_closed(&sets, edge));
    assert!(!tile.has_live_traffic());
    // Stamped within the limit: used (the stamp is read again for every record).
    extract.stamp(edge.tile_base_id(), now - 600);
    assert!(edge_is_closed(&sets, edge));
    assert!(tile.has_live_traffic());
    // A second too old: ignored, speeds and closures alike.
    extract.stamp(edge.tile_base_id(), now - 601);
    assert!(!edge_is_closed(&sets, edge));
    assert!(!tile.has_live_traffic());
    // Time passing makes a tile stale; a stamp from a clock ahead of ours is fresh.
    extract.stamp(edge.tile_base_id(), now);
    assert!(edge_is_closed(&sets, edge));
    sets.set_now(now + 601);
    assert!(!edge_is_closed(&sets, edge));
    extract.stamp(edge.tile_base_id(), now + 10_000);
    assert!(edge_is_closed(&sets, edge));
}

#[test]
fn stale_tiles_do_not_change_routes() {
    let extract = Extract::new("stale-routes");
    let scenario = "short_closed_both";
    let case = fixture().join("cases").join(scenario).join("short_current");
    let now = json(&case.join("meta.json"))["now"].as_i64().unwrap();
    let no_traffic = fixture().join("cases/zero/short_current");
    let expected_closed = json(&case.join("response.json"));
    let expected_open = json(&no_traffic.join("response.json"));
    assert_ne!(
        expected_closed["trip"]["summary"],
        expected_open["trip"]["summary"]
    );
    let summary = |router: &Router| {
        let (status, body) = send(router, &case, now, true);
        assert_eq!(status, 200);
        serde_json::from_slice::<Value>(&body).unwrap()["trip"]["summary"].clone()
    };

    extract.apply(&json(
        &fixture().join("scenarios").join(format!("{scenario}.json")),
    ));
    let router = router(&extract, Some(120));
    // Unstamped tiles are stale: the route is the one without traffic.
    assert_eq!(summary(&router), expected_open["trip"]["summary"]);
    // Fresh tiles close the road.
    for tile in extract.tiles() {
        extract.stamp(tile, u64::try_from(now).unwrap() - 60);
    }
    assert_eq!(summary(&router), expected_closed["trip"]["summary"]);
    // And stale again once the writer stops stamping.
    for tile in extract.tiles() {
        extract.stamp(tile, u64::try_from(now).unwrap() - 121);
    }
    assert_eq!(summary(&router), expected_open["trip"]["summary"]);
}

#[test]
fn traffic_stamps_read_the_tiles_by_the_request_rule() {
    let extract = Extract::new("stamps");
    let now = 1_796_778_272;
    // Without a maximum age the stamps never matter, and nothing reads them.
    let sets = TileSets::open(&[tiles()])
        .unwrap()
        .with_traffic(&extract.path, None)
        .unwrap();
    assert_eq!(sets.traffic_max_age(), None);
    assert_eq!(sets.traffic_stamps(now), None);
    assert_eq!(
        TileSets::open(&[tiles()]).unwrap().traffic_stamps(now),
        None
    );

    let sets = TileSets::open(&[tiles()])
        .unwrap()
        .with_traffic(&extract.path, Some(300))
        .unwrap();
    assert_eq!(sets.traffic_max_age(), Some(300));
    let mut all = extract.tiles();
    all.sort_unstable_by_key(GraphId::value);
    assert!(all.len() >= 3, "{all:?}");

    // A reset extract: nothing stamped yet.
    let stamps = sets.traffic_stamps(now).unwrap();
    assert_eq!((stamps.now, stamps.max_age), (now, 300));
    assert_eq!(stamps.tiles, all.len());
    assert!(stamps.stamped.is_empty());
    assert_eq!(
        (stamps.newest, stamps.oldest, stamps.past_max_age),
        (None, None, 0)
    );
    assert_eq!(stamps.newest_age(), None);
    assert!(!stamps.is_stale());

    // One tile at the limit, one a second past it, the rest never written:
    // only stamped tiles count as past the maximum age.
    extract.stamp(all[0], now - 300);
    extract.stamp(all[1], now - 301);
    let stamps = sets.traffic_stamps(now).unwrap();
    assert_eq!(stamps.stamped, all[..2]);
    assert_eq!(stamps.newest, Some(now - 300));
    assert_eq!(stamps.oldest, Some(now - 301));
    assert_eq!(
        (stamps.newest_age(), stamps.oldest_age()),
        (Some(300), Some(301))
    );
    assert_eq!(stamps.past_max_age, 1);
    assert!(!stamps.is_stale());
    // The stamped tiles agree with what a request reads from them.
    sets.set_now(now);
    let fresh = |tile: GraphId| {
        (&sets)
            .get_handle_for_tile_containing(tile)
            .unwrap()
            .has_live_traffic()
    };
    assert!(fresh(all[0]));
    assert!(!fresh(all[1]));
    // Reading the stamped tiles alone (named by any ID in them) gives the same.
    let edge = all[1].with_feature_index(3).unwrap();
    let of = sets.traffic_stamps_of(now, &[all[0], edge]).unwrap();
    assert_eq!(of.tiles, 2);
    assert_eq!(
        (of.stamped, of.newest, of.oldest, of.past_max_age),
        (
            stamps.stamped,
            stamps.newest,
            stamps.oldest,
            stamps.past_max_age
        )
    );
    // A tile the sets don't have is skipped.
    let elsewhere = GraphId::try_from_components(2, 1, 0).unwrap();
    let alone = sets.traffic_stamps_of(now, &[elsewhere, all[0]]).unwrap();
    assert_eq!((alone.tiles, alone.past_max_age), (1, 0));

    // A cycle stamps one tile, then the writer stops: stale a second past the limit.
    extract.stamp(all[2], now - 10);
    assert!(!sets.traffic_stamps(now + 290).unwrap().is_stale());
    let later = sets.traffic_stamps(now + 291).unwrap();
    assert!(later.is_stale());
    assert_eq!(later.past_max_age, 3);
    assert_eq!(later.newest_age(), Some(301));
    // A stamp from a clock ahead of this one is fresh.
    extract.stamp(all[0], now + 60);
    let stamps = sets.traffic_stamps(now).unwrap();
    assert_eq!(stamps.newest_age(), Some(0));
    assert!(!stamps.is_stale());
}

/// What [`TileSets::traffic_stamps`] and [`TileSets::traffic_stamps_of`] cost over a whole
/// planet's extract.
///
/// `VALINOR_PLANET_TILES` names a planet `build_extract` tarball and `VALINOR_PLANET_TRAFFIC`
/// a traffic extract made for it (`valinor-live-traffic-conflate --create-extract`),
/// whose stamps this test overwrites. Run it with `--release --ignored --nocapture`.
#[test]
#[ignore = "needs a planet's tiles and traffic extract"]
fn traffic_stamps_cost_on_a_planet() {
    let (Some(tiles), Some(traffic)) = (
        std::env::var_os("VALINOR_PLANET_TILES"),
        std::env::var_os("VALINOR_PLANET_TRAFFIC"),
    ) else {
        panic!("set VALINOR_PLANET_TILES and VALINOR_PLANET_TRAFFIC");
    };
    let sets = TileSets::open(&[PathBuf::from(tiles)])
        .unwrap()
        .with_traffic(Path::new(&traffic), Some(300))
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Stamp one tile in 400, as a regional conflator stamps the tiles it writes,
    // and clear the rest.
    let writer = TrafficTileProvider::new_mutable(Path::new(&traffic)).unwrap();
    for (i, &tile) in writer.tile_ids().enumerate() {
        let stamp = if i % 400 == 0 { now - 10 } else { 0 };
        // SAFETY: Only this test writes the extract, a whole word at a time.
        unsafe { writer.set_last_update(tile, stamp) }.unwrap();
    }
    let mut stamped = Vec::new();
    for run in 0..5 {
        let started = std::time::Instant::now();
        let stamps = sets.traffic_stamps(now).unwrap();
        let took = started.elapsed();
        assert_eq!(stamps.past_max_age, 0);
        println!(
            "full read {run}: {} tiles, {} stamped, in {:.2} ms",
            stamps.tiles,
            stamps.stamped.len(),
            took.as_secs_f64() * 1e3
        );
        stamped = stamps.stamped;
    }
    for run in 0..5 {
        let started = std::time::Instant::now();
        let stamps = sets.traffic_stamps_of(now, &stamped).unwrap();
        let took = started.elapsed();
        assert_eq!(stamps.stamped, stamped);
        println!(
            "stamped tiles alone {run}: {} tiles in {:.3} ms",
            stamps.tiles,
            took.as_secs_f64() * 1e3
        );
    }
}

#[test]
fn extracts_for_other_tiles_are_refused() {
    let extract = Extract::new("mismatch");
    // Another tile's traffic tile in this tile's place: shrink the count in the header by
    // rewriting the extract's bytes (the writer has no call for it, by design).
    let tile = extract.tiles()[0];
    let mut bytes = std::fs::read(&extract.path).unwrap();
    let sets = TileSets::open(&[tiles()]).unwrap();
    let expected = (&sets)
        .get_handle_for_tile_containing(tile)
        .unwrap()
        .header()
        .directed_edge_count();
    // Find the header: the tile ID, then `last_update`, then the count and the version.
    let needle: Vec<u8> = [
        tile.value().to_le_bytes(),
        0_u64.to_le_bytes(),
        (u64::from(expected) | (3 << 32)).to_le_bytes(),
    ]
    .concat();
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap();
    bytes[at + 16..at + 20].copy_from_slice(&(expected - 1).to_le_bytes());
    let other = extract.directory.join("other.tar");
    std::fs::write(&other, &bytes).unwrap();
    let error = TileSets::open(&[tiles()])
        .unwrap()
        .with_traffic(&other, None)
        .err()
        .unwrap();
    assert!(
        matches!(
            error,
            crate::OpenError::TrafficMismatch { expected: e, found, .. }
                if e == expected && found == expected - 1
        ),
        "{error}"
    );
}

/// The local date and time in Andorra `minutes` after `now` (cut to the minute, as the
/// router cuts it), as a request writes it.
fn andorra_time(now: i64, minutes: i64) -> String {
    let zone = jiff::tz::TimeZone::get("Europe/Andorra").unwrap();
    let local = zone.to_datetime(jiff::Timestamp::from_second(now - now.rem_euclid(60)).unwrap());
    local
        .checked_add(jiff::Span::new().minutes(minutes))
        .unwrap()
        .strftime("%Y-%m-%dT%H:%M")
        .to_string()
}

#[test]
fn live_closures_apply_within_a_day_of_now() {
    const HOUR: i64 = 60;
    // Minutes from now, and whether closures apply to a request at that time.
    const TIMES: [(i64, bool); 9] = [
        (0, true),
        (23 * HOUR, true),
        (-23 * HOUR, true),
        (24 * HOUR, true),
        (-24 * HOUR, true),
        (24 * HOUR + 1, false),
        (-24 * HOUR - 1, false),
        (25 * HOUR, false),
        (-25 * HOUR, false),
    ];
    let extract = Extract::new("closure-window");
    let scenario = "short_closed_both";
    extract.apply(&self::scenario(scenario));
    let router = router(&extract, None);
    let cases = fixture().join("cases").join(scenario);
    let now = json(&cases.join("short_current/meta.json"))["now"]
        .as_i64()
        .unwrap();
    let length = |response: &(u16, Vec<u8>)| {
        assert_eq!(response.0, 200);
        serde_json::from_slice::<Value>(&response.1).unwrap()["trip"]["summary"]["length"]
            .as_f64()
            .unwrap()
    };
    let seconds = |response: &(u16, Vec<u8>)| {
        serde_json::from_slice::<Value>(&response.1).unwrap()["trip"]["summary"]["time"]
            .as_f64()
            .unwrap()
    };

    // A route past the closure, one from it (which Loki moves off it), and a trace along it.
    let mut checks = 0;
    for name in [
        "short_current",
        "short_origin_on_closed_current",
        "short_destination_on_closed_current",
        "short_trace_route_map_snap_current",
    ] {
        let case = cases.join(name);
        let is_trace = name.contains("trace");
        // The request's time as `date_time` of each type, and on a location alone.
        for kind in [Some(1), Some(2), Some(3), None] {
            if is_trace && kind.is_none() {
                continue;
            }
            for (minutes, applies) in TIMES {
                let time = andorra_time(now, minutes);
                let at = |costing: &str| {
                    send_edited(&router, &case, now, |request| {
                        request["costing"] = Value::from(costing);
                        if let Some(kind) = kind {
                            request["date_time"] = serde_json::json!({"type": kind, "value": time});
                        } else {
                            request.as_object_mut().unwrap().remove("date_time");
                            request["locations"][0]["date_time"] = Value::from(time.as_str());
                        }
                    })
                };
                let (with, without) = (at("auto_traffic"), at("auto"));
                assert_eq!(
                    with != without,
                    applies,
                    "{name}, type {kind:?}, {minutes} minutes from now"
                );
                checks += 1;
                // A trip that leaves at the window's edge runs past it,
                // and keeps the closure to its end.
                if name == "short_current" && kind == Some(1) && minutes == 24 * HOUR {
                    assert!(seconds(&with) > 60.0);
                    assert!(length(&with) > length(&without));
                }
            }
        }
    }
    assert_eq!(checks, 3 * 4 * 9 + 3 * 9);

    // A request that ignores closures takes the closed road at any time.
    let case = cases.join("short_ignore_closures_current");
    let open = length(&send(&router, &case, now, false));
    for (minutes, _) in TIMES {
        let ignoring = send_edited(&router, &case, now, |request| {
            request["costing_options"]["auto_traffic"] = request["costing_options"]["auto"].take();
            request["costing"] = Value::from("auto_traffic");
            request["date_time"] =
                serde_json::json!({"type": 1, "value": andorra_time(now, minutes)});
        });
        assert!((length(&ignoring) - open).abs() < 1e-9, "{minutes}");
    }
}

/// Modelled congestion ("Modelled congestion" in `docs/routing.md`) fills in only where live
/// traffic has no record: an edge with a record keeps the record's numbers, unknown ones too,
/// and a costing that doesn't read live traffic gets the model's whatever the extract holds.
#[test]
fn a_live_record_s_congestion_stands_and_the_model_fills_in_where_there_is_none() {
    let extract = Extract::new("modelled");
    // Valinor's own defaults: control delays by movement, which the model reads.
    let router = Router::open_with_traffic(
        RouterConfig::default(),
        &[tiles()],
        None,
        Some(&extract.path),
    )
    .unwrap();
    let now: i64 = 1_796_778_272;
    let congestion = |costing: &str| -> Vec<u64> {
        let body = serde_json::json!({
            "costing": costing,
            "locations": [{"lat": 42.5078, "lon": 1.5211}, {"lat": 42.5355, "lon": 1.583}],
            "date_time": {"type": 1, "value": andorra_time(now, 0)},
            "format": "osrm",
            "filters": {"action": "include", "attributes": ["shape_attributes.congestion"]},
        });
        let response = router
            .handle_at(
                &HttpRequest {
                    method: &Method::POST,
                    target: b"/route",
                    content_type: None,
                    body: body.to_string().as_bytes(),
                },
                &|| false,
                jiff::Timestamp::from_second(now).unwrap(),
            )
            .unwrap();
        assert_eq!(response.status.as_u16(), 200, "{costing}");
        serde_json::from_slice::<Value>(&response.body).unwrap()["routes"][0]["legs"][0]
            ["annotation"]["congestion"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_u64().unwrap())
            .collect()
    };

    // No records: the controls on the way are the model's, with or without live traffic.
    let modelled = congestion("auto");
    assert!(modelled.iter().any(|value| *value > 0));
    assert!(modelled.contains(&0));
    assert_eq!(congestion("auto_traffic"), modelled);

    // A slow record without a congestion value on every edge: unknown, as the record says,
    // though the speed is well below the road's and the controls are still charged.
    let speed = SpeedValue::try_new(20).unwrap();
    let stamp = u64::try_from(now).unwrap();
    extract.fill(TrafficSpeed::single_speed(speed, None), stamp);
    let unknown = congestion("auto_traffic");
    assert!(!unknown.is_empty());
    assert!(unknown.iter().all(|value| *value == 0), "{unknown:?}");

    // And one with a value: the record's, on every segment.
    let value = CongestionValue::try_new(12).unwrap();
    extract.fill(TrafficSpeed::single_speed(speed, Some(value)), stamp);
    let live = congestion("auto_traffic");
    assert!(live.iter().all(|value| *value == 12), "{live:?}");

    // `auto` doesn't read the extract, so its numbers are the model's throughout.
    assert_eq!(congestion("auto"), modelled);
}
