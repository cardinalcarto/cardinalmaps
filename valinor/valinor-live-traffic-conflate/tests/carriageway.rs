//! Carriageway lines over the workspace's fixture tiles (Andorra), with synthetic stations.
//!
//! The stations are made up, as in `andorra.rs` and `milepost.rs`: points along one carriageway
//! of the CG-1, found by walking the graph, with mileposts in kilometers from the walk's start.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::Path;

use valhalla_graphtile::GraphId;
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::DirectoryGraphTileProvider;
use valinor_live_traffic::{Direction, FlowLevel, PointReading, RoadLocation};
use valinor_live_traffic_conflate::carriageway::{
    CarriagewayLine, LineSettings, TileGraph, build_lines,
};
use valinor_live_traffic_conflate::chain::build_chains;
use valinor_live_traffic_conflate::graph::{
    EdgeFacts, edge_facts, edges_leaving, edges_near, heading_difference_deg, opposing_edge,
};
use valinor_live_traffic_conflate::knowledge::{
    RoadKnowledge, RoadSpec, StationDoubt, UnknownRoad,
};
use valinor_live_traffic_conflate::line_placement::{
    LineDrop, NoClaim, PlacedBy, PlacementSettings, place_feed,
};
use valinor_live_traffic_conflate::line_report::{lines_geojson, lines_report};
use valinor_live_traffic_conflate::settings::MatchSettings;

const ROAD: &str = "CG-1";

/// A made-up provider: its designations are the map's route numbers,
/// and its mileposts are kilometers rising northbound.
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
}

fn provider() -> DirectoryGraphTileProvider {
    DirectoryGraphTileProvider::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures/andorra-tiles"),
        NonZeroUsize::new(64).unwrap(),
    )
}

/// One carriageway of the road, walked from a known point north-eastward: its edges in order,
/// up to the first roundabout, some 680 m on (as in `milepost.rs`).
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

/// The point `meters` along the walk.
fn point_along(path: &[EdgeFacts], meters: f64) -> PointLL {
    let mut before = 0.0;
    for edge in path {
        let length = f64::from(edge.length_m);
        if meters <= before + length {
            return edge.point_at((meters - before) / length).unwrap();
        }
        before += length;
    }
    panic!("the walk is shorter than {meters} m");
}

const STATIONS_M: [f64; 5] = [80.0, 200.0, 330.0, 460.0, 600.0];

