//! What the device's routing tiles say of a route: the directed edges it travels, in order,
//! and the other roads leaving each node it passes through.
//!
//! The matcher names the edge each fix was matched to ([`MatchedPosition::edge_id`]); with
//! a route's context, that edge can be found on the route, or not. The context comes from
//! one `trace_attributes` call that walks the route's own line over the tiles
//! (`edge_walk`), so it says nothing of a route whose line doesn't follow the tiles' edges
//! (one from a different tile build, say): such a route has no context.
//!
//! The request is built and the answer read here, so Dart makes one call per route
//! ([`OfflineRouter::route_context`]).
//!
//! [`MatchedPosition::edge_id`]: super::matching::MatchedPosition::edge_id
//! [`OfflineRouter::route_context`]: super::router::OfflineRouter::route_context

use super::matching;
use super::navigation::NavigationMode;
use ferrostar::models::GeographicCoordinate;
use flutter_rust_bridge::frb;
use serde_json::{Value, json};
use std::collections::HashMap;

/// A way off the route at a node: another road leaving the node the route passes through.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteBranch {
    /// The direction the branch leaves the node in, degrees clockwise from true north.
    pub heading: f64,
    /// Whether the trip's way of traveling may go down it from this node.
    pub traversable: bool,
    /// The router's names for its class and use, as the answer gives them (e.g.
    /// "residential", "road").
    pub road_class: String,
    pub road_use: String,
}

/// One directed edge of the route, in the order traveled.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteEdge {
    pub id: u64,
    /// Indexes into the route's geometry of the edge's first and last points.
    pub begin_shape_index: u32,
    pub end_shape_index: u32,
    pub length_meters: f64,
    /// Headings as the edge leaves its start node and as it arrives at its end node.
    pub begin_heading: f64,
    pub end_heading: f64,
    pub road_class: String,
    pub road_use: String,
    /// Lanes as the tiles count them for this directed edge; none if the answer doesn't say.
    pub lane_count: Option<u32>,
    /// Whether the trip's way of traveling may also go the other way along this edge, so the
    /// mapped line is the middle of a two-way road.
    pub two_way: bool,
    /// The ways off the route at the node where this edge ENDS (none for the last edge).
    pub branches: Vec<RouteBranch>,
}

/// What the device's tiles say of a route: the edges it travels and the ways off it.
/// Opaque to Dart.
#[frb(opaque)]
#[derive(Clone, Debug, PartialEq)]
pub struct RouteContext {
    /// The route's edges, in the order traveled.
    edges: Vec<RouteEdge>,
    /// Where in `edges` each edge ID is, in order: a route may travel an edge more than once.
    positions: HashMap<u64, Vec<usize>>,
}

impl RouteContext {
    /// The context of a route traveling `edges`, in order. Contexts come from the tiles
    /// ([`super::router::OfflineRouter::route_context`]); this is for those made by hand,
    /// as tests make them.
    #[frb(ignore)]
    pub fn new(edges: Vec<RouteEdge>) -> Self {
        let mut positions: HashMap<u64, Vec<usize>> = HashMap::new();
        for (position, edge) in edges.iter().enumerate() {
            positions.entry(edge.id).or_default().push(position);
        }
        Self { edges, positions }
    }

    /// The route's edges, in the order traveled.
    #[frb(ignore)]
    pub fn edges(&self) -> &[RouteEdge] {
        &self.edges
    }

    /// Where in the route this edge is traveled, in order; empty if the route doesn't use it.
    #[frb(ignore)]
    pub fn positions(&self, edge_id: u64) -> &[usize] {
        self.positions.get(&edge_id).map_or(&[], Vec::as_slice)
    }

    /// Whether the route travels this edge.
    #[frb(ignore)]
    pub fn contains(&self, edge_id: u64) -> bool {
        self.positions.contains_key(&edge_id)
    }

    /// How many edges; for Dart's logs.
    #[frb(sync)]
    pub fn edge_count(&self) -> u32 {
        u32::try_from(self.edges.len()).unwrap_or(u32::MAX)
    }
}

/// What the answer is asked to include: each edge's ID, length, headings, place in the
/// shape, class, use, lane count and which ways the trip may travel it, and of the roads
/// leaving its end node, their headings, classes, uses and whether this trip may take them.
const ATTRIBUTES: [&str; 14] = [
    "shape",
    "edge.id",
    "edge.length",
    "edge.begin_heading",
    "edge.end_heading",
    "edge.begin_shape_index",
    "edge.end_shape_index",
    "edge.road_class",
    "edge.use",
    "edge.lane_count",
    "edge.traversability",
    "node.intersecting_edge.begin_heading",
    "node.intersecting_edge.road_class",
    "node.intersecting_edge.use",
];

/// The `trace_attributes` request body walking `line` (a route's geometry) over the tiles,
/// for a trip traveling by `mode`, by wheelchair if `mode` is walking and `wheelchair` is
/// set: the same costing and costing options as the trip's fixes are matched with
/// ([`matching::match_body`]).
///
/// Ask for the shape reconstructed by `edge_walk` so [`parse_context`] can verify
/// that each returned shape index refers to the same point in `line`.
pub(crate) fn context_body(
    mode: NavigationMode,
    wheelchair: bool,
    line: &[GeographicCoordinate],
) -> Vec<u8> {
    let shape: Vec<Value> = line
        .iter()
        .map(|point| json!({"lat": point.lat, "lon": point.lng}))
        .collect();
    let mut attributes = ATTRIBUTES.to_vec();
    let access = format!(
        "node.intersecting_edge.{}",
        traversability_key(mode, wheelchair)
    );
    attributes.push(&access);
    let mut body = json!({
        "costing": mode.costing(),
        "shape_match": "edge_walk",
        "shape": shape,
        "units": "kilometers",
        "filters": {"attributes": attributes, "action": "include"},
    });
    if let Some(options) = matching::costing_options(mode, wheelchair) {
        body["costing_options"] = options;
    }
    serde_json::to_vec(&body).unwrap_or_default()
}

/// The answer's key for whether a road may be traveled by `mode`.
fn traversability_key(mode: NavigationMode, wheelchair: bool) -> &'static str {
    match mode {
        NavigationMode::Driving => "driveability",
        NavigationMode::Cycling => "cyclability",
        NavigationMode::Walking if wheelchair => "valinor_wheelchair_access",
        NavigationMode::Walking => "walkability",
    }
}

