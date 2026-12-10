//! Whole cycles over the workspace's fixture tiles (Andorra), with synthetic documents.
//!
//! The stations are made up: points placed along one carriageway of the CG-1,
//! found by walking the graph, with mileposts in kilometers from the walk's start.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::GraphTileView;
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::{
    DirectoryGraphTileProvider, GraphTileProvider, GraphTileProviderError, TrafficTileProvider,
};
use valhalla_graphtile::traffic_tile::{SegmentTrafficInfo, TrafficSegment, TrafficSpeed};
use valinor_live_traffic::{
    Direction, Document, Event, EventCategory, FeedKind, FlowLevel, MANIFEST_FORMAT,
    MANIFEST_VERSION, Manifest, ManifestDocument, PointReading, Ramp, RampKind, RoadEffect,
    RoadLocation,
};
use valinor_live_traffic_conflate::closure::{ClosureKind, LineSource, SkipReason};
use valinor_live_traffic_conflate::conflator::{Conflator, CycleReport, Difference, Unused};
use valinor_live_traffic_conflate::extract::{TrafficExtract, create_extract};
use valinor_live_traffic_conflate::graph::{
    EdgeFacts, edge_facts, edges_leaving, edges_near, heading_difference_deg, opposing_edge,
    shortcut_base_edges, shortcut_over,
};
use valinor_live_traffic_conflate::knowledge::{
    RoadKnowledge, RoadSpec, StationDoubt, UnknownRoad,
};
use valinor_live_traffic_conflate::settings::Settings;
use valinor_live_traffic_conflate::source::{Feeds, Source};
use valinor_live_traffic_conflate::speeds::{RecordKind, StationValue, speed_on_edge};
use valinor_live_traffic_conflate::static_match::StationStatus;
use valinor_live_traffic_conflate::tiles::{TileInfo, survey};

const ROAD: &str = "CG-1";
const NOW: i64 = 1_800_000_000;

/// A made-up provider: its designations are the map's route numbers,
/// and its mileposts are kilometers rising northbound and eastbound.
struct Kilometers;

impl RoadKnowledge for Kilometers {
    fn road(&self, designation: &str) -> Result<RoadSpec, UnknownRoad> {
        Ok(RoadSpec {
            route_numbers: vec![designation.to_owned()],
        })
    }

    fn mileposts_rise(&self, _designation: &str, direction: Direction) -> Option<bool> {
        match direction {
            Direction::Northbound | Direction::Eastbound => Some(true),
            Direction::Southbound | Direction::Westbound => Some(false),
            Direction::Both | Direction::Unknown => None,
        }
    }

    fn milepost_unit_m(&self) -> f64 {
        1000.0
    }

    fn measures_general_lanes(&self, _name: Option<&str>, station_class: Option<&str>) -> bool {
        station_class.is_none_or(|class| class == "MAINLINE")
    }

    fn doubt(&self, _reading: &PointReading) -> Option<StationDoubt> {
        None
    }
}

fn knowledge(provider: &str) -> Option<&'static dyn RoadKnowledge> {
    (provider == "test").then_some(&Kilometers as &'static dyn RoadKnowledge)
}

fn tiles_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures/andorra-tiles")
}

fn provider() -> DirectoryGraphTileProvider {
    DirectoryGraphTileProvider::new(tiles_dir(), NonZeroUsize::new(64).unwrap())
}

/// One carriageway of the road, walked from a known point northward: its edges in order.
/// (The walk ends at the first roundabout, some 680 m on, which is enough.)
fn walk(provider: &DirectoryGraphTileProvider, meters: f64) -> Vec<EdgeFacts> {
    let numbers = [ROAD.to_owned()];
    let start = edges_near(
        provider,
        PointLL::new(1.4850, 42.4500),
        30.0,
        |edge| !edge.is_shortcut(),
        |route_numbers| route_numbers.iter().any(|number| number == ROAD),
    )
    .unwrap()
    .into_iter()
    .map(|near| near.facts)
    .find(|facts| {
        facts.is_carriageway_of(&numbers, None)
            && facts
                .heading_deg()
                .is_some_and(|heading| heading_difference_deg(heading, 45.0) < 60.0)
    })
    .expect("the fixture has a north-eastward CG-1 edge at the known point");

    let mut path = vec![start];
    let mut length = 0.0;
    while length < meters {
        let last = path.last().unwrap();
        length += f64::from(last.length_m);
        let back = opposing_edge(provider, last.id).unwrap();
        let last_heading = {
            let shape = &last.shape;
            shape[shape.len() - 2].heading(shape[shape.len() - 1])
        };
        // Straight on along the road: the leaving edge that turns the least.
        let next = edges_leaving(provider, last.end_node)
            .unwrap()
            .into_iter()
            .filter(|&id| Some(id) != back)
            .map(|id| edge_facts(provider, id).unwrap())
            .filter(|facts| facts.is_carriageway_of(&numbers, None) && facts.shape.len() > 1)
            .min_by(|a, b| {
                let turn = |facts: &EdgeFacts| {
                    heading_difference_deg(facts.shape[0].heading(facts.shape[1]), last_heading)
                };
                turn(a).total_cmp(&turn(b))
            });
        match next {
            Some(next) if !path.iter().any(|edge| edge.id == next.id) => path.push(next),
            _ => break,
        }
    }
    path
}

/// The point `meters` along the walk, and the edge it is on.
fn point_along(path: &[EdgeFacts], meters: f64) -> (PointLL, GraphId) {
    let mut before = 0.0;
    for edge in path {
        let length = f64::from(edge.length_m);
        if meters <= before + length {
            return (edge.point_at((meters - before) / length).unwrap(), edge.id);
        }
        before += length;
    }
    panic!("the walk is shorter than {meters} m");
}

fn location(path: &[EdgeFacts], meters: f64, direction: Direction) -> RoadLocation {
    let (point, _) = point_along(path, meters);
    RoadLocation {
        road: Some(ROAD.to_owned()),
        direction,
        milepost: Some(meters / 1000.0),
        lat: Some(point.lat),
        lon: Some(point.lng),
        description: None,
    }
}

/// Where the synthetic stations stand along the walk, in meters.
const STATIONS_M: [f64; 4] = [80.0, 230.0, 400.0, 560.0];

fn readings(
    path: &[EdgeFacts],
    levels: [Option<FlowLevel>; 4],
    observed_at: i64,
) -> Vec<PointReading> {
    STATIONS_M
        .iter()
        .zip(levels)
        .enumerate()
        .map(|(index, (&meters, level))| PointReading {
            id: format!("station-{index}"),
            location: location(path, meters, Direction::Northbound),
            observed_at: Some(observed_at),
            level,
            speed_kph: None,
            name: None,
            station_class: None,
        })
        .collect()
}

fn closure(
    id: &str,
    effect: RoadEffect,
    start: RoadLocation,
    end: Option<RoadLocation>,
    ends_at: Option<i64>,
) -> Event {
    Event {
        id: id.to_owned(),
        category: EventCategory::Closure,
        provider_category: None,
        effect,
        closed_ramps: Vec::new(),
        priority: None,
        start,
        end,
        starts_at: Some(NOW - 3600),
        ends_at,
        updated_at: None,
        headline: None,
        description: None,
        geometry: None,
    }
}

/// Publishes documents to a directory the way a fetcher does, and reads them back as feeds.
fn publish(dir: &Path, flow: Option<&Document>, alerts: Option<&Document>) -> Feeds {
    let feeds = [(FeedKind::Readings, flow), (FeedKind::Events, alerts)];
    publish_all(
        dir,
        &feeds
            .into_iter()
            .filter_map(|(kind, document)| Some((kind, document?)))
            .collect::<Vec<_>>(),
    )
}

