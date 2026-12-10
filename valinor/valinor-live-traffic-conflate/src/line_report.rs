//! Reports on carriageway lines ([`crate::carriageway`]), for checking them by hand:
//! a text summary per road and direction, and `GeoJSON` of the lines.

use core::fmt::Write as _;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use valhalla_graphtile::midgard::PointLL;
use valinor_live_traffic::Direction;

use crate::carriageway::{CarriagewayLine, ExtensionStop, LineGraph, LinePiece, signed_for};
use crate::chain::direction_name;
use crate::graph::{GraphError, route_number_matches};
use crate::line_placement::{Disagreement, FeedPlacement};

/// Meters as kilometers, to two places.
fn km(meters: f64) -> String {
    format!("{:.2} km", meters / 1000.0)
}

/// The text summary of a feed's lines.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
#[expect(clippy::too_many_lines, reason = "one report, section by section")]
pub fn lines_report<G: LineGraph>(
    graph: &mut G,
    lines: &[CarriagewayLine],
    milepost_unit_m: f64,
) -> Result<String, GraphError> {
    let mut out = String::new();
    let built = lines.iter().filter(|line| !line.pieces.is_empty()).count();
    let multi = lines.iter().filter(|line| line.pieces.len() > 1).count();
    let bridged: f64 = lines
        .iter()
        .flat_map(|line| &line.pieces)
        .map(LinePiece::bridged_m)
        .sum();
    let total: f64 = lines
        .iter()
        .flat_map(|line| &line.pieces)
        .map(LinePiece::length_m)
        .sum();
    let _ = writeln!(out, "# Carriageway lines");
    let _ = writeln!(
        out,
        "{} roads and directions: {built} with a line ({multi} in more than one piece), {} \
         without; {} of line, {} of it bridged",
        lines.len(),
        lines.len() - built,
        km(total),
        km(bridged)
    );
    for line in lines {
        let chain = &line.chain;
        let stations = &chain.stations;
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "## {} ({}): {} stations, mileposts {:.2} to {:.2}",
            line.label(),
            chain.spec.route_numbers.join(" / "),
            stations.len(),
            stations.first().map_or(f64::NAN, |s| s.milepost),
            stations.last().map_or(f64::NAN, |s| s.milepost),
        );
        if let Some(failure) = line.failure() {
            let _ = writeln!(out, "NO LINE: {failure}");
        }
        for (k, piece) in line.pieces.iter().enumerate() {
            let [first, last] = piece.joined;
            let covered = piece.stations.clone();
            let covered_count = covered.clone().count();
            let id = |i: usize| stations.get(i).map_or("?", |s| s.id.as_str());
            let mp = |i: usize| stations.get(i).map_or(f64::NAN, |s| s.milepost);
            let joined_m = last.along_m - first.along_m;
            let milepost_m = (mp(last.station) - mp(first.station)).abs() * milepost_unit_m;
            let _ = writeln!(
                out,
                "piece {}: {}, {} edges; joins {} (mp {:.2}) to {} (mp {:.2}): {} along the \
                 line, {} by milepost ({:+.1} %)",
                k + 1,
                km(piece.length_m()),
                piece.edges.len(),
                id(first.station),
                mp(first.station),
                id(last.station),
                mp(last.station),
                km(joined_m),
                km(milepost_m),
                if milepost_m > 0.0 {
                    (joined_m / milepost_m - 1.0) * 100.0
                } else {
                    f64::NAN
                },
            );
            for (end, name) in piece.ends.iter().zip(["before", "after"]) {
                let short = if end.stop == ExtensionStop::Reached {
                    String::new()
                } else {
                    format!(" ({} short)", km((end.wanted_m - end.reached_m).max(0.0)))
                };
                let _ = writeln!(
                    out,
                    "  {name} its joined stations: reaches {} of {} wanted, {}{short}",
                    km(end.reached_m),
                    km(end.wanted_m),
                    end.stop.describe(),
                );
            }
            // Stations within reach of the line, in order of travel, should lie along it
            // in order too.
            let out_of_order = piece
                .on_line
                .windows(2)
                .filter(|pair| pair[1].along_m < pair[0].along_m)
                .count();
            let mut offsets: Vec<f64> = piece.on_line.iter().map(|s| s.offset_m).collect();
            offsets.sort_by(f64::total_cmp);
            let _ = writeln!(
                out,
                "  covers stations {}..{} ({covered_count}): {} within reach of the line \
                 (offset p50 {:.0} m, max {:.0} m), {} out of order along it",
                id(*covered.start()),
                id(*covered.end()),
                piece.on_line.len(),
                offsets.get(offsets.len() / 2).copied().unwrap_or(f64::NAN),
                offsets.last().copied().unwrap_or(f64::NAN),
                out_of_order,
            );
            let far: Vec<String> = covered
                .clone()
                .filter(|i| !piece.on_line.iter().any(|s| s.station == *i))
                .map(|i| format!("{} (mp {:.2})", id(i), mp(i)))
                .collect();
            if !far.is_empty() {
                let _ = writeln!(out, "  not within reach: {}", far.join(", "));
            }
            // Signing and other route numbers along the line.
            let mut signed_m = 0.0;
            let mut others: BTreeMap<String, f64> = BTreeMap::new();
            let mut classes: BTreeMap<String, f64> = BTreeMap::new();
            for edge in &piece.edges {
                let facts = graph.facts(edge.edge)?;
                if edge.bridge.is_none() {
                    if signed_for(&facts, &chain.spec.route_numbers, chain.direction) {
                        signed_m += edge.length_m;
                    }
                    *classes.entry(format!("{:?}", facts.class)).or_default() += edge.length_m;
                    for number in &facts.route_numbers {
                        let ours = chain
                            .spec
                            .route_numbers
                            .iter()
                            .any(|wanted| route_number_matches(number, wanted, None));
                        if !ours {
                            *others.entry(number.clone()).or_default() += edge.length_m;
                        }
                    }
                }
            }
            let _ = writeln!(
                out,
                "  signed for this direction: {}; classes: {}",
                km(signed_m),
                classes
                    .iter()
                    .map(|(class, m)| format!("{class} {}", km(*m)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if !others.is_empty() {
                let _ = writeln!(
                    out,
                    "  also signed: {}",
                    others
                        .iter()
                        .map(|(number, m)| format!("{number} {}", km(*m)))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            for bridge in &piece.bridges {
                let _ = writeln!(
                    out,
                    "  bridge at {}: {:.0} m over {} edges: {}",
                    km(bridge.start_m),
                    bridge.length_m,
                    bridge.edges.len(),
                    bridge.names.join(" > ")
                );
            }
            for [a, b] in &piece.seams {
                let along_m = b.along_m - a.along_m;
                let milepost_m = (mp(b.station) - mp(a.station)).abs() * milepost_unit_m;
                let _ = writeln!(
                    out,
                    "  stitched between {} and {}: {} along the line, {} by milepost \
                     ({:+.0} m)",
                    id(a.station),
                    id(b.station),
                    km(along_m),
                    km(milepost_m),
                    along_m - milepost_m
                );
            }
            for parallel in &piece.parallels {
                let _ = writeln!(
                    out,
                    "  parallel roadway at {}: the line's {:.0} m, beside another of {:.0} m \
                     that also carries the road's number",
                    km(parallel.start_m),
                    parallel.length_m,
                    parallel.other_length_m,
                );
            }
            // Each station within reach: how far along the line it lies, against how far its
            // milepost says from the first joined station (the residual), for checking by eye.
            let first_mp = mp(first.station);
            let rows: Vec<String> = piece
                .on_line
                .iter()
                .map(|s| {
                    let by_milepost =
                        first.along_m + (mp(s.station) - first_mp).abs() * milepost_unit_m;
                    format!(
                        "{} mp {:.2} at {:.3} km ({:+.0} m, {:.0} m off)",
                        id(s.station),
                        mp(s.station),
                        s.along_m / 1000.0,
                        s.along_m - by_milepost,
                        s.offset_m
                    )
                })
                .collect();
            let _ = writeln!(out, "  stations: {}", rows.join("; "));
        }
        for (i, failure) in &line.start_failures {
            let station = &stations[*i];
            let _ = writeln!(
                out,
                "station {} (mp {:.2}) starts no piece: {}",
                station.id,
                station.milepost,
                failure.describe()
            );
        }
        for ([i, j], failure) in &line.refused {
            let _ = writeln!(
                out,
                "path from {} to {} refused: {}",
                stations[*i].id,
                stations[*j].id,
                failure.describe()
            );
        }
        let pieces_cover: usize = line
            .pieces
            .iter()
            .map(|piece| piece.stations.clone().count())
            .sum();
        if pieces_cover < stations.len() && !line.pieces.is_empty() {
            let _ = writeln!(
                out,
                "{} stations are covered by no piece",
                stations.len() - pieces_cover
            );
        }
    }
    Ok(out)
}

fn round7(value: f64) -> f64 {
    (value * 1e7).round() / 1e7
}

fn coordinates(line: &[PointLL]) -> Value {
    Value::Array(
        line.iter()
            .map(|point| json!([round7(point.lng), round7(point.lat)]))
            .collect(),
    )
}

/// The shape of a run of a piece's edges, end to end.
fn run_shape<G: LineGraph>(
    graph: &mut G,
    piece: &LinePiece,
    range: core::ops::Range<usize>,
) -> Result<Vec<PointLL>, GraphError> {
    let mut shape: Vec<PointLL> = Vec::new();
    for edge in &piece.edges[range] {
        let facts = graph.facts(edge.edge)?;
        for &point in &facts.shape {
            if shape.last() != Some(&point) {
                shape.push(point);
            }
        }
    }
    Ok(shape)
}

/// `GeoJSON` of a feed's lines: each piece, each bridge on it, and each station,
/// with whether it lies within reach of its line.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn lines_geojson<G: LineGraph>(
    graph: &mut G,
    lines: &[CarriagewayLine],
) -> Result<Value, GraphError> {
    let mut features = Vec::new();
    for line in lines {
        let label = line.label();
        for (k, piece) in line.pieces.iter().enumerate() {
            let shape = run_shape(graph, piece, 0..piece.edges.len())?;
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": coordinates(&shape)},
                "properties": {
                    "kind": "line",
                    "line": label,
                    "piece": k + 1,
                    "length_m": piece.length_m().round(),
                    "bridged_m": piece.bridged_m().round(),
                    "stroke": if line.chain.direction == Direction::Northbound
                        || line.chain.direction == Direction::Eastbound
                    { "#1f77b4" } else { "#d62728" },
                    "stroke-width": 3,
                },
            }));
            for bridge in &piece.bridges {
                let shape = run_shape(graph, piece, bridge.edges.clone())?;
                features.push(json!({
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": coordinates(&shape)},
                    "properties": {
                        "kind": "bridge",
                        "line": label,
                        "piece": k + 1,
                        "length_m": bridge.length_m.round(),
                        "names": bridge.names.join(" > "),
                        "stroke": "#ff7f0e",
                        "stroke-width": 6,
                    },
                }));
            }
        }
        for (i, station) in line.chain.stations.iter().enumerate() {
            let on = line.pieces.iter().enumerate().find_map(|(k, piece)| {
                piece
                    .on_line
                    .iter()
                    .find(|s| s.station == i)
                    .map(|s| (k, *s))
            });
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates":
                    [round7(station.position.lng), round7(station.position.lat)]},
                "properties": {
                    "kind": "station",
                    "line": label,
                    "id": station.id,
                    "milepost": station.milepost,
                    "piece": on.map(|(k, _)| k + 1),
                    "along_m": on.map(|(_, s)| s.along_m.round()),
                    "offset_m": on.map(|(_, s)| (s.offset_m * 10.0).round() / 10.0),
                    "marker-color": if on.is_some() { "#2ca02c" } else { "#000000" },
                },
            }));
        }
    }
    Ok(json!({"type": "FeatureCollection", "features": features}))
}

