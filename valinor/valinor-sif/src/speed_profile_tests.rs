//! Regional speed profiles on the Andorra fixture tiles (two of them carry generated predicted
//! speeds): speeds an edge has in its tile win, the profile fills in only what it lacks,
//! edges are placed by their start node, and a profile that covers no edge changes nothing.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use enumset::EnumSet;
use serde_json::{Value, json};
use valhalla_graphtile::graph_tile::predicted_speeds::{DEFAULT_FLOW_MASK, FlowSource};
use valhalla_graphtile::graph_tile::{DirectedEdge, GraphTile};
use valhalla_graphtile::tile_provider::{DirectoryGraphTileProvider, GraphTileProvider};
use valhalla_graphtile::{GraphId, RoadClass, RoadUse};
use valhalla_proto::Costing as CostingProto;
use valhalla_proto::costing::Type as CostingType;
use zerocopy::{FromBytes, IntoBytes};

use crate::costing::edge_speed;
use crate::costing_options::parse_costing;
use crate::json::JsonValue;
use crate::time_info::TimeInfo;
use valinor_trace_report::{
    Cell, CellSize, ClassGroup, CurveRegion, HourOfWeek, RoadClass as TraceClass, TileId,
};

use crate::speed_profile::{
    Curve, Grid, PeriodValues, Row, STAND_IN_MIN_DENSITY, SpeedProfile, Values, class_name,
};
use crate::{AnyCosting, Costing};

/// Tuesday 08:10 and 03:10, local time, in seconds from Sunday 00:00.
const PEAK: u32 = 2 * 86_400 + 8 * 3_600 + 600;
const NIGHT: u32 = 2 * 86_400 + 3 * 3_600 + 600;

static TILES: LazyLock<DirectoryGraphTileProvider> = LazyLock::new(|| {
    DirectoryGraphTileProvider::new(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/andorra-predicted-tiles"),
        NonZeroUsize::new(8).expect("nonzero"),
    )
});

/// Time factors by class: weekday hours slow down by class, other days less;
/// untimed and free flow have values of their own, so each source can be told apart.
fn class_table(class: RoadClass) -> Value {
    let k = f64::from(class.discriminant());
    let weekday: Vec<f64> = (0..24)
        .map(|h| 1.0 + 0.02 * k + if (7..10).contains(&h) { 0.4 } else { 0.05 })
        .collect();
    json!({
        "weekday": weekday,
        "saturday": vec![1.1 + 0.01 * k; 24],
        "sunday": vec![1.05; 24],
        "untimed": 1.3 + 0.01 * k,
        "free_flow": 1.02,
    })
}

/// A profile over a rectangle with a hard edge, profiling every class but service roads.
fn profile(west: f64, south: f64, east: f64, north: f64) -> Arc<SpeedProfile> {
    profile_of_version(1, [west, south, east, north])
}

/// [`profile`] in a file of a version (version 2 keeps motorway ramps at their default).
fn profile_of_version(version: u32, bounds: [f64; 4]) -> Arc<SpeedProfile> {
    let [west, south, east, north] = bounds;
    let mut classes: serde_json::Map<String, Value> = [
        RoadClass::Motorway,
        RoadClass::Trunk,
        RoadClass::Primary,
        RoadClass::Secondary,
        RoadClass::Tertiary,
        RoadClass::Unclassified,
        RoadClass::Residential,
    ]
    .into_iter()
    .map(|c| (class_name(c).to_owned(), class_table(c)))
    .collect();
    let mut keep_default = vec!["service_other"];
    if version >= 2 {
        for c in classes.values_mut() {
            c["kind"] = json!("hourly");
        }
        keep_default.push("motorway_ramp");
    }
    let v = json!({
        "format": "valinor_speed_profile",
        "version": version,
        "regions": [{
            "name": "test",
            "area": {"type": "Polygon", "coordinates": [[
                [west, south], [east, south], [east, north], [west, north], [west, south]
            ]]},
            "taper_m": 0,
            "classes": classes,
            "keep_default": keep_default,
        }],
    });
    Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid profile"))
}

/// All of Andorra, and more.
fn andorra() -> Arc<SpeedProfile> {
    profile(0.0, 41.0, 3.0, 44.0)
}

/// Every edge in the fixture tiles: its ID, the edge, and its start node's position,
/// found by walking each node's edges (independently of how the profile finds start nodes).
fn edges() -> Vec<(GraphId, DirectedEdge, (f64, f64))> {
    let provider = &*TILES;
    let mut out = Vec::new();
    for tile_id in provider.tile_ids().expect("tile ids") {
        provider
            .with_tile_containing(tile_id, |tile| {
                let sw = tile.header().sw_corner();
                for node in tile.nodes() {
                    let c = node.coordinate_f64(sw);
                    let first = node.edge_index();
                    for i in first..first + u32::from(node.edge_count()) {
                        let id = tile_id.with_feature_index(u64::from(i)).expect("id");
                        let edge = tile.get_directed_edge(id).expect("edge");
                        out.push((id, edge.clone(), (c.x, c.y)));
                    }
                }
            })
            .expect("tile");
    }
    out
}

/// An edge's speed and sources, with or without a profile, as auto costing picks them.
fn speed(
    profile: Option<&SpeedProfile>,
    id: GraphId,
    mask: EnumSet<FlowSource>,
    seconds: Option<u32>,
) -> (u32, EnumSet<FlowSource>) {
    TILES
        .with_tile_containing(id, |tile| {
            let edge = tile.get_directed_edge(id).expect("edge");
            edge_speed(tile, edge, id, mask.as_repr(), seconds, 0, None, profile)
        })
        .expect("tile")
        .expect("speed")
}

/// What the profile gives an edge it covers: its default speed times the ratio, rounded as
/// mainline rounds predicted speeds.
fn expected_kph(edge: &DirectedEdge, ratio: f32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a small positive speed"
    )]
    let kph = ((f32::from(edge.speed()) * ratio).max(0.5) + 0.5) as u32;
    kph
}

/// Whether the profile may fill in an edge's speeds at all.
fn fillable(edge: &DirectedEdge) -> bool {
    edge.classification() != RoadClass::ServiceOther && edge.speed() > 0 && edge.is_road()
}