/// Publishes documents, each under its own feed's name, in this order in the manifest.
fn publish_all(dir: &Path, documents_in: &[(FeedKind, &Document)]) -> Feeds {
    let mut documents = Vec::new();
    for &(kind, document) in documents_in {
        let feed = document.feed.as_str();
        let key = format!("test/{feed}.json");
        std::fs::create_dir_all(dir.join("test")).unwrap();
        std::fs::write(dir.join(&key), serde_json::to_vec(document).unwrap()).unwrap();
        documents.push(ManifestDocument {
            provider: "test".to_owned(),
            feed: feed.to_owned(),
            kind,
            key,
            interval_s: 60,
        });
    }
    let manifest = Manifest {
        format: MANIFEST_FORMAT.to_owned(),
        version: MANIFEST_VERSION,
        documents,
    };
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let mut feeds = Feeds::new(Source::new(dir.to_str().unwrap()));
    feeds.poll().unwrap();
    feeds
}

fn flow_document(readings: Vec<PointReading>, fetched_at: i64) -> Document {
    let mut document = Document::new("test", "flow", fetched_at);
    document.readings = readings;
    document
}

fn alerts_document(events: Vec<Event>, fetched_at: i64) -> Document {
    let mut document = Document::new("test", "alerts", fetched_at);
    document.events = events;
    document
}

struct Fixture {
    provider: DirectoryGraphTileProvider,
    tiles: Vec<TileInfo>,
    fingerprint: String,
    dir: tempfile::TempDir,
    path: Vec<EdgeFacts>,
}

impl Fixture {
    fn new() -> Self {
        let provider = provider();
        let (tiles, fingerprint) = survey(&provider, provider.tile_ids().unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        create_extract(&dir.path().join("traffic.tar"), &tiles).unwrap();
        let path = walk(&provider, 3000.0);
        Self {
            provider,
            tiles,
            fingerprint,
            dir,
            path,
        }
    }

    fn extract_path(&self) -> PathBuf {
        self.dir.path().join("traffic.tar")
    }

    fn conflator(&self) -> Conflator<'_, DirectoryGraphTileProvider> {
        let extract = TrafficExtract::open(&self.extract_path(), &self.tiles).unwrap();
        Conflator::new(
            &self.provider,
            extract,
            self.fingerprint.clone(),
            Settings::default(),
            None,
            2,
        )
        .unwrap()
        .with_knowledge(knowledge)
    }

    /// A conflator reading the tiles through `provider`.
    fn conflator_over<'p, P: GraphTileProvider + Sync>(&self, provider: &'p P) -> Conflator<'p, P> {
        let extract = TrafficExtract::open(&self.extract_path(), &self.tiles).unwrap();
        Conflator::new(
            provider,
            extract,
            self.fingerprint.clone(),
            Settings::default(),
            None,
            2,
        )
        .unwrap()
        .with_knowledge(knowledge)
    }

    /// Every record in the extract that isn't unknown, read with the plain reader.
    fn records(&self) -> HashMap<GraphId, TrafficSpeed> {
        let reader = TrafficTileProvider::new_readonly(self.extract_path()).unwrap();
        let mut records = HashMap::new();
        for tile in &self.tiles {
            for index in 0..u64::from(tile.directed_edge_count) {
                let edge = tile.id.with_feature_index(index).unwrap();
                // SAFETY: Nothing writes the extract while a test reads it.
                let record = unsafe { reader.get_speeds_for_edge(edge) }.unwrap();
                if record != TrafficSpeed::default() {
                    records.insert(edge, record);
                }
            }
        }
        records
    }

    /// The records of edges that aren't shortcuts.
    fn base_records(&self) -> HashMap<GraphId, TrafficSpeed> {
        self.records()
            .into_iter()
            .filter(|(edge, _)| !edge_facts(&self.provider, *edge).unwrap().shortcut)
            .collect()
    }

    /// The last update time in every tile's header.
    fn stamps(&self) -> HashMap<GraphId, u64> {
        let reader = TrafficTileProvider::new_readonly(self.extract_path()).unwrap();
        self.tiles
            .iter()
            // SAFETY: Nothing writes the extract while a test reads it.
            .map(|tile| (tile.id, unsafe { reader.last_update(tile.id) }.unwrap()))
            .collect()
    }

    /// The tiles holding a record that isn't unknown.
    fn tiles_with_records(&self) -> HashSet<GraphId> {
        self.records().keys().map(GraphId::tile_base_id).collect()
    }

    /// The stamp of every tile in `tiles` (which must all be the same), and checks that
    /// every other tile still has `others`.
    fn stamp_of(&self, tiles: &HashSet<GraphId>, others: &HashMap<GraphId, u64>) -> u64 {
        assert!(!tiles.is_empty());
        let stamps = self.stamps();
        let of_tiles: HashSet<u64> = tiles.iter().map(|tile| stamps[tile]).collect();
        assert_eq!(of_tiles.len(), 1, "{of_tiles:?}");
        for (tile, stamp) in &stamps {
            if !tiles.contains(tile) {
                assert_eq!(stamp, &others[tile], "{tile:?}");
            }
        }
        of_tiles.into_iter().next().unwrap()
    }

    fn walked(&self) -> HashSet<GraphId> {
        self.path.iter().map(|edge| edge.id).collect()
    }
}

const ALL_HEAVY: [Option<FlowLevel>; 4] = [Some(FlowLevel::Heavy); 4];

/// The congestion value of each stretch of a record that has a speed (0 is unknown).
fn congestions(record: TrafficSpeed) -> Vec<u8> {
    [
        TrafficSegment::First,
        TrafficSegment::Second,
        TrafficSegment::Third,
    ]
    .into_iter()
    .filter(|&segment| {
        matches!(
            record.segment_info(segment),
            SegmentTrafficInfo::Speed { .. }
        )
    })
    .map(|segment| record.segment_congestion(segment))
    .collect()
}

fn total(report: &CycleReport) -> usize {
    report.speeds_by_kind.values().sum()
}

#[test]
fn the_walk_is_long_enough_for_the_stations() {
    let fixture = Fixture::new();
    let length: f64 = fixture
        .path
        .iter()
        .map(|edge| f64::from(edge.length_m))
        .sum();
    assert!(length > 600.0, "walked only {length} m");
}