/// The context in a `trace_attributes` answer to [`context_body`] for the route's line.
/// Returns none for an error (any status but 200), an
/// answer that isn't what was asked for, or one without edges.
///
/// The edges' shape indexes must cover the line exactly, in order: the first edge begins
/// at its first point, each edge begins where the one before ended and doesn't end before
/// it begins, and the last ends at the line's last point. An answer that doesn't is none,
/// since its indexes wouldn't say where on the route each edge is.
///
/// A branch is traversable when the answer says `mode` may travel it `forward` or `both`
/// ways: an intersecting edge is a directed edge leaving the node, so `forward` is away
/// from it. An absent key means the branch can't be traveled that way at all.
///
/// An edge without a lane count has none (the answer is still read); one without a
/// traversability isn't two-way. The traversability is the trip's own way of traveling's:
/// `both` is two-way.
pub(crate) fn parse_context(
    status: u16,
    body: &[u8],
    line: &[GeographicCoordinate],
    mode: NavigationMode,
    wheelchair: bool,
) -> Option<RouteContext> {
    let answer = matching::parse_answer(status, body)?;
    // A lenient walk may skip a vertex and restore another elsewhere. Compare
    // the full shape at the router's polyline6 precision before using its indexes.
    let walked = polyline::decode_polyline(answer["shape"].as_str()?, 6).ok()?;
    if walked.0.len() != line.len() {
        return None;
    }
    for (i, (point, original)) in walked.0.iter().zip(line).enumerate() {
        // The router snaps the two endpoints to their edges again. Rounding
        // the new projections can move either coordinate by one microdegree.
        let tolerance = if i == 0 || i + 1 == line.len() {
            1.0
        } else {
            0.0
        };
        let agrees = |a: f64, b: f64| ((a * 1e6).round() - (b * 1e6).round()).abs() <= tolerance;
        if !agrees(point.x, original.lng) || !agrees(point.y, original.lat) {
            return None;
        }
    }
    parse_edges(&answer, line.len(), traversability_key(mode, wheelchair))
}

fn parse_edges(answer: &Value, points: usize, key: &str) -> Option<RouteContext> {
    let edges = answer["edges"].as_array()?;
    let mut parsed = Vec::with_capacity(edges.len());
    let mut next_begin = 0;
    for edge in edges {
        let begin_shape_index = shape_index(&edge["begin_shape_index"])?;
        let end_shape_index = shape_index(&edge["end_shape_index"])?;
        if begin_shape_index != next_begin || end_shape_index < begin_shape_index {
            return None;
        }
        next_begin = end_shape_index;
        parsed.push(RouteEdge {
            id: edge["id"].as_u64()?,
            begin_shape_index,
            end_shape_index,
            length_meters: edge["length"].as_f64()? * 1000.0,
            begin_heading: edge["begin_heading"].as_f64()?,
            end_heading: edge["end_heading"].as_f64()?,
            road_class: edge["road_class"].as_str()?.to_owned(),
            road_use: edge["use"].as_str()?.to_owned(),
            lane_count: edge["lane_count"]
                .as_u64()
                .and_then(|lanes| u32::try_from(lanes).ok()),
            two_way: edge["traversability"].as_str() == Some("both"),
            branches: branches(&edge["end_node"], key)?,
        });
    }
    let last = parsed.last()?;
    if usize::try_from(last.end_shape_index).ok()? + 1 != points {
        return None;
    }
    Some(RouteContext::new(parsed))
}

/// A shape index, if it is one.
fn shape_index(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()
}