#[test]
fn a_profile_away_from_the_tiles_changes_nothing() {
    // A region in Washington State: no Andorra edge is in it or its band.
    let far = profile(-122.5, 47.2, -121.8, 47.9);
    let mut checked = 0;
    for (id, _, _) in edges() {
        {
            for mask in [
                DEFAULT_FLOW_MASK,
                FlowSource::FreeFlow.into(),
                EnumSet::empty(),
            ] {
                for seconds in [None, Some(PEAK), Some(NIGHT)] {
                    assert_eq!(
                        speed(Some(&far), id, mask, seconds),
                        speed(None, id, mask, seconds),
                        "{id} {mask:?} {seconds:?}"
                    );
                }
            }
            checked += 1;
        }
    }
    assert!(checked > 1000, "only {checked} edges");
}

#[test]
fn edges_keep_their_own_speeds_and_take_the_rest_from_the_profile() {
    let p = andorra();
    let (mut own_predicted, mut filled, mut kept) = (0, 0, 0);
    for (id, edge, (lon, lat)) in edges() {
        let edge = &edge;
        let mainline = |mask: EnumSet<FlowSource>, s| speed(None, id, mask, s);
        let with = |mask: EnumSet<FlowSource>, s| speed(Some(&p), id, mask, s);
        if !fillable(edge) {
            // Service roads (kept at their default), ferries, and edges without a speed.
            for s in [None, Some(PEAK), Some(NIGHT)] {
                assert_eq!(with(DEFAULT_FLOW_MASK, s), mainline(DEFAULT_FLOW_MASK, s));
            }
            kept += 1;
            continue;
        }
        let class = edge.classification();
        // With a time: an edge's own predicted speeds win; others take the profile's.
        if edge.has_predicted_speed() {
            for s in [PEAK, NIGHT] {
                let tile = mainline(DEFAULT_FLOW_MASK, Some(s));
                assert_eq!(tile.1, EnumSet::only(FlowSource::Predicted));
                assert_eq!(with(DEFAULT_FLOW_MASK, Some(s)), tile, "{id}");
            }
            own_predicted += 1;
        } else {
            for s in [PEAK, NIGHT] {
                let ratio = p.ratio(class, lon, lat, Some(s));
                assert_eq!(
                    with(DEFAULT_FLOW_MASK, Some(s)),
                    (expected_kph(edge, ratio), FlowSource::Predicted.into()),
                    "{id} at {s}"
                );
            }
            filled += 1;
        }
        // Without a time: the edge's own constrained flow speed, else the profile's
        // untimed one.
        let untimed = if edge.constrained_flow_speed() > 0 {
            mainline(DEFAULT_FLOW_MASK, None)
        } else {
            (
                expected_kph(edge, p.ratio(class, lon, lat, None)),
                FlowSource::ConstrainedFlow.into(),
            )
        };
        assert_eq!(with(DEFAULT_FLOW_MASK, None), untimed, "{id} untimed");
        // A mask without predicted speeds at night: free flow, the edge's own first.
        let mask = FlowSource::FreeFlow | FlowSource::ConstrainedFlow;
        let night = if edge.free_flow_speed() > 0 {
            mainline(mask, Some(NIGHT))
        } else {
            (
                expected_kph(edge, p.free_flow_ratio(class, lon, lat)),
                FlowSource::FreeFlow.into(),
            )
        };
        assert_eq!(with(mask, Some(NIGHT)), night, "{id} night");
        // No sources allowed: the default speed, whatever the profile says.
        assert_eq!(
            with(EnumSet::empty(), Some(PEAK)),
            mainline(EnumSet::empty(), Some(PEAK))
        );
    }
    assert!(
        own_predicted > 500,
        "only {own_predicted} edges with their own profile"
    );
    assert!(filled > 500, "only {filled} filled edges");
    assert!(kept > 100, "only {kept} kept edges");
}

#[test]
fn edges_are_placed_by_their_start_node() {
    // A hard-edged region over the eastern half of the fixture tile: an edge takes the
    // profile exactly when its start node is east of the line.
    let line = 1.55;
    let p = profile(line, 41.0, 3.0, 44.0);
    let (mut inside, mut outside) = (0, 0);
    for (id, edge, (lon, _)) in edges() {
        let edge = &edge;
        if !fillable(edge) || edge.has_predicted_speed() {
            continue;
        }
        let filled = speed(Some(&p), id, DEFAULT_FLOW_MASK, Some(PEAK))
            != speed(None, id, DEFAULT_FLOW_MASK, Some(PEAK));
        let source = speed(Some(&p), id, DEFAULT_FLOW_MASK, Some(PEAK)).1;
        if lon > line {
            assert_eq!(
                source,
                EnumSet::only(FlowSource::Predicted),
                "{id} at {lon}"
            );
            inside += 1;
        } else {
            assert!(!filled, "{id} at {lon} isn't in the region");
            assert!(source.is_empty() || edge.constrained_flow_speed() > 0);
            outside += 1;
        }
    }
    assert!(
        inside > 100 && outside > 100,
        "{inside} inside, {outside} outside"
    );
}

/// A costing with the request defaults filled in, as the front fills them.
fn costing(costing_type: CostingType, profile: Option<&Arc<SpeedProfile>>) -> AnyCosting {
    let doc = JsonValue::parse(b"{}").expect("json");
    let mut proto = CostingProto::default();
    parse_costing(&doc, "", &mut proto, &mut Vec::new(), Some(costing_type)).expect("options");
    AnyCosting::with_speed_profile(&proto, profile).expect("costing")
}

#[test]
fn costing_from_the_known_start_node_matches_looking_it_up() {
    let region = profile(1.55, 41.0, 3.0, 44.0);
    let grid = grid_and_region(&[
        ClassGroup::Motorway,
        ClassGroup::Arterial,
        ClassGroup::Local,
    ]);
    for profile in [&region, &grid] {
        let auto = costing(CostingType::Auto, Some(profile));
        let mut checked = 0;
        for tile_id in TILES.tile_ids().unwrap() {
            TILES
                .with_tile_containing(tile_id, |tile| {
                    for node in tile.nodes() {
                        for (offset, edge) in
                            tile.get_outbound_edges_from_node(node).iter().enumerate()
                        {
                            if !fillable(edge) {
                                continue;
                            }
                            let index = u64::from(node.edge_index()) + offset as u64;
                            let id = tile_id.with_feature_index(index).unwrap();
                            for seconds in [Some(PEAK), None] {
                                let time = TimeInfo::of_week(seconds);
                                assert_eq!(
                                    auto.edge_cost_from(edge, id, tile, node, &time).unwrap(),
                                    auto.edge_cost(edge, id, tile, &time).unwrap(),
                                    "{id} at {seconds:?}"
                                );
                            }
                            checked += 1;
                        }
                    }
                })
                .unwrap();
        }
        assert!(checked > 500);
    }
}

