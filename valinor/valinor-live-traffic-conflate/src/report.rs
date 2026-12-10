//! Reports for checking a match by hand: a text summary, and `GeoJSON` for a GIS.

use core::fmt::Write as _;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use valhalla_graphtile::GraphId;
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::GraphTileProvider;

use crate::chain::{DropReason, direction_name};
use crate::closure::ClosureRecord;
use crate::graph::{
    EdgeFacts, GraphError, edge_facts, opposing_edge, route_number_matches, shape_length_m,
};
use crate::static_match::{PlacedBy, StaticMatch, StationRecord, StationStatus};

/// Colors for telling neighboring stations' edges apart on a map.
const PALETTE: [&str; 10] = [
    "#1f77b4", "#ff7f0e", "#2ca02c", "#d62728", "#9467bd", "#8c564b", "#e377c2", "#7f7f7f",
    "#bcbd22", "#17becf",
];

/// A quantile of sorted values (nearest rank).
fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "an index into a slice, from a share between 0 and 1"
    )]
    let index = ((sorted.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn distribution(label: &str, mut values: Vec<f64>, unit: &str) -> String {
    values.sort_by(f64::total_cmp);
    format!(
        "{label}: n={} min={:.1} p50={:.1} p90={:.1} p95={:.1} p99={:.1} max={:.1} {unit}",
        values.len(),
        quantile(&values, 0.0),
        quantile(&values, 0.5),
        quantile(&values, 0.9),
        quantile(&values, 0.95),
        quantile(&values, 0.99),
        quantile(&values, 1.0),
    )
}

/// What the static match's own checks found, which need the graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchChecks {
    /// Governed edges whose opposing edge is governed too.
    pub edge_pairs_both_governed: usize,
    /// Of those, pairs that share a station (must be none).
    pub pairs_sharing_a_station: Vec<(u64, u64)>,
    /// Governed edges that are ramps, shortcuts, HOV-only, or not drivable (must be none).
    pub edges_not_carriageway: Vec<u64>,
    /// Governed edges that don't carry one of their chain's route numbers (must be none).
    pub edges_off_road: Vec<u64>,
}

/// Checks a static match against the graph, independently of how it was made.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn check_match<P: GraphTileProvider>(
    provider: &P,
    matched: &StaticMatch,
) -> Result<MatchChecks, GraphError> {
    let mut checks = MatchChecks::default();
    let stations_of: HashMap<u64, Vec<u32>> = matched
        .edges
        .iter()
        .map(|plan| {
            let mut stations: Vec<u32> = plan.claims.iter().map(|claim| claim.station).collect();
            stations.sort_unstable();
            stations.dedup();
            (plan.edge, stations)
        })
        .collect();
    for plan in &matched.edges {
        let Ok(id) = GraphId::try_from_id(plan.edge) else {
            continue;
        };
        let facts = edge_facts(provider, id)?;
        if !facts.drivable || facts.link || facts.shortcut || facts.hov_only {
            checks.edges_not_carriageway.push(plan.edge);
        }
        let on_road = matched
            .chains
            .get(plan.chain as usize)
            .is_some_and(|chain| {
                facts.route_numbers.iter().any(|carried| {
                    chain
                        .route_numbers
                        .iter()
                        .any(|wanted| route_number_matches(carried, wanted, Some(chain.direction)))
                })
            });
        if !on_road {
            checks.edges_off_road.push(plan.edge);
        }
        let Some(opposing) = opposing_edge(provider, id)? else {
            continue;
        };
        if let Some(theirs) = stations_of.get(&opposing.value())
            && plan.edge < opposing.value()
        {
            checks.edge_pairs_both_governed += 1;
            let ours = &stations_of[&plan.edge];
            if ours.iter().any(|station| theirs.contains(station)) {
                checks
                    .pairs_sharing_a_station
                    .push((plan.edge, opposing.value()));
            }
        }
    }
    Ok(checks)
}

/// A station in a report line (`3357 mp 23.16 (Tuk Intl Blvd-NB)`).
fn station_label_of(station: &StationRecord) -> String {
    format!(
        "{} mp {} ({})",
        station.id,
        station
            .milepost
            .map_or_else(String::new, |mp| format!("{mp:.2}")),
        station.description.as_deref().unwrap_or("")
    )
}

