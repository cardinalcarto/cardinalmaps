//! Modelled congestion ("Modelled congestion" in `docs/routing.md`), through the router:
//! a leg's `shape_attributes.congestion` where live traffic has nothing,
//! held to the control delay table and the speed profile themselves.

use super::*;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::{DirectedEdge, GraphTile};
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valhalla_proto::prost::Message;
use valhalla_proto::{Api, TripLeg};
use valinor_sif::control_delay::{
    CONTROL_DELAYS, ControlDelayMode, DelaySlot, controlled_movement,
};

/// What a leg must carry for these tests.
const ATTRIBUTES: [&str; 6] = [
    "edge.id",
    "edge.begin_shape_index",
    "edge.end_shape_index",
    "node.transition_time",
    "node.elapsed_time",
    "shape_attributes.congestion",
];

/// [`ROUTE`] after `edit` has changed the request: its shape,
/// and its congestion as OSRM's annotation has it, a value for each segment of the shape.
fn route(router: &Router, edit: impl FnOnce(&mut Value)) -> (String, Vec<u32>) {
    let mut body: Value = serde_json::from_str(ROUTE).unwrap();
    edit(&mut body);
    body["format"] = "osrm".into();
    body["filters"] = serde_json::json!({
        "action": "include", "attributes": ["shape_attributes.congestion"],
    });
    let response = router.route(body.to_string().as_bytes());
    assert_eq!(response.status, StatusCode::OK, "{body}");
    let osrm: Value = serde_json::from_slice(&response.body).unwrap();
    let congestion = osrm["routes"][0]["legs"][0]["annotation"]["congestion"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| u32::try_from(value.as_u64().unwrap()).unwrap())
        .collect();
    let shape = osrm["routes"][0]["geometry"].as_str().unwrap().to_owned();
    (shape, congestion)
}

/// The leg of a trace along `shape`, leaving at `time`, with control delays in `mode`
/// (as protocol buffers, which carry the leg itself).
fn trace_leg(router: &Router, shape: &str, time: &str, mode: &str) -> TripLeg {
    let body = serde_json::json!({
        "encoded_polyline": shape,
        "costing": "auto",
        "costing_options": {"auto": {"valinor_control_delays": mode}},
        "shape_match": "map_snap",
        "date_time": {"type": 1, "value": time},
        "format": "pbf",
        "filters": {"action": "include", "attributes": ATTRIBUTES},
    });
    let response = router.trace_attributes(body.to_string().as_bytes());
    assert_eq!(
        response.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let api = Api::decode(response.body.as_slice()).unwrap();
    api.trip.unwrap().routes.remove(0).legs.remove(0)
}

fn depart_at(time: &str) -> impl FnOnce(&mut Value) + '_ {
    move |body| body["date_time"] = serde_json::json!({"type": 1, "value": time})
}

fn congestion(leg: &TripLeg) -> &[u32] {
    &leg.shape_attributes.as_ref().unwrap().congestion
}

fn edge_ids(leg: &TripLeg) -> Vec<GraphId> {
    leg.node
        .iter()
        .filter_map(|node| node.edge.as_ref())
        .map(|edge| GraphId::try_from_id(edge.id).unwrap())
        .collect()
}

fn directed_edge(router: &Router, id: GraphId) -> DirectedEdge {
    router
        .tiles()
        .with_tile_containing(id, |tile| tile.get_directed_edge(id).cloned())
        .unwrap()
        .unwrap()
}

/// The compiled-in table's delay for going from `approach` onto `next` in `slot`, by
/// movement; 0 where the approach isn't controlled.
fn table_delay(
    router: &Router,
    approach: &DirectedEdge,
    next: &DirectedEdge,
    slot: DelaySlot,
) -> f64 {
    let tiles = router.tiles();
    let end = approach.end_node_id();
    tiles
        .with_tile_containing(end, |tile| {
            let node = tile.get_node(end).unwrap();
            controlled_movement(&tiles, tile, node, approach, next.local_edge_index()).unwrap()
        })
        .unwrap()
        .map_or(0.0, |movement| {
            f64::from(ControlDelayMode::ByMovement.delay(&CONTROL_DELAYS, slot, movement))
        })
}

/// How far back a control's delay reaches, in meters (`valinor-thor`'s `CONTROL_REACH_M`).
const REACH_M: f64 = 150.0;

/// Seconds along an edge at its default speed.
fn default_seconds(edge: &DirectedEdge) -> f64 {
    f64::from(edge.length()) * 3.6 / f64::from(edge.speed())
}