#[test]
fn auto_costing_times_edges_at_the_profile_speed() {
    let p = andorra();
    let auto = costing(CostingType::Auto, Some(&p));
    let plain = costing(CostingType::Auto, None);
    let provider = &*TILES;
    let mut checked = 0;
    for (id, edge, (lon, lat)) in edges() {
        let edge = &edge;
        if !fillable(edge) || edge.has_predicted_speed() || edge.length() < 50 {
            continue;
        }
        let (with, without) = provider
            .with_tile_containing(id, |tile| {
                (
                    auto.edge_cost(edge, id, tile, &TimeInfo::of_week(Some(PEAK)))
                        .expect("cost"),
                    plain
                        .edge_cost(edge, id, tile, &TimeInfo::of_week(Some(PEAK)))
                        .expect("cost"),
                )
            })
            .expect("tile");
        let kph = expected_kph(edge, p.ratio(edge.classification(), lon, lat, Some(PEAK)));
        #[expect(clippy::cast_precision_loss, reason = "lengths and speeds are small")]
        let secs = edge.length() as f32 * 3.6 / kph.max(1) as f32;
        assert!(
            (with.cost.secs - secs).abs() <= 1e-3 * secs,
            "{id}: {} s, not {secs} s at {kph} kph",
            with.cost.secs
        );
        assert_eq!(with.flow_sources, EnumSet::only(FlowSource::Predicted));
        assert!(without.flow_sources.is_empty() || edge.constrained_flow_speed() > 0);
        checked += 1;
    }
    assert!(checked > 100, "only {checked} edges");
}

#[test]
fn only_auto_costing_takes_the_profile() {
    let p = andorra();
    let provider = &*TILES;
    for costing_type in [CostingType::Pedestrian, CostingType::Bicycle] {
        let with = costing(costing_type, Some(&p));
        let without = costing(costing_type, None);
        for (id, edge, _) in edges() {
            let edge = &edge;
            let (a, b) = provider
                .with_tile_containing(id, |tile| {
                    (
                        with.edge_cost(edge, id, tile, &TimeInfo::of_week(Some(PEAK)))
                            .ok(),
                        without
                            .edge_cost(edge, id, tile, &TimeInfo::of_week(Some(PEAK)))
                            .ok(),
                    )
                })
                .expect("tile");
            // Debug, since impassable edges cost NaN.
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "{costing_type:?} {id}");
        }
    }
}

/// A timing test: `edge_cost` per edge, with the speed from the default, from a profile,
/// from a profile whose region is elsewhere, and decoded from predicted speeds in the tile.
/// Run it with `cargo test --release -p valinor-sif speed_profile_timings -- --ignored
/// --nocapture`. A guide, not a benchmark suite.
#[test]
#[ignore = "a timing test; run it in release mode"]
#[expect(clippy::too_many_lines, reason = "one table of cases")]
fn speed_profile_timings() {
    use core::hint::black_box;
    use std::time::Instant;

    let plain = DirectoryGraphTileProvider::new(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../valhalla-graphtile/fixtures/andorra-tiles"),
        NonZeroUsize::new(8).expect("nonzero"),
    );
    // The level 2 tile with generated predicted speeds on its edges, and the same tile without.
    let tile_id = GraphId::try_from_components(2, 763_927, 0).expect("tile id");
    let with_speeds = TILES.get_handle_for_tile_containing(tile_id).expect("tile");
    let without = plain.get_handle_for_tile_containing(tile_id).expect("tile");
    let here = andorra();
    let here_v2 = profile_of_version(2, [0.0, 41.0, 3.0, 44.0]);
    // A region's polygon is rarely a rectangle: the same region as a 256-gon around Andorra
    // (as a metro area's outline might have), for the cost of testing many sides.
    let here_v2_round = {
        let mut v = json_of(&here_v2);
        let ring: Vec<[f64; 2]> = (0..=256)
            .map(|i| {
                let a = f64::from(i % 256) * core::f64::consts::TAU / 256.0;
                [1.5 + 1.5 * a.cos(), 42.5 + 1.5 * a.sin()]
            })
            .collect();
        v["regions"][0]["area"]["coordinates"] = json!([ring]);
        Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid profile"))
    };
    let far = profile(-122.5, 47.2, -121.8, 47.9);
    // The largest level 2 tile, for the cost of finding start nodes among many.
    let big_id = GraphId::try_from_components(2, 763_926, 0).expect("tile id");
    let big = plain.get_handle_for_tile_containing(big_id).expect("tile");
    let all = [
        ClassGroup::Motorway,
        ClassGroup::Arterial,
        ClassGroup::Local,
    ];
    let grid_here = grid_profile(andorra_grid(&all));
    let grid_without_cells = grid_profile(andorra_grid_with(&all, false));
    let grid_and_region_here = grid_and_region(&all);
    let grid_elsewhere = grid_profile({
        let region = CurveRegion::containing(-122.3, 47.6).expect("region");
        let mut b = Grid::builder();
        b.insert_curve(
            region,
            ClassGroup::Local,
            Curve::new(&[0.5; 168]).expect("curve"),
        )
        .expect("new");
        for &class in ClassGroup::Local.classes() {
            let depths = PeriodValues {
                weekday_am: 1.0,
                weekday_pm: 1.0,
                weekend: 1.0,
            };
            let v = Values::new(2.0, depths).expect("valid");
            b.insert_region_values(region, class, v).expect("new");
        }
        b.build().expect("valid")
    });
    let cases = [
        ("large tile, no profile", &big, None),
        ("large tile, profile here", &big, Some(&here)),
        ("large tile, version 2 profile here", &big, Some(&here_v2)),
        (
            "large tile, version 2 profile here, 256-gon",
            &big,
            Some(&here_v2_round),
        ),
        ("large tile, grid here", &big, Some(&grid_here)),
        (
            "large tile, grid here without cells",
            &big,
            Some(&grid_without_cells),
        ),
        (
            "large tile, grid and region here",
            &big,
            Some(&grid_and_region_here),
        ),
        ("large tile, grid elsewhere", &big, Some(&grid_elsewhere)),
        ("tile without speeds, no profile", &without, None),
        ("tile without speeds, profile here", &without, Some(&here)),
        (
            "tile without speeds, profile elsewhere",
            &without,
            Some(&far),
        ),
        ("tile with predicted speeds, no profile", &with_speeds, None),
    ];
    for (name, tile, profile) in cases {
        let costing = costing(CostingType::Auto, profile);
        let tile_id = tile.graph_id();
        let edges: Vec<(GraphId, DirectedEdge)> = tile
            .directed_edges()
            .iter()
            .enumerate()
            .map(|(i, e)| (tile_id.with_feature_index(i as u64).expect("id"), e.clone()))
            .collect();
        let rounds = 50;
        let start = Instant::now();
        for r in 0..rounds {
            for (id, edge) in &edges {
                black_box(
                    costing
                        .edge_cost(edge, *id, &**tile, &TimeInfo::of_week(Some(PEAK + r * 61)))
                        .ok(),
                );
            }
        }
        #[expect(clippy::cast_precision_loss, reason = "a timing")]
        let ns = start.elapsed().as_nanos() as f64 / f64::from(rounds) / edges.len() as f64;
        println!("{name}: {} edges, edge_cost {ns:.1} ns", edges.len());
    }
}

