//! Stations placed on their line by milepost where their coordinates are off it, over the
//! workspace's fixture tiles (Andorra), with synthetic stations: the static match end to end
//! (chains, lines, calibration, placement, governed stretches).
//!
//! The stations are made up, as in `andorra.rs`: points along one carriageway of the CG-1,
//! found by walking the graph, with mileposts in kilometers from the walk's start.
//! One station's coordinates are then moved off the road,
//! as WSDOT's are in the SR 99 tunnel (where they sit on the surface streets above it).

use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::path::Path;

use valhalla_graphtile::GraphId;
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::DirectoryGraphTileProvider;
use valinor_live_traffic::{Direction, FlowLevel, PointReading, RoadLocation};
use valinor_live_traffic_conflate::chain::DropReason;
use valinor_live_traffic_conflate::graph::{
    EdgeFacts, edge_facts, edges_leaving, edges_near, heading_difference_deg, opposing_edge,
};
use valinor_live_traffic_conflate::knowledge::{
    MilepostDoubt, RoadKnowledge, RoadSpec, StationDoubt, UnknownRoad,
};
use valinor_live_traffic_conflate::report::{check_match, match_report};
use valinor_live_traffic_conflate::settings::MatchSettings;
use valinor_live_traffic_conflate::static_match::{
    PlacedBy, StaticMatch, StationStatus, build_static_match,
};

const ROAD: &str = "CG-1";

/// A made-up provider: its designations are the map's route numbers,
/// and its mileposts are kilometers rising northbound.
/// A station it names `Ramp` is never placed by milepost.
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

    fn measures_general_lanes(&self, _name: Option<&str>, _station_class: Option<&str>) -> bool {
        true
    }

    fn doubt(&self, _reading: &PointReading) -> Option<StationDoubt> {
        None
    }

    fn milepost_doubt(&self, reading: &PointReading) -> Option<MilepostDoubt> {
        (reading.name.as_deref() == Some("Ramp")).then_some(MilepostDoubt::CallsItselfARamp)
    }
}

fn provider() -> DirectoryGraphTileProvider {
    DirectoryGraphTileProvider::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures/andorra-tiles"),
        NonZeroUsize::new(64).unwrap(),
    )
}

/// One carriageway of the road, walked from a known point north-eastward: its edges in order,
/// up to the first roundabout, some 680 m on.
fn walk(provider: &DirectoryGraphTileProvider) -> Vec<EdgeFacts> {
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
    loop {
        let last = path.last().unwrap();
        let back = opposing_edge(provider, last.id).unwrap();
        let shape = &last.shape;
        let last_heading = shape[shape.len() - 2].heading(shape[shape.len() - 1]);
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

/// Where the synthetic stations stand along the walk, in meters.
/// Two on either side of the middle one, whose coordinates the tests move:
/// a station placed by milepost needs an anchor on either side.
const STATIONS_M: [f64; 5] = [80.0, 200.0, 330.0, 460.0, 600.0];

fn reading(id: &str, milepost_km: f64, position: PointLL) -> PointReading {
    PointReading {
        id: id.to_owned(),
        location: RoadLocation {
            road: Some(ROAD.to_owned()),
            direction: Direction::Northbound,
            milepost: Some(milepost_km),
            lat: Some(position.lat),
            lon: Some(position.lng),
            description: None,
        },
        name: None,
        station_class: None,
        observed_at: Some(0),
        level: Some(FlowLevel::FreeFlow),
        speed_kph: None,
    }
}

/// The stations, each where its milepost says.
fn readings(path: &[EdgeFacts]) -> Vec<PointReading> {
    STATIONS_M
        .iter()
        .enumerate()
        .map(|(index, &meters)| {
            reading(
                &format!("station-{index}"),
                meters / 1000.0,
                point_along(path, meters).0,
            )
        })
        .collect()
}

/// The nearest point off the walk near `meters`, at a distance from the walk's point within
/// `distance_m`, with no edge within the line's candidate radius (so that the station is no
/// anchor): where a provider's wrong coordinates might put a station.
/// (The fixture has no other drivable road within 80 m of the walked stretch,
/// so wrong coordinates on another road can't be made up here.)
fn off_every_road(
    provider: &DirectoryGraphTileProvider,
    path: &[EdgeFacts],
    meters: f64,
    distance_m: RangeInclusive<f64>,
) -> PointLL {
    let (point, _) = point_along(path, meters);
    let settings = MatchSettings::default();
    // Steps of a thousandth of a degree, in the eight compass directions.
    let mut candidates: Vec<PointLL> = (1..=12)
        .flat_map(|step| {
            let step = f64::from(step) * 0.001;
            [-1.0, 0.0, 1.0]
                .into_iter()
                .flat_map(move |x| [-1.0, 0.0, 1.0].map(move |y| (x * step, y * step)))
        })
        .filter(|&(dlng, dlat)| dlng != 0.0 || dlat != 0.0)
        .map(|(dlng, dlat)| PointLL::new(point.lng + dlng, point.lat + dlat))
        .filter(|away| distance_m.contains(&point.distance(*away)))
        .collect();
    candidates.sort_by(|a, b| point.distance(*a).total_cmp(&point.distance(*b)));
    candidates
        .into_iter()
        .find(|&away| {
            edges_near(
                provider,
                away,
                settings.lines.candidate_radius_m,
                |_| true,
                |_| true,
            )
            .unwrap()
            .is_empty()
        })
        .expect("the fixture has a point off every road near the walk")
}

fn static_match(provider: &DirectoryGraphTileProvider, readings: &[PointReading]) -> StaticMatch {
    build_static_match(
        "test/flow",
        provider,
        String::new(),
        readings,
        &Kilometers,
        &MatchSettings::default(),
        1,
    )
    .unwrap()
    .0
}

fn status<'a>(matched: &'a StaticMatch, id: &str) -> &'a StationStatus {
    &matched
        .stations
        .iter()
        .find(|station| station.id == id)
        .unwrap()
        .status
}

