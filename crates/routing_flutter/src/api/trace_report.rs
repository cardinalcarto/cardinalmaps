//! What Dart calls to measure a driving navigation session for traffic priors
//! (Part 1 of `valinor/docs/traffic-priors-from-traces.md`): a [`TraceMeasurement`] per
//! session, which matches each fix for navigation and measures it in the same call, and at
//! the end gives the upload's JSON.
//!
//! The measurement itself is [`crate::trace`]'s; this is its bridge, and the one place that
//! reads the router's tiles for it.

use super::directions::NavigableRoute;
use super::matching::{self, MatchedPosition};
use super::navigation::{NavLocation, NavigationMode};
use super::router::OfflineRouter;
use crate::trace::answer::Answer;
use crate::trace::coverage::{CoverageCache, TileCoverage};
use crate::trace::graph::Tiles;
use crate::trace::measure::{Counted, Measurement};
use flutter_rust_bridge::frb;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use valhalla_graphtile::graph_tile::BuildId;
use valinor_trace_report::rows::{
    MAX_CONTROL_COUNT, MAX_ROW_METRES, MAX_ROW_QUEUED_SECONDS, MAX_ROW_SECONDS,
};
use valinor_trace_report::upload::{MAX_CONTROL_ROWS, MAX_SPEED_ROWS};
use valinor_trace_report::{
    ControlApproach, ControlKey, EdgeDrive, Pace, RoutingRelease, SessionTotals, SpeedKey, TileId,
};

/// Why a measurement couldn't start.
pub struct TraceReportError {
    /// A description for logs.
    pub message: String,
}

/// The measurement of one driving navigation session. Opaque to Dart.
///
/// Calls take `&mut self`, so flutter_rust_bridge runs them one at a time; like navigation's,
/// they run on its worker pool, and Dart awaits each before the next.
#[frb(opaque)]
pub struct TraceMeasurement {
    release: RoutingRelease,
    /// Where coverage is cached (see `trace::coverage`).
    cache_dir: PathBuf,
    /// The build of the tiles the session is measured on, from the first match.
    build: Option<BuildId>,
    /// None once finished, or stopped because the tiles changed build.
    measurement: Option<Measurement>,
}

impl TraceMeasurement {
    /// Starts measuring a session of `route` on the tiles of `routing_release` (its name, as
    /// in `routing/<name>/`), caching coverage under `cache_dir`. The session started at
    /// `started_ms` (milliseconds since the epoch): fixes from before then, such as free
    /// drive's still in navigation's window, are matched with but not measured. No road near
    /// one of the route's waypoints counts (see `trace::measure`, "Stops"), whatever
    /// navigation later says of them: give the route the trip started with, not a reroute,
    /// whose first waypoint is wherever the car was.
    ///
    /// Fails if `routing_release` isn't a release's name.
    #[frb(sync)]
    pub fn start(
        routing_release: String,
        cache_dir: String,
        started_ms: i64,
        route: &NavigableRoute,
    ) -> Result<TraceMeasurement, TraceReportError> {
        let release = routing_release
            .parse::<RoutingRelease>()
            .map_err(|e| TraceReportError {
                message: e.to_string(),
            })?;
        Ok(Self {
            release,
            cache_dir: PathBuf::from(cache_dir),
            build: None,
            measurement: Some(Measurement::new(
                started_ms,
                route
                    .route
                    .waypoints
                    .iter()
                    .map(|w| (w.coordinate.lng, w.coordinate.lat))
                    .collect(),
            )),
        })
    }

    /// Whether the session is still being measured: not finished, and its tiles haven't
    /// changed build.
    #[frb(sync)]
    pub fn is_measuring(&self) -> bool {
        self.measurement.is_some()
    }

