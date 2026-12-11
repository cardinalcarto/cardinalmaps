//! Map matching for navigation: where on the roads the latest fix was, from a window of
//! recent fixes, through the offline router's `trace_attributes`.
//!
//! A single fix can't say which of two roads 15 m apart you're on; the fixes before it can,
//! since only one of the roads goes where they went. So each fix is matched together with
//! the recent ones before it, and only the last fix's match is used: the matched point, and
//! the heading of the road there. [`NavigationSession::update_location`] then decides
//! whether to trust it.
//!
//! The request is built and the answer read here, so Dart makes one call per fix
//! ([`OfflineRouter::match_position`]).
//!
//! [`NavigationSession::update_location`]: super::navigation::NavigationSession::update_location
//! [`OfflineRouter::match_position`]: super::router::OfflineRouter::match_position

use super::directions::PEDESTRIAN;
use super::navigation::{NavLocation, NavigationMode};
use serde_json::{Value, json};

/// How a fix was matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    /// Matched to a road on its own merits.
    Matched,
    /// Too close to the fix before to be matched on its own, so placed along the path
    /// between its neighbors' matches.
    Interpolated,
}

/// Where on the roads the last fix of a window was matched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchedPosition {
    pub lat: f64,
    pub lng: f64,
    pub kind: MatchKind,
    /// The direction the matched road goes there, the way the trace traveled it, in degrees
    /// clockwise from true north; none when the matched path ends without length to take a
    /// heading from (matched right at its first node).
    pub heading: Option<f64>,
    /// The directed graph edge the fix was matched to, as the tiles number it (`edge.id`);
    /// none if the answer didn't say. Only meaningful against the same tiles.
    pub edge_id: Option<u64>,
    /// How far along that edge the match is, from 0 at its start to 1 at its end.
    pub distance_along_edge: Option<f64>,
}

impl NavigationMode {
    /// The router's costing for matching fixes of a trip traveling this way, so a car isn't
    /// matched onto a footpath or a walker onto a motorway.
    pub(crate) fn costing(self) -> &'static str {
        match self {
            NavigationMode::Driving => "auto",
            NavigationMode::Cycling => "bicycle",
            NavigationMode::Walking => PEDESTRIAN,
        }
    }
}

/// What the answer is asked to include: only what [`parse_match`] reads, and what the
/// measurement of a driving session reads of the same answer (`crate::trace::answer`: the
/// path's edge IDs, how far along its edge each fix matched, and where the path breaks),
/// so the router serializes no more than they need.
const ATTRIBUTES: [&str; 8] = [
    "edge.end_heading",
    "edge.id",
    "matched.point",
    "matched.type",
    "matched.edge_index",
    "matched.distance_along_edge",
    "matched.begin_route_discontinuity",
    "matched.end_route_discontinuity",
];

/// The `trace_attributes` request body matching `fixes` (oldest first, the fix to place
/// last), traveling by `mode`, and by wheelchair if `mode` is walking and `wheelchair` is
/// set: the same `pedestrian` costing of type `wheelchair` as the trip's routes, so the
/// match keeps to the ways they take. `wheelchair` means nothing for other modes, as in
/// the app's `TravelMode.byWheelchair`.
///
/// `map_snap`, since fixes are a noisy trace of positions, not a route's own shape for
/// `edge_walk`. Each fix carries its time and its own accuracy. The accuracy doesn't make a
/// poor fix weigh less in the match: every fix's distance from a road is scored against the
/// matcher's one configured GPS spread (`sigma_z`). It only widens the search for roads
/// near that fix past the router's default radius (50 m), up to its largest (200 m), so it
/// changes nothing for a fix claiming 50 m or better.
pub(crate) fn match_body(mode: NavigationMode, wheelchair: bool, fixes: &[NavLocation]) -> Vec<u8> {
    let shape: Vec<Value> = fixes
        .iter()
        .map(|fix| {
            json!({
                "lat": fix.lat,
                "lon": fix.lng,
                "time": fix.timestamp_ms as f64 / 1000.0,
                // Whole meters, as Valhalla takes them; at least 1, since 0 would say the
                // fix is exact.
                "accuracy": fix.horizontal_accuracy.ceil().clamp(1.0, f64::from(u16::MAX)) as u32,
            })
        })
        .collect();
    let mut body = json!({
        "costing": mode.costing(),
        "shape_match": "map_snap",
        "shape": shape,
        "filters": {"attributes": ATTRIBUTES, "action": "include"},
    });
    if let Some(options) = costing_options(mode, wheelchair) {
        body["costing_options"] = options;
    }
    serde_json::to_vec(&body).unwrap_or_default()
}

/// The `costing_options` for matching a trip traveling by `mode` (by wheelchair if `mode` is
/// walking and `wheelchair` is set), as [`match_body`] describes them: the trip's routes'
/// for a wheelchair, and none otherwise.
pub(crate) fn costing_options(mode: NavigationMode, wheelchair: bool) -> Option<Value> {
    (wheelchair && mode == NavigationMode::Walking)
        .then(|| json!({ (PEDESTRIAN): { "type": "wheelchair" } }))
}

/// The last fix's match in a `trace_attributes` answer, or none if it has none: an error
/// (any status but 200), an unmatched last point, or an answer without points.
///
/// The heading is the `end_heading` of the last fix's edge when that edge is the last of the
/// path: Thor trims the path's last edge at the last matched point, so its end heading is
/// the road's heading coming into that point, taken over the chord from 15 m back along the
/// edge (24 m on motorways, 7.5 m on paths, less where the edge is shorter).
/// `end_heading_is_the_roads_heading_at_the_last_fix` checks this on real tiles: on a curve
/// the chord lags the tangent at the point by up to a few tens of degrees, which still
/// points a new route the right way along the road.
/// Were the last fix on an earlier edge, that edge's end would be somewhere ahead of it, so
/// there's no heading.
pub(crate) fn parse_match(status: u16, body: &[u8]) -> Option<MatchedPosition> {
    last_match(&parse_answer(status, body)?)
}

/// A `trace_attributes` answer's JSON, or none for an error (any status but 200) or a body
/// that isn't JSON: read once, for [`last_match`] and the measurement of driving.
pub(crate) fn parse_answer(status: u16, body: &[u8]) -> Option<Value> {
    if status != 200 {
        return None;
    }
    serde_json::from_slice(body).ok()
}