#[test]
fn a_cycle_writes_levels_that_a_reader_reads_back() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW - 60), NOW - 10);
    let feeds = publish(&fixture.dir.path().join("docs"), Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();

    // Every station is matched, to the edge it was placed on.
    let matched = conflator.static_match("test/flow").unwrap();
    assert_eq!(matched.stations.len(), 4);
    for (station, &meters) in matched.stations.iter().zip(&STATIONS_M) {
        let (_, on) = point_along(&fixture.path, meters);
        match &station.status {
            StationStatus::Matched { edge, offset_m, .. } => {
                assert_eq!(*edge, on.value(), "{}", station.id);
                assert!(*offset_m < 5.0, "{} is {offset_m} m off", station.id);
            }
            StationStatus::Dropped { reason, .. } => {
                panic!("{} was dropped: {reason:?}", station.id)
            }
        }
    }

    // What is written lies on the walked carriageway only, and every edge between the
    // first and the last station is written (the gaps are shorter than twice the reach).
    let all = fixture.records();
    assert!(report.readings[0].used);
    assert_eq!(report.edges_written, all.len());
    assert_eq!(
        report.shortcuts_with_speed,
        all.len() - fixture.base_records().len()
    );
    // (Shortcuts over the written edges get records of their own: see the tests for those.)
    let records = fixture.base_records();
    assert_eq!(report.edges_closed, 0);
    let walked = fixture.walked();
    for edge in records.keys() {
        assert!(walked.contains(edge), "{edge:?} isn't on the walked road");
    }
    let (_, first) = point_along(&fixture.path, STATIONS_M[0]);
    let (_, last) = point_along(&fixture.path, STATIONS_M[3]);
    let from = fixture
        .path
        .iter()
        .position(|edge| edge.id == first)
        .unwrap();
    let to = fixture
        .path
        .iter()
        .position(|edge| edge.id == last)
        .unwrap();
    for edge in &fixture.path[from + 1..to] {
        assert!(
            records.contains_key(&edge.id),
            "{:?} has no record",
            edge.id
        );
    }

    // Each record is half the edge's free-flow speed, never more than its default speed.
    let plans: HashMap<u64, _> = matched.edges.iter().map(|plan| (plan.edge, plan)).collect();
    let settings = Settings::default();
    for (edge, record) in &records {
        let plan = plans[&edge.value()];
        let speed = speed_on_edge(StationValue::Level(FlowLevel::Heavy), plan, &settings).unwrap();
        let kph = u32::from(speed.into_encoded_value()) << 1;
        assert!(
            kph <= u32::from(plan.speed_kph) / 2 + 2,
            "{kph} on {plan:?}"
        );
        assert!(record.has_valid_speed());
        assert_eq!(u32::from(record.overall_speed().unwrap_or(0)), kph);
        // Heavy is a congestion of 32 on every stretch, whatever the edge's speed.
        let congestion = congestions(*record);
        assert!(!congestion.is_empty());
        assert!(
            congestion.iter().all(|&value| value == 32),
            "{congestion:?}"
        );
    }
    // No record with a speed, a shortcut's included, is without a congestion value,
    // or has the one that a reader takes as closed.
    for (edge, record) in &all {
        let congestion = congestions(*record);
        assert!(!congestion.is_empty(), "{edge:?}");
        assert!(
            congestion.iter().all(|value| (1..=62).contains(value)),
            "{congestion:?} on {edge:?}"
        );
    }

    // Every edge with a speed is heavy.
    assert_eq!(total(&report), records.len());
    assert_eq!(
        report.speeds_by_kind.get(&RecordKind::Level(2)),
        Some(&records.len())
    );
    // The plain reader finds exactly what was written.
    assert_verified(&conflator, &fixture, &report);

    // The header of every tile holding a record carries the cycle's time;
    // tiles never written keep the stamp of a new extract.
    let never: HashMap<GraphId, u64> = fixture.tiles.iter().map(|tile| (tile.id, 0)).collect();
    let written = fixture.tiles_with_records();
    assert!(written.len() < fixture.tiles.len(), "{written:?}");
    assert_eq!(
        fixture.stamp_of(&written, &never),
        u64::try_from(NOW).unwrap()
    );
    assert_eq!(report.tiles_stamped, written.len());
}

#[test]
fn the_opposite_carriageway_is_never_written() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    let feeds = publish(&fixture.dir.path().join("docs"), Some(&flow), None);
    conflator.cycle(feeds.feeds(), NOW).unwrap();
    let records = fixture.records();
    assert!(!records.is_empty());
    for edge in records.keys() {
        if let Some(back) = opposing_edge(&fixture.provider, *edge).unwrap() {
            assert!(
                !records.contains_key(&back),
                "{edge:?} and its opposing edge"
            );
        }
    }
}

#[test]
fn old_readings_and_old_documents_go_back_to_unknown() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW - 60), NOW - 10);
    let feeds = publish(&docs, Some(&flow), None);
    let first = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert!(first.edges_written > 0);
    let written = fixture.tiles_with_records();
    let never: HashMap<GraphId, u64> = fixture.tiles.iter().map(|tile| (tile.id, 0)).collect();
    assert_eq!(
        fixture.stamp_of(&written, &never),
        u64::try_from(NOW).unwrap()
    );

    // The same document four minutes on: still used. (Its readings are five minutes old.)
    let report = conflator.cycle(feeds.feeds(), NOW + 240).unwrap();
    assert_eq!(report.edges_written, first.edges_written);
    assert_eq!(report.edges_cleared, 0);
    assert_eq!(
        fixture.stamp_of(&written, &never),
        u64::try_from(NOW + 240).unwrap()
    );

    // Six minutes on, the document itself is too old: everything is unknown again,
    // and the tiles just cleared are stamped once more.
    let report = conflator.cycle(feeds.feeds(), NOW + 360).unwrap();
    assert!(!report.readings[0].used);
    assert_eq!(
        report.readings[0].unused,
        Some(Unused::Expired {
            age_s: 370,
            expiry_s: 300
        })
    );
    assert_eq!(report.edges_written, 0);
    assert_eq!(report.edges_cleared, first.edges_written);
    assert!(fixture.records().is_empty());
    assert_eq!(report.tiles_stamped, written.len());
    assert_eq!(
        fixture.stamp_of(&written, &never),
        u64::try_from(NOW + 360).unwrap()
    );
    // With nothing to write or clear, nothing is stamped: a router with a maximum age
    // takes the extract as stale once it passes.
    let report = conflator.cycle(feeds.feeds(), NOW + 390).unwrap();
    assert_eq!((report.edges_cleared, report.tiles_stamped), (0, 0));
    assert_eq!(
        fixture.stamp_of(&written, &never),
        u64::try_from(NOW + 360).unwrap()
    );

    // A fresh document comes: the speeds are back.
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW + 400), NOW + 400);
    let feeds = publish(&docs, Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW + 420).unwrap();
    assert_eq!(report.edges_written, first.edges_written);

    // A fresh document whose readings are over 15 minutes old: unknown.
    let later = NOW + 2000;
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, later - 901), later);
    let feeds = publish(&docs, Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), later).unwrap();
    assert!(report.readings[0].used);
    assert_eq!(report.readings[0].values.stale, 4);
    assert_eq!(report.edges_written, 0);
    assert!(fixture.records().is_empty());
}

#[test]
fn a_silent_station_leaves_its_stretch_unknown() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    let feeds = publish(&docs, Some(&flow), None);
    let all = conflator.cycle(feeds.feeds(), NOW).unwrap();

    let mut levels = ALL_HEAVY;
    levels[1] = None;
    let flow = flow_document(readings(&fixture.path, levels, NOW), NOW);
    let feeds = publish(&docs, Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert_eq!(report.readings[0].values.silent, 1);
    assert!(report.readings[0].known_m < all.readings[0].known_m);
    // The silent station's own edge has no speed.
    let (_, silent) = point_along(&fixture.path, STATIONS_M[1]);
    let records = fixture.records();
    // The edge may still hold its neighbors' stretches, but not over its whole length.
    if let Some(record) = records.get(&silent) {
        assert_ne!(
            record.first_breakpoint(),
            255,
            "the silent station's edge is known over its whole length"
        );
    }
}

#[test]
fn starting_resets_what_an_earlier_run_left() {
    let fixture = Fixture::new();
    {
        let extract = TrafficExtract::open(&fixture.extract_path(), &fixture.tiles).unwrap();
        extract
            .write(fixture.path[0].id, TrafficSpeed::closed())
            .unwrap();
        extract.flush().unwrap();
    }
    assert_eq!(fixture.records().len(), 1);
    let _conflator = fixture.conflator();
    assert!(fixture.records().is_empty());
}