/// JSON of a feed's lines and their calibration: per road and direction, each piece's edges
/// (with whether they take claims, and why not), bridges, parallel stretches, seams,
/// calibration stretches, breaks, and outliers. Stations are named by their IDs.
pub fn lines_json(lines: &[CarriagewayLine], placed: &FeedPlacement) -> Value {
    let lines: Vec<Value> = lines
        .iter()
        .zip(&placed.lines)
        .map(|(line, placement)| {
            let id = |station: usize| {
                line.chain
                    .stations
                    .get(station)
                    .map_or("?", |station| station.id.as_str())
            };
            let disagreement = |d: &Disagreement| {
                json!({
                    "from": id(d.stations[0]),
                    "to": id(d.stations[1]),
                    "line_m": d.line_m,
                    "milepost_m": d.milepost_m,
                })
            };
            let pieces: Vec<Value> = line
                .pieces
                .iter()
                .enumerate()
                .map(|(k, piece)| {
                    let calibration = placement.calibrations.get(k);
                    let candidates = placement.candidates.get(k);
                    let anchor = |i: &usize| {
                        candidates
                            .and_then(|candidates| candidates.get(*i))
                            .map_or("?", |candidate| id(candidate.station))
                    };
                    json!({
                        "length_m": piece.length_m(),
                        "edges": piece.edges.iter().enumerate().map(|(index, edge)| json!({
                            "edge": edge.edge.value(),
                            "start_m": edge.start_m,
                            "length_m": edge.length_m,
                            "bridge": edge.bridge,
                            "no_claim": placement.no_claim.get(k)
                                .and_then(|no_claim| no_claim.get(&index))
                                .map(|why| why.describe()),
                        })).collect::<Vec<_>>(),
                        "bridges": piece.bridges.iter().map(|bridge| json!({
                            "start_m": bridge.start_m,
                            "length_m": bridge.length_m,
                            "names": bridge.names,
                        })).collect::<Vec<_>>(),
                        "parallels": piece.parallels.iter().map(|stretch| json!({
                            "start_m": stretch.start_m,
                            "length_m": stretch.length_m,
                            "other_length_m": stretch.other_length_m,
                        })).collect::<Vec<_>>(),
                        "seams": piece.seams.iter()
                            .map(|[a, b]| json!([id(a.station), id(b.station)]))
                            .collect::<Vec<_>>(),
                        "stretches": calibration.map(|calibration| calibration.stretches.iter()
                            .map(|stretch| stretch.iter().map(anchor).collect::<Vec<_>>())
                            .collect::<Vec<_>>()),
                        "breaks": calibration.map(|calibration| calibration.breaks.iter()
                            .map(|step| {
                                let mut value = disagreement(&step.between);
                                value["kind"] = json!(format!("{:?}", step.kind).to_lowercase());
                                value
                            })
                            .collect::<Vec<_>>()),
                        "outliers": calibration.map(|calibration| calibration.outliers.iter()
                            .map(|(i, against)| json!({
                                "station": anchor(i),
                                "disagreements": against.iter().map(disagreement)
                                    .collect::<Vec<_>>(),
                            }))
                            .collect::<Vec<_>>()),
                    })
                })
                .collect();
            json!({
                "road": line.chain.road,
                "direction": direction_name(line.chain.direction),
                "route_numbers": line.chain.spec.route_numbers,
                "failure": line.failure(),
                "pieces": pieces,
            })
        })
        .collect();
    json!({ "lines": lines })
}