/// A version 2 profile over all of Andorra that profiles motorway ramps only.
fn ramp_profile() -> Arc<SpeedProfile> {
    let mut ramp = class_table(RoadClass::Motorway);
    ramp["kind"] = json!("hourly");
    let kept: Vec<&str> = Row::ALL
        .iter()
        .filter(|r| **r != Row::MotorwayRamp)
        .map(|r| r.name())
        .collect();
    let v = json!({
        "format": "valinor_speed_profile",
        "version": 2,
        "regions": [{
            "name": "test",
            "area": {"type": "Polygon", "coordinates": [[
                [0.0, 41.0], [3.0, 41.0], [3.0, 44.0], [0.0, 44.0], [0.0, 41.0]
            ]]},
            "taper_m": 0,
            "classes": {"motorway_ramp": ramp},
            "keep_default": kept,
        }],
    });
    Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid profile"))
}

/// A copy of `edge` with another road class and use, as an edge's bytes hold them (the third
/// 64-bit field: use in bits 40 to 45, class in bits 54 to 56).
fn with_class_and_use(edge: &DirectedEdge, class: RoadClass, road_use: RoadUse) -> DirectedEdge {
    let mut bytes = edge.as_bytes().to_vec();
    let field = 16..24;
    let mut third = u64::from_le_bytes(bytes[field.clone()].try_into().expect("8 bytes"));
    third &= !((0x3f << 40) | (0x7 << 54));
    third |= (road_use as u64) << 40 | u64::from(class.discriminant()) << 54;
    bytes[field].copy_from_slice(&third.to_le_bytes());
    let out = DirectedEdge::read_from_bytes(&bytes).expect("an edge's bytes");
    assert_eq!(out.classification(), class);
    assert_eq!(out.road_use(), Ok(road_use));
    assert_eq!(out.speed(), edge.speed());
    out
}

/// A copy of `edge` with another road density (bits 50 to 53 of the third 64-bit field).
fn with_density(edge: &DirectedEdge, density: u8) -> DirectedEdge {
    let mut bytes = edge.as_bytes().to_vec();
    let field = 16..24;
    let mut third = u64::from_le_bytes(bytes[field.clone()].try_into().expect("8 bytes"));
    third &= !(0xf << 50);
    third |= u64::from(density) << 50;
    bytes[field].copy_from_slice(&third.to_le_bytes());
    let out = DirectedEdge::read_from_bytes(&bytes).expect("an edge's bytes");
    assert_eq!(out.density(), density);
    assert_eq!(out.classification(), edge.classification());
    assert_eq!(out.speed(), edge.speed());
    out
}

#[test]
fn version_2_gives_motorway_ramps_their_own_row() {
    // The fixture has no motorway ramps: make them from its roads without predicted speeds.
    let p = ramp_profile();
    let mut checked = 0;
    for (id, edge, (lon, lat)) in edges() {
        if !edge.is_road() || edge.speed() == 0 || edge.has_predicted_speed() {
            continue;
        }
        let at = |e: &DirectedEdge, profile: Option<&SpeedProfile>| {
            TILES
                .with_tile_containing(id, |tile| {
                    edge_speed(
                        tile,
                        e,
                        id,
                        DEFAULT_FLOW_MASK.as_repr(),
                        Some(PEAK),
                        0,
                        None,
                        profile,
                    )
                })
                .expect("tile")
                .expect("speed")
        };
        let ramp = with_class_and_use(&edge, RoadClass::Motorway, RoadUse::Ramp);
        assert_eq!(Row::of_edge(&ramp), Some(Row::MotorwayRamp));
        let ratio = p.ratio(Row::MotorwayRamp, lon, lat, Some(PEAK));
        assert!(ratio < 1.0);
        assert_eq!(
            at(&ramp, Some(&p)),
            (expected_kph(&ramp, ratio), FlowSource::Predicted.into()),
            "{id}"
        );
        // The ramp row is not the motorway class's: a mainline motorway keeps its speeds.
        let mainline = with_class_and_use(&edge, RoadClass::Motorway, RoadUse::Road);
        assert_eq!(at(&mainline, Some(&p)), at(&mainline, None), "{id}");
        // Ramps of other classes, and turn channels, take no row at all.
        let trunk_ramp = with_class_and_use(&edge, RoadClass::Trunk, RoadUse::Ramp);
        assert_eq!(Row::of_edge(&trunk_ramp), None);
        assert_eq!(at(&trunk_ramp, Some(&p)), at(&trunk_ramp, None), "{id}");
        let channel = with_class_and_use(&edge, RoadClass::Motorway, RoadUse::TurnChannel);
        assert_eq!(at(&channel, Some(&p)), at(&channel, None), "{id}");
        // A version 1 profile of every class leaves motorway ramps alone.
        assert_eq!(at(&ramp, Some(&andorra())), at(&ramp, None), "{id}");
        checked += 1;
    }
    assert!(checked > 500, "only {checked} edges");
}