    /// Where the last of `fixes` (the recent fixes, oldest first) was, matched by `router` for
    /// a car as [`OfflineRouter::match_position`] matches it, with the same one match also
    /// measured. Local time is `utc_offset_seconds` ahead of UTC.
    ///
    /// If the tiles' build changed since the session's first match (a new routing release
    /// arrived), the session stops being measured: its edges no longer mean anything.
    ///
    /// # Performance
    ///
    /// One `trace_attributes` call, as navigation makes anyway, with a few more attributes;
    /// a second only after a gap in the fixes over 10 s, which navigation's window starts over
    /// after (see `trace::measure`'s "Gaps").
    pub fn match_position(
        &mut self,
        router: &OfflineRouter,
        fixes: Vec<NavLocation>,
        utc_offset_seconds: i32,
    ) -> Option<MatchedPosition> {
        if fixes.is_empty() {
            return None;
        }
        let inner = router.inner();
        let response = inner.trace_attributes(&matching::match_body(
            NavigationMode::Driving,
            false,
            &fixes,
        ));
        let answer = matching::parse_answer(response.status.as_u16(), &response.body);
        let matched = answer.as_ref().and_then(matching::last_match);

        let build = inner.tiles().build_id();
        if *self.build.get_or_insert(build) != build {
            self.measurement = None;
        }
        let Some(measurement) = self.measurement.as_mut() else {
            return matched;
        };
        let graph = Tiles(inner.tiles());
        match measurement.bridge_from(&fixes) {
            Some(before) => {
                let bridged: Vec<NavLocation> = core::iter::once(before).chain(fixes).collect();
                let response = inner.trace_attributes(&matching::match_body(
                    NavigationMode::Driving,
                    false,
                    &bridged,
                ));
                let answer = matching::parse_answer(response.status.as_u16(), &response.body)
                    .as_ref()
                    .and_then(Answer::of);
                measurement.observe(&graph, &bridged, answer.as_ref(), utc_offset_seconds);
            }
            None => {
                let answer = answer.as_ref().and_then(Answer::of);
                measurement.observe(&graph, &fixes, answer.as_ref(), utc_offset_seconds);
            }
        }
        matched
    }

    /// Ends the session: the upload's JSON for `POST /v1/trace-report`, or none if nothing
    /// counted (or the session stopped being measured, or was finished before).
    ///
    /// The cells are chosen here, from `router`'s tiles, whose counts are cached under the
    /// measurement's directory; a cache that can't be written is only slower next time.
    ///
    /// # Performance
    ///
    /// Counting a tile not cached reads it whole, and the 1° and 4° tiles over it: up to a few
    /// hundred milliseconds on a phone the first time a session drives in a region.
    pub fn finish(&mut self, router: &OfflineRouter) -> Option<String> {
        let measurement = self.measurement.take()?;
        let inner = router.inner();
        let build = inner.tiles().build_id();
        if self.build.is_some_and(|b| b != build) {
            return None;
        }
        let counted = measurement.finish();
        if counted.drives.is_empty() && counted.approaches.is_empty() {
            return None;
        }
        let mut cache = CoverageCache::load(&self.cache_dir, self.release, build);
        let tiles = counted
            .drives
            .iter()
            .map(|d| d.place.tile)
            .chain(counted.approaches.iter().map(|a| a.place.tile))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|tile| (tile, cache.tile(&inner.tiles(), tile).cloned()))
            .collect();
        // The cache only saves recounting; failing to write it loses nothing.
        let _ = cache.save();
        let upload = totals(&counted, &tiles).finish(self.release).ok()?;
        serde_json::to_string(&upload).ok()
    }
}

/// The session's totals: each counted drive and approach under the cell its tile's coverage
/// gives it (from `tiles`), and none in a tile without coverage.
///
/// A row is capped at its bounds, so one over-full row can't spoil the whole upload: a drive
/// or approach that would take its row past a bound (a row's 2 hours, say, when the hour of
/// daylight saving time's end repeats) is left out, and the row keeps what came before it.
/// So are new rows past an upload's most.
fn totals(counted: &Counted, tiles: &BTreeMap<TileId, Option<TileCoverage>>) -> SessionTotals {
    let coverage = |tile| tiles.get(&tile).and_then(Option::as_ref);
    let mut totals = SessionTotals::new();
    let mut speed: HashMap<SpeedKey, (f64, f64)> = HashMap::new();
    for drive in &counted.drives {
        let Some(cell) =
            coverage(drive.place.tile).and_then(|c| c.class_cell(drive.place, drive.class))
        else {
            continue;
        };
        let drive = EdgeDrive {
            cell,
            class: drive.class,
            default_kph: drive.default_kph,
            hour_of_week: drive.hour_of_week,
            metres: drive.metres,
            moving_seconds: drive.moving_seconds,
        };
        // A drive past a row's own bounds (hours along one edge) can't be counted.
        let Ok(pace) = Pace::censored(drive.metres, drive.moving_seconds, drive.default_kph) else {
            continue;
        };
        let key = SpeedKey {
            cell,
            class: drive.class,
            default_kph: drive.default_speed(),
            hour_of_week: drive.hour_of_week,
            pace_bin: pace.bin,
        };
        if !speed.contains_key(&key) && speed.len() >= MAX_SPEED_ROWS {
            continue;
        }
        let (metres, seconds) = speed.get(&key).copied().unwrap_or_default();
        let (metres, seconds) = (metres + drive.metres, seconds + pace.seconds);
        if metres > f64::from(MAX_ROW_METRES) || seconds > f64::from(MAX_ROW_SECONDS) {
            continue;
        }
        if totals.add_drive(drive).is_ok() {
            speed.insert(key, (metres, seconds));
        }
    }
    let mut control: HashMap<ControlKey, (u32, f64)> = HashMap::new();
    for approach in &counted.approaches {
        let Some(cell) = coverage(approach.place.tile)
            .and_then(|c| c.control_cell(approach.place, approach.control))
        else {
            continue;
        };
        let key = ControlKey {
            cell,
            control: approach.control,
            movement: approach.movement,
            hour_of_week: approach.hour_of_week,
        };
        if !control.contains_key(&key) && control.len() >= MAX_CONTROL_ROWS {
            continue;
        }
        let (count, queued) = control.get(&key).copied().unwrap_or_default();
        let (count, queued) = (count + 1, queued + approach.queued_seconds);
        if count > MAX_CONTROL_COUNT || queued > f64::from(MAX_ROW_QUEUED_SECONDS) {
            continue;
        }
        // An approach queued past its own bound (ten minutes) is left out.
        if totals
            .add_approach(ControlApproach {
                cell,
                control: approach.control,
                movement: approach.movement,
                hour_of_week: approach.hour_of_week,
                queued_seconds: approach.queued_seconds,
            })
            .is_ok()
        {
            control.insert(key, (count, queued));
        }
    }
    totals
}