#[test]
fn closures_close_only_while_in_force_and_win_over_speeds() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    let start = location(&fixture.path, 230.0, Direction::Northbound);
    let end = location(&fixture.path, 400.0, Direction::Northbound);

    // Over: nothing is closed. Not yet begun: nothing is closed.
    let mut later = closure(
        "later",
        RoadEffect::Closed,
        start.clone(),
        Some(end.clone()),
        None,
    );
    later.starts_at = Some(NOW + 60);
    let alerts = alerts_document(
        vec![
            closure(
                "over",
                RoadEffect::Closed,
                start.clone(),
                Some(end.clone()),
                Some(NOW - 1),
            ),
            later,
        ],
        NOW,
    );
    let feeds = publish(&docs, Some(&flow), Some(&alerts));
    let open = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert_eq!(open.edges_closed, 0);
    assert!(open.events[0].closures.is_empty());

    // In force, northbound, from the second station to the third.
    let alerts = alerts_document(
        vec![closure(
            "stretch",
            RoadEffect::Closed,
            start.clone(),
            Some(end.clone()),
            Some(NOW + 3600),
        )],
        NOW,
    );
    let feeds = publish(&docs, Some(&flow), Some(&alerts));
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    let placed = &report.events[0].closures[0];
    assert_eq!(placed.skipped, None, "{placed:?}");
    // The flow feed's stations have a line of the road northbound: the stretch is on it.
    assert!(matches!(placed.paths.as_slice(), [path] if path.line == Some(LineSource::Feed)));
    let records = fixture.records();
    let closed: HashSet<GraphId> = records
        .iter()
        .filter(|(_, record)| record.is_completely_closed())
        .map(|(&edge, _)| edge)
        .collect();
    assert_eq!(closed.len(), report.edges_closed);
    // A closed record says nothing of congestion.
    for edge in &closed {
        assert_eq!(records[edge], TrafficSpeed::closed());
        assert_eq!(records[edge].segment_congestion(TrafficSegment::First), 0);
    }
    let (_, first) = point_along(&fixture.path, 230.0);
    let (_, last) = point_along(&fixture.path, 400.0);
    let from = fixture
        .path
        .iter()
        .position(|edge| edge.id == first)
        .unwrap();
    let to = fixture
        .path
        .iter()
        .position(|edge| edge.id == last)
        .unwrap();
    // The walked edges from the start's to the end's are closed, and no other
    // edge of the walked carriageway is. (Shortcuts over them are closed too.)
    for (index, edge) in fixture.path.iter().enumerate() {
        assert_eq!(
            closed.contains(&edge.id),
            (from..=to).contains(&index),
            "edge {index} of the walk"
        );
    }
    for edge in &closed {
        let facts = edge_facts(&fixture.provider, *edge).unwrap();
        assert!(
            fixture.walked().contains(edge) || facts.shortcut,
            "{edge:?} is closed: {}",
            facts.describe()
        );
    }
    // The speeds around the closure are still there.
    assert!(report.edges_written > report.edges_closed);
    assert_eq!(
        total(&report),
        report.edges_written - report.edges_closed - report.shortcuts_with_speed
    );

    // The event goes: the edges take their speeds again.
    let alerts = alerts_document(Vec::new(), NOW);
    let feeds = publish(&docs, Some(&flow), Some(&alerts));
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert_eq!(report.edges_closed, 0);
    assert_eq!(report.edges_written, open.edges_written);
    assert!(
        fixture
            .records()
            .values()
            .all(|record| !record.is_completely_closed())
    );
}

#[test]
fn a_point_closure_on_a_road_with_stations_is_placed_on_their_line() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    // Between the second and third stations, northbound as they are.
    let alerts = alerts_document(
        vec![closure(
            "point",
            RoadEffect::ClosedAtStart,
            location(&fixture.path, 315.0, Direction::Northbound),
            None,
            None,
        )],
        NOW,
    );
    let report = conflator
        .cycle(publish(&docs, Some(&flow), Some(&alerts)).feeds(), NOW)
        .unwrap();
    let placed = &report.events[0].closures[0];
    assert_eq!(placed.skipped, None, "{placed:?}");
    let (_, at) = point_along(&fixture.path, 315.0);
    assert_eq!(placed.paths.len(), 1);
    assert_eq!(placed.paths[0].edges, [at.value()]);
    assert_eq!(placed.paths[0].line, Some(LineSource::Feed));
    // The stations' mileposts put the event's milepost about where its point is.
    let offset_m = placed.milepost_offset_m.unwrap();
    assert!(offset_m < 20.0, "{offset_m}");
}

#[test]
fn a_closure_at_its_start_closes_the_edges_at_that_point_only() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let mut start = location(&fixture.path, 230.0, Direction::Both);
    start.milepost = Some(0.23);
    let mut end = location(&fixture.path, 560.0, Direction::Both);
    end.milepost = Some(0.56);
    let alerts = alerts_document(
        vec![closure(
            "bridge",
            RoadEffect::ClosedAtStart,
            start,
            Some(end),
            None,
        )],
        NOW,
    );
    let feeds = publish(&docs, None, Some(&alerts));
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    let placed = &report.events[0].closures[0];
    let (_, at) = point_along(&fixture.path, 230.0);
    let closed: HashSet<GraphId> = fixture
        .records()
        .into_iter()
        .filter(|(_, record)| record.is_completely_closed())
        .map(|(edge, _)| edge)
        .collect();
    if placed.skipped.is_some() {
        // No edge the other way could be told with confidence: nothing is closed.
        assert!(closed.is_empty());
        return;
    }
    // The edge at the point, one edge the other way, and the shortcuts over them.
    assert!(closed.contains(&at));
    let plain: Vec<EdgeFacts> = closed
        .iter()
        .map(|&edge| edge_facts(&fixture.provider, edge).unwrap())
        .filter(|facts| !facts.shortcut)
        .collect();
    assert_eq!(plain.len(), 2, "{plain:?}");
    let headings: Vec<f64> = plain
        .iter()
        .map(|facts| facts.heading_deg().unwrap())
        .collect();
    assert!(heading_difference_deg(headings[0], headings[1]) > 135.0);
    for facts in &plain {
        assert!(facts.route_numbers.iter().any(|number| number == ROAD));
    }
    // Nothing at the event's end is closed.
    let (_, far) = point_along(&fixture.path, 560.0);
    assert!(!closed.contains(&far));
}

/// The signed direction whose compass heading is nearest a heading.
fn nearest_direction(heading: f64) -> Direction {
    [
        (0.0, Direction::Northbound),
        (90.0, Direction::Eastbound),
        (180.0, Direction::Southbound),
        (270.0, Direction::Westbound),
    ]
    .into_iter()
    .min_by(|(a, _), (b, _)| {
        heading_difference_deg(heading, *a).total_cmp(&heading_difference_deg(heading, *b))
    })
    .unwrap()
    .1
}

#[test]
fn a_closure_at_a_point_in_one_direction_closes_that_carriageway_only() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let (point, at) = point_along(&fixture.path, 230.0);
    let walked = fixture.path.iter().find(|edge| edge.id == at).unwrap();
    // The fixture's signing gives no direction, so the edges' headings decide.
    assert!(walked.route_numbers.iter().all(|number| number == ROAD));
    let heading = {
        let (before, _) = point_along(&fixture.path, 205.0);
        let (after, _) = point_along(&fixture.path, 255.0);
        before.heading(after)
    };
    let with = nearest_direction(heading);
    let against = nearest_direction(heading + 180.0);
    // No end, no milepost: only the point and the signed direction.
    let at_point = |direction| RoadLocation {
        road: Some(ROAD.to_owned()),
        direction,
        milepost: None,
        lat: Some(point.lat),
        lon: Some(point.lng),
        description: None,
    };
    let closed_edges = || -> Vec<EdgeFacts> {
        fixture
            .records()
            .into_iter()
            .filter(|(_, record)| record.is_completely_closed())
            .map(|(edge, _)| edge_facts(&fixture.provider, edge).unwrap())
            .filter(|facts| !facts.shortcut)
            .collect()
    };

    // In the walk's direction: the walked edge at the point, and nothing else.
    let alerts = alerts_document(
        vec![closure(
            "with",
            RoadEffect::ClosedAtStart,
            at_point(with),
            None,
            None,
        )],
        NOW,
    );
    let report = conflator
        .cycle(publish(&docs, None, Some(&alerts)).feeds(), NOW)
        .unwrap();
    let placed = &report.events[0].closures[0];
    assert_eq!(placed.skipped, None, "{placed:?}");
    assert_eq!(placed.paths.len(), 1);
    assert_eq!(placed.paths[0].edges, [at.value()]);
    // No feed has stations on the road: the line is built from the event.
    assert_eq!(placed.paths[0].line, Some(LineSource::Event));
    let closed = closed_edges();
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0].id, at);

    // The other way: one edge, running the other way beside the point, and never the walk's.
    let alerts = alerts_document(
        vec![closure(
            "against",
            RoadEffect::ClosedAtStart,
            at_point(against),
            None,
            None,
        )],
        NOW,
    );
    let report = conflator
        .cycle(publish(&docs, None, Some(&alerts)).feeds(), NOW)
        .unwrap();
    let placed = &report.events[0].closures[0];
    assert_eq!(placed.skipped, None, "{placed:?}");
    let closed = closed_edges();
    assert_eq!(closed.len(), 1, "{closed:?}");
    let other = &closed[0];
    assert!(!fixture.walked().contains(&other.id));
    assert!(other.route_numbers.iter().any(|number| number == ROAD));
    let (_, distance_m, _) = point.closest_point(&other.shape).unwrap();
    assert!(distance_m <= Settings::default().matching.closure_search_radius_m);
    let (_, _, segment) = point.closest_point(&other.shape).unwrap();
    let other_heading = other.shape[segment].heading(other.shape[segment + 1]);
    assert!(
        heading_difference_deg(heading, other_heading) > 135.0,
        "{heading} and {other_heading}"
    );

    // A closure in one direction with an end but no mileposts is placed the same way:
    // the end can't tell the direction without them.
    let mut end = at_point(with);
    let (far, _) = point_along(&fixture.path, 560.0);
    end.lat = Some(far.lat);
    end.lon = Some(far.lng);
    let alerts = alerts_document(
        vec![closure(
            "with-end",
            RoadEffect::ClosedAtStart,
            at_point(with),
            Some(end),
            None,
        )],
        NOW,
    );
    let report = conflator
        .cycle(publish(&docs, None, Some(&alerts)).feeds(), NOW)
        .unwrap();
    let placed = &report.events[0].closures[0];
    assert_eq!(placed.skipped, None, "{placed:?}");
    assert_eq!(placed.paths[0].edges, [at.value()]);
}