/// Phones report traffic for exactly the edges a profile gives a road-class row, under the
/// same class (and the same JSON name).
#[test]
fn reported_edges_are_the_class_rows() {
    let mut reported = 0;
    let mut left_out = 0;
    for (id, edge, _) in edges() {
        let class = valinor_trace_report::reportable_class(&edge);
        match Row::of_edge(&edge) {
            Some(Row::Class(c)) => {
                assert_eq!(
                    class.map(valinor_trace_report::RoadClass::name),
                    Some(class_name(c)),
                    "{id}"
                );
                reported += 1;
            }
            Some(Row::MotorwayRamp) | None => {
                assert_eq!(class, None, "{id}");
                left_out += 1;
            }
        }
    }
    assert!(
        reported > 500 && left_out > 0,
        "{reported} reported, {left_out} left out"
    );
}

/// A grid over Andorra's curve region (the 4° square from 0°E, 42°N): curves for the groups
/// listed, every class of them at a level and depths of its own, and a tile and a district near
/// the middle with their own primary and residential values, so that edges there blend.
fn andorra_grid(groups: &[ClassGroup]) -> Grid {
    andorra_grid_with(groups, true)
}

/// [`andorra_grid`], with or without its cells (without, every edge takes the curve region's
/// values).
fn andorra_grid_with(groups: &[ClassGroup], cells: bool) -> Grid {
    let region = CurveRegion::containing(1.5, 42.5).expect("on the grid");
    let curve: Vec<f64> = HourOfWeek::all()
        .map(|h| match (h.day().is_weekend(), h.hour_of_day()) {
            (false, 7..=9 | 16..=18) => 1.0,
            (false, 10..=15) => 0.4,
            (true, 11..=16) => 0.6,
            _ => 0.0,
        })
        .collect();
    let curve = Curve::new(&curve).expect("curve");
    let depths = |k: f64| PeriodValues {
        weekday_am: 0.3 + k,
        weekday_pm: 0.5 + k,
        weekend: 0.2,
    };
    let mut b = Grid::builder();
    for &group in groups {
        b.insert_curve(region, group, curve.clone()).expect("new");
        for &class in group.classes() {
            let k = f64::from(class as u8) / 20.0;
            let v = Values::new(1.05 + k, depths(k)).expect("valid");
            b.insert_region_values(region, class, v).expect("new");
        }
    }
    let tile = TileId::containing(1.55, 42.55).expect("tile");
    let district = Cell::containing(1.55, 42.55, CellSize::District).expect("district");
    for class in [TraceClass::Primary, TraceClass::Residential] {
        if cells && groups.contains(&class.group()) {
            let v = Values::new(1.4, depths(0.4)).expect("valid");
            b.insert_cell_values(Cell::Tile(tile), class, v)
                .expect("new");
            let v = Values::new(1.8, depths(0.8)).expect("valid");
            b.insert_cell_values(district, class, v).expect("new");
        }
    }
    b.build().expect("valid")
}

fn grid_profile(grid: Grid) -> Arc<SpeedProfile> {
    let published = "2026-11-29".parse().expect("a date");
    Arc::new(SpeedProfile::from_grid(published, None, None, grid))
}

/// A profile's JSON, as a value.
fn json_of(p: &SpeedProfile) -> Value {
    serde_json::from_str(&p.to_json().expect("writes")).expect("json")
}

/// A version 2 file of one region over all of Andorra that profiles every row but service
/// roads, motorway ramps included.
fn andorra_region() -> Value {
    let mut v = json_of(&profile_of_version(2, [0.0, 41.0, 3.0, 44.0]));
    let mut ramp = class_table(RoadClass::Motorway);
    ramp["kind"] = json!("hourly");
    v["regions"][0]["classes"]["motorway_ramp"] = ramp;
    v["regions"][0]["keep_default"] = json!(["service_other"]);
    v
}

/// [`andorra_region`] alone.
fn region_only() -> Arc<SpeedProfile> {
    Arc::new(SpeedProfile::from_json(&andorra_region().to_string()).expect("valid profile"))
}

/// [`andorra_grid`] beside [`andorra_region`]'s region.
fn grid_and_region(groups: &[ClassGroup]) -> Arc<SpeedProfile> {
    let mut v = json_of(&grid_profile(andorra_grid(groups)));
    v["regions"] = andorra_region()["regions"].clone();
    Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid profile"))
}

/// The edge's speed and sources at a time, with the default flow mask.
fn timed(
    profile: Option<&SpeedProfile>,
    id: GraphId,
    s: Option<u32>,
) -> (u32, EnumSet<FlowSource>) {
    speed(profile, id, DEFAULT_FLOW_MASK, s)
}