/// The last fix's match in a `trace_attributes` answer, as [`parse_match`] reads it.
pub(crate) fn last_match(answer: &Value) -> Option<MatchedPosition> {
    let last = answer["matched_points"].as_array()?.last()?;
    let kind = match last["type"].as_str()? {
        "matched" => MatchKind::Matched,
        "interpolated" => MatchKind::Interpolated,
        _ => return None,
    };
    let edges = answer["edges"].as_array();
    let index = last["edge_index"]
        .as_u64()
        .and_then(|i| usize::try_from(i).ok());
    let edge = index.and_then(|i| edges?.get(i));
    let heading = index
        .filter(|&i| edges.is_some_and(|edges| i + 1 == edges.len()))
        .and_then(|i| edges?[i]["end_heading"].as_f64());
    Some(MatchedPosition {
        lat: last["lat"].as_f64()?,
        lng: last["lon"].as_f64()?,
        kind,
        heading,
        edge_id: edge.and_then(|edge| edge["id"].as_u64()),
        distance_along_edge: last["distance_along_edge"].as_f64(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(lat: f64, lng: f64, accuracy: f64, timestamp_ms: i64) -> NavLocation {
        NavLocation {
            lat,
            lng,
            horizontal_accuracy: accuracy,
            course: None,
            course_accuracy: None,
            speed: None,
            speed_accuracy: None,
            fix_id: None,
            timestamp_ms,
        }
    }

    #[test]
    fn the_body_has_each_fix_with_its_time_and_accuracy() {
        let body: Value = serde_json::from_slice(&match_body(
            NavigationMode::Cycling,
            false,
            &[
                fix(47.6, -122.3, 4.2, 1_000_500),
                fix(47.61, -122.3, 0.0, 1_001_500),
            ],
        ))
        .unwrap();
        assert_eq!(body["costing"], "bicycle");
        assert_eq!(body["shape_match"], "map_snap");
        let shape = body["shape"].as_array().unwrap();
        assert_eq!(shape.len(), 2);
        assert_eq!(shape[0]["lat"], 47.6);
        assert_eq!(shape[0]["lon"], -122.3);
        assert_eq!(shape[0]["time"], 1000.5);
        assert_eq!(shape[0]["accuracy"], 5);
        assert_eq!(shape[1]["accuracy"], 1);
        assert_eq!(body["filters"]["action"], "include");
        assert_eq!(NavigationMode::Driving.costing(), "auto");
        assert_eq!(NavigationMode::Walking.costing(), "pedestrian");
    }

    #[test]
    fn a_wheelchair_trip_is_matched_with_its_routes_costing_options() {
        let fixes = [fix(47.6, -122.3, 4.0, 1_000_000)];
        let body: Value =
            serde_json::from_slice(&match_body(NavigationMode::Walking, true, &fixes)).unwrap();
        assert_eq!(body["costing"], "pedestrian");
        assert_eq!(body["costing_options"]["pedestrian"]["type"], "wheelchair");
        // The same as the route's request asks for.
        let adapter = crate::api::directions::DirectionsAdapter::valhalla(
            "http://router/route".into(),
            "pedestrian".into(),
            0,
            "en-US".into(),
            crate::api::directions::DistanceUnits::Kilometers,
            true,
        )
        .unwrap();
        let point = crate::api::directions::DirectionsPoint {
            lat: 47.6,
            lng: -122.3,
        };
        let route: Value =
            serde_json::from_slice(&adapter.request(point, point).unwrap().body).unwrap();
        assert_eq!(body["costing_options"], route["costing_options"]);
    }

    #[test]
    fn only_a_wheelchair_walking_trip_has_costing_options() {
        let fixes = [fix(47.6, -122.3, 4.0, 1_000_000)];
        for (mode, wheelchair) in [
            (NavigationMode::Walking, false),
            (NavigationMode::Driving, true),
            (NavigationMode::Cycling, true),
        ] {
            let body: Value =
                serde_json::from_slice(&match_body(mode, wheelchair, &fixes)).unwrap();
            assert!(body["costing_options"].is_null(), "{mode:?} {wheelchair}");
        }
    }

    #[test]
    fn the_last_points_match_and_its_edges_end_heading() {
        let answer = br#"{"edges": [{"end_heading": 10, "id": 7}, {"end_heading": 92.5, "id": 9}],
            "matched_points": [
                {"lat": 1, "lon": 2, "type": "matched", "edge_index": 0,
                    "distance_along_edge": 0.9},
                {"lat": 3, "lon": 4, "type": "interpolated", "edge_index": 1,
                    "distance_along_edge": 0.25}]}"#;
        assert_eq!(
            parse_match(200, answer),
            Some(MatchedPosition {
                lat: 3.0,
                lng: 4.0,
                kind: MatchKind::Interpolated,
                heading: Some(92.5),
                edge_id: Some(9),
                distance_along_edge: Some(0.25),
            })
        );
        // On an edge before the last, the edge's end is ahead of the point.
        let earlier = br#"{"edges": [{"end_heading": 10, "id": 7}, {"end_heading": 92.5, "id": 9}],
            "matched_points": [{"lat": 3, "lon": 4, "type": "matched", "edge_index": 0,
                "distance_along_edge": 0.5}]}"#;
        let earlier = parse_match(200, earlier).unwrap();
        assert_eq!(earlier.heading, None);
        assert_eq!(earlier.edge_id, Some(7));
        assert_eq!(earlier.distance_along_edge, Some(0.5));
    }

    /// The edge and how far along it are extras: when the answer doesn't give them properly,
    /// the match is still the match it was.
    #[test]
    fn a_missing_or_malformed_edge_leaves_the_rest_of_the_match() {
        let expected = MatchedPosition {
            lat: 3.0,
            lng: 4.0,
            kind: MatchKind::Matched,
            heading: Some(92.5),
            edge_id: None,
            distance_along_edge: None,
        };
        // The edge index is past the edges (so there's no heading either, as before).
        let out_of_range = br#"{"edges": [{"end_heading": 92.5, "id": 9}],
            "matched_points": [{"lat": 3, "lon": 4, "type": "matched", "edge_index": 1}]}"#;
        assert_eq!(
            parse_match(200, out_of_range),
            Some(MatchedPosition {
                heading: None,
                ..expected
            })
        );
        // An edge whose ID isn't a number, or isn't a whole one.
        for id in [r#""9""#, "-9", "9.5", "null"] {
            let answer = format!(
                r#"{{"edges": [{{"end_heading": 92.5, "id": {id}}}],
                    "matched_points": [{{"lat": 3, "lon": 4, "type": "matched", "edge_index": 0,
                        "distance_along_edge": 0.5}}]}}"#
            );
            assert_eq!(
                parse_match(200, answer.as_bytes()),
                Some(MatchedPosition {
                    distance_along_edge: Some(0.5),
                    ..expected
                }),
                "{id}"
            );
        }
        // No distance along the edge, or not a number.
        for distance in ["", r#", "distance_along_edge": "half""#] {
            let answer = format!(
                r#"{{"edges": [{{"end_heading": 92.5, "id": 9}}],
                    "matched_points": [{{"lat": 3, "lon": 4, "type": "matched",
                        "edge_index": 0{distance}}}]}}"#
            );
            assert_eq!(
                parse_match(200, answer.as_bytes()),
                Some(MatchedPosition {
                    edge_id: Some(9),
                    ..expected
                }),
                "{distance}"
            );
        }
        // No edge index at all.
        let no_index = br#"{"edges": [{"end_heading": 92.5, "id": 9}],
            "matched_points": [{"lat": 3, "lon": 4, "type": "matched"}]}"#;
        assert_eq!(
            parse_match(200, no_index),
            Some(MatchedPosition {
                heading: None,
                ..expected
            })
        );
    }

    #[test]
    fn errors_unmatched_points_and_nothing_are_no_match() {
        assert_eq!(parse_match(400, br#"{"error_code": 444}"#), None);
        assert_eq!(parse_match(200, b"not json"), None);
        assert_eq!(parse_match(200, br#"{"matched_points": []}"#), None);
        let unmatched = br#"{"edges": [],
            "matched_points": [{"lat": 3, "lon": 4, "type": "unmatched",
                "edge_index": 18446744073709551615}]}"#;
        assert_eq!(parse_match(200, unmatched), None);
    }
    /// Over Seattle's tiles, from `CARDINAL_SEATTLE_TILES` (real data, so not in the
    /// repository): simulated trips with noisy fixes a second apart, matched as navigation
    /// matches them.
    mod seattle {
        use super::super::*;
        use crate::api::directions::{DirectionsAdapter, DirectionsPoint, DistanceUnits};
        use crate::api::navigation::{LocationSimulation, SimulationBias};
        use crate::api::router::OfflineRouter;
        use std::time::Instant;

        fn router() -> OfflineRouter {
            let tiles = std::env::var("CARDINAL_SEATTLE_TILES").expect("CARDINAL_SEATTLE_TILES");
            OfflineRouter::open(vec![tiles], None).ok().unwrap()
        }

        fn point(lat: f64, lng: f64) -> DirectionsPoint {
            DirectionsPoint { lat, lng }
        }

        /// Trips for each way of traveling, and how fast each goes, in meters per second.
        fn trips() -> Vec<(
            &'static str,
            NavigationMode,
            f64,
            DirectionsPoint,
            DirectionsPoint,
        )> {
            vec![
                // Northgate to Sea-Tac: city streets, then I-5.
                (
                    "auto north-south",
                    NavigationMode::Driving,
                    15.0,
                    point(47.7062, -122.3255),
                    point(47.4502, -122.3088),
                ),
                // Westlake to Cal Anderson Park: downtown's grid, where the most roads are.
                (
                    "auto downtown",
                    NavigationMode::Driving,
                    10.0,
                    point(47.6114, -122.3375),
                    point(47.6170378, -122.3191692),
                ),
                (
                    "bicycle",
                    NavigationMode::Cycling,
                    5.0,
                    point(47.6510, -122.3500),
                    point(47.6553, -122.3035),
                ),
                (
                    "pedestrian",
                    NavigationMode::Walking,
                    1.4,
                    point(47.6094, -122.3422),
                    point(47.6205, -122.3493),
                ),
            ]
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

        /// Fixes a second apart along the route from `from` to `to`, set 3 m to the left
        /// (Ferrostar's simulation bias) and thrown up to 3 m more each way at random, as a
        /// phone's are, each claiming 5 m of accuracy.
        fn fixes(
            router: &OfflineRouter,
            mode: NavigationMode,
            speed: f64,
            from: DirectionsPoint,
            to: DirectionsPoint,
        ) -> Vec<NavLocation> {
            let adapter = DirectionsAdapter::valhalla(
                "offline:route".into(),
                mode.costing().into(),
                0,
                "en-US".into(),
                DistanceUnits::Kilometers,
                false,
            )
            .unwrap();
            let request = adapter.request(from, to).unwrap();
            let response = router.route(request.body);
            assert_eq!(response.status, 200);
            let route = adapter
                .parse(response.body)
                .unwrap()
                .swap_remove(0)
                .navigable;
            let mut simulation =
                LocationSimulation::new(&route, Some(speed), SimulationBias::Left, 3.0).unwrap();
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

        /// The degrees between two headings, 0 to 180.
        fn angle(a: f64, b: f64) -> f64 {
            let d = (a - b).rem_euclid(360.0);
            d.min(360.0 - d)
        }

        fn bearing(a: (f64, f64), b: (f64, f64)) -> f64 {
            let (la, lb) = (a.0.to_radians(), b.0.to_radians());
            let dl = (b.1 - a.1).to_radians();
            let y = dl.sin() * lb.cos();
            let x = la.cos() * lb.sin() - la.sin() * lb.cos() * dl.cos();
            y.atan2(x).to_degrees().rem_euclid(360.0)
        }

        fn meters(a: (f64, f64), b: (f64, f64)) -> f64 {
            let cos = a.0.to_radians().cos();
            ((a.0 - b.0) * 111_195.0).hypot((a.1 - b.1) * 111_195.0 * cos)
        }

        /// A Valhalla polyline (six decimal places) as latitudes and longitudes.
        fn decode(polyline: &str) -> Vec<(f64, f64)> {
            let (mut points, mut lat, mut lng) = (Vec::new(), 0i64, 0i64);
            let mut bytes = polyline.bytes().peekable();
            let mut next = || -> Option<i64> {
                let (mut result, mut shift) = (0i64, 0);
                loop {
                    let b = i64::from(bytes.next()?) - 63;
                    result |= (b & 0x1f) << shift;
                    shift += 5;
                    if b < 0x20 {
                        break;
                    }
                }
                Some(if result & 1 == 1 {
                    !(result >> 1)
                } else {
                    result >> 1
                })
            };
            while let (Some(dlat), Some(dlng)) = (next(), next()) {
                lat += dlat;
                lng += dlng;
                points.push((lat as f64 / 1e6, lng as f64 / 1e6));
            }
            points
        }

        /// The inference [`parse_match`] relies on: the path's last edge ends at the last
        /// matched point (Thor trims it there), so its `end_heading` is the road's heading
        /// at the last fix.
        ///
        /// For windows ending all along each trip, the answer's shape ends where the last
        /// point matched, that point is on the last edge, and the last edge's `end_heading`
        /// is the heading of the chord over that edge's last few meters, as mainline takes
        /// it. On a curve the chord lags the road's tangent at the point: it prints by how
        /// much at worst.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn end_heading_is_the_roads_heading_at_the_last_fix() {
            let router = router();
            for (name, mode, speed, from, to) in trips() {
                let fixes = fixes(&router, mode, speed, from, to);
                let (mut checked, mut no_heading, mut past_15) = (0, 0, 0);
                let (mut worst_end, mut worst_heading, mut worst_tangent) =
                    (0.0f64, 0.0f64, 0.0f64);
                for end in (30..fixes.len()).step_by(7) {
                    let window = &fixes[end - 30..end];
                    let mut body: Value =
                        serde_json::from_slice(&match_body(mode, false, window)).unwrap();
                    body["filters"]["attributes"]
                        .as_array_mut()
                        .unwrap()
                        .extend(["shape".into(), "edge.begin_shape_index".into()]);
                    let response = router.trace_attributes(serde_json::to_vec(&body).unwrap());
                    assert_eq!(response.status, 200, "{name} {end}");
                    let answer: Value = serde_json::from_slice(&response.body).unwrap();
                    let last = answer["matched_points"].as_array().unwrap().last().unwrap();
                    if last["type"] == "unmatched" {
                        continue;
                    }
                    let edges = answer["edges"].as_array().unwrap();
                    assert_eq!(
                        last["edge_index"].as_u64(),
                        Some(edges.len() as u64 - 1),
                        "{name} {end}: the last point is on the last edge"
                    );
                    let shape = decode(answer["shape"].as_str().unwrap());
                    let matched = (last["lat"].as_f64().unwrap(), last["lon"].as_f64().unwrap());
                    let tail = *shape.last().unwrap();
                    worst_end = worst_end.max(meters(tail, matched));
                    // The heading over the shape's last 2 m, as near the tangent there as
                    // the shape says.
                    let before = shape
                        .iter()
                        .rev()
                        .find(|p| meters(**p, tail) >= 2.0)
                        .copied();
                    // Mainline takes an edge's end heading from the point 15 m back along
                    // the edge (21 or 24 m on major roads, 7.5 m on paths: `heading_offset`)
                    // to its end, within the edge's own part of the shape; that point, for
                    // each offset.
                    let first =
                        edges.last().unwrap()["begin_shape_index"].as_u64().unwrap() as usize;
                    let chords: Vec<(f64, f64)> = [7.5, 15.0, 21.0, 24.0]
                        .iter()
                        .map(|&offset| {
                            let mut walked = 0.0;
                            for i in (first + 1..shape.len()).rev() {
                                let step = meters(shape[i - 1], shape[i]);
                                if walked + step > offset {
                                    let t = (offset - walked) / step;
                                    let (p0, p1) = (shape[i - 1], shape[i]);
                                    return (p1.0 + (p0.0 - p1.0) * t, p1.1 + (p0.1 - p1.1) * t);
                                }
                                walked += step;
                            }
                            shape[first]
                        })
                        .collect();
                    let heading = parse_match(200, &response.body).unwrap().heading;
                    match (heading, before) {
                        (Some(heading), Some(before)) => {
                            let tangent = angle(heading, bearing(before, tail));
                            worst_tangent = worst_tangent.max(tangent);
                            past_15 += usize::from(tangent > 15.0);
                            let off = chords
                                .iter()
                                .map(|&chord| angle(heading, bearing(chord, tail)))
                                .fold(f64::MAX, f64::min);
                            worst_heading = worst_heading.max(off);
                        }
                        _ => no_heading += 1,
                    }
                    checked += 1;
                }
                println!(
                    "{name}: {checked} windows; the shape ends at most {worst_end:.2} m from the \
                     last match; end_heading is at most {worst_heading:.1}° from the last edge's \
                     chord and {worst_tangent:.1}° from its last 2 m ({past_15} over 15°); \
                     {no_heading} without a heading"
                );
                assert!(checked > 0, "{name}");
                assert!(worst_end < 0.5, "{name}: {worst_end} m");
                // Whole degrees, and the shape's six decimal places over a short chord.
                assert!(worst_heading < 3.0, "{name}: {worst_heading}°");
            }
        }

        /// How long [`OfflineRouter::match_position`] takes per fix, body and parsing
        /// included, over 30 s and 60 s windows of each trip. Run it in a release build:
        ///
        /// ```sh
        /// CARDINAL_SEATTLE_TILES=... cargo test --release -p routing_flutter match_latency \
        ///     -- --ignored --nocapture
        /// ```
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES; a benchmark"]
        fn match_latency() {
            let router = router();
            println!("| trip | window | fixes matched | unmatched | median ms | p95 ms | max ms |");
            println!("|---|---|---|---|---|---|---|");
            for (name, mode, speed, from, to) in trips() {
                let fixes = fixes(&router, mode, speed, from, to);
                for window in [30, 60] {
                    // Warm the candidate grids along the way first, as a trip does as it goes.
                    let ends: Vec<usize> = (window..=fixes.len())
                        .step_by((fixes.len() / 300).max(1))
                        .collect();
                    for &end in ends.iter().take(3) {
                        router.match_position(mode, false, fixes[end - window..end].to_vec());
                    }
                    let mut times = Vec::new();
                    let mut unmatched = 0;
                    for &end in &ends {
                        let window = fixes[end - window..end].to_vec();
                        let started = Instant::now();
                        let matched = router.match_position(mode, false, window);
                        times.push(started.elapsed().as_secs_f64() * 1000.0);
                        unmatched += usize::from(matched.is_none());
                    }
                    times.sort_by(f64::total_cmp);
                    let at = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
                    println!(
                        "| {name} | {window} s | {} | {unmatched} | {:.2} | {:.2} | {:.2} |",
                        times.len(),
                        at(0.5),
                        at(0.95),
                        times.last().unwrap()
                    );
                }
            }
        }

        /// How long a history to match each fix with: measurements over windows from 30 s to
        /// 10 minutes.
        mod window {
            use super::*;
            use crate::api::navigation::meters_between;
            use std::ops::Range;

            /// The windows compared: seconds back, and the most fixes.
            const WINDOWS: [(i64, usize); 5] =
                [(30, 30), (60, 60), (120, 120), (300, 300), (600, 600)];

            /// How far a matched position may be from the route before the app counts the
            /// car as off it, in meters (driving).
            const OFF: f64 = 10.0;

            /// How many consecutive fixes off the route (a second apart) make the app ask for
            /// a new route: it waits 3 s from the first.
            const REROUTE_RUN: usize = 3;

            const START_MS: i64 = 1_763_000_000_000;

            fn landmarks() -> Vec<(&'static str, DirectionsPoint)> {
                vec![
                    ("Northgate", point(47.7062, -122.3255)),
                    ("Sea-Tac", point(47.4502, -122.3088)),
                    ("Westlake", point(47.6114, -122.3375)),
                    ("Cal Anderson", point(47.6170378, -122.3191692)),
                    ("Fremont", point(47.6510, -122.3500)),
                    ("UW", point(47.6553, -122.3035)),
                    ("Pike Place", point(47.6094, -122.3422)),
                    ("Space Needle", point(47.6205, -122.3493)),
                    ("downtown", point(47.6062, -122.3321)),
                ]
            }

            fn landmark(name: &str) -> DirectionsPoint {
                landmarks().into_iter().find(|(n, _)| *n == name).unwrap().1
            }

            /// The driving route's line from `from` to `to`, as the app asks for it.
            fn route_line(
                router: &OfflineRouter,
                from: DirectionsPoint,
                to: DirectionsPoint,
            ) -> Option<Line> {
                let adapter = DirectionsAdapter::valhalla(
                    "offline:route".into(),
                    "auto".into(),
                    0,
                    "en-US".into(),
                    DistanceUnits::Kilometers,
                    false,
                )
                .unwrap();
                let response = router.route(adapter.request(from, to).unwrap().body);
                if response.status != 200 {
                    return None;
                }
                let route = adapter.parse(response.body).ok()?.swap_remove(0);
                Some(Line::new(route.geometry.iter().map(|p| (p.lat, p.lng))))
            }

            impl Noise {
                fn seeded(seed: u64) -> Self {
                    let mut noise = Noise(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
                    noise.next();
                    noise
                }

                /// Standard normal (Box-Muller).
                fn gauss(&mut self) -> f64 {
                    let u1 = 1.0 - (self.next() + 1.0) / 2.0;
                    let u2 = (self.next() + 1.0) / 2.0;
                    (-2.0 * u1.ln()).sqrt() * (core::f64::consts::TAU * u2).cos()
                }
            }

            /// `p` moved `east` and `north` meters.
            fn shift(p: (f64, f64), east: f64, north: f64) -> (f64, f64) {
                let cos = p.0.to_radians().cos();
                (p.0 + north / 111_195.0, p.1 + east / (111_195.0 * cos))
            }

            /// A line along the ground, measured along its length.
            struct Line {
                points: Vec<(f64, f64)>,
                along: Vec<f64>,
            }

            impl Line {
                fn new(points: impl IntoIterator<Item = (f64, f64)>) -> Self {
                    let mut kept: Vec<(f64, f64)> = Vec::new();
                    for p in points {
                        if kept.last().is_none_or(|q| meters(*q, p) > 0.01) {
                            kept.push(p);
                        }
                    }
                    let mut along = vec![0.0];
                    for w in kept.windows(2) {
                        along.push(along.last().unwrap() + meters(w[0], w[1]));
                    }
                    Self {
                        points: kept,
                        along,
                    }
                }

                fn len(&self) -> f64 {
                    *self.along.last().unwrap()
                }

                /// The point `s` meters along, and the line's bearing there.
                fn at(&self, s: f64) -> ((f64, f64), f64) {
                    let s = s.clamp(0.0, self.len());
                    let i = self
                        .along
                        .partition_point(|&a| a <= s)
                        .clamp(1, self.points.len() - 1);
                    let (a, b) = (self.points[i - 1], self.points[i]);
                    let seg = self.along[i] - self.along[i - 1];
                    let t = if seg > 0.0 {
                        (s - self.along[i - 1]) / seg
                    } else {
                        0.0
                    };
                    (
                        (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t),
                        bearing(a, b),
                    )
                }

                /// `offset` meters to the left of the line, `s` meters along.
                fn left_of(&self, s: f64, offset: f64) -> (f64, f64) {
                    let (p, heading) = self.at(s);
                    let left = (heading - 90.0).to_radians();
                    shift(p, offset * left.sin(), offset * left.cos())
                }

                /// How far `p` is from the line, in meters.
                fn distance(&self, p: (f64, f64)) -> f64 {
                    self.distance_in(p, 0..self.points.len())
                }

                fn distance_in(&self, p: (f64, f64), points: Range<usize>) -> f64 {
                    let cos = p.0.to_radians().cos();
                    let xy =
                        |q: (f64, f64)| ((q.1 - p.1) * 111_195.0 * cos, (q.0 - p.0) * 111_195.0);
                    let points = &self.points[points];
                    if points.len() == 1 {
                        return meters(points[0], p);
                    }
                    points
                        .windows(2)
                        .map(|w| {
                            let (a, b) = (xy(w[0]), xy(w[1]));
                            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                            let l2 = dx * dx + dy * dy;
                            let t = if l2 > 0.0 {
                                (-(a.0 * dx + a.1 * dy) / l2).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            (a.0 + t * dx).hypot(a.1 + t * dy)
                        })
                        .fold(f64::MAX, f64::min)
                }
            }

            /// Simulated fixes a second apart along a line.
            struct Drive {
                fixes: Vec<NavLocation>,
                /// Whether the car stood still at each fix.
                stopped: Vec<bool>,
            }

            /// How hard the simulated car brakes and accelerates, in m/s².
            const BRAKING: f64 = 2.0;

            /// A drive along `line` from `from` meters along it, at `speed` m/s, stopping at
            /// each of `stops` (meters along, seconds stood) after braking at [`BRAKING`],
            /// for at most `seconds` fixes, ending `after` seconds after the last stop if
            /// given, or at the line's end.
            ///
            /// A moving car's fixes are the crate's usual: 3 m to the left of the line, thrown
            /// up to 3 m more each way at random, claiming 5 m of accuracy. A standing car's
            /// are its stop on the line plus an error that wanders (first-order
            /// autoregressive, standard deviation 4 m each way, time constant 20 s) plus 1.5 m
            /// of independent noise each way, with speed 0, no course, and 5 m of accuracy.
            fn drive(
                line: &Line,
                from: f64,
                speed: f64,
                stops: &[(f64, f64)],
                seconds: usize,
                after: Option<f64>,
                seed: u64,
            ) -> Drive {
                const DT: f64 = 0.05;
                const WANDER: f64 = 4.0;
                const JITTER: f64 = 1.5;
                let phi = (-1.0f64 / 20.0).exp();
                let mut noise = Noise::seeded(seed);
                let (mut s, mut v) = (from, speed);
                let mut next_stop = 0;
                let mut standing: Option<f64> = None;
                let mut wander = (0.0, 0.0);
                let mut since_last: Option<f64> = None;
                let mut drive = Drive {
                    fixes: Vec::new(),
                    stopped: Vec::new(),
                };
                for k in 0..seconds {
                    if after.is_some_and(|after| since_last.is_some_and(|t| t >= after)) {
                        break;
                    }
                    let timestamp_ms = START_MS + 1000 * k as i64;
                    let fix = if standing.is_some() {
                        wander = (
                            phi * wander.0 + (1.0 - phi * phi).sqrt() * WANDER * noise.gauss(),
                            phi * wander.1 + (1.0 - phi * phi).sqrt() * WANDER * noise.gauss(),
                        );
                        let (east, north) = (
                            wander.0 + JITTER * noise.gauss(),
                            wander.1 + JITTER * noise.gauss(),
                        );
                        let (lat, lng) = shift(line.at(s).0, east, north);
                        NavLocation {
                            lat,
                            lng,
                            horizontal_accuracy: 5.0,
                            course: None,
                            course_accuracy: None,
                            speed: Some(0.0),
                            speed_accuracy: None,
                            fix_id: None,
                            timestamp_ms,
                        }
                    } else {
                        if s >= line.len() - 0.05 {
                            break;
                        }
                        let (east, north) = (3.0 * noise.next(), 3.0 * noise.next());
                        let (lat, lng) = shift(line.left_of(s, 3.0), east, north);
                        NavLocation {
                            lat,
                            lng,
                            horizontal_accuracy: 5.0,
                            course: Some(line.at(s).1),
                            course_accuracy: None,
                            speed: Some(v),
                            speed_accuracy: None,
                            fix_id: None,
                            timestamp_ms,
                        }
                    };
                    drive.fixes.push(fix);
                    drive.stopped.push(standing.is_some());
                    for _ in 0..20 {
                        if let Some(left) = standing.as_mut() {
                            *left -= DT;
                            if *left <= 1e-9 {
                                standing = None;
                                since_last = Some(0.0);
                                v = 0.0;
                            }
                            continue;
                        }
                        let mut allowed = speed;
                        if let Some(&(at, _)) = stops.get(next_stop) {
                            let to_go = at - s;
                            if to_go < 0.05 {
                                s = at;
                                standing = Some(stops[next_stop].1);
                                next_stop += 1;
                                // The error wanders from its long-run spread at once.
                                wander = (WANDER * noise.gauss(), WANDER * noise.gauss());
                                continue;
                            }
                            allowed = allowed.min((2.0 * BRAKING * to_go).sqrt());
                        }
                        v = (v + BRAKING * DT).min(allowed);
                        s = (s + v * DT).min(line.len());
                        if let Some(t) = since_last.as_mut() {
                            *t += DT;
                        }
                    }
                }
                drive
            }

            /// Where each fix of `fixes` starts its window of `seconds` and at most `most`
            /// fixes, as the app's `MatchWindow` keeps it: the fixes within `seconds` of it,
            /// at most `most`, starting over after a gap of over 10 s.
            fn window_starts(fixes: &[NavLocation], seconds: i64, most: usize) -> Vec<usize> {
                let mut after_gap = 0;
                (0..fixes.len())
                    .map(|k| {
                        if k > 0 && fixes[k].timestamp_ms - fixes[k - 1].timestamp_ms > 10_000 {
                            after_gap = k;
                        }
                        let mut j = after_gap.max((k + 1).saturating_sub(most));
                        while fixes[k].timestamp_ms - fixes[j].timestamp_ms > seconds * 1000 {
                            j += 1;
                        }
                        j
                    })
                    .collect()
            }

            /// One fix's match, as the app makes it.
            struct Replayed {
                matched: Option<MatchedPosition>,
                /// How long [`OfflineRouter::match_position`] took, in milliseconds.
                ms: f64,
                /// The first fix of its window.
                start: usize,
            }

            /// Matches each fix of `which` as the app does with a window of `seconds` and at
            /// most `most` fixes ([`window_starts`]), with [`OfflineRouter::match_position`].
            fn replay(
                router: &OfflineRouter,
                fixes: &[NavLocation],
                (seconds, most): (i64, usize),
                which: Range<usize>,
            ) -> Vec<Replayed> {
                let starts = window_starts(fixes, seconds, most);
                which
                    .map(|k| {
                        let window = fixes[starts[k]..=k].to_vec();
                        let started = Instant::now();
                        let matched = router.match_position(NavigationMode::Driving, false, window);
                        Replayed {
                            matched,
                            ms: started.elapsed().as_secs_f64() * 1000.0,
                            start: starts[k],
                        }
                    })
                    .collect()
            }

            /// The use and road class of the edge the last of `window` matched on.
            fn matched_edge(router: &OfflineRouter, window: &[NavLocation]) -> String {
                let mut body: Value =
                    serde_json::from_slice(&match_body(NavigationMode::Driving, false, window))
                        .unwrap();
                body["filters"]["attributes"]
                    .as_array_mut()
                    .unwrap()
                    .extend(["edge.use".into(), "edge.road_class".into()]);
                let response = router.trace_attributes(serde_json::to_vec(&body).unwrap());
                let Some(answer) = parse_answer(response.status, &response.body) else {
                    return "error".into();
                };
                let last = answer["matched_points"].as_array().unwrap().last().unwrap();
                let Some(i) = last["edge_index"].as_u64() else {
                    return "?".into();
                };
                let edge = &answer["edges"][i as usize];
                format!(
                    "{}/{}",
                    edge["use"].as_str().unwrap_or("?"),
                    edge["road_class"].as_str().unwrap_or("?")
                )
            }

            fn quantile(sorted: &[f64], q: f64) -> f64 {
                if sorted.is_empty() {
                    return f64::NAN;
                }
                sorted[((sorted.len() - 1) as f64 * q).round() as usize]
            }

            /// p50, p95 and max of `times`.
            fn summary(mut times: Vec<f64>) -> String {
                times.sort_by(f64::total_cmp);
                format!(
                    "{:.1} | {:.1} | {:.1}",
                    quantile(&times, 0.5),
                    quantile(&times, 0.95),
                    times.last().copied().unwrap_or(f64::NAN)
                )
            }

            /// The longest run of trues.
            fn longest_run(flags: impl IntoIterator<Item = bool>) -> usize {
                let (mut run, mut best) = (0, 0);
                for f in flags {
                    run = if f { run + 1 } else { 0 };
                    best = best.max(run);
                }
                best
            }

            /// City streets with many turns: Space Needle, Pike Place, Westlake, Cal
            /// Anderson Park, UW, Fremont, and back to the Space Needle, one route after
            /// another.
            fn city_line(router: &OfflineRouter) -> Line {
                let stops = [
                    "Space Needle",
                    "Pike Place",
                    "Westlake",
                    "Cal Anderson",
                    "UW",
                    "Fremont",
                    "Space Needle",
                ];
                Line::new(stops.windows(2).flat_map(|w| {
                    route_line(router, landmark(w[0]), landmark(w[1]))
                        .unwrap()
                        .points
                }))
            }

            /// The three traces timed: 900 fixes each.
            fn cost_traces(router: &OfflineRouter) -> Vec<(&'static str, Drive)> {
                let highway =
                    route_line(router, landmark("Northgate"), landmark("Sea-Tac")).unwrap();
                let city = city_line(router);
                // A 90 s stop after each 60 s of driving: 600 m at 10 m/s, braking and
                // pulling away included.
                let stops: Vec<(f64, f64)> = (1..20).map(|k| (600.0 * k as f64, 90.0)).collect();
                vec![
                    (
                        "highway 28 m/s",
                        drive(&highway, 0.0, 28.0, &[], 900, None, 1),
                    ),
                    ("city 10 m/s", drive(&city, 0.0, 10.0, &[], 900, None, 2)),
                    (
                        "city, 90 s stops",
                        drive(&city, 0.0, 10.0, &stops, 900, None, 3),
                    ),
                ]
            }

            /// M1: how long one match takes with each window, on three traces of 900 fixes.
            #[test]
            #[ignore = "needs CARDINAL_SEATTLE_TILES; a benchmark"]
            fn window_cost() {
                let router = router();
                let traces = cost_traces(&router);
                println!(
                    "| trace | fixes | window | full: calls | full: p50 ms | p95 ms | max ms \
                     | all: p50 ms | p95 ms | max ms | unmatched |"
                );
                println!("|---|---|---|---|---|---|---|---|---|---|---|");
                for (name, drive) in &traces {
                    let n = drive.fixes.len();
                    for window in WINDOWS {
                        // Warm the candidate grids along the way first, as a trip does as
                        // it goes.
                        replay(&router, &drive.fixes, window, 0..n.min(5));
                        let replayed = replay(&router, &drive.fixes, window, 0..n);
                        let full: Vec<f64> = replayed
                            .iter()
                            .enumerate()
                            .filter(|(k, r)| k + 1 - r.start == window.1)
                            .map(|(_, r)| r.ms)
                            .collect();
                        let unmatched = replayed.iter().filter(|r| r.matched.is_none()).count();
                        println!(
                            "| {name} | {n} | {} s/{} | {} | {} | {} | {unmatched} |",
                            window.0,
                            window.1,
                            full.len(),
                            summary(full),
                            summary(replayed.iter().map(|r| r.ms).collect()),
                        );
                    }
                }
            }

            /// M1: the first match after the router opens (its tiles cold, though the
            /// operating system has the file cached), with the 600 fix window, on each trace.
            /// Run on its own, as the first test in its process.
            #[test]
            #[ignore = "needs CARDINAL_SEATTLE_TILES; a benchmark"]
            fn window_cost_cold() {
                let traces = cost_traces(&router());
                for (name, drive) in &traces {
                    let fresh = router();
                    let window = drive.fixes[..600.min(drive.fixes.len())].to_vec();
                    let started = Instant::now();
                    let matched = fresh.match_position(NavigationMode::Driving, false, window);
                    let cold = started.elapsed().as_secs_f64() * 1000.0;
                    let window = drive.fixes[..600.min(drive.fixes.len())].to_vec();
                    let started = Instant::now();
                    fresh.match_position(NavigationMode::Driving, false, window);
                    let warm = started.elapsed().as_secs_f64() * 1000.0;
                    println!(
                        "{name}: first 600-fix match on a fresh router {cold:.1} ms (matched: \
                         {}); the same again {warm:.1} ms",
                        matched.is_some()
                    );
                }
            }

            /// An intersection where a car would stop on a route.
            struct Crossing {
                route: String,
                line: Line,
                /// Meters along the line to the intersection's node.
                node: f64,
                /// The turn channels and ramps near the stop, or empty for an ordinary
                /// intersection with a side street.
                slips: Vec<String>,
            }

            /// The intersections along each route between the landmarks where a car going
            /// through would stop beside a turn channel or ramp (one leaving or joining a
            /// node within 30 m of the stop, 8 m before the intersection's node), found in
            /// the tiles: `trace_attributes` with `edge_walk` over the route's own line, at
            /// most `per_route` on each route; and the ordinary intersections with a side
            /// street, for when there aren't enough.
            fn crossings(
                router: &OfflineRouter,
                per_route: usize,
            ) -> (Vec<Crossing>, Vec<Crossing>) {
                let (mut slipped, mut plain): (Vec<Crossing>, Vec<Crossing>) = (vec![], vec![]);
                let near = |chosen: &[Crossing], p: (f64, f64)| {
                    chosen.iter().any(|c| meters(c.line.at(c.node).0, p) < 80.0)
                };
                for (from_name, from) in landmarks() {
                    for (to_name, to) in landmarks() {
                        if from_name == to_name {
                            continue;
                        }
                        let Some(route) = route_line(router, from, to) else {
                            continue;
                        };
                        let shape: Vec<Value> = route
                            .points
                            .iter()
                            .map(|p| json!({"lat": p.0, "lon": p.1}))
                            .collect();
                        let body = json!({
                            "costing": "auto",
                            "shape_match": "edge_walk",
                            "shape": shape,
                            "filters": {"action": "include", "attributes": [
                                "shape", "edge.id", "edge.begin_shape_index",
                                "edge.end_shape_index", "edge.use", "edge.road_class",
                                "node.intersecting_edge.begin_heading",
                                "node.intersecting_edge.use",
                                "node.intersecting_edge.road_class",
                                "node.intersecting_edge.driveability",
                            ]},
                        });
                        let response = router.trace_attributes(serde_json::to_vec(&body).unwrap());
                        let Some(answer) = parse_answer(response.status, &response.body) else {
                            println!("{from_name} to {to_name}: edge_walk failed");
                            continue;
                        };
                        let line = Line::new(decode(answer["shape"].as_str().unwrap()));
                        let edges = answer["edges"].as_array().unwrap();
                        let node_at = |e: &Value| {
                            let i = e["end_shape_index"].as_u64().unwrap() as usize;
                            line.along[i.min(line.along.len() - 1)]
                        };
                        let drivable = |x: &Value| x["driveability"].is_string();
                        let slip = |x: &Value| {
                            drivable(x)
                                && matches!(x["use"].as_str(), Some("turn_channel" | "ramp"))
                        };
                        let name = format!("{from_name} to {to_name}");
                        let (mut found_slipped, mut found_plain) = (0, 0);
                        for (i, pair) in edges.windows(2).enumerate() {
                            let (into, out) = (&pair[0], &pair[1]);
                            let ordinary =
                                |e: &Value| e["use"] == "road" && e["road_class"] != "motorway";
                            let crossing = into["end_node"]["intersecting_edges"]
                                .as_array()
                                .is_some_and(|xs| {
                                    xs.iter().any(|x| drivable(x) && x["use"] == "road")
                                });
                            if !ordinary(into) || !ordinary(out) || !crossing {
                                continue;
                            }
                            let node = node_at(into);
                            let stop = node - 8.0;
                            if stop < 300.0 || line.len() - node < 150.0 {
                                continue;
                            }
                            let mut slips = Vec::new();
                            for e in &edges[..edges.len() - 1] {
                                let at = node_at(e);
                                if (at - stop).abs() > 30.0 {
                                    continue;
                                }
                                for x in e["end_node"]["intersecting_edges"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter(|x| slip(x))
                                {
                                    slips.push(format!(
                                        "{} ({}, {}) {:+.0} m",
                                        x["use"].as_str().unwrap(),
                                        x["road_class"].as_str().unwrap_or("?"),
                                        x["driveability"].as_str().unwrap(),
                                        at - stop
                                    ));
                                }
                            }
                            let p = line.at(node).0;
                            let c = Crossing {
                                route: format!("{name} ({}/{})", i, edges.len()),
                                line: Line::new(line.points.iter().copied()),
                                node,
                                slips,
                            };
                            if !c.slips.is_empty() {
                                if found_slipped < per_route && !near(&slipped, p) {
                                    found_slipped += 1;
                                    slipped.push(c);
                                }
                            } else if found_plain < 1 && !near(&plain, p) && !near(&slipped, p) {
                                found_plain += 1;
                                plain.push(c);
                            }
                        }
                    }
                }
                (slipped, plain)
            }

            /// What a red light does to the match, with one window: a car stopped 8 m before
            /// `crossing`'s node for 120 s, then on for 30 s.
            struct Stopped {
                /// Stationary fixes matched more than [`OFF`] from the route.
                off: usize,
                /// The longest run of them.
                run: usize,
                /// Matches more than 30 m from their fix (navigation would use the fix).
                implausible: usize,
                unmatched: usize,
                /// Fixes after pulling away matched more than [`OFF`] from the route, and
                /// the longest run.
                off_after: usize,
                run_after: usize,
                /// Where the stationary fixes off the route matched.
                edges: Vec<String>,
                /// How many seconds into the stop the first run of [`REROUTE_RUN`] fixes off
                /// the route began.
                first_run: Option<usize>,
            }

            fn red_light(
                router: &OfflineRouter,
                crossing: &Crossing,
                window: (i64, usize),
                stop_seconds: f64,
                seed: u64,
                describe: bool,
            ) -> Stopped {
                let stop = crossing.node - 8.0;
                // From far enough back that the longest window reaches the approach.
                let from = (stop - 4_900.0).max(0.0);
                let drive = drive(
                    &crossing.line,
                    from,
                    10.0,
                    &[(stop, stop_seconds)],
                    2_000,
                    Some(30.0),
                    seed,
                );
                let first = drive.stopped.iter().position(|&s| s).unwrap();
                let starts = window_starts(&drive.fixes, window.0, window.1);
                let replayed = replay(router, &drive.fixes, window, first..drive.fixes.len());
                let mut result = Stopped {
                    off: 0,
                    run: 0,
                    implausible: 0,
                    unmatched: 0,
                    off_after: 0,
                    run_after: 0,
                    edges: Vec::new(),
                    first_run: None,
                };
                let mut off_flags = Vec::new();
                let mut after_flags = Vec::new();
                for (k, r) in (first..).zip(&replayed) {
                    let fix = &drive.fixes[k];
                    let off = r
                        .matched
                        .is_some_and(|m| crossing.line.distance((m.lat, m.lng)) > OFF);
                    if let Some(m) = r.matched
                        && meters_between(fix.lat, fix.lng, m.lat, m.lng) > 30.0
                    {
                        result.implausible += 1;
                    }
                    if drive.stopped[k] {
                        result.unmatched += usize::from(r.matched.is_none());
                        result.off += usize::from(off);
                        off_flags.push(off);
                        if off && describe {
                            result
                                .edges
                                .push(matched_edge(router, &drive.fixes[starts[k]..=k]));
                        }
                    } else {
                        result.off_after += usize::from(off);
                        after_flags.push(off);
                    }
                }
                result.first_run = off_flags
                    .windows(REROUTE_RUN)
                    .position(|w| w.iter().all(|&off| off));
                result.run = longest_run(off_flags);
                result.run_after = longest_run(after_flags);
                result
            }

            /// M2: a car stopped at a red light for 120 s beside a turn channel or ramp.
            #[test]
            #[ignore = "needs CARDINAL_SEATTLE_TILES; a measurement"]
            fn window_red_light() {
                let router = router();
                let (slipped, plain) = crossings(&router, 2);
                println!(
                    "{} intersections beside a turn channel or ramp, {} ordinary",
                    slipped.len(),
                    plain.len()
                );
                let mut chosen: Vec<&Crossing> = slipped.iter().take(12).collect();
                if chosen.len() < 8 {
                    chosen.extend(plain.iter().take(12 - chosen.len()));
                }
                for (i, c) in chosen.iter().enumerate() {
                    let p = c.line.at(c.node).0;
                    println!(
                        "#{i}: {}, {:.0} m along, node at {:.5},{:.5}: {}",
                        c.route,
                        c.node,
                        p.0,
                        p.1,
                        if c.slips.is_empty() {
                            "ordinary".to_owned()
                        } else {
                            c.slips.join("; ")
                        }
                    );
                }
                const SEEDS: [u64; 3] = [11, 12, 13];
                println!(
                    "| window | intersection | seed | stationary off | longest run | reroute \
                     | >30 m from fix | unmatched | after: off | after: run | matched to |"
                );
                println!("|---|---|---|---|---|---|---|---|---|---|---|");
                let mut totals = Vec::new();
                for window in WINDOWS {
                    let (mut off, mut runs, mut bad) = (0, 0, std::collections::BTreeSet::new());
                    for (i, c) in chosen.iter().enumerate() {
                        for seed in SEEDS {
                            let r = red_light(&router, c, window, 120.0, seed, true);
                            let mut edges = r.edges.clone();
                            edges.sort();
                            edges.dedup();
                            println!(
                                "| {} s | #{i} | {seed} | {} | {} | {} | {} | {} | {} | {} | {} |",
                                window.0,
                                r.off,
                                r.run,
                                if r.run >= REROUTE_RUN { "yes" } else { "" },
                                r.implausible,
                                r.unmatched,
                                r.off_after,
                                r.run_after,
                                edges.join(", ")
                            );
                            off += r.off;
                            if r.run >= REROUTE_RUN {
                                runs += 1;
                                bad.insert(i);
                            }
                        }
                    }
                    totals.push((window, off, runs, bad));
                }
                println!(
                    "| window | stationary off fixes | runs ≥ 3 s (of {}) | intersections with one |",
                    chosen.len() * SEEDS.len()
                );
                println!("|---|---|---|---|");
                for (window, off, runs, bad) in totals {
                    println!(
                        "| {} s | {off} | {runs} | {} {:?} |",
                        window.0,
                        bad.len(),
                        bad
                    );
                }
            }

            /// M2b: the same stops for `STOP_SECONDS` (120 if unset), over a finer set of
            /// windows: how many stops would reroute, and how far into the stop the
            /// earliest did.
            #[test]
            #[ignore = "needs CARDINAL_SEATTLE_TILES; a measurement"]
            fn window_stop_grid() {
                const GRID: [i64; 11] = [30, 60, 90, 120, 150, 180, 240, 300, 360, 480, 600];
                const SEEDS: [u64; 3] = [11, 12, 13];
                let stop_seconds: f64 = std::env::var("STOP_SECONDS")
                    .ok()
                    .map_or(120.0, |s| s.parse().unwrap());
                let router = router();
                let (slipped, plain) = crossings(&router, 2);
                let mut chosen: Vec<&Crossing> = slipped.iter().take(12).collect();
                if chosen.len() < 8 {
                    chosen.extend(plain.iter().take(12 - chosen.len()));
                }
                println!(
                    "| stop | window | stationary off fixes | reroutes (of {}) | intersections \
                     | earliest reroute run, s into the stop |",
                    chosen.len() * SEEDS.len()
                );
                println!("|---|---|---|---|---|---|");
                for seconds in GRID {
                    let window = (seconds, seconds as usize);
                    let (mut off, mut runs) = (0, 0);
                    let mut bad = std::collections::BTreeSet::new();
                    let mut earliest: Option<usize> = None;
                    for (i, c) in chosen.iter().enumerate() {
                        for seed in SEEDS {
                            let r = red_light(&router, c, window, stop_seconds, seed, false);
                            off += r.off;
                            if let Some(at) = r.first_run {
                                runs += 1;
                                bad.insert(i);
                                earliest = Some(earliest.map_or(at, |e| e.min(at)));
                            }
                        }
                    }
                    println!(
                        "| {stop_seconds:.0} s | {seconds} s | {off} | {runs} | {:?} | {} |",
                        bad,
                        earliest.map_or(String::new(), |e| e.to_string()),
                    );
                }
            }

            /// M3: navigating one route while driving another from the same origin, from
            /// where they part.
            #[test]
            #[ignore = "needs CARDINAL_SEATTLE_TILES; a measurement"]
            fn window_leaving() {
                const SPEED: f64 = 15.0;
                let router = router();
                let names: Vec<&str> = landmarks().iter().map(|(n, _)| *n).collect();
                let mut lines = std::collections::HashMap::new();
                for &a in &names {
                    for &b in &names {
                        if a != b
                            && let Some(line) = route_line(&router, landmark(a), landmark(b))
                        {
                            lines.insert((a, b), line);
                        }
                    }
                }
                // (origin, A, B, where B parts from A, meters along B)
                let mut pairs: Vec<(&str, &str, &str, f64)> = Vec::new();
                let mut partings: Vec<((f64, f64), (f64, f64))> = Vec::new();
                for &o in &names {
                    for &a in &names {
                        for &b in &names {
                            if o == a || o == b || a == b {
                                continue;
                            }
                            let (Some(la), Some(lb)) = (lines.get(&(o, a)), lines.get(&(o, b)))
                            else {
                                continue;
                            };
                            // The shared start is the same vertices; part from the last.
                            let same = la
                                .points
                                .iter()
                                .zip(&lb.points)
                                .take_while(|(p, q)| meters(**p, **q) < 0.5)
                                .count();
                            if same < 2 {
                                continue;
                            }
                            let mut s = lb.along[same - 1];
                            let window = same.saturating_sub(2)..la.points.len();
                            while s < lb.len() && la.distance_in(lb.at(s).0, window.clone()) <= 2.0
                            {
                                s += 0.5;
                            }
                            if s < 300.0 || lb.len() - s < 1_000.0 {
                                continue;
                            }
                            let key = (lb.at(s).0, lb.at(s + 50.0).0);
                            if partings
                                .iter()
                                .any(|(p, q)| meters(*p, key.0) < 30.0 && meters(*q, key.1) < 20.0)
                            {
                                continue;
                            }
                            partings.push(key);
                            pairs.push((o, a, b, s));
                        }
                    }
                }
                println!("{} pairs part 300 m or more from their start", pairs.len());
                let pairs: Vec<_> = pairs.into_iter().take(12).collect();
                print!("| pair | parts at (m) |");
                for w in WINDOWS {
                    print!(" {} s |", w.0);
                }
                println!();
                println!("|---|---|{}", "---|".repeat(WINDOWS.len()));
                let mut per_window: Vec<Vec<f64>> = vec![Vec::new(); WINDOWS.len()];
                for (o, a, b, s_part) in &pairs {
                    let la = &lines[&(*o, *a)];
                    let lb = &lines[&(*o, *b)];
                    let t_part = s_part / SPEED;
                    let seconds = (t_part + 70.0) as usize;
                    let drive = drive(lb, 0.0, SPEED, &[], seconds, None, 21);
                    let from = (t_part as usize).saturating_sub(5);
                    let to = drive.fixes.len().min(from + 70);
                    print!("| from {o}: navigating to {a}, driving to {b} | {s_part:.0} |");
                    for (w, window) in WINDOWS.iter().enumerate() {
                        let replayed = replay(&router, &drive.fixes, *window, from..to);
                        let off: Vec<bool> = replayed
                            .iter()
                            .map(|r| r.matched.is_some_and(|m| la.distance((m.lat, m.lng)) > OFF))
                            .collect();
                        let first = off.windows(REROUTE_RUN).position(|w| w.iter().all(|&f| f));
                        let unmatched = replayed.iter().filter(|r| r.matched.is_none()).count();
                        match first {
                            Some(i) => {
                                let t = (from + i) as f64 + REROUTE_RUN as f64 - t_part;
                                per_window[w].push(t);
                                print!(" {t:.1}");
                            }
                            None => {
                                per_window[w].push(f64::INFINITY);
                                print!(" none");
                            }
                        }
                        if unmatched > 0 {
                            print!(" ({unmatched} unmatched)");
                        }
                        print!(" |");
                    }
                    println!();
                }
                print!("| median | |");
                for mut times in per_window {
                    times.sort_by(f64::total_cmp);
                    print!(" {:.1} |", quantile(&times, 0.5));
                }
                println!();
            }

            /// M4: Northgate to Sea-Tac on the route itself.
            #[test]
            #[ignore = "needs CARDINAL_SEATTLE_TILES; a measurement"]
            fn window_staying() {
                let router = router();
                let line = route_line(&router, landmark("Northgate"), landmark("Sea-Tac")).unwrap();
                let drive = drive(&line, 0.0, 15.0, &[], 10_000, None, 31);
                let n = drive.fixes.len();
                println!("{n} fixes, {:.0} m", line.len());
                println!(
                    "| window | off route | longest run | unmatched | p50 ms | p95 ms | max ms |"
                );
                println!("|---|---|---|---|---|---|---|");
                for window in WINDOWS {
                    let replayed = replay(&router, &drive.fixes, window, 1..n);
                    let off: Vec<bool> = replayed
                        .iter()
                        .map(|r| {
                            r.matched
                                .is_some_and(|m| line.distance((m.lat, m.lng)) > OFF)
                        })
                        .collect();
                    println!(
                        "| {} s | {} | {} | {} | {} |",
                        window.0,
                        off.iter().filter(|&&f| f).count(),
                        longest_run(off.iter().copied()),
                        replayed.iter().filter(|r| r.matched.is_none()).count(),
                        summary(replayed.iter().map(|r| r.ms).collect()),
                    );
                }
            }
        }
    }
}