/// For a station placed by milepost, the anchors it was placed between,
/// and how far its coordinates are from its position, in meters.
fn placed_by_milepost(station: &StationRecord) -> Option<([u32; 2], f64)> {
    match station.status {
        StationStatus::Matched {
            offset_m,
            placed_by: PlacedBy::Milepost { between },
            ..
        } => Some((between, offset_m)),
        _ => None,
    }
}

/// A text report of a static match: per chain, the stations placed (and how) and dropped
/// (and why), and the line's length; then totals and distributions.
#[expect(clippy::too_many_lines, reason = "one report, section by section")]
pub fn match_report(matched: &StaticMatch, checks: Option<&MatchChecks>) -> String {
    let mut out = String::new();
    let station_label = |index: u32| {
        matched
            .stations
            .get(index as usize)
            .map_or_else(String::new, station_label_of)
    };
    // Governed length per chain: the length of unconditional claims, and of conditional ones.
    let mut sure_m: HashMap<u32, f64> = HashMap::new();
    let mut conditional_m: HashMap<u32, f64> = HashMap::new();
    let mut edges_of: HashMap<u32, usize> = HashMap::new();
    for plan in &matched.edges {
        *edges_of.entry(plan.chain).or_default() += 1;
        for claim in &plan.claims {
            let target = if claim.partner.is_some() {
                &mut conditional_m
            } else {
                &mut sure_m
            };
            *target.entry(plan.chain).or_default() += claim.to_m - claim.from_m;
        }
    }

    let _ = writeln!(out, "# Static match {}", matched.key);
    let _ = writeln!(out);
    let _ = writeln!(out, "## Chains");
    for (chain, index) in matched.chains.iter().zip(0u32..) {
        let stations: Vec<&StationRecord> = chain
            .stations
            .iter()
            .filter_map(|&station| matched.stations.get(station as usize))
            .collect();
        let placed = stations
            .iter()
            .filter(|station| matches!(station.status, StationStatus::Matched { .. }))
            .count();
        let by_milepost = stations
            .iter()
            .filter(|station| placed_by_milepost(station).is_some())
            .count();
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "### {} ({}): {} stations, {} placed{}, {} dropped",
            chain.label(),
            chain.route_numbers.join(" / "),
            stations.len(),
            placed,
            if by_milepost > 0 {
                format!(" ({by_milepost} by milepost)")
            } else {
                String::new()
            },
            stations.len() - placed
        );
        if let Some(failure) = &chain.failure {
            let _ = writeln!(out, "no line: {failure}");
        }
        let _ = writeln!(
            out,
            "line {:.1} km ({:.1} km may take claims), {} pieces; governs {} edges: {:.1} km \
             always, {:.1} km more when neighbors agree",
            chain.line_m / 1000.0,
            chain.line_claimable_m / 1000.0,
            chain.pieces,
            edges_of.get(&index).copied().unwrap_or(0),
            sure_m.get(&index).copied().unwrap_or(0.0) / 1000.0,
            conditional_m.get(&index).copied().unwrap_or(0.0) / 1000.0,
        );
        for station in &stations {
            if let Some(([a, b], offset_m)) = placed_by_milepost(station) {
                let id = |index: u32| {
                    matched
                        .stations
                        .get(index as usize)
                        .map_or("?", |station| station.id.as_str())
                };
                let _ = writeln!(
                    out,
                    "- by milepost {}: between anchors {} and {}; its coordinates are \
                     {offset_m:.0} m from its position",
                    station_label_of(station),
                    id(a),
                    id(b),
                );
            }
            if let StationStatus::Dropped { reason, detail } = &station.status {
                let _ = writeln!(
                    out,
                    "- dropped {}: {}",
                    station_label_of(station),
                    detail.as_deref().unwrap_or_else(|| reason.describe()),
                );
            }
        }
        for gap in matched
            .gaps
            .iter()
            .filter(|gap| gap.chain == index && !gap.joined)
        {
            let _ = writeln!(
                out,
                "- not joined: {} -> {}: line {}",
                station_label(gap.from),
                station_label(gap.to),
                gap.line_m.map_or_else(
                    || "broken (different pieces)".to_owned(),
                    |line| format!("{line:.0} m")
                ),
            );
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "## Stations outside every chain");
    for station in matched
        .stations
        .iter()
        .filter(|station| station.chain.is_none())
    {
        if let StationStatus::Dropped { reason, .. } = &station.status {
            let _ = writeln!(
                out,
                "- {} {} {} mp {} ({}): {}",
                station.id,
                station.road.as_deref().unwrap_or("?"),
                direction_name(station.direction),
                station
                    .milepost
                    .map_or_else(String::new, |mp| format!("{mp:.2}")),
                station.description.as_deref().unwrap_or(""),
                reason.describe()
            );
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "## Totals");
    let mut by_reason: BTreeMap<DropReason, usize> = BTreeMap::new();
    let mut offsets = Vec::new();
    let mut milepost_offsets = Vec::new();
    for station in &matched.stations {
        match &station.status {
            StationStatus::Matched {
                offset_m,
                placed_by: PlacedBy::Anchor,
                ..
            } => offsets.push(*offset_m),
            StationStatus::Matched {
                offset_m,
                placed_by: PlacedBy::Milepost { .. },
                ..
            } => milepost_offsets.push(*offset_m),
            StationStatus::Dropped { reason, .. } => {
                *by_reason.entry(*reason).or_default() += 1;
            }
        }
    }
    let placed = offsets.len() + milepost_offsets.len();
    let _ = writeln!(
        out,
        "stations: {} in the feed, {} placed ({} by milepost), {} dropped",
        matched.stations.len(),
        placed,
        milepost_offsets.len(),
        matched.stations.len() - placed
    );
    for (reason, count) in &by_reason {
        let _ = writeln!(out, "- dropped, {}: {count}", reason.describe());
    }
    let _ = writeln!(
        out,
        "{}",
        distribution("anchors: coordinates to the line", offsets, "m")
    );
    let _ = writeln!(
        out,
        "{}",
        distribution(
            "coordinates to the point placed by milepost",
            milepost_offsets,
            "m"
        )
    );
    let total = |lengths: &HashMap<u32, f64>| lengths.values().sum::<f64>() / 1000.0;
    let _ = writeln!(
        out,
        "governed: {} directed edges; {:.1} km always, {:.1} km more when neighbors agree \
         (edge length {:.1} km)",
        matched.edges.len(),
        total(&sure_m),
        total(&conditional_m),
        matched
            .edges
            .iter()
            .map(|plan| f64::from(plan.length_m))
            .sum::<f64>()
            / 1000.0
    );
    let joined: Vec<f64> = matched
        .gaps
        .iter()
        .filter(|gap| gap.joined)
        .filter_map(|gap| gap.line_m)
        .collect();
    let over = |limit: f64| joined.iter().filter(|&&gap| gap > limit).count();
    let _ = writeln!(
        out,
        "gaps between consecutive placed stations: {} ({} joined, {} not)",
        matched.gaps.len(),
        joined.len(),
        matched.gaps.len() - joined.len()
    );
    let _ = writeln!(
        out,
        "joined gaps over 3 km: {}; over 10 km: {}",
        over(3_000.0),
        over(10_000.0)
    );
    let _ = writeln!(out, "{}", distribution("joined gap length", joined, "m"));
    let ratios: Vec<f64> = matched
        .gaps
        .iter()
        .filter_map(|gap| Some(gap.line_m? / gap.milepost_m))
        .filter(|ratio| ratio.is_finite())
        .collect();
    let _ = writeln!(
        out,
        "{}",
        distribution("line length over milepost distance", ratios, "")
    );
    let _ = writeln!(
        out,
        "edges claimed by two chains, or twice by one (left unknown): {}",
        matched.conflicts.len()
    );
    for conflict in &matched.conflicts {
        let chains: Vec<String> = conflict
            .chains
            .iter()
            .filter_map(|&chain| matched.chains.get(chain as usize))
            .map(crate::static_match::ChainRecord::label)
            .collect();
        let _ = writeln!(out, "- edge {}: {}", conflict.edge, chains.join(", "));
    }
    if let Some(checks) = checks {
        let _ = writeln!(
            out,
            "edge pairs governed in both directions: {}; sharing a station: {}",
            checks.edge_pairs_both_governed,
            checks.pairs_sharing_a_station.len()
        );
        let _ = writeln!(
            out,
            "governed edges that are not a general carriageway: {}; off their chain's road: {}",
            checks.edges_not_carriageway.len(),
            checks.edges_off_road.len()
        );
    }
    out
}

/// The part of a polyline between two distances along it, in meters.
fn sub_line(shape: &[PointLL], from_m: f64, to_m: f64) -> Vec<PointLL> {
    let mut line = Vec::new();
    let mut along = 0.0;
    for pair in shape.windows(2) {
        let length = pair[0].distance(pair[1]);
        let (start, end) = (along, along + length);
        along = end;
        if end < from_m || start > to_m || length <= 0.0 {
            continue;
        }
        let point_at =
            |m: f64| pair[0].point_along_segment(pair[1], ((m - start) / length).clamp(0.0, 1.0));
        if line.is_empty() {
            line.push(point_at(from_m.max(start)));
        }
        line.push(point_at(to_m.min(end)));
    }
    line
}

fn coordinates(line: &[PointLL]) -> Value {
    Value::Array(
        line.iter()
            .map(|point| json!([round7(point.lng), round7(point.lat)]))
            .collect(),
    )
}

fn round7(value: f64) -> f64 {
    (value * 1e7).round() / 1e7
}

/// `GeoJSON` of a static match: each governed stretch of each edge, colored by its station;
/// each station, with what became of it; and a line from each placed station to its
/// position on its line.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
#[expect(
    clippy::too_many_lines,
    reason = "one feature collection, kind by kind"
)]
pub fn match_geojson<P: GraphTileProvider>(
    provider: &P,
    matched: &StaticMatch,
) -> Result<Value, GraphError> {
    let mut features = Vec::new();
    let color = |station: u32| PALETTE[station as usize % PALETTE.len()];
    let mut facts_cache: HashMap<u64, EdgeFacts> = HashMap::new();
    let mut facts_of = |edge: u64| -> Result<Option<EdgeFacts>, GraphError> {
        if let Some(facts) = facts_cache.get(&edge) {
            return Ok(Some(facts.clone()));
        }
        let Ok(id) = GraphId::try_from_id(edge) else {
            return Ok(None);
        };
        let facts = edge_facts(provider, id)?;
        facts_cache.insert(edge, facts.clone());
        Ok(Some(facts))
    };
    for plan in &matched.edges {
        let Some(facts) = facts_of(plan.edge)? else {
            continue;
        };
        // Claims are in meters of the edge's stated length; the shape may differ a little.
        let scale = if plan.length_m > 0 {
            shape_length_m(&facts.shape) / f64::from(plan.length_m)
        } else {
            1.0
        };
        for claim in &plan.claims {
            let line = sub_line(&facts.shape, claim.from_m * scale, claim.to_m * scale);
            if line.len() < 2 {
                continue;
            }
            let station = matched.stations.get(claim.station as usize);
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": coordinates(&line)},
                "properties": {
                    "kind": "governed",
                    "edge": plan.edge,
                    "chain": matched.chains.get(plan.chain as usize)
                        .map(crate::static_match::ChainRecord::label),
                    "station": station.map(|station| station.id.as_str()),
                    "station_placed_by_milepost": station
                        .is_some_and(|station| placed_by_milepost(station).is_some()),
                    "only_if_agrees_with": claim.partner
                        .and_then(|partner| matched.stations.get(partner as usize))
                        .map(|partner| partner.id.as_str()),
                    "route_numbers": facts.route_numbers.join(";"),
                    "stroke": color(claim.station),
                    "stroke-width": if claim.partner.is_some() { 2 } else { 4 },
                },
            }));
        }
    }
    for (station, index) in matched.stations.iter().zip(0u32..) {
        let (Some(lat), Some(lon)) = (station.lat, station.lon) else {
            continue;
        };
        let (status, reason, edge, offset_m, along) = match &station.status {
            StationStatus::Matched {
                edge,
                along_edge,
                offset_m,
                placed_by,
                ..
            } => (
                match placed_by {
                    PlacedBy::Anchor => "anchor",
                    PlacedBy::Milepost { .. } => "by_milepost",
                },
                None,
                Some(*edge),
                Some(*offset_m),
                Some(*along_edge),
            ),
            StationStatus::Dropped { reason, detail } => (
                "dropped",
                Some(
                    detail
                        .clone()
                        .unwrap_or_else(|| reason.describe().to_owned()),
                ),
                None,
                None,
                None,
            ),
        };
        features.push(json!({
            "type": "Feature",
            "geometry": {"type": "Point", "coordinates": [lon, lat]},
            "properties": {
                "kind": "station",
                "id": station.id,
                "road": station.road,
                "direction": direction_name(station.direction),
                "milepost": station.milepost,
                "description": station.description,
                "status": status,
                "reason": reason,
                "edge": edge,
                "offset_m": offset_m.map(|offset| (offset * 10.0).round() / 10.0),
                "marker-color": if status == "dropped" { "#000000" } else { color(index) },
                "marker-symbol": (status == "by_milepost").then_some("m"),
            },
        }));
        if let (Some(edge), Some(along)) = (edge, along)
            && let Some(facts) = facts_of(edge)?
            && let Some(point) = facts.point_at(along)
        {
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "LineString",
                             "coordinates": [[lon, lat], [round7(point.lng), round7(point.lat)]]},
                "properties": {"kind": "station_to_line", "id": station.id, "stroke": "#000000",
                               "stroke-width": 1},
            }));
        }
    }
    Ok(json!({"type": "FeatureCollection", "features": features}))
}