#[test]
fn a_grid_fills_what_edges_lack_and_tiles_still_win() {
    let all = [
        ClassGroup::Motorway,
        ClassGroup::Arterial,
        ClassGroup::Local,
    ];
    let grid = grid_profile(andorra_grid(&all));
    let both = grid_and_region(&all);
    let region = region_only();
    let (mut own, mut filled, mut blended) = (0, 0, 0);
    let saturday = 6 * 86_400 + 13 * 3_600;
    let times = [None, Some(PEAK), Some(NIGHT), Some(saturday)];
    for (id, edge, (lon, lat)) in edges() {
        if !edge.is_road() || edge.speed() == 0 {
            // Ferries, turn channels, and edges without a speed: mainline's, whatever the file.
            for s in times {
                assert_eq!(timed(Some(&both), id, s), timed(None, id, s), "{id}");
            }
            continue;
        }
        let class = edge.classification();
        assert!(grid.grid_applies(class, lon, lat), "{id}");
        for s in times {
            // The grid wins over the region for every class it has a curve for.
            assert_eq!(
                timed(Some(&both), id, s),
                timed(Some(&grid), id, s),
                "{id} {s:?}"
            );
        }
        if edge.has_predicted_speed() {
            assert_eq!(
                timed(Some(&grid), id, Some(PEAK)),
                timed(None, id, Some(PEAK))
            );
            own += 1;
        } else {
            for s in [PEAK, NIGHT, saturday] {
                let ratio = grid.ratio(class, lon, lat, Some(s));
                assert!(ratio <= 1.0, "never faster than the default speed");
                assert_eq!(
                    timed(Some(&grid), id, Some(s)),
                    (expected_kph(&edge, ratio), FlowSource::Predicted.into()),
                    "{id} at {s}"
                );
            }
            filled += 1;
        }
        if edge.constrained_flow_speed() == 0 {
            assert_eq!(
                timed(Some(&grid), id, None),
                (
                    expected_kph(&edge, grid.ratio(class, lon, lat, None)),
                    FlowSource::ConstrainedFlow.into()
                ),
                "{id} untimed"
            );
        }
        let mask = FlowSource::FreeFlow | FlowSource::ConstrainedFlow;
        if edge.free_flow_speed() == 0 {
            assert_eq!(
                speed(Some(&grid), id, mask, Some(NIGHT)),
                (
                    expected_kph(&edge, grid.free_flow_ratio(class, lon, lat)),
                    FlowSource::FreeFlow.into()
                ),
                "{id} free flow"
            );
        }
        // Near the tile and district with values of their own, edges take a blend of them.
        let r = grid.free_flow_ratio(class, lon, lat);
        if matches!(class, RoadClass::Primary | RoadClass::Residential)
            && r < 1.0 / 1.4 - 1e-3
            && r > 1.0 / 1.8 + 1e-3
        {
            blended += 1;
        }
        // Motorway ramps never take the grid: the region's ramp row, or mainline's speeds.
        let ramp = with_class_and_use(&edge, RoadClass::Motorway, RoadUse::Ramp);
        let as_ramp = |p: Option<&SpeedProfile>| {
            TILES
                .with_tile_containing(id, |tile| {
                    edge_speed(
                        tile,
                        &ramp,
                        id,
                        DEFAULT_FLOW_MASK.as_repr(),
                        Some(PEAK),
                        0,
                        None,
                        p,
                    )
                })
                .expect("tile")
                .expect("speed")
        };
        assert_eq!(
            as_ramp(Some(&both)),
            as_ramp(Some(&region)),
            "{id} as a ramp"
        );
        assert_eq!(as_ramp(Some(&grid)), as_ramp(None), "{id} as a ramp");
    }
    assert!(own > 500 && filled > 500, "{own} own, {filled} filled");
    assert!(blended > 20, "only {blended} blended");
}

/// The arterial classes, whose worst values a motorway without values takes.
const ARTERIALS: [RoadClass; 4] = [
    RoadClass::Trunk,
    RoadClass::Primary,
    RoadClass::Secondary,
    RoadClass::Tertiary,
];

/// A motorway in a curve region with an arterial curve and no motorway curve takes the worst
/// of the arterial classes at its place, for every source, and a region's motorway row (real
/// numbers) wins over that. The fixture has no motorways: its roads are made into them.
#[test]
#[expect(
    clippy::float_cmp,
    reason = "one class's ratio, exactly, where every centre has the same worst class"
)]
fn motorways_without_values_take_the_worst_arterial_class() {
    let grid = grid_profile(andorra_grid(&[ClassGroup::Arterial]));
    let both = grid_and_region(&[ClassGroup::Arterial]);
    let region = region_only();
    let saturday = 6 * 86_400 + 13 * 3_600;
    let (mut checked, mut exact, mut slower) = (0, 0, 0);
    for (id, edge, (lon, lat)) in edges() {
        if !edge.is_road() || edge.speed() == 0 || edge.has_predicted_speed() {
            continue;
        }
        // In a built-up place, at each density from the least that counts
        // (the fixture's own roads are all at rural densities).
        let index = u8::try_from(id.feature_index() % 10).expect("below 10");
        let rural = with_class_and_use(&edge, RoadClass::Motorway, RoadUse::Road);
        let motorway = with_density(&rural, STAND_IN_MIN_DENSITY + index);
        assert_eq!(
            Row::of_edge(&motorway),
            Some(Row::Class(RoadClass::Motorway))
        );
        let speed_of =
            |motorway: &DirectedEdge, profile: Option<&SpeedProfile>, seconds: Option<u32>| {
                TILES
                    .with_tile_containing(id, |tile| {
                        edge_speed(
                            tile,
                            motorway,
                            id,
                            DEFAULT_FLOW_MASK.as_repr(),
                            seconds,
                            0,
                            None,
                            profile,
                        )
                    })
                    .expect("tile")
                    .expect("speed")
            };
        assert!(grid.grid_applies(RoadClass::Motorway, lon, lat), "{id}");
        // A rural motorway (any density below the least) keeps mainline's speeds, or a
        // region's row where there is one.
        let rural = with_density(&rural, index % STAND_IN_MIN_DENSITY);
        for s in [None, Some(PEAK), Some(NIGHT)] {
            assert_eq!(
                speed_of(&rural, Some(&grid), s),
                speed_of(&rural, None, s),
                "{id} {s:?}"
            );
            assert_eq!(
                speed_of(&rural, Some(&both), s),
                speed_of(&rural, Some(&region), s),
                "{id} {s:?}"
            );
        }
        let at = |profile: Option<&SpeedProfile>, seconds: Option<u32>| {
            speed_of(&motorway, profile, seconds)
        };
        for s in [None, Some(PEAK), Some(NIGHT), Some(saturday)] {
            let worst = ARTERIALS
                .map(|class| grid.ratio(class, lon, lat, s))
                .into_iter()
                .fold(f32::MAX, f32::min);
            let ratio = grid.ratio(RoadClass::Motorway, lon, lat, s);
            // Never better than the worst class there. Where the classes' worst changes
            // between the district centres around the edge, the blend of each centre's worst
            // is a little worse than the worst of the classes' blends.
            assert!(ratio <= worst + 1e-6, "{id} {s:?}: {ratio} against {worst}");
            exact += usize::from((ratio - worst).abs() < 1e-6);
            if let Some(s) = s {
                assert_eq!(
                    at(Some(&grid), Some(s)),
                    (expected_kph(&motorway, ratio), FlowSource::Predicted.into()),
                    "{id} at {s}"
                );
            }
            slower += usize::from(at(Some(&grid), s).0 < at(None, s).0);
            // A region's motorway row is the motorway's own numbers: over all of the
            // region, the grid's stand-ins give way to it.
            assert_eq!(at(Some(&both), s), at(Some(&region), s), "{id} {s:?}");
            checked += 1;
        }
        let free = ARTERIALS
            .map(|class| grid.free_flow_ratio(class, lon, lat))
            .into_iter()
            .fold(f32::MAX, f32::min);
        assert!(grid.free_flow_ratio(RoadClass::Motorway, lon, lat) <= free + 1e-6);
        // A motorway ramp still takes nothing from the grid.
        assert!(!grid.grid_applies(Row::MotorwayRamp, lon, lat));
    }
    assert!(checked > 2000, "only {checked}");
    // (The fixture's town is at the corner of the tile with values of its own, so most of
    // its edges are between centres whose worst class differs.)
    assert!(exact > 500 && exact < checked, "{exact} of {checked} exact");
    assert!(slower * 2 > checked, "{slower} of {checked} slower");
    // With the curve region's values alone, every centre has the same worst class,
    // and the motorway's ratio is that class's exactly.
    let flat = grid_profile(andorra_grid_with(&[ClassGroup::Arterial], false));
    for (id, _, (lon, lat)) in edges() {
        for s in [None, Some(PEAK), Some(NIGHT), Some(saturday)] {
            let worst = ARTERIALS
                .map(|class| flat.ratio(class, lon, lat, s))
                .into_iter()
                .fold(f32::MAX, f32::min);
            assert_eq!(flat.ratio(RoadClass::Motorway, lon, lat, s), worst, "{id}");
        }
    }
    // A grid with a motorway curve gives motorways its own values, whatever the arterials'.
    let own = grid_profile(andorra_grid(&[ClassGroup::Motorway, ClassGroup::Arterial]));
    let (lon, lat) = (1.2, 42.3);
    assert!(
        own.ratio(RoadClass::Motorway, lon, lat, Some(PEAK))
            > grid.ratio(RoadClass::Motorway, lon, lat, Some(PEAK)) + 0.01
    );
    // And one with only a local curve gives them nothing.
    let local = grid_profile(andorra_grid(&[ClassGroup::Local]));
    assert!(!local.grid_applies(RoadClass::Motorway, lon, lat));
}