/// An event on `road` at `(lat, lon)`, southbound or northbound, with `effect` on the road,
/// closing a ramp of `kind` in the same direction.
fn ramp_closure(
    id: &str,
    effect: RoadEffect,
    (road, (lat, lon), direction): (&str, (f64, f64), Direction),
    milepost: Option<f64>,
    kind: RampKind,
) -> Event {
    let at = RoadLocation {
        road: Some(road.to_owned()),
        direction,
        milepost,
        lat: Some(lat),
        lon: Some(lon),
        description: None,
    };
    let mut event = closure(id, effect, at, None, None);
    event.closed_ramps = vec![Ramp { kind, direction }];
    event
}

/// Where a link joins the CG-3a's north-westward carriageway, which signs no direction:
/// an on-ramp of the CG-3a northbound, by the carriageway's heading.
const CG3A_ON_RAMP: (&str, (f64, f64), Direction) =
    ("CG-3a", (42.51842, 1.55494), Direction::Northbound);
/// Where a link leaves the CG-3's south-westward carriageway, half a meter away:
/// an off-ramp of the CG-3 southbound. The fixture's map signs no exit numbers at all.
const CG3_OFF_RAMP: (&str, (f64, f64), Direction) =
    ("CG-3", (42.5498, 1.5250), Direction::Southbound);

/// The closed edges in the extract that aren't shortcuts.
fn closed_base_edges(fixture: &Fixture) -> Vec<EdgeFacts> {
    fixture
        .records()
        .into_iter()
        .filter(|(_, record)| record.is_completely_closed())
        .map(|(edge, _)| edge_facts(&fixture.provider, edge).unwrap())
        .filter(|facts| !facts.shortcut)
        .collect()
}

/// Runs a cycle with these events as the alerts.
fn cycle_with(
    fixture: &Fixture,
    conflator: &mut Conflator<'_, DirectoryGraphTileProvider>,
    events: Vec<Event>,
) -> CycleReport {
    let docs = fixture.dir.path().join("docs");
    let alerts = alerts_document(events, NOW);
    conflator
        .cycle(publish(&docs, None, Some(&alerts)).feeds(), NOW)
        .unwrap()
}

#[test]
fn a_ramp_without_an_exit_number_to_place_it_by_closes_nothing() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let skipped = |conflator: &mut Conflator<'_, DirectoryGraphTileProvider>, event| {
        let report = cycle_with(&fixture, conflator, vec![event]);
        let closures = &report.events[0].closures;
        assert_eq!(closures.len(), 1, "{closures:?}");
        assert!(closures[0].paths.is_empty() && closures[0].shortcuts.is_empty());
        assert!(closed_base_edges(&fixture).is_empty());
        (
            closures[0].kind,
            closures[0].skipped,
            closures[0].exits.clone(),
        )
    };

    // An on-ramp, beside the link that joins the carriageway: on-ramps aren't placed.
    let entrance = ramp_closure(
        "entrance",
        RoadEffect::None,
        CG3A_ON_RAMP,
        Some(3.0),
        RampKind::OnRamp,
    );
    assert_eq!(
        skipped(&mut conflator, entrance),
        (
            ClosureKind::OnRamp,
            Some(SkipReason::OnRampNotPlaced),
            Vec::new()
        )
    );

    // An off-ramp, half a meter from a link that leaves the carriageway: the nearest ramp is
    // never taken for want of an exit number.
    let (_, (lat, lon), _) = CG3_OFF_RAMP;
    let leaving = edges_near(
        &fixture.provider,
        PointLL::new(lon, lat),
        5.0,
        |edge| edge.is_link() && !edge.is_shortcut(),
        |_| true,
    )
    .unwrap();
    assert!(
        leaving.iter().any(|near| near.facts.drivable),
        "{leaving:?}"
    );
    let exit = |milepost| {
        ramp_closure(
            "exit",
            RoadEffect::None,
            CG3_OFF_RAMP,
            milepost,
            RampKind::OffRamp,
        )
    };
    assert_eq!(
        skipped(&mut conflator, exit(Some(3.0))),
        (
            ClosureKind::OffRamp,
            Some(SkipReason::NoExitSigns),
            Vec::new()
        )
    );
    // Without a milepost, there is nothing to find the exit by.
    assert_eq!(
        skipped(&mut conflator, exit(None)).1,
        Some(SkipReason::NoMilepost)
    );
    assert_eq!(
        skipped(&mut conflator, exit(Some(f64::NAN))).1,
        Some(SkipReason::NoMilepost)
    );
    // A ramp in no single direction closes nothing.
    let mut both = exit(Some(3.0));
    both.closed_ramps[0].direction = Direction::Both;
    assert_eq!(
        skipped(&mut conflator, both).1,
        Some(SkipReason::NoDirection)
    );
}

#[test]
fn an_event_may_close_its_road_and_list_ramps_each_on_its_own() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let numbers = [CG3A_ON_RAMP.0.to_owned()];

    // The road closed at the point, and an on-ramp listed (twice): each is matched on its own,
    // the road's first, and the same ramp listed twice is one record.
    let mut event = ramp_closure(
        "road-and-ramp",
        RoadEffect::ClosedAtStart,
        CG3A_ON_RAMP,
        None,
        RampKind::OnRamp,
    );
    event.closed_ramps.push(event.closed_ramps[0]);
    let report = cycle_with(&fixture, &mut conflator, vec![event]);
    let closures = &report.events[0].closures;
    assert_eq!(
        closures
            .iter()
            .map(|closure| (closure.kind, closure.skipped))
            .collect::<Vec<_>>(),
        [
            (ClosureKind::Point, None),
            (ClosureKind::OnRamp, Some(SkipReason::OnRampNotPlaced))
        ]
    );
    let closed = closed_base_edges(&fixture);
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert!(closed[0].is_carriageway_of(&numbers, None));

    // Gone from the document: everything reopens.
    cycle_with(&fixture, &mut conflator, Vec::new());
    assert!(closed_base_edges(&fixture).is_empty());
}

/// The walked road's shape from one distance along it to another, as a provider's line.
fn line_along(path: &[EdgeFacts], from_m: f64, to_m: f64) -> Vec<[f64; 2]> {
    let mut line = Vec::new();
    let mut meters = from_m;
    while meters < to_m {
        let (point, _) = point_along(path, meters);
        line.push([point.lng, point.lat]);
        meters += 20.0;
    }
    let (point, _) = point_along(path, to_m);
    line.push([point.lng, point.lat]);
    line
}