/// `GeoJSON` of closures: each closed edge, and each event's start (and end) point.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn closures_geojson<P: GraphTileProvider>(
    provider: &P,
    closures: &[ClosureRecord],
) -> Result<Value, GraphError> {
    let mut features = Vec::new();
    for closure in closures {
        let shortcuts = &closure.shortcuts;
        for edge in closure.edges() {
            let Ok(id) = GraphId::try_from_id(edge) else {
                continue;
            };
            let facts = edge_facts(provider, id)?;
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": coordinates(&facts.shape)},
                "properties": {
                    "kind": if shortcuts.contains(&edge) { "closed_shortcut" } else { "closed" },
                    "event": closure.event,
                    "edge": edge,
                    "length_m": facts.length_m,
                    "route_numbers": facts.route_numbers.join(";"),
                    "names": facts.names.join(";"),
                    "stroke": "#d62728",
                    "stroke-width": 4,
                },
            }));
        }
    }
    Ok(json!({"type": "FeatureCollection", "features": features}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_lines_are_cut_at_distances() {
        // Three points, about 111 m apart along a meridian.
        let shape = [
            PointLL::new(0.0, 0.0),
            PointLL::new(0.0, 0.001),
            PointLL::new(0.0, 0.002),
        ];
        let total = shape_length_m(&shape);
        let whole = sub_line(&shape, 0.0, total);
        assert_eq!(whole.len(), 3);
        let middle = sub_line(&shape, total * 0.25, total * 0.75);
        assert_eq!(middle.len(), 3);
        assert!((middle[0].lat - 0.0005).abs() < 1e-6);
        assert!((middle[2].lat - 0.0015).abs() < 1e-6);
        let first = sub_line(&shape, 0.0, total * 0.25);
        assert_eq!(first.len(), 2);
        assert!((first[1].lat - 0.0005).abs() < 1e-6);
    }

    #[test]
    fn quantiles_are_nearest_rank() {
        let values = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert!((quantile(&values, 0.0) - 1.0).abs() < 1e-12);
        assert!((quantile(&values, 0.5) - 3.0).abs() < 1e-12);
        assert!((quantile(&values, 1.0) - 5.0).abs() < 1e-12);
        assert!(quantile(&[], 0.5).is_nan());
    }
}