fn index(matched: &StaticMatch, id: &str) -> u32 {
    u32::try_from(
        matched
            .stations
            .iter()
            .position(|station| station.id == id)
            .unwrap(),
    )
    .unwrap()
}

/// Whether a station is placed as an anchor.
fn is_anchor(matched: &StaticMatch, id: &str) -> bool {
    matches!(
        status(matched, id),
        StationStatus::Matched {
            placed_by: PlacedBy::Anchor,
            ..
        }
    )
}

/// A dropped station's reason and its reason in full.
fn dropped<'a>(matched: &'a StaticMatch, id: &str) -> (DropReason, &'a str) {
    match status(matched, id) {
        StationStatus::Dropped { reason, detail } => (*reason, detail.as_deref().unwrap_or("")),
        other @ StationStatus::Matched { .. } => panic!("{id} is {other:?}"),
    }
}

/// The match's own checks find nothing wrong.
fn assert_checks_pass(provider: &DirectoryGraphTileProvider, matched: &StaticMatch) {
    let checks = check_match(provider, matched).unwrap();
    assert!(checks.edges_off_road.is_empty(), "{checks:?}");
    assert!(checks.edges_not_carriageway.is_empty(), "{checks:?}");
    assert!(checks.pairs_sharing_a_station.is_empty(), "{checks:?}");
}

#[test]
fn a_station_off_the_road_is_placed_by_its_milepost() {
    let provider = provider();
    let path = walk(&provider);
    let mut readings = readings(&path);
    let wrong = off_every_road(&provider, &path, STATIONS_M[2], 150.0..=250.0);
    readings[2] = reading("station-2", STATIONS_M[2] / 1000.0, wrong);
    let matched = static_match(&provider, &readings);

    let (truth, on) = point_along(&path, STATIONS_M[2]);
    let between = [index(&matched, "station-1"), index(&matched, "station-3")];
    match status(&matched, "station-2") {
        StationStatus::Matched {
            edge,
            offset_m,
            placed_by: PlacedBy::Milepost { between: found },
            ..
        } => {
            assert_eq!(*edge, on.value());
            assert_eq!(*found, between);
            // The offset is from the wrong coordinates to the placed point.
            assert!(
                (offset_m - wrong.distance(truth)).abs() < 20.0,
                "{offset_m}"
            );
        }
        other => panic!("station-2 is {other:?}"),
    }
    // The others are anchors.
    for id in ["station-0", "station-1", "station-3", "station-4"] {
        assert!(
            is_anchor(&matched, id),
            "{id} is {:?}",
            status(&matched, id)
        );
    }
    // Station 2 governs its own edge, and the governed edges are all the walk's.
    let walked: Vec<u64> = path.iter().map(|edge| edge.id.value()).collect();
    assert!(matched.edges.iter().all(|plan| walked.contains(&plan.edge)));
    let station_2 = index(&matched, "station-2");
    assert!(
        matched
            .edges
            .iter()
            .filter(|plan| plan.edge == on.value())
            .flat_map(|plan| &plan.claims)
            .any(|claim| claim.station == station_2)
    );
    assert_checks_pass(&provider, &matched);
}