#[test]
fn a_closed_stretch_with_its_own_line_is_placed_by_the_line() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    // The event's locations name the road and nothing else: no positions, no mileposts.
    let nowhere = RoadLocation {
        road: Some(ROAD.to_owned()),
        direction: Direction::Both,
        milepost: None,
        lat: None,
        lon: None,
        description: None,
    };
    let mut event = closure("line", RoadEffect::Closed, nowhere.clone(), None, None);
    event.geometry = Some(line_along(&fixture.path, 230.0, 400.0));
    let feeds = publish(
        &docs,
        None,
        Some(&alerts_document(vec![event.clone()], NOW)),
    );
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    let placed = &report.events[0].closures[0];
    assert_eq!(placed.skipped, None, "{placed:?}");
    assert!(
        (placed.geometry_m.unwrap() - 170.0).abs() < 2.0,
        "{placed:?}"
    );
    let closed: HashSet<GraphId> = fixture.records().into_keys().collect();
    let (_, first) = point_along(&fixture.path, 230.0);
    let (_, last) = point_along(&fixture.path, 400.0);
    let from = fixture
        .path
        .iter()
        .position(|edge| edge.id == first)
        .unwrap();
    let to = fixture
        .path
        .iter()
        .position(|edge| edge.id == last)
        .unwrap();
    for (index, edge) in fixture.path.iter().enumerate() {
        assert_eq!(
            closed.contains(&edge.id),
            (from..=to).contains(&index),
            "edge {index} of the walk"
        );
    }

    // The same line on an event closed only at its start is not used:
    // without a position, nothing is closed.
    let mut at_start = event.clone();
    at_start.id = "point".to_owned();
    at_start.effect = RoadEffect::ClosedAtStart;
    let feeds = publish(&docs, None, Some(&alerts_document(vec![at_start], NOW)));
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert!(report.events[0].closures[0].skipped.is_some());
    assert_eq!(report.edges_closed, 0);
    assert!(fixture.records().is_empty());
}

#[test]
fn a_shortcut_stands_for_the_edges_between_its_ends() {
    let fixture = Fixture::new();
    let first = &fixture.path[0];
    let shortcut = shortcut_over(&fixture.provider, first.id)
        .unwrap()
        .expect("the fixture has a shortcut over the walk's first edge");
    let facts = edge_facts(&fixture.provider, shortcut).unwrap();
    assert!(facts.shortcut);
    let base = shortcut_base_edges(&fixture.provider, shortcut)
        .unwrap()
        .expect("the shortcut's edges can be told");
    assert!(base.contains(&first.id));
    let edges: Vec<EdgeFacts> = base
        .iter()
        .map(|&edge| edge_facts(&fixture.provider, edge).unwrap())
        .collect();
    // They run end to end from the shortcut's start to its end, and are as long as it.
    for pair in edges.windows(2) {
        assert_eq!(
            opposing_edge(&fixture.provider, pair[1].id)
                .unwrap()
                .map(|back| edge_facts(&fixture.provider, back).unwrap().end_node),
            Some(pair[0].end_node)
        );
    }
    assert_eq!(edges.last().unwrap().end_node, facts.end_node);
    let length: u32 = edges.iter().map(|edge| edge.length_m).sum();
    assert!(length.abs_diff(facts.length_m) <= u32::try_from(edges.len()).unwrap() + 1);
    assert!(edges.iter().all(|edge| !edge.shortcut));
    // An edge that isn't a shortcut stands for nothing.
    assert_eq!(
        shortcut_base_edges(&fixture.provider, first.id).unwrap(),
        None
    );
}

#[test]
fn a_shortcut_over_a_congested_edge_gets_a_slower_record() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    let feeds = publish(&fixture.dir.path().join("docs"), Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert!(report.shortcuts_with_speed > 0);
    assert_eq!(report.shortcuts_closed, 0);

    let records = fixture.records();
    let first = &fixture.path[0];
    let shortcut = shortcut_over(&fixture.provider, first.id).unwrap().unwrap();
    let facts = edge_facts(&fixture.provider, shortcut).unwrap();
    let record = records
        .get(&shortcut)
        .expect("the shortcut over the first edge has a record");
    // One speed over the whole shortcut, read back by the plain reader.
    assert_eq!(record.first_breakpoint(), 255);
    let kph = f64::from(record.overall_speed().unwrap());

    // It is the shortcut's length over the time to cross its edges:
    // each at its record's speed, or at its own speed where it has none.
    let base = shortcut_base_edges(&fixture.provider, shortcut)
        .unwrap()
        .unwrap();
    let mut hours = 0.0;
    let mut live = 0;
    for edge in &base {
        let edge_facts = edge_facts(&fixture.provider, *edge).unwrap();
        let own = edge_facts
            .free_flow_kph
            .map_or(edge_facts.speed_kph, |kph| kph.min(edge_facts.speed_kph));
        let speed = match records.get(edge) {
            Some(record) if record.first_breakpoint() == 255 => {
                live += 1;
                f64::from(record.overall_speed().unwrap())
            }
            // A partly known edge: not worked out by hand here.
            Some(_) => panic!("partly known"),
            None => f64::from(own),
        };
        hours += f64::from(edge_facts.length_m) / 1000.0 / speed;
    }
    assert!(live > 0);
    let expected = (f64::from(facts.length_m) / 1000.0 / hours).min(f64::from(facts.speed_kph));
    assert!(
        (kph - expected).abs() <= 2.0,
        "{kph} km/h, expected {expected:.1}"
    );
    assert!(
        kph < f64::from(facts.speed_kph),
        "{kph} km/h on {}",
        facts.describe()
    );
    // Its congestion is that speed's share of the shortcut's own speed
    // (to within the rounding of the speeds read back here).
    let own = facts
        .free_flow_kph
        .map_or(facts.speed_kph, |kph| kph.min(facts.speed_kph));
    let share = (expected / f64::from(own)).min(1.0);
    let congestion = f64::from(record.segment_congestion(TrafficSegment::First));
    assert!(
        (congestion - (1.0 + 62.0 * (1.0 - share))).abs() <= 2.5,
        "{congestion} for {kph} of {own} km/h"
    );
    assert!(congestion > 1.0);

    // The shortcut the other way along the road has no record.
    let (_, other) = other_way(&fixture);
    assert!(!records.contains_key(&other));

    // When the readings go stale, the shortcut goes back to unknown with its edges.
    conflator.cycle(feeds.feeds(), NOW + 1000).unwrap();
    assert!(fixture.records().is_empty());
}

/// The edge of the opposite carriageway beside the walk's first edge, and the shortcut over it.
fn other_way(fixture: &Fixture) -> (GraphId, GraphId) {
    let first = &fixture.path[0];
    let heading = first.heading_deg().unwrap();
    let numbers = [ROAD.to_owned()];
    let other = edges_near(
        &fixture.provider,
        first.point_at(0.5).unwrap(),
        50.0,
        |edge| !edge.is_shortcut(),
        |route_numbers| route_numbers.iter().any(|number| number == ROAD),
    )
    .unwrap()
    .into_iter()
    .map(|near| near.facts)
    .find(|facts| {
        facts.is_carriageway_of(&numbers, None)
            && facts
                .heading_deg()
                .is_some_and(|other| heading_difference_deg(heading, other) > 135.0)
    })
    .expect("the fixture has a carriageway the other way");
    let shortcut = shortcut_over(&fixture.provider, other.id)
        .unwrap()
        .expect("the fixture has a shortcut over the other carriageway");
    (other.id, shortcut)
}