/// The value of a stretch that takes `seconds` at its default speed with `delay` seconds of
/// control at its end: how far its speed with the delay is below its speed without,
/// on live traffic's scale.
fn value_with_delay(seconds: f64, delay: f64) -> u32 {
    let share = seconds / (seconds + delay);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "from 1 to 62"
    )]
    let value = (1.0 + (62.0 * (1.0 - share)).round()) as u32;
    value
}

/// Each edge's one value (all of an edge's segments must carry the same).
fn values_by_edge(leg: &TripLeg) -> Vec<u32> {
    let congestion = congestion(leg);
    let shape_segments = leg
        .node
        .iter()
        .filter_map(|node| node.edge.as_ref())
        .map(|edge| edge.end_shape_index as usize)
        .max()
        .unwrap();
    assert_eq!(congestion.len(), shape_segments, "one value per segment");
    leg.node
        .iter()
        .filter_map(|node| node.edge.as_ref())
        .map(|edge| {
            let values =
                &congestion[edge.begin_shape_index as usize..edge.end_shape_index as usize];
            assert!(!values.is_empty());
            assert!(values.iter().all(|v| *v == values[0]), "{values:?}");
            values[0]
        })
        .collect()
}

/// Holds a leg costed by movement, without a speed profile, to the table: each control's
/// delay is shared over its approach (the whole edges of the last [`REACH_M`] before it,
/// back to the control before at most), which reads as one number, and every other edge
/// says nothing. Returns how many controls the leg passes, and its longest approach in edges.
fn check_against_the_table(
    router: &Router,
    leg: &TripLeg,
    slot: DelaySlot,
    what: &str,
) -> (usize, usize) {
    let ids = edge_ids(leg);
    let values = values_by_edge(leg);
    assert_eq!(ids.len(), values.len());
    assert!(ids.len() > 10, "{what}: a leg of {} edges", ids.len());
    let edges: Vec<DirectedEdge> = ids.iter().map(|id| directed_edge(router, *id)).collect();
    let mut expected = vec![0; edges.len()];
    let (mut controls, mut longest) = (0, 0);
    // The edges a control further on still reaches, oldest first.
    let mut approach: Vec<usize> = Vec::new();
    for i in 0..edges.len() {
        approach.push(i);
        let after = |approach: &[usize]| -> f64 {
            approach[1..]
                .iter()
                .map(|j| f64::from(edges[*j].length()))
                .sum()
        };
        while after(&approach) >= REACH_M {
            approach.remove(0);
        }
        let Some(next) = edges.get(i + 1) else {
            break;
        };
        // The transition onto the next edge holds the delay, and is what was charged.
        let charged = leg.node[i + 1]
            .cost
            .as_ref()
            .and_then(|cost| cost.transition_cost.as_ref())
            .map_or(0.0, |cost| cost.seconds);
        let delay = table_delay(router, &edges[i], next, slot).min(charged);
        if delay <= 0.0 {
            continue;
        }
        let seconds: f64 = approach.iter().map(|j| default_seconds(&edges[*j])).sum();
        let value = value_with_delay(seconds, delay);
        if approach[0] == 0 {
            // The leg starts part of the way along its first edge: the same delay over
            // less road is no less congestion, and still one number over the approach.
            let got = values[0];
            assert!(got >= value, "{what}: the first approach");
            assert!(approach.iter().all(|j| values[*j] == got), "{what}");
            for j in &approach {
                expected[*j] = got;
            }
        } else {
            for j in &approach {
                expected[*j] = value;
            }
        }
        controls += 1;
        longest = longest.max(approach.len());
        approach.clear();
    }
    for (i, (got, expected)) in values.iter().zip(&expected).enumerate() {
        assert_eq!(
            got,
            expected,
            "{what}: edge {i} ({}), {} m at {} km/h",
            ids[i],
            edges[i].length(),
            edges[i].speed()
        );
    }
    // The last edge goes on to nothing.
    assert_eq!(values.last(), Some(&0), "{what}: the last edge");
    (controls, longest)
}

/// A control's whole delay is congestion on the approach to it, at any hour, in every kind
/// of search, and nothing else on these tiles is (they have no speeds by time).
#[test]
fn a_control_delay_is_congestion_on_the_approach_to_it() {
    let router = router_with(None);
    // A request's time, and a time in the same slot for a trace along its route.
    for (kind, time, same_slot, slot) in [
        (1, "2026-12-01T17:00", "2026-12-01T17:00", DelaySlot::PmPeak),
        (1, "2026-12-01T03:00", "2026-12-01T03:00", DelaySlot::Night),
        (2, "2026-12-01T12:30", "2026-12-01T12:00", DelaySlot::Midday),
        (
            3,
            "2026-12-05T20:00",
            "2026-12-05T20:00",
            DelaySlot::Evening,
        ),
    ] {
        let what = format!("type {kind} at {time}");
        let (shape, congestion) = route(&router, |body| {
            body["date_time"] = serde_json::json!({"type": kind, "value": time});
        });
        // A trace along the route is charged the same, and carries the leg itself.
        let leg = trace_leg(&router, &shape, same_slot, "by_movement");
        let (controls, longest) = check_against_the_table(&router, &leg, slot, &what);
        assert!(controls >= 3, "{what}: {controls} controls");
        // The edge before a signal is a few meters long here: the approach is more of them.
        assert!(longest >= 3, "{what}: {longest} edges");
        assert_eq!(congestion, self::congestion(&leg), "{what}");
    }
}