#[test]
fn the_same_station_with_good_coordinates_is_an_anchor() {
    let provider = provider();
    let path = walk(&provider);
    let matched = static_match(&provider, &readings(&path));
    for station in &matched.stations {
        assert!(is_anchor(&matched, &station.id), "{station:?}");
    }
    assert_eq!(matched.chains.len(), 1);
    assert_eq!(matched.chains[0].pieces, 1);
    assert_checks_pass(&provider, &matched);
}

#[test]
fn a_station_beyond_the_last_anchor_is_never_placed_by_milepost() {
    let provider = provider();
    let path = walk(&provider);
    let mut readings = readings(&path);
    let wrong = off_every_road(&provider, &path, STATIONS_M[4], 150.0..=800.0);
    readings[4] = reading("station-4", STATIONS_M[4] / 1000.0, wrong);
    let matched = static_match(&provider, &readings);
    assert_eq!(
        dropped(&matched, "station-4").0,
        DropReason::BeyondEndAnchors
    );
    assert_checks_pass(&provider, &matched);
}

#[test]
fn a_milepost_step_places_nothing_by_milepost_across_it() {
    let provider = provider();
    let path = walk(&provider);
    let mut readings = readings(&path);
    let wrong = off_every_road(&provider, &path, STATIONS_M[2], 150.0..=250.0);
    readings[2] = reading("station-2", STATIONS_M[2] / 1000.0, wrong);
    // The mileposts step 400 m between stations 1 and 3 (a milepost equation, say):
    // the line still joins them, but calibration breaks there.
    readings[3].location.milepost = Some((STATIONS_M[3] + 400.0) / 1000.0);
    readings[4].location.milepost = Some((STATIONS_M[4] + 400.0) / 1000.0);
    let matched = static_match(&provider, &readings);
    let (reason, detail) = dropped(&matched, "station-2");
    assert_eq!(reason, DropReason::BetweenStretches, "{detail}");
    assert!(
        detail.contains("Step between station-1 and station-3"),
        "{detail}"
    );
    // Its neighbors are anchors either side of the step, and still govern.
    assert!(is_anchor(&matched, "station-1"));
    assert!(is_anchor(&matched, "station-3"));
    assert_checks_pass(&provider, &matched);
}

#[test]
fn coordinates_too_far_from_the_milepost_position_are_refused() {
    let provider = provider();
    let path = walk(&provider);
    let mut readings = readings(&path);
    let cap = MatchSettings::default().milepost_max_offset_m;
    let wrong = off_every_road(&provider, &path, STATIONS_M[2], cap + 20.0..=3.0 * cap);
    readings[2] = reading("station-2", STATIONS_M[2] / 1000.0, wrong);
    let matched = static_match(&provider, &readings);
    let (reason, detail) = dropped(&matched, "station-2");
    assert_eq!(reason, DropReason::FarFromMilepostPosition);
    // The report says so.
    let report = match_report(&matched, None);
    assert!(report.contains(detail), "{report}");
    assert!(
        detail.contains("from where its milepost places it on the line"),
        "{detail}"
    );
    assert!(report.contains("- dropped, coordinates far from where its milepost places it: 1"));
    assert_checks_pass(&provider, &matched);
}

#[test]
fn a_station_named_a_ramp_is_never_placed_by_milepost() {
    let provider = provider();
    let path = walk(&provider);
    let mut readings = readings(&path);
    let wrong = off_every_road(&provider, &path, STATIONS_M[2], 150.0..=250.0);
    readings[2] = reading("station-2", STATIONS_M[2] / 1000.0, wrong);
    readings[2].name = Some("Ramp".to_owned());
    let matched = static_match(&provider, &readings);
    let (reason, detail) = dropped(&matched, "station-2");
    assert_eq!(reason, DropReason::MilepostDoubted);
    for id in ["station-0", "station-1", "station-3", "station-4"] {
        assert!(
            is_anchor(&matched, id),
            "{id} is {:?}",
            status(&matched, id)
        );
    }
    let report = match_report(&matched, None);
    assert!(
        report.contains("not placed by milepost: its name calls it a ramp"),
        "{report}"
    );
    assert!(report.contains(detail));
    assert_checks_pass(&provider, &matched);
}

#[test]
fn a_station_named_a_ramp_is_still_an_anchor_by_good_coordinates() {
    let provider = provider();
    let path = walk(&provider);
    let mut readings = readings(&path);
    readings[2].name = Some("Ramp".to_owned());
    let matched = static_match(&provider, &readings);
    assert!(
        is_anchor(&matched, "station-2"),
        "{:?}",
        status(&matched, "station-2")
    );
}