fn reading(id: &str, direction: Direction, milepost_km: f64, position: PointLL) -> PointReading {
    PointReading {
        id: id.to_owned(),
        location: RoadLocation {
            road: Some(ROAD.to_owned()),
            direction,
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

/// Stations in one direction, each where its milepost says along the walk.
fn readings(path: &[EdgeFacts], direction: Direction) -> Vec<PointReading> {
    STATIONS_M
        .iter()
        .enumerate()
        .map(|(index, &meters)| {
            reading(
                &format!("{direction:?}-{index}"),
                direction,
                meters / 1000.0,
                point_along(path, meters),
            )
        })
        .collect()
}

fn lines(provider: &DirectoryGraphTileProvider, readings: &[PointReading]) -> Vec<CarriagewayLine> {
    let (chains, dropped) = build_chains(readings, &Kilometers, 0.3);
    assert!(dropped.is_empty(), "{dropped:?}");
    build_lines(provider, &chains, 1000.0, &LineSettings::default(), 2).unwrap()
}

fn line_edges(line: &CarriagewayLine) -> Vec<GraphId> {
    line.pieces
        .iter()
        .flat_map(|piece| piece.edges.iter().map(|edge| edge.edge))
        .collect()
}

/// Whether `inner` appears in `outer` as a contiguous run.
fn contains_run(outer: &[GraphId], inner: &[GraphId]) -> bool {
    inner.is_empty() || outer.windows(inner.len()).any(|window| window == inner)
}

#[test]
fn the_line_runs_along_the_walked_carriageway_in_order() {
    let provider = provider();
    let path = walk(&provider);
    let walked: Vec<GraphId> = path.iter().map(|edge| edge.id).collect();
    let built = lines(&provider, &readings(&path, Direction::Northbound));
    assert_eq!(built.len(), 1);
    let line = &built[0];
    assert_eq!(line.pieces.len(), 1, "{:?}", line.failure());
    assert!(line.start_failures.is_empty());
    let piece = &line.pieces[0];
    let edges = line_edges(line);
    // The edges the stations stand on, from the first station's to the last's.
    let first = walked
        .iter()
        .position(|&id| id == piece.edges[piece.joined[0].edge_index].edge)
        .unwrap();
    let last = walked
        .iter()
        .position(|&id| id == piece.edges[piece.joined[1].edge_index].edge)
        .unwrap();
    assert!(
        contains_run(&edges, &walked[first..=last]),
        "{edges:?} vs {walked:?}"
    );
    // Every station lies on it, in order, where its milepost says (to within a few meters:
    // the walk starts at the line's first edge or after it).
    assert_eq!(piece.on_line.len(), STATIONS_M.len());
    assert!(piece.on_line.iter().all(|station| station.offset_m < 1.0));
    let start_of_walk = piece.joined[0].along_m - STATIONS_M[0];
    for (station, meters) in piece.on_line.iter().zip(STATIONS_M) {
        assert!(
            (station.along_m - start_of_walk - meters).abs() < 2.0,
            "{station:?} at {meters} m"
        );
    }
    // Cumulative distances add up, and never both directions of a segment.
    for pair in piece.edges.windows(2) {
        assert!((pair[0].start_m + pair[0].length_m - pair[1].start_m).abs() < 1e-9);
    }
    let set: HashSet<GraphId> = edges.iter().copied().collect();
    for &edge in &edges {
        if let Some(back) = opposing_edge(&provider, edge).unwrap() {
            assert!(!set.contains(&back));
        }
    }
}

#[test]
fn the_other_direction_never_uses_the_walked_edges() {
    let provider = provider();
    let path = walk(&provider);
    let walked: HashSet<GraphId> = path.iter().map(|edge| edge.id).collect();
    // The same points, signed southbound: mileposts fall in the order of travel.
    let built = lines(&provider, &readings(&path, Direction::Southbound));
    assert_eq!(built.len(), 1);
    let line = &built[0];
    assert_eq!(line.pieces.len(), 1, "{:?}", line.failure());
    let edges = line_edges(line);
    // Between its stations, the line is on the other carriageway (the road is divided here,
    // some 50 m apart). Beyond them it may share edges with the walk: extended back from its
    // first station, it runs through the roundabout the walk ends in, which both use.
    let piece = &line.pieces[0];
    let between = &piece.edges[piece.joined[0].edge_index..=piece.joined[1].edge_index];
    assert!(between.iter().all(|edge| !walked.contains(&edge.edge)));
    // The walked carriageway is one-way: its opposing edges can't be driven,
    // so the other direction can only be the other carriageway.
    for edge in &path {
        let back = opposing_edge(&provider, edge.id).unwrap().unwrap();
        assert!(!edge_facts(&provider, back).unwrap().drivable);
    }
    // And it runs south-west, the walk's way back.
    let point_of = |station: &valinor_live_traffic_conflate::carriageway::StationOnLine| {
        let edge = &piece.edges[station.edge_index];
        edge_facts(&provider, edge.edge)
            .unwrap()
            .point_at((station.along_m - edge.start_m) / edge.length_m)
            .unwrap()
    };
    let heading = point_of(&piece.joined[0]).heading(point_of(&piece.joined[1]));
    assert!(heading_difference_deg(heading, 225.0) < 60.0, "{heading}");
    let mut graph = TileGraph::new(&provider);
    let report = lines_report(&mut graph, &built, 1000.0).unwrap();
    assert_eq!(piece.on_line.len(), STATIONS_M.len(), "{report}");
    assert_eq!(edges.len(), edges.iter().collect::<HashSet<_>>().len());
}

#[test]
fn a_station_with_coordinates_off_the_road_changes_nothing() {
    let provider = provider();
    let path = walk(&provider);
    let good = lines(&provider, &readings(&path, Direction::Northbound));
    let mut moved = readings(&path, Direction::Northbound);
    // The middle station 0.0015 degrees (some 150 m) north-west of the road.
    let location = &mut moved[2].location;
    location.lat = location.lat.map(|lat| lat + 0.0011);
    location.lon = location.lon.map(|lon| lon - 0.0011);
    let bad = lines(&provider, &moved);
    assert_eq!(line_edges(&good[0]), line_edges(&bad[0]));
    assert_eq!(bad[0].pieces[0].on_line.len(), STATIONS_M.len() - 1);

    // The reports render.
    let mut graph = TileGraph::new(&provider);
    let report = lines_report(&mut graph, &bad, 1000.0).unwrap();
    assert!(
        report.contains("not within reach: Northbound-2"),
        "{report}"
    );
    let geojson = lines_geojson(&mut graph, &bad).unwrap();
    assert_eq!(geojson["type"], "FeatureCollection");
}

#[test]
fn both_directions_are_placed_and_govern_only_their_own_edges() {
    let provider = provider();
    let path = walk(&provider);
    let mut all = readings(&path, Direction::Northbound);
    all.extend(readings(&path, Direction::Southbound));
    // The middle northbound station some 150 m off the road: placed by its milepost.
    let location = &mut all[2].location;
    location.lat = location.lat.map(|lat| lat + 0.0011);
    location.lon = location.lon.map(|lon| lon - 0.0011);
    let built = lines(&provider, &all);
    assert_eq!(built.len(), 2);
    let mut graph = TileGraph::new(&provider);
    let index = |id: &str| {
        all.iter()
            .position(|reading| reading.id == id)
            .and_then(|i| u32::try_from(i).ok())
    };
    let placed = place_feed(
        &mut graph,
        &built,
        &index,
        1000.0,
        &PlacementSettings::default(),
        &MatchSettings::default(),
    )
    .unwrap();
    for (line, placement) in built.iter().zip(&placed.lines) {
        for outcome in &placement.stations {
            let station = &line.chain.stations[outcome.station];
            assert_eq!(
                outcome.dropped,
                None,
                "{} {:?}",
                station.id,
                outcome.dropped.map(|dropped| dropped.describe(&line.chain))
            );
            let position = outcome.position.unwrap();
            let expected = if station.id == "Northbound-2" {
                PlacedBy::Milepost {
                    between: [outcome.station - 1, outcome.station + 1],
                }
            } else {
                PlacedBy::Anchor
            };
            assert_eq!(position.by, expected, "{}", station.id);
        }
        // Positions are as far apart as the mileposts (stations stand where they say).
        let positions: Vec<f64> = placement
            .stations
            .iter()
            .map(|outcome| outcome.position.unwrap().along_m)
            .collect();
        let mileposts_m: Vec<f64> = line
            .chain
            .stations
            .iter()
            .map(|station| station.milepost * 1000.0)
            .collect();
        for (pair, meters) in positions.windows(2).zip(mileposts_m.windows(2)) {
            assert!(
                ((pair[1] - pair[0]) - (meters[1] - meters[0]).abs()).abs() < 15.0,
                "{} {positions:?}",
                line.label()
            );
        }
    }
    // Edges both lines use would take no claims (here they share none: the rule is tested in
    // `line_placement`), and every governed edge is a
    // carriageway of its own line's road in its direction.
    let sets: Vec<HashSet<GraphId>> = built
        .iter()
        .map(|line| line_edges(line).into_iter().collect())
        .collect();
    let shared: HashSet<GraphId> = sets[0].intersection(&sets[1]).copied().collect();
    assert!(!placed.edges.is_empty());
    for plan in &placed.edges {
        let id = GraphId::try_from_id(plan.edge).unwrap();
        assert!(!shared.contains(&id));
        let line = &built[plan.chain as usize];
        let facts = edge_facts(&provider, id).unwrap();
        assert!(
            facts.is_carriageway_of(&line.chain.spec.route_numbers, Some(line.chain.direction))
        );
        assert!(sets[plan.chain as usize].contains(&id));
    }
    assert!(placed.conflicts.is_empty());
    for (line, placement) in built.iter().zip(&placed.lines) {
        for (k, no_claim) in placement.no_claim.iter().enumerate() {
            for (&index, &why) in no_claim {
                if shared.contains(&line.pieces[k].edges[index].edge) {
                    assert_eq!(why, NoClaim::SharedWithOpposite);
                }
            }
        }
    }
}

#[test]
fn a_station_whose_milepost_is_far_from_its_coordinates_is_refused() {
    let provider = provider();
    let path = walk(&provider);
    let mut moved = readings(&path, Direction::Northbound);
    // The middle station 0.004 degrees (some 400 m) off the road: not an anchor, and its
    // milepost places it farther from its coordinates than a station may be.
    let location = &mut moved[2].location;
    location.lat = location.lat.map(|lat| lat + 0.003);
    location.lon = location.lon.map(|lon| lon - 0.003);
    let built = lines(&provider, &moved);
    let mut graph = TileGraph::new(&provider);
    let index = |id: &str| {
        moved
            .iter()
            .position(|reading| reading.id == id)
            .and_then(|i| u32::try_from(i).ok())
    };
    let placed = place_feed(
        &mut graph,
        &built,
        &index,
        1000.0,
        &PlacementSettings::default(),
        &MatchSettings::default(),
    )
    .unwrap();
    let outcome = &placed.lines[0].stations[2];
    assert!(
        matches!(outcome.dropped, Some(LineDrop::FarFromMilepostPosition { offset_m }) if offset_m > 300.0),
        "{outcome:?}"
    );
    assert_eq!(
        placed.lines[0]
            .stations
            .iter()
            .filter(|o| o.dropped.is_none())
            .count(),
        4
    );
}