/// The ways off the route at an edge's `end_node`, as the answer gives them; none at all
/// where it gives none, and none (for the whole answer) where one isn't what was asked for.
fn branches(end_node: &Value, key: &str) -> Option<Vec<RouteBranch>> {
    let Some(intersecting) = end_node.get("intersecting_edges") else {
        return Some(Vec::new());
    };
    intersecting
        .as_array()?
        .iter()
        .map(|branch| {
            Some(RouteBranch {
                heading: branch["begin_heading"].as_f64()?,
                traversable: matches!(branch[key].as_str(), Some("forward" | "both")),
                road_class: branch["road_class"].as_str()?.to_owned(),
                road_use: branch["use"].as_str()?.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn line(points: &[(f64, f64)]) -> Vec<GeographicCoordinate> {
        points
            .iter()
            .map(|&(lat, lng)| GeographicCoordinate { lat, lng })
            .collect()
    }

    #[test]
    fn the_body_walks_the_routes_line_in_order() {
        let points = [(47.6, -122.3), (47.601, -122.3), (47.601, -122.299)];
        let body: Value = serde_json::from_slice(&context_body(
            NavigationMode::Driving,
            false,
            &line(&points),
        ))
        .unwrap();
        assert_eq!(body["costing"], "auto");
        assert_eq!(body["shape_match"], "edge_walk");
        assert_eq!(body["units"], "kilometers");
        let shape = body["shape"].as_array().unwrap();
        assert_eq!(shape.len(), points.len());
        for (point, (lat, lng)) in shape.iter().zip(points) {
            // Only where each point is: no time, accuracy or radius.
            assert_eq!(point, &json!({"lat": lat, "lon": lng}));
        }
        assert_eq!(body["filters"]["action"], "include");
        assert_eq!(
            body["filters"]["attributes"],
            json!([
                "shape",
                "edge.id",
                "edge.length",
                "edge.begin_heading",
                "edge.end_heading",
                "edge.begin_shape_index",
                "edge.end_shape_index",
                "edge.road_class",
                "edge.use",
                "edge.lane_count",
                "edge.traversability",
                "node.intersecting_edge.begin_heading",
                "node.intersecting_edge.road_class",
                "node.intersecting_edge.use",
                "node.intersecting_edge.driveability",
            ])
        );
        assert!(body["costing_options"].is_null());
    }

    #[test]
    fn each_mode_walks_with_its_matching_costing() {
        let line = line(&[(47.6, -122.3), (47.601, -122.3)]);
        for (mode, wheelchair, costing) in [
            (NavigationMode::Driving, false, "auto"),
            (NavigationMode::Driving, true, "auto"),
            (NavigationMode::Cycling, false, "bicycle"),
            (NavigationMode::Cycling, true, "bicycle"),
            (NavigationMode::Walking, false, "pedestrian"),
            (NavigationMode::Walking, true, "pedestrian"),
        ] {
            let body: Value =
                serde_json::from_slice(&context_body(mode, wheelchair, &line)).unwrap();
            assert_eq!(body["costing"], costing, "{mode:?} {wheelchair}");
            // The same costing options the trip's fixes are matched with: a wheelchair's
            // only when walking.
            let matched: Value =
                serde_json::from_slice(&matching::match_body(mode, wheelchair, &[])).unwrap();
            assert_eq!(
                body["costing_options"], matched["costing_options"],
                "{mode:?} {wheelchair}"
            );
            assert_eq!(
                body["costing_options"].is_null(),
                !(wheelchair && mode == NavigationMode::Walking),
                "{mode:?} {wheelchair}"
            );
        }
        let body: Value =
            serde_json::from_slice(&context_body(NavigationMode::Walking, true, &line)).unwrap();
        assert_eq!(body["costing_options"]["pedestrian"]["type"], "wheelchair");
    }

    /// Three edges over a line of seven points; the third is the first again (the route
    /// loops back over it), and lengths come in kilometers.
    fn answer() -> Value {
        json!({
            "units": "kilometers",
            "edges": [
                {
                    "id": 1001, "length": 0.125, "begin_heading": 10, "end_heading": 15,
                    "begin_shape_index": 0, "end_shape_index": 2,
                    "road_class": "residential", "use": "road",
                    "lane_count": 1, "traversability": "both",
                    "end_node": {"intersecting_edges": [
                        {"begin_heading": 90, "road_class": "residential", "use": "road",
                            "driveability": "forward", "cyclability": "both",
                            "walkability": "both"},
                        {"begin_heading": 270, "road_class": "service_other", "use": "driveway",
                            "driveability": "backward", "walkability": "both"},
                    ]}
                },
                {
                    "id": 2002, "length": 0.4, "begin_heading": 100, "end_heading": 182,
                    "begin_shape_index": 2, "end_shape_index": 5,
                    "road_class": "secondary", "use": "road",
                    "lane_count": 3, "traversability": "forward",
                    "end_node": {"intersecting_edges": [
                        {"begin_heading": 355, "road_class": "secondary", "use": "road",
                            "driveability": "both", "cyclability": "backward",
                            "walkability": "forward"},
                    ]}
                },
                {
                    "id": 1001, "length": 0.05, "begin_heading": 10, "end_heading": 12,
                    "begin_shape_index": 5, "end_shape_index": 6,
                    "road_class": "residential", "use": "road",
                    "lane_count": 1, "traversability": "both",
                    "end_node": {}
                },
            ]
        })
    }

    fn parse(answer: &Value, points: usize, mode: NavigationMode) -> Option<RouteContext> {
        parse_edges(answer, points, traversability_key(mode, false))
    }

    #[test]
    fn the_walk_must_preserve_the_position_of_each_vertex() {
        let mut route = line(&[
            (0., 0.),
            (0., 0.001),
            (0., 0.002),
            (0., 0.003),
            (0., 0.004),
            (0., 0.005),
            (0., 0.006),
        ]);
        let mut response = answer();
        response["shape"] = polyline::encode_coordinates(
            route.iter().map(|p| geo::Coord { x: p.lng, y: p.lat }),
            6,
        )
        .unwrap()
        .into();
        let body = serde_json::to_vec(&response).unwrap();
        let context = |route: &[GeographicCoordinate]| {
            parse_context(200, &body, route, NavigationMode::Driving, false)
        };
        assert!(context(&route).is_some());
        let mut snapped = route.clone();
        snapped[0].lat += 1e-6;
        snapped[6].lng -= 1e-6;
        assert!(context(&snapped).is_some());
        snapped[6].lng -= 1e-6;
        assert!(context(&snapped).is_none());
        snapped[6] = route[6];
        snapped[2].lng += 1e-6;
        assert!(context(&snapped).is_none());
        // Inserting one point and removing another keeps the length but
        // shifts the first junction from index 2 to index 3.
        route.remove(5);
        route.insert(
            1,
            GeographicCoordinate {
                lat: 0.,
                lng: 0.0005,
            },
        );
        assert!(context(&route).is_none());
    }

    #[test]
    fn wheelchair_access_is_directional_and_independent_of_walking() {
        let mut response = answer();
        let exits = &mut response["edges"][0]["end_node"]["intersecting_edges"];
        exits[0]["valinor_wheelchair_access"] = "backward".into();
        exits[1]["valinor_wheelchair_access"] = "forward".into();
        let ctx = parse_edges(
            &response,
            7,
            traversability_key(NavigationMode::Walking, true),
        )
        .unwrap();
        let allowed: Vec<_> = ctx
            .edges()
            .iter()
            .flat_map(|edge| edge.branches.iter().map(|b| b.traversable))
            .collect();
        // The third exit allows walking but has no wheelchair access.
        assert_eq!(allowed, [false, true, false]);
    }

    #[test]
    fn reads_the_routes_edges_and_branches() {
        let context = parse(&answer(), 7, NavigationMode::Driving).unwrap();
        let edges = context.edges();
        assert_eq!(edges.len(), 3);
        assert_eq!(context.edge_count(), 3);
        assert_eq!(
            edges[0],
            RouteEdge {
                id: 1001,
                begin_shape_index: 0,
                end_shape_index: 2,
                length_meters: 125.0,
                begin_heading: 10.0,
                end_heading: 15.0,
                road_class: "residential".into(),
                road_use: "road".into(),
                lane_count: Some(1),
                two_way: true,
                branches: vec![
                    RouteBranch {
                        heading: 90.0,
                        traversable: true,
                        road_class: "residential".into(),
                        road_use: "road".into(),
                    },
                    RouteBranch {
                        heading: 270.0,
                        traversable: false,
                        road_class: "service_other".into(),
                        road_use: "driveway".into(),
                    },
                ],
            }
        );
        assert_eq!(edges[1].id, 2002);
        assert_eq!(
            (edges[1].begin_shape_index, edges[1].end_shape_index),
            (2, 5)
        );
        assert_eq!(edges[1].length_meters, 400.0);
        assert_eq!(
            (edges[1].begin_heading, edges[1].end_heading),
            (100.0, 182.0)
        );
        assert_eq!(
            (edges[1].road_class.as_str(), edges[1].road_use.as_str()),
            ("secondary", "road")
        );
        assert_eq!((edges[1].lane_count, edges[1].two_way), (Some(3), false));
        assert_eq!(edges[1].branches.len(), 1);
        assert_eq!(edges[1].branches[0].heading, 355.0);
        assert!(edges[1].branches[0].traversable);
        assert_eq!(edges[2].length_meters, 50.0);
        assert!(edges[2].branches.is_empty());

        assert_eq!(context.positions(1001), [0, 2]);
        assert_eq!(context.positions(2002), [1]);
        assert_eq!(context.positions(3003), [] as [usize; 0]);
        assert!(context.contains(1001));
        assert!(context.contains(2002));
        assert!(!context.contains(3003));
    }

    /// Whether each branch can be taken depends on the trip's way of traveling: `forward`
    /// and `both` can, `backward` and an absent key can't.
    #[test]
    fn a_branch_is_traversable_by_the_trips_own_way_of_traveling() {
        let traversable = |mode| {
            let context = parse(&answer(), 7, mode).unwrap();
            context
                .edges()
                .iter()
                .flat_map(|edge| edge.branches.iter().map(|branch| branch.traversable))
                .collect::<Vec<_>>()
        };
        // Driving: forward, backward, both.
        assert_eq!(traversable(NavigationMode::Driving), [true, false, true]);
        // Cycling: both, absent, backward.
        assert_eq!(traversable(NavigationMode::Cycling), [true, false, false]);
        // Walking: both, both, forward.
        assert_eq!(traversable(NavigationMode::Walking), [true, true, true]);

        let mut no_walking = answer();
        no_walking["edges"][0]["end_node"]["intersecting_edges"][1]
            .as_object_mut()
            .unwrap()
            .remove("walkability");
        no_walking["edges"][1]["end_node"]["intersecting_edges"][0]["walkability"] =
            "backward".into();
        let context = parse(&no_walking, 7, NavigationMode::Walking).unwrap();
        let walkable: Vec<bool> = context
            .edges()
            .iter()
            .flat_map(|edge| edge.branches.iter().map(|branch| branch.traversable))
            .collect();
        assert_eq!(walkable, [true, false, false]);
    }

    /// A lane count the answer leaves out, or that isn't one, is none; the answer is still
    /// read. A traversability that is left out, or is anything but `both`, isn't two-way.
    #[test]
    fn lanes_and_two_way_are_read_without_rejecting_the_answer() {
        let mode = NavigationMode::Driving;
        let read = |key: &str, value: Value| {
            let mut changed = answer();
            if value.is_null() {
                changed["edges"][0].as_object_mut().unwrap().remove(key);
            } else {
                changed["edges"][0][key] = value;
            }
            let context = parse(&changed, 7, mode).unwrap();
            (context.edges()[0].lane_count, context.edges()[0].two_way)
        };
        assert_eq!(read("lane_count", Value::Null), (None, true));
        assert_eq!(read("lane_count", "2".into()), (None, true));
        assert_eq!(read("lane_count", (-1).into()), (None, true));
        assert_eq!(read("lane_count", 0.into()), (Some(0), true));
        assert_eq!(read("lane_count", 4.into()), (Some(4), true));
        assert_eq!(read("traversability", Value::Null), (Some(1), false));
        for value in ["forward", "backward", "none", "BOTH"] {
            assert_eq!(
                read("traversability", value.into()),
                (Some(1), false),
                "{value}"
            );
        }
        assert_eq!(read("traversability", 3.into()), (Some(1), false));
    }

    #[test]
    fn an_answer_that_doesnt_cover_the_line_has_no_context() {
        let mode = NavigationMode::Driving;
        let body = serde_json::to_vec(&answer()).unwrap();
        // An error, or not JSON.
        assert_eq!(parse_context(400, &body, &[], mode, false), None);
        assert_eq!(
            parse_context(400, br#"{"error_code": 443}"#, &[], mode, false),
            None
        );
        assert_eq!(parse_context(200, b"not json", &[], mode, false), None);
        // No edges.
        assert_eq!(parse(&json!({"edges": []}), 7, mode), None);
        assert_eq!(parse(&json!({"units": "kilometers"}), 7, mode), None);
        // An edge without its ID, or either shape index, or with one that isn't one.
        for (key, value) in [
            ("id", Value::Null),
            ("id", "1001".into()),
            ("id", (-1).into()),
            ("begin_shape_index", Value::Null),
            ("end_shape_index", Value::Null),
            ("end_shape_index", 2.5.into()),
        ] {
            let mut broken = answer();
            if value.is_null() {
                broken["edges"][1].as_object_mut().unwrap().remove(key);
            } else {
                broken["edges"][1][key] = value.clone();
            }
            assert_eq!(parse(&broken, 7, mode), None, "{key}: {value}");
        }
        // The line isn't covered exactly: the first edge doesn't begin at its start, an edge
        // ends before it begins, an edge doesn't begin where the last ended (a gap, or an
        // overlap), or the last doesn't end at the line's last point.
        let mut late_start = answer();
        late_start["edges"][0]["begin_shape_index"] = 1.into();
        assert_eq!(parse(&late_start, 7, mode), None);
        let mut backwards = answer();
        backwards["edges"][1]["end_shape_index"] = 1.into();
        backwards["edges"][2]["begin_shape_index"] = 1.into();
        assert_eq!(parse(&backwards, 7, mode), None);
        let mut gap = answer();
        gap["edges"][1]["begin_shape_index"] = 3.into();
        assert_eq!(parse(&gap, 7, mode), None);
        let mut overlap = answer();
        overlap["edges"][1]["begin_shape_index"] = 1.into();
        assert_eq!(parse(&overlap, 7, mode), None);
        assert_eq!(parse(&answer(), 8, mode), None);
        assert_eq!(parse(&answer(), 6, mode), None);
        assert_eq!(parse(&answer(), 0, mode), None);
        // Edges that begin and end at the same point still cover the line.
        let mut points = answer();
        points["edges"][1]["end_shape_index"] = 2.into();
        points["edges"][2]["begin_shape_index"] = 2.into();
        points["edges"][2]["end_shape_index"] = 2.into();
        assert!(parse(&points, 3, mode).is_some());
        // Something asked for missing or of the wrong kind.
        for (key, value) in [
            ("length", Value::Null),
            ("begin_heading", "north".into()),
            ("end_heading", Value::Null),
            ("road_class", 6.into()),
            ("use", Value::Null),
            ("end_node", json!({"intersecting_edges": {}})),
            (
                "end_node",
                json!({"intersecting_edges": [{"road_class": "residential", "use": "road"}]}),
            ),
        ] {
            let mut broken = answer();
            if value.is_null() {
                broken["edges"][0].as_object_mut().unwrap().remove(key);
            } else {
                broken["edges"][0][key] = value.clone();
            }
            assert_eq!(parse(&broken, 7, mode), None, "{key}: {value}");
        }
    }

    /// Over Seattle's tiles, from `CARDINAL_SEATTLE_TILES` (real data, so not in the
    /// repository): routes from the router itself, their contexts, and simulated trips along
    /// them matched as navigation matches them.
    pub(crate) mod seattle {
        use super::super::*;
        use crate::api::directions::{
            DirectionsAdapter, DirectionsPoint, DistanceUnits, NavigableRoute,
        };
        use crate::api::navigation::{LocationSimulation, NavLocation, SimulationBias};
        use crate::api::router::OfflineRouter;
        use std::time::Instant;
        use valhalla_graphtile::graph_tile::GraphTile;
        use valhalla_graphtile::tile_provider::GraphTileProvider;
        use valhalla_graphtile::{Access, GraphId};

        pub(crate) fn router() -> OfflineRouter {
            let tiles = std::env::var("CARDINAL_SEATTLE_TILES").expect("CARDINAL_SEATTLE_TILES");
            OfflineRouter::open(vec![tiles], None).ok().unwrap()
        }

        pub(crate) fn point(lat: f64, lng: f64) -> DirectionsPoint {
            DirectionsPoint { lat, lng }
        }

        /// The router's first route from `from` to `to`, asked for as the app asks; none if
        /// there's no route.
        pub(crate) fn route(
            router: &OfflineRouter,
            mode: NavigationMode,
            wheelchair: bool,
            from: DirectionsPoint,
            to: DirectionsPoint,
        ) -> Option<NavigableRoute> {
            let adapter = DirectionsAdapter::valhalla(
                "offline:route".into(),
                mode.costing().into(),
                0,
                "en-US".into(),
                DistanceUnits::Kilometers,
                wheelchair,
            )
            .unwrap();
            let response = router.route(adapter.request(from, to).unwrap().body);
            if response.status != 200 {
                return None;
            }
            Some(adapter.parse(response.body).ok()?.swap_remove(0).navigable)
        }

        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn wheelchair_context_excludes_the_stairs_near_the_waterfront() {
            let router = router();
            let mode = NavigationMode::Walking;
            let route = route(
                &router,
                mode,
                true,
                point(47.6114, -122.3375),
                point(47.605, -122.34),
            )
            .unwrap();
            let wheelchair = router.route_context(&route, mode, true).unwrap();
            let walking = router.route_context(&route, mode, false).unwrap();
            assert!(
                wheelchair
                    .edges()
                    .iter()
                    .flat_map(|e| &e.branches)
                    .any(|b| b.traversable)
            );
            assert!(
                walking
                    .edges()
                    .iter()
                    .zip(wheelchair.edges())
                    .any(|(foot, chair)| {
                        foot.id == chair.id
                            && foot.branches.iter().zip(&chair.branches).any(|(a, b)| {
                                a.road_use == "steps"
                                    && a.traversable
                                    && b.road_use == "steps"
                                    && !b.traversable
                            })
                    })
            );
        }

        /// Northgate to Sea-Tac by car: city streets, then I-5.
        pub(crate) fn drive(router: &OfflineRouter) -> NavigableRoute {
            route(
                router,
                NavigationMode::Driving,
                false,
                point(47.7062, -122.3255),
                point(47.4502, -122.3088),
            )
            .unwrap()
        }

        /// A small deterministic generator, for the fixes' noise.
        struct Noise(u64);

        impl Noise {
            /// Uniform in [-1, 1).
            fn next(&mut self) -> f64 {
                self.0 = self
                    .0
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
            }
        }

        /// Fixes a second apart along `route` at `speed` meters per second, set 3 m to the
        /// left (Ferrostar's simulation bias) and thrown up to 3 m more each way at random,
        /// each claiming 5 m of accuracy: as `matching`'s Seattle tests make them.
        pub(crate) fn fixes(route: &NavigableRoute, speed: f64) -> Vec<NavLocation> {
            let mut simulation =
                LocationSimulation::new(route, Some(speed), SimulationBias::Left, 3.0).unwrap();
            let mut noise = Noise(7);
            let mut fixes = Vec::new();
            let start = 1_763_000_000_000;
            while !simulation.is_finished() {
                let mut fix = simulation.advance();
                let cos = fix.lat.to_radians().cos();
                fix.lat += 3.0 * noise.next() / 111_195.0;
                fix.lng += 3.0 * noise.next() / (111_195.0 * cos);
                fix.horizontal_accuracy = 5.0;
                fix.timestamp_ms = start + 1000 * fixes.len() as i64;
                fixes.push(fix);
            }
            fixes
        }

        /// The index of the segment of `line` nearest `(lat, lng)` (the index of its first
        /// point), on a flat projection, which is plenty for a few meters.
        fn nearest_segment(line: &[GeographicCoordinate], lat: f64, lng: f64) -> usize {
            let cos = lat.to_radians().cos();
            let xy = |p: &GeographicCoordinate| ((p.lng - lng) * cos, p.lat - lat);
            let distance = |i: usize| {
                let (a, b) = (xy(&line[i]), xy(&line[i + 1]));
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let length = dx * dx + dy * dy;
                let t = if length == 0.0 {
                    0.0
                } else {
                    (-(a.0 * dx + a.1 * dy) / length).clamp(0.0, 1.0)
                };
                (a.0 + t * dx).hypot(a.1 + t * dy)
            };
            (0..line.len() - 1)
                .min_by(|&i, &j| distance(i).total_cmp(&distance(j)))
                .unwrap_or(0)
        }

        /// An edge's start node, end node and opposing edge, from the tiles.
        fn edge_ends(router: &OfflineRouter, id: u64) -> Option<(GraphId, GraphId, GraphId)> {
            let tiles = router.inner().tiles();
            let id = GraphId::try_from_id(id).ok()?;
            let (start, end, opposing_index) = tiles
                .with_tile_containing(id, |tile| {
                    let edge = tile.get_directed_edge(id).ok()?;
                    // Edges are stored by start node, in node order.
                    let index = u32::try_from(id.feature_index()).ok()?;
                    let node = tile
                        .nodes()
                        .partition_point(|n| n.edge_index() <= index)
                        .checked_sub(1)?;
                    let start = id.tile_base_id().with_feature_index(node as u64).ok()?;
                    Some((start, edge.end_node_id(), edge.opposing_edge_index()))
                })
                .ok()??;
            let opposing = tiles
                .with_tile_containing(end, |tile| {
                    let node = tile.get_node(end).ok()?;
                    end.tile_base_id()
                        .with_feature_index(u64::from(node.edge_index() + opposing_index))
                        .ok()
                })
                .ok()??;
            Some((start, end, opposing))
        }

        /// An edge's class and use, from the tiles, for the report.
        fn edge_kind(router: &OfflineRouter, id: u64) -> String {
            let Ok(id) = GraphId::try_from_id(id) else {
                return "?".into();
            };
            router
                .inner()
                .tiles()
                .with_tile_containing(id, |tile| {
                    tile.get_directed_edge(id)
                        .ok()
                        .map(|edge| format!("{:?} {:?}", edge.classification(), edge.road_use()))
                })
                .ok()
                .flatten()
                .unwrap_or_else(|| "?".into())
        }

        /// What a trip along a route made of its context: how many fixes matched onto an
        /// edge, how many of those edges the context has, and each of the others.
        struct Identity {
            fixes: usize,
            matched: usize,
            in_context: usize,
            misses: Vec<Miss>,
        }

        /// A fix matched onto an edge the route's context doesn't have.
        #[derive(Debug)]
        struct Miss {
            fix: usize,
            edge_id: u64,
            /// The matched edge's class and use.
            kind: String,
            distance_along_edge: Option<f64>,
            /// The segment of the route's line nearest the match, and the route's edge there.
            segment: usize,
            route_edge: usize,
            /// The edge is the opposing edge of one of the route's (the same road, the other
            /// way).
            opposing: bool,
            /// The edge starts or ends at a node the route passes through.
            at_route_node: bool,
        }

        /// Drives (or rides, or walks) `route` at `speed`, matching each fix with the app's
        /// window (the last up to 30 fixes within 30 s, a fix a second) through
        /// [`OfflineRouter::match_position`], and checks each matched edge against `context`.
        fn identity(
            router: &OfflineRouter,
            mode: NavigationMode,
            route: &NavigableRoute,
            context: &RouteContext,
            speed: f64,
        ) -> Identity {
            let fixes = fixes(route, speed);
            let line = &route.route.geometry;
            let edges = context.edges();
            let ends: Vec<(GraphId, GraphId, GraphId)> = edges
                .iter()
                .map(|edge| edge_ends(router, edge.id).unwrap())
                .collect();
            let nodes: std::collections::HashSet<GraphId> = ends
                .iter()
                .flat_map(|&(start, end, _)| [start, end])
                .collect();
            let opposing: std::collections::HashSet<GraphId> =
                ends.iter().map(|&(_, _, opposing)| opposing).collect();
            let mut identity = Identity {
                fixes: fixes.len(),
                matched: 0,
                in_context: 0,
                misses: Vec::new(),
            };
            for i in 1..fixes.len() {
                let window = fixes[i.saturating_sub(29)..=i].to_vec();
                let Some(matched) = router.match_position(mode, false, window) else {
                    continue;
                };
                let Some(edge_id) = matched.edge_id else {
                    continue;
                };
                identity.matched += 1;
                if context.contains(edge_id) {
                    identity.in_context += 1;
                    continue;
                }
                let segment = nearest_segment(line, matched.lat, matched.lng);
                let route_edge = edges
                    .iter()
                    .position(|edge| (segment as u32) < edge.end_shape_index)
                    .unwrap_or(edges.len() - 1);
                let (start, end, _) = edge_ends(router, edge_id).unwrap();
                identity.misses.push(Miss {
                    fix: i,
                    edge_id,
                    kind: edge_kind(router, edge_id),
                    distance_along_edge: matched.distance_along_edge,
                    segment,
                    route_edge,
                    opposing: GraphId::try_from_id(edge_id).is_ok_and(|id| opposing.contains(&id)),
                    at_route_node: nodes.contains(&start) || nodes.contains(&end),
                });
            }
            identity
        }

        fn report(name: &str, context: &RouteContext, identity: &Identity) {
            let misses = &identity.misses;
            println!(
                "{name}: {} edges; {} fixes, {} matched onto an edge, {} of them in the \
                 context ({:.2}%); {} not: {} the opposing edge of a route edge, {} at a \
                 node of the route, {} neither",
                context.edge_count(),
                identity.fixes,
                identity.matched,
                identity.in_context,
                100.0 * identity.in_context as f64 / identity.matched.max(1) as f64,
                misses.len(),
                misses.iter().filter(|m| m.opposing).count(),
                misses
                    .iter()
                    .filter(|m| !m.opposing && m.at_route_node)
                    .count(),
                misses
                    .iter()
                    .filter(|m| !m.opposing && !m.at_route_node)
                    .count(),
            );
            let mut kinds: std::collections::BTreeMap<&str, usize> = Default::default();
            for miss in misses {
                *kinds.entry(&miss.kind).or_default() += 1;
            }
            println!("  matched onto: {kinds:?}");
            for miss in misses {
                let edge = &context.edges()[miss.route_edge];
                println!(
                    "  fix {}: edge {} ({}) at {:?} along it, nearest segment {} (route edge {} \
                     of {}, shape {}..{}, {} {}); opposing: {}, at a route node: {}",
                    miss.fix,
                    miss.edge_id,
                    miss.kind,
                    miss.distance_along_edge,
                    miss.segment,
                    miss.route_edge,
                    context.edge_count(),
                    edge.begin_shape_index,
                    edge.end_shape_index,
                    edge.road_class,
                    edge.road_use,
                    miss.opposing,
                    miss.at_route_node,
                );
            }
        }

        /// A drive across Seattle has a context that covers the route: as long as the route
        /// says it is, and with no ways off it at its end.
        ///
        /// It also reads, from the tiles, the driveability every way off the route has at
        /// each node it passes, as the answer's `driveability` comes from: how many agree
        /// with the road's own access away from the node (`forward` meaning the way off can
        /// be driven away from the node) and how many with the opposite reading.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn a_drive_across_seattle_has_its_edges_and_ways_off() {
            let router = router();
            let route = drive(&router);
            let context = router
                .route_context(&route, NavigationMode::Driving, false)
                .expect("the route's line walks on the tiles it came from");
            let edges = context.edges();
            let branches: usize = edges.iter().map(|edge| edge.branches.len()).sum();
            let traversable = edges
                .iter()
                .flat_map(|edge| &edge.branches)
                .filter(|branch| branch.traversable)
                .count();
            let length: f64 = edges.iter().map(|edge| edge.length_meters).sum();
            let distance = route.route.distance;
            let zero_length = edges
                .iter()
                .filter(|edge| edge.begin_shape_index == edge.end_shape_index)
                .count();
            println!(
                "{} points, {} edges ({zero_length} of one point), {branches} branches, \
                 {traversable} traversable; edges {length:.1} m, route {distance:.1} m, \
                 {:+.1} m ({:+.3}%)",
                route.route.geometry.len(),
                edges.len(),
                length - distance,
                100.0 * (length - distance) / distance,
            );
            assert!(edges.len() > 1);
            assert!((length - distance).abs() < distance * 0.01);
            assert!(edges.last().unwrap().branches.is_empty());

            let tiles = router.inner().tiles();
            let (mut away, mut toward, mut nodes) = (0, 0, 0);
            let mut neither = Vec::new();
            for edge in &edges[..edges.len() - 1] {
                let id = GraphId::try_from_id(edge.id).unwrap();
                let end = tiles
                    .with_tile_containing(id, |tile| {
                        tile.get_directed_edge(id).unwrap().end_node_id()
                    })
                    .unwrap();
                tiles
                    .with_tile_containing(end, |tile| {
                        let node = tile.get_node(end).unwrap();
                        nodes += 1;
                        for way in tile.get_outbound_edges_from_node(node) {
                            let Some(driveability) =
                                node.local_driveability(way.local_edge_index())
                            else {
                                continue;
                            };
                            if way.is_shortcut() {
                                continue;
                            }
                            let along = way.forward_access().contains(Access::Auto);
                            let against = way.reverse_access().contains(Access::Auto);
                            let reading = |forward: bool, backward: bool| match (forward, backward)
                            {
                                (true, true) => 3,
                                (true, false) => 1,
                                (false, true) => 2,
                                (false, false) => 0,
                            };
                            let value = driveability as u8;
                            if value == reading(along, against) {
                                away += 1;
                            }
                            if value == reading(against, along) {
                                toward += 1;
                            }
                            if value != reading(along, against) {
                                neither.push((end, way.local_edge_index(), value, along, against));
                            }
                        }
                    })
                    .unwrap();
            }
            println!(
                "driveability of the roads leaving {nodes} route nodes: {away} agree with \
                 access away from the node, {toward} with access toward it; {} disagree with \
                 away: {:?}",
                neither.len(),
                &neither[..neither.len().min(10)],
            );
        }

        /// How the tiles count lanes, over two drives: Northgate to Sea-Tac (city streets,
        /// then I-5) and Fremont to Wallingford (mostly residential). Prints the route's edges
        /// counted by (class, two-way, lane count), and for the two-way ones, how often the
        /// opposing edge (the same road the other way) has a different count: a road's total
        /// would be the same both ways, so a different count means each direction has its own.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn how_the_tiles_count_lanes() {
            let router = router();
            let drives = [
                ("Northgate to Sea-Tac", drive(&router)),
                (
                    "Fremont to Wallingford",
                    route(
                        &router,
                        NavigationMode::Driving,
                        false,
                        point(47.6510, -122.3500),
                        point(47.6610, -122.3350),
                    )
                    .unwrap(),
                ),
            ];
            let tiles = router.inner().tiles();
            let lanes = |id: GraphId| {
                tiles
                    .with_tile_containing(id, |tile| {
                        tile.get_directed_edge(id)
                            .ok()
                            .map(|edge| edge.lane_count())
                    })
                    .ok()
                    .flatten()
            };
            for (name, route) in drives {
                let context = router
                    .route_context(&route, NavigationMode::Driving, false)
                    .unwrap();
                let mut counts: std::collections::BTreeMap<(String, bool, Option<u32>), usize> =
                    Default::default();
                let mut opposing: std::collections::BTreeMap<(String, u8, u8), usize> =
                    Default::default();
                let mut missing = 0;
                for edge in context.edges() {
                    *counts
                        .entry((edge.road_class.clone(), edge.two_way, edge.lane_count))
                        .or_default() += 1;
                    if !edge.two_way {
                        continue;
                    }
                    let Some((_, _, back)) = edge_ends(&router, edge.id) else {
                        missing += 1;
                        continue;
                    };
                    let (Some(this), Some(that)) = (
                        GraphId::try_from_id(edge.id).ok().and_then(lanes),
                        lanes(back),
                    ) else {
                        missing += 1;
                        continue;
                    };
                    *opposing
                        .entry((edge.road_class.clone(), this, that))
                        .or_default() += 1;
                }
                println!("{name}: {} edges", context.edge_count());
                println!("  class, two-way, lanes: edges");
                for ((class, two_way, lanes), n) in &counts {
                    println!("  {class:<14} {two_way:<5} {lanes:?}: {n}");
                }
                println!(
                    "  two-way edges by class, lanes this way, lanes the opposing edge: edges"
                );
                for ((class, this, that), n) in &opposing {
                    let differ = if this == that { "" } else { "  (differ)" };
                    println!("  {class:<14} {this} {that}: {n}{differ}");
                }
                println!("  two-way edges whose opposing edge wasn't found: {missing}");
            }
        }

        /// Each fix of a drive along the route, matched as navigation matches it, is matched
        /// onto one of the route's own edges, nearly always.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn a_drive_along_the_route_matches_onto_its_edges() {
            let router = router();
            let route = drive(&router);
            let context = router
                .route_context(&route, NavigationMode::Driving, false)
                .unwrap();
            let identity = identity(&router, NavigationMode::Driving, &route, &context, 15.0);
            report("drive", &context, &identity);
            assert!(identity.matched > 0);
            assert!(identity.in_context * 100 >= identity.matched * 95);
        }

        /// The same for a ride and a walk, on the first of each's routes whose line walks on
        /// the tiles; the ones that don't are printed.
        ///
        /// Only the ride is held to 95%. A walk's fixes, 3 m to the left and noisy, match onto
        /// the sidewalks, crossings and footways beside and across the route's own often
        /// enough that walks fall short of it on these tiles (84 to 95% over nine walks across
        /// Seattle, against 96.4% for the first with fixes right on the route's line), so the
        /// walk's share is printed, not asserted.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn a_ride_and_a_walk_match_onto_their_routes() {
            let router = router();
            let rides = [
                // Fremont to the University of Washington, along the Burke-Gilman.
                ((47.6510, -122.3500), (47.6553, -122.3035)),
                // Ballard to Gas Works Park.
                ((47.6687, -122.3847), (47.6456, -122.3344)),
                // Westlake to Cal Anderson Park.
                ((47.6114, -122.3375), (47.6170378, -122.3191692)),
                // Pioneer Square to the Seattle Center.
                ((47.6016, -122.3343), (47.6205, -122.3493)),
                // Columbia City to Seward Park.
                ((47.5596, -122.2869), (47.5500, -122.2560)),
                // Green Lake to Wallingford.
                ((47.6800, -122.3280), (47.6610, -122.3350)),
                // Capitol Hill to the University District.
                ((47.6250, -122.3210), (47.6590, -122.3130)),
                // South Lake Union to Fremont.
                ((47.6250, -122.3370), (47.6510, -122.3500)),
                // Beacon Hill to the International District.
                ((47.5790, -122.3110), (47.5980, -122.3240)),
                // Magnolia to Interbay.
                ((47.6450, -122.4000), (47.6370, -122.3770)),
            ];
            let walks = [
                // Pike Place Market to the Seattle Center.
                ((47.6094, -122.3422), (47.6205, -122.3493)),
                // Westlake to Pioneer Square.
                ((47.6114, -122.3375), (47.6016, -122.3343)),
                // Cal Anderson Park to Volunteer Park.
                ((47.6170378, -122.3191692), (47.6302, -122.3150)),
                // Around Green Lake's south end.
                ((47.6760, -122.3260), (47.6800, -122.3400)),
                // The University District to the UW's Red Square.
                ((47.6610, -122.3130), (47.6560, -122.3100)),
                // Fremont to Gas Works Park.
                ((47.6510, -122.3500), (47.6456, -122.3344)),
                // Ballard Avenue to the Locks.
                ((47.6670, -122.3840), (47.6655, -122.3970)),
                // Columbia City along Rainier.
                ((47.5596, -122.2869), (47.5660, -122.2900)),
                // South Lake Union to Westlake.
                ((47.6250, -122.3370), (47.6114, -122.3375)),
                // Capitol Hill's Broadway.
                ((47.6150, -122.3210), (47.6250, -122.3210)),
            ];
            for (name, mode, speed, trips, held) in [
                ("ride", NavigationMode::Cycling, 5.0, rides, true),
                ("walk", NavigationMode::Walking, 1.4, walks, false),
            ] {
                let mut found = false;
                for (n, (from, to)) in trips.into_iter().enumerate() {
                    let Some(route) = route(
                        &router,
                        mode,
                        false,
                        point(from.0, from.1),
                        point(to.0, to.1),
                    ) else {
                        println!("{name} {n} {from:?} -> {to:?}: no route");
                        continue;
                    };
                    let Some(context) = router.route_context(&route, mode, false) else {
                        let line = &route.route.geometry;
                        let response = router.trace_attributes(context_body(mode, false, line));
                        println!(
                            "{name} {n} {from:?} -> {to:?}: no context ({} points, {:.0} m): \
                             {} {}",
                            line.len(),
                            route.route.distance,
                            response.status,
                            String::from_utf8_lossy(&response.body),
                        );
                        continue;
                    };
                    let identity = identity(&router, mode, &route, &context, speed);
                    report(
                        &format!("{name} {n} {from:?} -> {to:?}"),
                        &context,
                        &identity,
                    );
                    assert!(identity.matched > 0, "{name}");
                    assert!(
                        !held || identity.in_context * 100 >= identity.matched * 95,
                        "{name}: {} of {}",
                        identity.in_context,
                        identity.matched
                    );
                    found = true;
                    break;
                }
                if !found {
                    println!("{name}: none of the {} routes walks", trips.len());
                }
            }
        }

        /// How long [`OfflineRouter::route_context`] takes for the drive across Seattle: the
        /// median of 5 calls after one to warm up. Run it in a release build for a number
        /// that means anything:
        ///
        /// ```sh
        /// CARDINAL_SEATTLE_TILES=... cargo test --release -p routing_flutter \
        ///     route_context_latency -- --ignored --nocapture
        /// ```
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES; a benchmark"]
        fn route_context_latency() {
            let router = router();
            let route = drive(&router);
            assert!(
                router
                    .route_context(&route, NavigationMode::Driving, false)
                    .is_some()
            );
            let mut times: Vec<f64> = (0..5)
                .map(|_| {
                    let started = Instant::now();
                    let context = router.route_context(&route, NavigationMode::Driving, false);
                    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                    assert!(context.is_some());
                    elapsed
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "route_context over {} points, {:.1} km: median {:.2} ms (of {:?})",
                route.route.geometry.len(),
                route.route.distance / 1000.0,
                times[2],
                times
            );
        }
    }
}