#[cfg(test)]
mod tests {
    //! Simulated drives over Andorra's fixture tiles, matched and measured as navigation
    //! does it, but for the window's length: a fix a second, each with the 30 fixes before
    //! it, where navigation's window is 300 s, which takes this test ten times as long.

    use super::*;
    use crate::api::directions::{DirectionsAdapter, DirectionsPoint, DistanceUnits};
    use crate::api::navigation::{LocationSimulation, SimulationBias, meters_between};
    use valinor_trace_report::{Cell, CellSize, ValidUpload};

    fn tiles() -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../valinor/valhalla-graphtile/fixtures/andorra-tiles.tar")
            .to_string_lossy()
            .into_owned()
    }

    /// A fresh directory for a test's coverage cache.
    fn cache_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "routing-flutter-trace-{test}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Fixes a second apart along the car's route from `from` to `to` at `speed` m/s, from
    /// `start_ms`, each claiming 5 m of accuracy, the route's length, and the route.
    fn drive(
        router: &OfflineRouter,
        from: DirectionsPoint,
        to: DirectionsPoint,
        speed: f64,
        start_ms: i64,
    ) -> (Vec<NavLocation>, f64, NavigableRoute) {
        let adapter = DirectionsAdapter::valhalla(
            "offline:route".into(),
            "auto".into(),
            0,
            "en-US".into(),
            DistanceUnits::Kilometers,
            false,
        )
        .ok()
        .unwrap();
        let request = adapter.request(from, to).ok().unwrap();
        let response = router.route(request.body);
        assert_eq!(response.status, 200);
        let route = adapter
            .parse(response.body)
            .ok()
            .unwrap()
            .swap_remove(0)
            .navigable;
        let line = &route.route.geometry;
        let length: f64 = line
            .windows(2)
            .map(|w| meters_between(w[0].lat, w[0].lng, w[1].lat, w[1].lng))
            .sum();
        let mut simulation =
            LocationSimulation::new(&route, Some(speed), SimulationBias::None, 0.0)
                .ok()
                .unwrap();
        let mut fixes = Vec::new();
        while !simulation.is_finished() {
            let mut fix = simulation.advance();
            fix.horizontal_accuracy = 5.0;
            fix.timestamp_ms = start_ms + 1000 * fixes.len() as i64;
            fixes.push(fix);
        }
        (fixes, length, route)
    }

    /// From the west of Andorra la Vella to Encamp, over its arterials.
    fn across_andorra(router: &OfflineRouter) -> (Vec<NavLocation>, f64, NavigableRoute) {
        drive(
            router,
            DirectionsPoint {
                lat: 42.5078,
                lng: 1.5211,
            },
            DirectionsPoint {
                lat: 42.5355,
                lng: 1.583,
            },
            12.0,
            // Monday 2026-11-30 08:00 UTC.
            1_795_996_800_000 + 8 * 3_600_000,
        )
    }

    /// Feeds `fixes` to `measurement` as navigation would.
    fn measure(router: &OfflineRouter, measurement: &mut TraceMeasurement, fixes: &[NavLocation]) {
        for end in 1..=fixes.len() {
            let window = fixes[end.saturating_sub(30)..end].to_vec();
            let matched = measurement.match_position(router, window, 3600);
            // Navigation's match, as `OfflineRouter::match_position` gives it.
            assert_eq!(
                matched,
                router.match_position(
                    NavigationMode::Driving,
                    false,
                    fixes[end.saturating_sub(30)..end].to_vec()
                ),
            );
        }
    }

    #[test]
    fn a_drive_is_measured_and_uploaded() {
        let router = OfflineRouter::open(vec![tiles()], None).ok().unwrap();
        let (fixes, length, route) = across_andorra(&router);
        let dir = cache_dir("upload");
        let mut measurement = TraceMeasurement::start(
            "2026-11-11".into(),
            dir.to_string_lossy().into_owned(),
            0,
            &route,
        )
        .ok()
        .unwrap();
        measure(&router, &mut measurement, &fixes);
        let m = measurement.measurement.as_ref().unwrap();
        // The odometer follows the matched path, which is the route: `distance_along_edge`
        // is read as a fraction of the whole edge.
        let odo = m.odometer();
        assert!(
            (odo - length).abs() < 0.03 * length,
            "{odo} m driven of {length} m"
        );
        // Most of the route, less the trims, is whole edges that count.
        let counted: f64 = m.counted().drives.iter().map(|d| d.metres).sum();
        assert!(counted > 0.6 * (length - 600.0), "{counted} of {length}");
        assert!(counted <= length - 600.0 + 1.0, "{counted} of {length}");
        for drive in &m.counted().drives {
            // The simulation keeps to 12 m/s, near the default speeds of Andorra's arterials,
            // so no drive's time is far from its default time.
            let default_seconds = drive.metres * 3.6 / f64::from(drive.default_kph.get());
            let ratio = drive.moving_seconds / default_seconds;
            assert!(ratio > 0.2 && ratio < 5.0, "{ratio}: {drive:?}");
        }

        let json = measurement.finish(&router).unwrap();
        let upload = ValidUpload::from_json(json.as_bytes()).ok().unwrap();
        assert!(!upload.speed_rows().is_empty());
        let reported: u32 = upload.speed_rows().iter().map(|r| r.metres).sum();
        assert!(
            f64::from(reported) <= counted + 1.0,
            "{reported} of {counted}"
        );
        // Every row is in Andorra's tiles, and its hour is Monday 09:00 local (UTC+1).
        for row in upload.speed_rows() {
            assert_eq!(row.hour_of_week.into_inner(), 24 + 9, "{row:?}");
            assert!(
                [762_485, 762_486, 763_925, 763_926, 763_927]
                    .contains(&row.cell.tile().into_inner()),
                "{row:?}"
            );
        }
        // No identifier, no time, no place but cells: only the upload's keys.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "control_rows",
                "routing_release",
                "schema_version",
                "speed_rows"
            ]
        );
        // The coverage was cached for the release.
        assert!(dir.join("2026-11-11.json").exists());
        // Finished: nothing more.
        assert!(!measurement.is_measuring());
        assert_eq!(measurement.finish(&router), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_row_past_its_bounds_is_capped_and_the_rest_uploads() {
        use crate::trace::graph::Place;
        use crate::trace::measure::{CountedApproach, CountedDrive};
        use core::num::NonZeroU8;
        use valinor_trace_report::{Control, DistrictIndex, HourOfWeek, Movement, RoadClass};

        let place = Place {
            tile: TileId::try_new(762_485).unwrap(),
            district: DistrictIndex::try_new(0).unwrap(),
        };
        let full = serde_json::json!({
            "metres": vec![1e6_f64; 8], "named_roads": vec![100; 8], "signals": 100, "stop_signs": 100,
        });
        let coverage: TileCoverage = serde_json::from_value(serde_json::json!({
            "districts": vec![full.clone(); 16], "tile": full,
        }))
        .unwrap();
        let tiles = BTreeMap::from([(place.tile, Some(coverage))]);
        let hour = HourOfWeek::try_new(9).unwrap();
        // The hour daylight saving time ends repeats: 2 hours and a half of slow driving in
        // one key, past a row's 2 hours.
        let slow = CountedDrive {
            place,
            class: RoadClass::Residential,
            default_kph: NonZeroU8::new(36).unwrap(),
            hour_of_week: hour,
            metres: 3000.0,
            moving_seconds: 1800.0,
        };
        let other = CountedDrive {
            class: RoadClass::Primary,
            ..slow
        };
        let approach = CountedApproach {
            place,
            control: Control::Signal,
            movement: Movement::Left,
            hour_of_week: hour,
            queued_seconds: 500.0,
        };
        let counted = Counted {
            drives: [vec![slow; 5], vec![other]].concat(),
            approaches: vec![approach; 20],
        };
        let upload = totals(&counted, &tiles)
            .finish("2026-11-11".parse().unwrap())
            .ok()
            .unwrap();
        let rows: Vec<(RoadClass, u32)> = upload
            .speed_rows()
            .iter()
            .map(|r| (r.class, r.seconds))
            .collect();
        // Four of the five fit; the other class's row is whole.
        assert_eq!(
            rows,
            [(RoadClass::Primary, 1800), (RoadClass::Residential, 7200)]
        );
        // 14 approaches of 500 s fit in a row's 7200 s.
        let control = upload
            .control_rows()
            .iter()
            .map(|r| (r.count, r.queued_seconds));
        assert_eq!(control.collect::<Vec<_>>(), [(14, 7000)]);
    }

    #[test]
    fn a_short_session_uploads_nothing() {
        let router = OfflineRouter::open(vec![tiles()], None).ok().unwrap();
        let (fixes, _, route) = across_andorra(&router);
        let dir = cache_dir("short");
        let mut measurement = TraceMeasurement::start(
            "2026-11-11".into(),
            dir.to_string_lossy().into_owned(),
            0,
            &route,
        )
        .ok()
        .unwrap();
        // 40 s at 12 m/s: within the trims.
        measure(&router, &mut measurement, &fixes[..40]);
        assert_eq!(measurement.finish(&router), None);
        // Nothing counted: nothing counted, nothing cached.
        assert!(!dir.exists());
    }

    #[test]
    fn a_release_name_is_needed() {
        let router = OfflineRouter::open(vec![tiles()], None).ok().unwrap();
        let (_, _, route) = across_andorra(&router);
        let error = TraceMeasurement::start("latest".into(), "/tmp".into(), 0, &route)
            .err()
            .unwrap();
        assert!(error.message.contains("latest"), "{}", error.message);
    }

    #[test]
    fn coverage_counts_road_and_controls_and_is_cached() {
        let router = OfflineRouter::open(vec![tiles()], None).ok().unwrap();
        let tiles = router.inner().tiles();
        let build = tiles.build_id();
        let dir = cache_dir("coverage");
        let release: RoutingRelease = "2026-11-11".parse().unwrap();
        // Andorra la Vella's tile.
        let place = crate::trace::graph::Place::of(1.5211, 42.5078).unwrap();
        let mut cache = CoverageCache::load(&dir, release, build);
        let coverage = cache.tile(&tiles, place.tile).cloned().unwrap();
        // Its residential streets, primary roads (level 0), and secondary ones (level 1)
        // are all counted, and its signals.
        let json = serde_json::to_value(&coverage).unwrap();
        let tile = &json["tile"];
        let metres = |class: valinor_trace_report::RoadClass| {
            let i = valinor_trace_report::RoadClass::ALL
                .iter()
                .position(|c| *c == class)
                .unwrap();
            (
                tile["metres"][i].as_f64().unwrap(),
                tile["named_roads"][i].as_u64().unwrap(),
            )
        };
        use valinor_trace_report::RoadClass as C;
        for class in [C::Primary, C::Secondary, C::Residential] {
            let (m, named) = metres(class);
            assert!(m > 1000.0 && named >= 1, "{class:?}: {m} m, {named} named");
        }
        let districts: f64 = (0..16)
            .map(|d| json["districts"][d]["metres"][6].as_f64().unwrap())
            .sum();
        assert!((districts - metres(C::Residential).0).abs() < 1e-6);
        // The tile holds the most signals of Andorra's.
        assert!(tile["signals"].as_u64().unwrap() > 0, "{tile}");
        // A cell is chosen by the counts.
        let cell = coverage.class_cell(place, C::Residential);
        assert!(
            matches!(cell, Some(Cell::Tile(_) | Cell::District(..)) | None),
            "{cell:?}"
        );
        // Cached: a second load reads the file, without the tiles.
        cache.save().unwrap();
        let mut again = CoverageCache::load(&dir, release, build);
        let empty = valhalla_graphtile::tile_provider::DirectoryGraphTileProvider::new(
            dir.clone(),
            core::num::NonZeroUsize::new(1).unwrap(),
        );
        assert_eq!(again.tile(&empty, place.tile), Some(&coverage));
        // Another release's file is dropped when this one is saved, and another build's
        // file isn't used.
        let other: RoutingRelease = "2026-12-01".parse().unwrap();
        let mut next = CoverageCache::load(&dir, other, build);
        assert!(next.tile(&tiles, place.tile).is_some());
        next.save().unwrap();
        assert!(!dir.join("2026-11-11.json").exists());
        assert!(dir.join("2026-12-01.json").exists());
        let mut rebuilt = CoverageCache::load(
            &dir,
            other,
            valhalla_graphtile::graph_tile::BuildId::new(build.value().wrapping_add(1)),
        );
        assert_eq!(rebuilt.tile(&empty, place.tile), None);
        // A tile that isn't on the phone has no coverage, and no rows.
        let far = Cell::containing(10.0, 10.0, CellSize::Tile).unwrap().tile();
        assert_eq!(cache.tile(&tiles, far), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `inner`'s tiles but `hidden`: a phone whose download stops at it.
    struct Hiding<'a, P> {
        inner: &'a P,
        hidden: valhalla_graphtile::GraphId,
    }

    impl<P: valhalla_graphtile::tile_provider::GraphTileProvider>
        valhalla_graphtile::tile_provider::GraphTileProvider for Hiding<'_, P>
    {
        type TileHandle = P::TileHandle;

        fn with_tile_containing<F, T>(
            &self,
            graph_id: valhalla_graphtile::GraphId,
            process: F,
        ) -> Result<T, valhalla_graphtile::tile_provider::GraphTileProviderError>
        where
            F: FnOnce(&valhalla_graphtile::graph_tile::GraphTileView) -> T,
        {
            if graph_id.tile_base_id() == self.hidden {
                return Err(
                    valhalla_graphtile::tile_provider::GraphTileProviderError::TileNotAvailable(
                        graph_id,
                    ),
                );
            }
            self.inner.with_tile_containing(graph_id, process)
        }

        fn get_handle_for_tile_containing(
            &self,
            graph_id: valhalla_graphtile::GraphId,
        ) -> Result<Self::TileHandle, valhalla_graphtile::tile_provider::GraphTileProviderError>
        {
            if graph_id.tile_base_id() == self.hidden {
                return Err(
                    valhalla_graphtile::tile_provider::GraphTileProviderError::TileNotAvailable(
                        graph_id,
                    ),
                );
            }
            self.inner.get_handle_for_tile_containing(graph_id)
        }

        fn contains_tile(
            &self,
            graph_id: valhalla_graphtile::GraphId,
        ) -> Result<bool, valhalla_graphtile::tile_provider::GraphTileProviderError> {
            Ok(graph_id.tile_base_id() != self.hidden && self.inner.contains_tile(graph_id)?)
        }
    }

    #[test]
    fn a_tile_whose_approaches_cant_all_be_read_has_no_coverage() {
        use valhalla_graphtile::tile_provider::GraphTileProvider as _;
        let router = OfflineRouter::open(vec![tiles()], None).ok().unwrap();
        let tiles = router.inner().tiles();
        let build = tiles.build_id();
        let release: RoutingRelease = "2026-11-11".parse().unwrap();
        // Andorra la Vella's tile, at 42.5° N: roads cross into the tile south of it, so
        // some of its intersections' approaches start there.
        let place = crate::trace::graph::Place::of(1.5211, 42.5078).unwrap();
        let south = crate::trace::graph::Place::of(1.5211, 42.49).unwrap();
        assert_ne!(place.tile, south.tile);
        let south_tile = valhalla_graphtile::GraphId::try_from_components(
            2,
            u64::from(south.tile.into_inner()),
            0,
        )
        .unwrap();
        assert!(tiles.contains_tile(south_tile).unwrap());
        let hiding = Hiding {
            inner: &tiles,
            hidden: south_tile,
        };
        // Without the tile south of it, its controls aren't all known: no coverage, and
        // nothing cached, so it's counted once the neighbour is downloaded.
        let dir = cache_dir("coverage-unread");
        let mut cache = CoverageCache::load(&dir, release, build);
        assert_eq!(cache.tile(&hiding, place.tile), None);
        cache.save().unwrap();
        let mut later = CoverageCache::load(&dir, release, build);
        assert!(later.tile(&tiles, place.tile).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