#[test]
fn closures_outlast_readings_when_the_documents_stop_coming() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    // Speeds on the first part of the walk, and a closure at its far end.
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    let mut at = location(&fixture.path, 640.0, Direction::Both);
    at.milepost = None;
    let mut ends = closure("ends", RoadEffect::ClosedAtStart, at.clone(), None, None);
    ends.ends_at = Some(NOW + 20 * 60);
    let alerts = alerts_document(
        vec![
            closure(
                "open-ended",
                RoadEffect::ClosedAtStart,
                at.clone(),
                None,
                None,
            ),
            ends,
        ],
        NOW,
    );
    let feeds = publish(&docs, Some(&flow), Some(&alerts));
    let first = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert!(first.edges_closed > 0);
    assert!(first.edges_written > first.edges_closed);
    assert_eq!(first.events[0].closures.len(), 2);

    // Neither document is fetched again.
    // After 6 minutes the readings are gone; the closure holds.
    let report = conflator.cycle(feeds.feeds(), NOW + 6 * 60).unwrap();
    assert!(!report.readings[0].used);
    assert!(report.events[0].used);
    assert_eq!(report.edges_closed, first.edges_closed);
    assert_eq!(report.edges_written, first.edges_closed);

    // After 29 minutes it still holds, though the event with an end time is over.
    let report = conflator.cycle(feeds.feeds(), NOW + 29 * 60).unwrap();
    assert_eq!(report.events[0].closures.len(), 1);
    assert_eq!(report.edges_closed, first.edges_closed);
    assert!(
        fixture
            .records()
            .values()
            .all(TrafficSpeed::is_completely_closed)
    );

    // After 31 minutes the road is unknown again.
    let report = conflator.cycle(feeds.feeds(), NOW + 31 * 60).unwrap();
    assert!(!report.events[0].used);
    assert_eq!(report.edges_closed, 0);
    assert_eq!(report.edges_written, 0);
    assert!(fixture.records().is_empty());
}

/// Readings that measure a speed at each station (`None`: the station is silent).
fn measured(path: &[EdgeFacts], speeds: [Option<f64>; 4], observed_at: i64) -> Vec<PointReading> {
    let mut readings = readings(path, [None; 4], observed_at);
    for (reading, speed) in readings.iter_mut().zip(speeds) {
        reading.speed_kph = speed;
    }
    readings
}

/// What free flow means on each station's edge: its free-flow speed, never above its default.
fn free_flow_at_stations(fixture: &Fixture) -> [f64; 4] {
    STATIONS_M.map(|meters| {
        let (_, edge) = point_along(&fixture.path, meters);
        let facts = edge_facts(&fixture.provider, edge).unwrap();
        f64::from(
            facts
                .free_flow_kph
                .map_or(facts.speed_kph, |kph| kph.min(facts.speed_kph)),
        )
    })
}

/// Verifies the whole extract against what the conflator wrote, and the counts of the cycle's
/// report against the extract.
fn assert_verified<P: GraphTileProvider + Sync>(
    conflator: &Conflator<'_, P>,
    fixture: &Fixture,
    report: &CycleReport,
) {
    let verification = conflator.verify().unwrap();
    assert!(verification.holds(), "{verification:#?}");
    assert!(verification.examples.is_empty());
    assert_eq!(verification.tiles, fixture.tiles.len());
    assert_eq!(
        verification.records,
        fixture
            .tiles
            .iter()
            .map(|tile| u64::from(tile.directed_edge_count))
            .sum::<u64>()
    );
    assert_eq!(verification.held, report.edges_written);
    assert_eq!(verification.closed, report.edges_closed);
    assert_eq!(verification.held, fixture.records().len());
}

#[test]
fn verification_holds_where_a_measured_speed_is_what_a_level_means() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");

    // Each station measures what free flow means on its edge.
    let speeds = free_flow_at_stations(&fixture).map(Some);
    let flow = flow_document(measured(&fixture.path, speeds, NOW), NOW);
    let feeds = publish(&docs, Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    let measured_records = fixture.base_records();
    assert!(!measured_records.is_empty());
    // The writer took every record for a measured speed...
    assert_eq!(
        report.speeds_by_kind,
        BTreeMap::from([(RecordKind::Other, measured_records.len())])
    );
    // ...and the extract holds exactly what it wrote.
    assert_verified(&conflator, &fixture, &report);

    // Free flow at every station: many records come out the same, bit for bit,
    // so no reader can tell which the conflator meant. (The check that told levels
    // apart by the stored speeds took each of these for free flow, and failed.)
    let flow = flow_document(
        readings(&fixture.path, [Some(FlowLevel::FreeFlow); 4], NOW),
        NOW,
    );
    let feeds = publish(&docs, Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    let free_flow_records = fixture.base_records();
    assert_eq!(
        report.speeds_by_kind,
        BTreeMap::from([(RecordKind::Level(0), free_flow_records.len())])
    );
    let same = free_flow_records
        .iter()
        .filter(|(edge, record)| measured_records.get(edge) == Some(record))
        .count();
    assert!(same > 0, "no record is the same: the test shows nothing");
    assert_verified(&conflator, &fixture, &report);
}

#[test]
fn verification_finds_every_record_and_stamp_that_was_not_written() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let flow = flow_document(readings(&fixture.path, ALL_HEAVY, NOW), NOW);
    let feeds = publish(&fixture.dir.path().join("docs"), Some(&flow), None);
    let report = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert_verified(&conflator, &fixture, &report);

    // Behind the conflator's back: a record on an edge it never wrote (the other carriageway),
    // a record it wrote set back to unknown, and a stamp on a tile it never wrote.
    let records = fixture.records();
    let lost = fixture.path[fixture.path.len() / 4].id;
    let record = records[&lost];
    let (stray, _) = other_way(&fixture);
    assert!(!records.contains_key(&stray));
    let with_records = fixture.tiles_with_records();
    let untouched = fixture
        .tiles
        .iter()
        .find(|tile| !with_records.contains(&tile.id))
        .unwrap()
        .id;
    {
        let writer = TrafficTileProvider::new_mutable(fixture.extract_path()).unwrap();
        // SAFETY: Nothing else writes the extract while a test writes it, and nothing truncates it.
        unsafe {
            writer.update_speed_for_edge(stray, record).unwrap();
            writer
                .update_speed_for_edge(lost, TrafficSpeed::default())
                .unwrap();
            writer.set_last_update(untouched, 1).unwrap();
        }
        writer.flush().unwrap();
    }

    let verification = conflator.verify().unwrap();
    assert!(!verification.holds());
    assert_eq!(
        (verification.wrong_records, verification.wrong_stamps),
        (2, 1)
    );
    // Counting alone can't tell: as many records with a speed, and as many closed.
    assert_eq!(verification.held, report.edges_written);
    assert_eq!(verification.closed, report.edges_closed);
    assert_eq!(verification.examples.len(), 3);
    for difference in [
        Difference::Record {
            edge: stray,
            meant: TrafficSpeed::default(),
            found: record,
        },
        Difference::Record {
            edge: lost,
            meant: record,
            found: TrafficSpeed::default(),
        },
        Difference::Stamp {
            tile: untouched,
            meant: 0,
            found: 1,
        },
    ] {
        assert!(
            verification.examples.contains(&difference),
            "{difference:?}"
        );
    }

    // The next cycle writes its own records again, but knows nothing of the stray record
    // or the stamp: those are still found.
    let report = conflator.cycle(feeds.feeds(), NOW + 30).unwrap();
    assert_eq!(report.edges_cleared, 0);
    let verification = conflator.verify().unwrap();
    assert_eq!(
        (verification.wrong_records, verification.wrong_stamps),
        (1, 1)
    );
    assert_eq!(verification.held, report.edges_written + 1);
}