/// Without stand-ins a lookup by point gives a motorway only the file's own numbers for
/// motorways, and every other class what it gets with them.
#[test]
#[expect(clippy::float_cmp, reason = "the same lookups, and the default's 1")]
fn a_lookup_without_stand_ins_gives_motorways_only_their_own_numbers() {
    let grid = grid_profile(andorra_grid(&[ClassGroup::Arterial]));
    let own = grid_profile(andorra_grid(&[ClassGroup::Motorway, ClassGroup::Arterial]));
    let (lon, lat) = (1.2, 42.3);
    let peak = Some(PEAK);
    assert!(grid.ratio(RoadClass::Motorway, lon, lat, peak) < 1.0);
    assert_eq!(
        grid.ratio_without_stand_ins(RoadClass::Motorway, lon, lat, peak),
        1.0
    );
    assert_eq!(
        own.ratio_without_stand_ins(RoadClass::Motorway, lon, lat, peak),
        own.ratio(RoadClass::Motorway, lon, lat, peak)
    );
    for class in ARTERIALS {
        assert_eq!(
            grid.ratio_without_stand_ins(class, lon, lat, peak),
            grid.ratio(class, lon, lat, peak)
        );
    }
}

/// A copy of `edge` as the first shortcut from its start node (the last 32-bit field: the
/// shortcut's mask in bits 14 to 20, and the flag in bit 28).
fn as_shortcut(edge: &DirectedEdge) -> DirectedEdge {
    let mut bytes = edge.as_bytes().to_vec();
    let field = 44..48;
    let mut seventh = u32::from_le_bytes(bytes[field.clone()].try_into().expect("4 bytes"));
    seventh &= !(0x7f << 14);
    seventh |= 1 << 14 | 1 << 28;
    bytes[field].copy_from_slice(&seventh.to_le_bytes());
    let out = DirectedEdge::read_from_bytes(&bytes).expect("an edge's bytes");
    assert!(out.is_shortcut());
    assert_eq!(out.density(), edge.density());
    assert_eq!(out.classification(), edge.classification());
    assert_eq!(out.speed(), edge.speed());
    out
}

/// A motorway shortcut takes stand-ins by its own density, as any edge does: the
/// length-weighted mean of the edges it stands for, which the tile builder gives it. So one
/// that is part built up and part rural takes them for all of its length or for none, by which
/// side of the least density its mean falls.
#[test]
fn a_motorway_shortcut_takes_stand_ins_by_its_mean_density() {
    let grid = grid_profile(andorra_grid(&[ClassGroup::Arterial]));
    // 8 km at density 10 and 12 km at density 2, as the builder averages and truncates
    // them: below the least. And 12 km at 10 and 8 km at 2: above it.
    let mean = |built_up_km: u32, rural_km: u32| {
        u8::try_from((built_up_km * 10 + rural_km * 2) / (built_up_km + rural_km)).expect("small")
    };
    let (mostly_rural, mostly_built_up) = (mean(8, 12), mean(12, 8));
    assert!(mostly_rural < STAND_IN_MIN_DENSITY && mostly_built_up >= STAND_IN_MIN_DENSITY);
    let (mut checked, mut slower) = (0, 0);
    for (id, edge, _) in edges() {
        if !edge.is_road() || edge.speed() == 0 || edge.has_predicted_speed() {
            continue;
        }
        let motorway = with_class_and_use(&edge, RoadClass::Motorway, RoadUse::Road);
        let speed_of = |edge: &DirectedEdge, profile: Option<&SpeedProfile>, seconds| {
            TILES
                .with_tile_containing(id, |tile| {
                    edge_speed(
                        tile,
                        edge,
                        id,
                        DEFAULT_FLOW_MASK.as_repr(),
                        seconds,
                        0,
                        None,
                        profile,
                    )
                })
                .expect("tile")
                .expect("speed")
        };
        for s in [None, Some(PEAK), Some(NIGHT)] {
            // Mostly rural: mainline's speeds over all of it, the built-up part included.
            let rural = as_shortcut(&with_density(&motorway, mostly_rural));
            assert_eq!(
                speed_of(&rural, Some(&grid), s),
                speed_of(&rural, None, s),
                "{id} {s:?}"
            );
            // Mostly built up: over all of it, what an edge of that density takes.
            let edge = with_density(&motorway, mostly_built_up);
            let built_up = as_shortcut(&edge);
            assert_eq!(
                speed_of(&built_up, Some(&grid), s),
                speed_of(&edge, Some(&grid), s),
                "{id} {s:?}"
            );
            slower +=
                usize::from(speed_of(&built_up, Some(&grid), s).0 < speed_of(&built_up, None, s).0);
            checked += 1;
        }
    }
    assert!(checked > 2000, "only {checked}");
    assert!(slower * 2 > checked, "{slower} of {checked} slower");
}