/// Where the costing has nothing to say, the numbers are mainline's: unknown.
/// That is a request without a time, a costing that tells no speeds,
/// and a timed auto request with control delays off and no speed profile.
#[test]
fn a_leg_with_nothing_modelled_has_no_congestion() {
    const OFF: &str = r#"{"auto": {"valinor_control_delays": "off"}}"#;
    const BY_MOVEMENT: &str = r#"{"auto": {"valinor_control_delays": "by_movement"}}"#;
    let by_movement = router_with(None);
    let off = router_with_control_delays(ValinorControlDelays::Off);
    let unknown = |(_, congestion): (String, Vec<u32>), what: &str| {
        assert!(!congestion.is_empty(), "{what}");
        assert!(congestion.iter().all(|value| *value == 0), "{what}");
    };
    unknown(route(&by_movement, |_| {}), "no time");
    unknown(
        route(&off, depart_at("2026-12-01T17:00")),
        "a router with control delays off",
    );
    unknown(
        route(&by_movement, |body| {
            depart_at("2026-12-01T17:00")(body);
            body["costing_options"] = serde_json::from_str(OFF).unwrap();
        }),
        "a request with control delays off",
    );
    for costing in ["bicycle", "pedestrian"] {
        unknown(
            route(&by_movement, |body| {
                depart_at("2026-12-01T17:00")(body);
                body["costing"] = costing.into();
            }),
            costing,
        );
    }
    // And a request that asks for them where the router is off gets them.
    let (_, asked) = route(&off, |body| {
        depart_at("2026-12-01T17:00")(body);
        body["costing_options"] = serde_json::from_str(BY_MOVEMENT).unwrap();
    });
    assert!(asked.iter().any(|value| *value > 0));
}

/// A speed profile's slower speeds are congestion on their own, with control delays off:
/// a road at half its default speed reads as half (32, give or take the whole km/h the
/// costing rounds to), and one the profile leaves alone as unknown.
#[test]
fn a_speed_profile_s_slower_speeds_are_congestion() {
    const ANDORRA: [f64; 4] = [0.0, 41.0, 3.0, 44.0];
    const OFF: &str = r#"{"auto": {"valinor_control_delays": "off"}}"#;
    let off = |body: &mut Value| {
        depart_at("2026-12-01T17:00")(body);
        body["costing_options"] = serde_json::from_str(OFF).unwrap();
    };
    let halved = router_with(Some(profile_of_version_times(2, ANDORRA, 2.0)));
    let (shape, congestion) = route(&halved, off);
    let alone = trace_leg(&halved, &shape, "2026-12-01T17:00", "off");
    assert_eq!(congestion, self::congestion(&alone));
    let values = values_by_edge(&alone);
    let ids = edge_ids(&alone);
    let mut slowed = 0;
    for (id, value) in ids.iter().zip(&values) {
        if *value == 0 {
            continue;
        }
        // Half the default speed, as a whole number of km/h either way.
        let basis = f64::from(directed_edge(&halved, *id).speed());
        let of = |kph: f64| 1.0 + (62.0 * (1.0 - kph / basis)).round();
        assert!(
            (of((basis / 2.0).ceil())..=of((basis / 2.0).floor())).contains(&f64::from(*value)),
            "{id}: {value} at {basis} km/h"
        );
        slowed += 1;
    }
    assert!(
        slowed * 10 >= values.len() * 9,
        "{slowed} of {}",
        values.len()
    );

    // A profile that changes no speed says nothing.
    let same = router_with(Some(profile_of_version_times(2, ANDORRA, 1.0)));
    assert!(route(&same, off).1.iter().all(|value| *value == 0));

    // With control delays as well, no edge is less congested than with the profile alone,
    // and the ones before controls are more (the same roads: traces along one route).
    let both = trace_leg(&halved, &shape, "2026-12-01T17:00", "by_movement");
    assert_eq!(ids, edge_ids(&both));
    let both = values_by_edge(&both);
    assert!(values.iter().zip(&both).all(|(alone, both)| both >= alone));
    let more = values.iter().zip(&both).filter(|(a, b)| b > a).count();
    assert!(more >= 3, "{more} edges");
}