#[test]
fn verification_holds_over_cycles_that_write_clear_and_expire() {
    let fixture = Fixture::new();
    let mut conflator = fixture.conflator();
    let docs = fixture.dir.path().join("docs");
    let free_flow = free_flow_at_stations(&fixture);
    let heavy = |meters| {
        let (_, edge) = point_along(&fixture.path, meters);
        let facts = edge_facts(&fixture.provider, edge).unwrap();
        f64::from(facts.speed_kph) / 2.0
    };
    // Two stations measure what free flow means, two a slower speed; a closure, in force for
    // two minutes, from the second station to the third.
    let speeds = [
        Some(free_flow[0]),
        Some(free_flow[1]),
        Some(heavy(STATIONS_M[2])),
        Some(heavy(STATIONS_M[3])),
    ];
    let flow = flow_document(measured(&fixture.path, speeds, NOW), NOW);
    let alerts = alerts_document(
        vec![closure(
            "stretch",
            RoadEffect::Closed,
            location(&fixture.path, 230.0, Direction::Northbound),
            Some(location(&fixture.path, 400.0, Direction::Northbound)),
            Some(NOW + 120),
        )],
        NOW,
    );
    let feeds = publish(&docs, Some(&flow), Some(&alerts));
    let first = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert!(first.edges_closed > 0);
    assert!(first.edges_written > first.edges_closed);
    assert_verified(&conflator, &fixture, &first);

    // A minute on, the last station falls silent: its edges are cleared.
    let mut speeds = speeds;
    speeds[3] = None;
    let flow = flow_document(measured(&fixture.path, speeds, NOW + 60), NOW + 60);
    let feeds = publish(&docs, Some(&flow), Some(&alerts));
    let report = conflator.cycle(feeds.feeds(), NOW + 60).unwrap();
    assert!(report.edges_cleared > 0);
    assert_eq!(report.edges_closed, first.edges_closed);
    assert_verified(&conflator, &fixture, &report);

    // Three minutes on, the closure is over: its edges take speeds again or are cleared.
    let report = conflator.cycle(feeds.feeds(), NOW + 180).unwrap();
    assert_eq!(report.edges_closed, 0);
    assert!(report.edges_written > 0);
    assert_verified(&conflator, &fixture, &report);
    let written = report.edges_written;

    // The readings document expires: everything is cleared, and the tiles cleared are stamped.
    let report = conflator.cycle(feeds.feeds(), NOW + 400).unwrap();
    assert_eq!(
        report.readings[0].unused,
        Some(Unused::Expired {
            age_s: 340,
            expiry_s: 300
        })
    );
    assert!(report.events[0].used);
    assert_eq!(report.edges_written, 0);
    assert_eq!(report.edges_cleared, written);
    assert!(report.tiles_stamped > 0);
    assert!(fixture.records().is_empty());
    assert_verified(&conflator, &fixture, &report);
    let stamps = fixture.stamps();
    assert!(
        stamps
            .values()
            .any(|&stamp| stamp == u64::try_from(NOW + 400).unwrap())
    );

    // With nothing to write or clear, nothing is stamped.
    let report = conflator.cycle(feeds.feeds(), NOW + 430).unwrap();
    assert_eq!((report.edges_cleared, report.tiles_stamped), (0, 0));
    assert_eq!(fixture.stamps(), stamps);
    assert_verified(&conflator, &fixture, &report);
}

/// The fixture's tiles, which can't be read at all while `failing` is set,
/// as if the storage under them failed.
struct Unreadable<'a> {
    tiles: &'a DirectoryGraphTileProvider,
    failing: AtomicBool,
}

impl Unreadable<'_> {
    fn check(&self, id: GraphId) -> Result<(), GraphTileProviderError> {
        if self.failing.load(Ordering::Relaxed) {
            let error = std::io::Error::other(format!("tile {} failed", id.tile_base_id()));
            return Err(GraphTileProviderError::Io(error));
        }
        Ok(())
    }
}

impl GraphTileProvider for Unreadable<'_> {
    type TileHandle = <DirectoryGraphTileProvider as GraphTileProvider>::TileHandle;

    fn with_tile_containing<F, T>(
        &self,
        graph_id: GraphId,
        process: F,
    ) -> Result<T, GraphTileProviderError>
    where
        F: FnOnce(&GraphTileView) -> T,
    {
        self.check(graph_id)?;
        self.tiles.with_tile_containing(graph_id, process)
    }

    fn get_handle_for_tile_containing(
        &self,
        graph_id: GraphId,
    ) -> Result<Self::TileHandle, GraphTileProviderError> {
        self.check(graph_id)?;
        self.tiles.get_handle_for_tile_containing(graph_id)
    }

    fn contains_tile(&self, graph_id: GraphId) -> Result<bool, GraphTileProviderError> {
        self.check(graph_id)?;
        self.tiles.contains_tile(graph_id)
    }
}

#[test]
fn tiles_that_cant_be_read_leave_out_only_what_needs_them() {
    let fixture = Fixture::new();
    let tiles = Unreadable {
        tiles: &fixture.provider,
        failing: AtomicBool::new(false),
    };
    let mut conflator = fixture.conflator_over(&tiles);
    let docs = fixture.dir.path().join("docs");
    // The road's first two stations in one feed and its last two in another,
    // and a closure between the second and the third.
    let stations = readings(&fixture.path, [Some(FlowLevel::Heavy); 4], NOW);
    let feed = |name: &str, readings: &[PointReading]| {
        let mut document = Document::new("test", name, NOW);
        document.readings = readings.to_vec();
        document
    };
    let west = feed("west", &stations[..2]);
    let east = feed("east", &stations[2..]);
    let alerts = alerts_document(
        vec![closure(
            "stretch",
            RoadEffect::Closed,
            location(&fixture.path, 230.0, Direction::Northbound),
            Some(location(&fixture.path, 400.0, Direction::Northbound)),
            None,
        )],
        NOW,
    );
    let publish = |west: &Document| {
        publish_all(
            &docs,
            &[
                (FeedKind::Readings, west),
                (FeedKind::Readings, &east),
                (FeedKind::Events, &alerts),
            ],
        )
    };
    let feeds = publish(&west);
    let first = conflator.cycle(feeds.feeds(), NOW).unwrap();
    assert!(
        first
            .readings
            .iter()
            .all(|feed| feed.used && !feed.edges.is_empty())
    );
    assert!(first.edges_closed > 0);
    assert_verified(&conflator, &fixture, &first);

    // A station of the first feed changes while no tile can be read: its feed is left out
    // and its edges cleared, the closure placed on its line is skipped, and the other feed,
    // matched already, is written as before.
    tiles.failing.store(true, Ordering::Relaxed);
    let mut moved = stations[..2].to_vec();
    moved[0].id = "station-0-moved".to_owned();
    let feeds = publish(&feed("west", &moved));
    let failed = conflator.cycle(feeds.feeds(), NOW + 30).unwrap();
    let Some(Unused::MatchFailed { error }) = &failed.readings[0].unused else {
        panic!("{:?}", failed.readings[0]);
    };
    assert!(error.starts_with("read the graph"), "{error}");
    assert!(!failed.readings[0].used);
    assert!(failed.readings[1].used && !failed.readings[1].edges.is_empty());
    let skipped: Vec<_> = failed.events[0]
        .closures
        .iter()
        .map(|closure| closure.skipped)
        .collect();
    assert_eq!(skipped, [Some(SkipReason::TilesUnreadable)]);
    assert_eq!(failed.edges_closed, 0);
    assert!(failed.edges_cleared > 0);
    assert_verified(&conflator, &fixture, &failed);

    // With the tiles readable again, neither is tried again until what it depends on changes.
    tiles.failing.store(false, Ordering::Relaxed);
    let again = conflator.cycle(feeds.feeds(), NOW + 60).unwrap();
    assert_eq!(again.readings[0].unused, failed.readings[0].unused);
    assert_eq!(again.events[0].closures, failed.events[0].closures);
    assert_eq!(again.edges_written, failed.edges_written);

    // The feed's stations change back: it is matched, and the closure placed on its line.
    let feeds = publish(&west);
    let report = conflator.cycle(feeds.feeds(), NOW + 90).unwrap();
    assert_eq!(report.readings[0].unused, None);
    assert!(report.readings[0].used);
    assert_eq!(report.edges_closed, first.edges_closed);
    assert_eq!(report.edges_written, first.edges_written);
    assert_verified(&conflator, &fixture, &report);
}