/// A profile's speed ratio for a class at a longitude, for one of the speed sources.
type RatioAt<'a> = &'a dyn Fn(&SpeedProfile, RoadClass, f64) -> f32;

/// Across a region's taper, its motorway row takes over from the grid's stand-in values by
/// the region's weight, as it takes over from the default speed without a grid: the region's
/// own ratio inside, the worst arterial class's outside the band, and no step between.
#[test]
fn a_region_s_motorway_row_takes_over_from_stand_ins_across_its_taper() {
    let grid = grid_profile(andorra_grid(&[ClassGroup::Arterial]));
    // A small region away from the grid's tile and district with values of their own, so
    // that the stand-ins are the curve region's all along the line.
    let mut v = json_of(&grid);
    let mut regions = andorra_region()["regions"].clone();
    regions[0]["area"] = json!({"type": "Polygon", "coordinates": [[
        [1.0, 42.2], [1.2, 42.2], [1.2, 42.4], [1.0, 42.4], [1.0, 42.2]
    ]]});
    regions[0]["taper_m"] = json!(15_000);
    let mut alone = andorra_region();
    alone["regions"] = regions.clone();
    v["regions"] = regions;
    let both = SpeedProfile::from_json(&v.to_string()).expect("valid profile");
    let alone = SpeedProfile::from_json(&alone.to_string()).expect("valid profile");
    let motorway = RoadClass::Motorway;
    let lat = 42.3;
    let sources: [(&str, RatioAt<'_>); 3] = [
        ("peak", &|p, class, lon| {
            p.ratio(class, lon, lat, Some(PEAK))
        }),
        ("untimed", &|p, class, lon| p.ratio(class, lon, lat, None)),
        ("free flow", &|p, class, lon| {
            p.free_flow_ratio(class, lon, lat)
        }),
    ];
    for (name, ratio) in sources {
        let region_s = ratio(&alone, motorway, 1.1);
        let mut weights = Vec::new();
        let mut previous: Option<f32> = None;
        for step in 0..=300 {
            let lon = 1.1 + 0.002 * f64::from(step);
            let stand_in = ARTERIALS
                .map(|class| ratio(&grid, class, lon))
                .into_iter()
                .fold(f32::MAX, f32::min);
            assert!((ratio(&grid, motorway, lon) - stand_in).abs() < 1e-6);
            let weight = both.weight(motorway, lon, lat);
            let got = ratio(&both, motorway, lon);
            let expected = stand_in + weight * (region_s - stand_in);
            assert!(
                (got - expected).abs() < 1e-5,
                "{name} at {lon}: {got} against {expected} (weight {weight})"
            );
            if let Some(previous) = previous {
                assert!((got - previous).abs() < 0.01, "{name}: a step at {lon}");
            }
            previous = Some(got);
            weights.push(weight);
        }
        // The line runs from inside the region, across the band, to well outside it.
        assert!(weights[0] >= 1.0 && weights.iter().any(|w| *w > 0.2 && *w < 0.8));
        assert!(weights.last().is_some_and(|w| *w <= 0.0));
        assert!(
            (region_s - ratio(&grid, motorway, 1.1)).abs() > 0.01,
            "{name}"
        );
    }
}

#[test]
fn groups_without_a_curve_take_the_region() {
    // The fixture has arterial roads (trunk among them) and local roads. Beside the region, a
    // grid with only the arterial curve must take the arterials and leave the other roads to the
    // region; one with every other group's curve in the same curve region, and not the arterial
    // one, must take the other roads and leave the arterials to the region. `by_region` counts
    // the times each grid left to the region, and `by_grid` the peak times each grid changed.
    let arterial_only = grid_and_region(&[ClassGroup::Arterial]);
    let all_but_arterial = grid_and_region(&[ClassGroup::Motorway, ClassGroup::Local]);
    let region = region_only();
    let (mut by_grid, mut by_region) = (0, 0);
    for (id, edge, _) in edges() {
        if !fillable(&edge) {
            continue;
        }
        let arterial = TraceClass::from(edge.classification()).group() == ClassGroup::Arterial;
        for s in [None, Some(PEAK)] {
            let r = timed(Some(&region), id, s);
            for (p, has_curve) in [(&arterial_only, arterial), (&all_but_arterial, !arterial)] {
                let b = timed(Some(p), id, s);
                if !has_curve {
                    assert_eq!(b, r, "{id} {s:?}");
                    by_region += 1;
                } else if s.is_some() && !edge.has_predicted_speed() && edge.speed() > 30 {
                    by_grid += usize::from(b != r);
                }
            }
        }
    }
    assert!(
        by_grid > 100 && by_region > 500,
        "{by_grid} by the grid, {by_region} by the region"
    );
}

#[test]
fn a_grid_elsewhere_changes_nothing() {
    // Seattle's grid, alone and beside Andorra's region: Andorra is exactly as without it.
    let region = CurveRegion::containing(-122.3, 47.6).expect("region");
    let curve = Curve::new(&[0.5; 168]).expect("curve");
    let mut b = Grid::builder();
    for group in [
        ClassGroup::Motorway,
        ClassGroup::Arterial,
        ClassGroup::Local,
    ] {
        b.insert_curve(region, group, curve.clone()).expect("new");
        for &class in group.classes() {
            let depths = PeriodValues {
                weekday_am: 1.0,
                weekday_pm: 1.0,
                weekend: 1.0,
            };
            let v = Values::new(2.0, depths).expect("valid");
            b.insert_region_values(region, class, v).expect("new");
        }
    }
    let alone = grid_profile(b.build().expect("valid"));
    let v2 = profile_of_version(2, [0.0, 41.0, 3.0, 44.0]);
    let mut v = json_of(&alone);
    v["regions"] = json_of(&v2)["regions"].clone();
    let beside = Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid"));
    for (id, _, _) in edges() {
        for mask in [DEFAULT_FLOW_MASK, FlowSource::FreeFlow.into()] {
            for s in [None, Some(PEAK), Some(NIGHT)] {
                assert_eq!(
                    speed(Some(&alone), id, mask, s),
                    speed(None, id, mask, s),
                    "{id}"
                );
                assert_eq!(
                    speed(Some(&beside), id, mask, s),
                    speed(Some(&v2), id, mask, s),
                    "{id}"
                );
            }
        }
    }
}
