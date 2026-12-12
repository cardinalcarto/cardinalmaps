//! `match-shapes`: matches every bus shape of a static GTFS feed (or of several versions of
//! one, under version-qualified shape IDs: see `valinor_traffic::gtfs::FeedSet`) to a routing
//! tile set, and writes:
//! - `shape_edges.csv`: each shape's matched edges in order, with path and shape distances;
//! - `shape_quality.csv`: per-shape match figures and the problems they suggest;
//! - `worst_shapes.geojson`: the shapes with problems (shape line, snapped points, and
//!   unmatched points), for eyeballing.

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Context;
use serde_json::json;
use valhalla_graphtile::tile_provider::DirectoryGraphTileProvider;
use valinor_meili::{MapMatcherFactory, Workspace};
use valinor_traffic::gtfs::{FeedSet, Shape};
use valinor_traffic::polyline::Polyline;
use valinor_traffic::shape_match::{MatchSettings, ShapeMatch, bus_matcher, match_shape};

/// A shape's outcome: its match, or why it failed.
type Outcome = Result<ShapeMatch, String>;

pub(crate) fn run(
    gtfs: &[PathBuf],
    valhalla_json: &Path,
    tiles: PathBuf,
    out: &Path,
    only: &[String],
    threads: Option<NonZeroUsize>,
    worst: usize,
) -> anyhow::Result<()> {
    let mut shapes = FeedSet::read(gtfs)
        .context("reading the GTFS feed")?
        .feed
        .shapes;
    if !only.is_empty() {
        shapes.retain(|s| only.contains(&s.shape_id));
    }
    tracing::info!("{} shapes", shapes.len());
    let settings = MatchSettings::default();
    let lines: Vec<Polyline> = shapes
        .iter()
        .map(|s| settings.polyline(&s.points))
        .collect();

    let json = std::fs::read_to_string(valhalla_json).context("reading valhalla.json")?;
    let config = *MapMatcherFactory::from_valhalla_json(&json)?.config();
    let matcher = bus_matcher(config)?;
    let cache = NonZeroUsize::new(4096).unwrap_or(NonZeroUsize::MIN);
    let provider = DirectoryGraphTileProvider::new(tiles, cache);

    let threads = threads
        .or_else(|| std::thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get);
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Outcome>>> = Mutex::new(vec![None; shapes.len()]);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut workspace = Workspace::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(line) = lines.get(i) else { break };
                    let outcome = match_shape(&matcher, &provider, &mut workspace, line, &settings)
                        .map_err(|e| e.to_string());
                    if let Ok(mut r) = results.lock() {
                        r[i] = Some(outcome);
                    }
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(200) {
                        tracing::info!("matched {n}/{}", shapes.len());
                    }
                }
            });
        }
    });
    let results = results
        .into_inner()
        .map_err(|_| anyhow::anyhow!("a worker panicked"))?;

    std::fs::create_dir_all(out)?;
    write_edges(&out.join("shape_edges.csv"), &shapes, &results)?;
    let worst_ids = write_quality(&out.join("shape_quality.csv"), &shapes, &results)?;
    write_worst(
        &out.join("worst_shapes.geojson"),
        &shapes,
        &lines,
        &results,
        &worst_ids[..worst_ids.len().min(worst)],
    )?;
    Ok(())
}

fn write_edges(path: &Path, shapes: &[Shape], results: &[Option<Outcome>]) -> anyhow::Result<()> {
    let mut w = csv::Writer::from_path(path)?;
    w.write_record([
        "shape_id",
        "seq",
        "edge_id",
        "edge_graph_id",
        "way_id",
        "way_forward",
        "road_class",
        "road_use",
        "edge_length_m",
        "source",
        "target",
        "path_start_m",
        "path_end_m",
        "shape_start_m",
        "shape_end_m",
        "discontinuity_after",
        "piece",
        "signal_at_end",
        "stop_sign_at_end",
    ])?;
    for (shape, result) in shapes.iter().zip(results) {
        let Some(Ok(m)) = result else { continue };
        for (seq, e) in m.edges.iter().enumerate() {
            w.write_record([
                shape.shape_id.clone(),
                seq.to_string(),
                e.edge_id.value().to_string(),
                e.edge_id.to_string(),
                e.way_id.to_string(),
                e.way_forward.to_string(),
                format!("{:?}", e.road_class),
                e.road_use.map_or_else(String::new, |u| format!("{u:?}")),
                format!("{:.0}", e.edge_length_m),
                format!("{:.5}", e.source),
                format!("{:.5}", e.target),
                format!("{:.1}", e.path_start_m),
                format!("{:.1}", e.path_end_m),
                format!("{:.1}", e.shape_start_m),
                format!("{:.1}", e.shape_end_m),
                e.discontinuity_after.to_string(),
                e.piece.to_string(),
                e.signal_at_end.to_string(),
                e.stop_sign_at_end.to_string(),
            ])?;
        }
    }
    w.flush()?;
    Ok(())
}

/// Writes the quality table and returns the indices of problem shapes, most-used first.
fn write_quality(
    path: &Path,
    shapes: &[Shape],
    results: &[Option<Outcome>],
) -> anyhow::Result<Vec<usize>> {
    let mut w = csv::Writer::from_path(path)?;
    w.write_record([
        "shape_id",
        "routes",
        "trips",
        "points",
        "matched",
        "interpolated",
        "unmatched",
        "discontinuities",
        "shape_length_m",
        "path_length_m",
        "length_ratio",
        "offset_p50_m",
        "offset_p95_m",
        "offset_max_m",
        "problems",
        "error",
    ])?;
    let mut problem = Vec::new();
    let (mut ok, mut flagged, mut failed) = (0usize, 0usize, 0usize);
    for (i, (shape, result)) in shapes.iter().zip(results).enumerate() {
        let routes = shape.route_ids.join(" ");
        match result {
            Some(Ok(m)) => {
                let q = &m.quality;
                let problems = q.problems();
                if problems.is_empty() {
                    ok += 1;
                } else {
                    flagged += 1;
                    problem.push(i);
                }
                w.write_record([
                    shape.shape_id.clone(),
                    routes,
                    shape.trip_count.to_string(),
                    q.points.to_string(),
                    q.matched.to_string(),
                    q.interpolated.to_string(),
                    q.unmatched.to_string(),
                    q.discontinuities.to_string(),
                    format!("{:.0}", q.shape_length_m),
                    format!("{:.0}", q.path_length_m),
                    format!("{:.4}", q.length_ratio()),
                    format!("{:.1}", q.offset_p50_m),
                    format!("{:.1}", q.offset_p95_m),
                    format!("{:.1}", q.offset_max_m),
                    problems.join(" "),
                    String::new(),
                ])?;
            }
            other => {
                failed += 1;
                problem.push(i);
                let err = match other {
                    Some(Err(e)) => e.clone(),
                    _ => "not attempted".to_owned(),
                };
                let mut row = vec![shape.shape_id.clone(), routes, shape.trip_count.to_string()];
                row.extend(std::iter::repeat_n(String::new(), 11));
                row.extend(["failed".to_owned(), err]);
                w.write_record(row)?;
            }
        }
    }
    w.flush()?;
    tracing::info!("{ok} clean, {flagged} flagged, {failed} failed");
    problem.sort_by_key(|&i| std::cmp::Reverse(shapes[i].trip_count));
    Ok(problem)
}

fn write_worst(
    path: &Path,
    shapes: &[Shape],
    lines: &[Polyline],
    results: &[Option<Outcome>],
    worst: &[usize],
) -> anyhow::Result<()> {
    let mut features = Vec::new();
    for &i in worst {
        let shape = &shapes[i];
        let id = &shape.shape_id;
        let line: Vec<[f64; 2]> = shape.points.iter().map(|p| [p.0, p.1]).collect();
        let (problems, quality) = match &results[i] {
            Some(Ok(m)) => (
                m.quality.problems().join(" "),
                json!({
                    "length_ratio": m.quality.length_ratio(),
                    "discontinuities": m.quality.discontinuities,
                    "unmatched": m.quality.unmatched,
                    "offset_p95_m": m.quality.offset_p95_m,
                }),
            ),
            Some(Err(e)) => (format!("failed: {e}"), json!({})),
            None => ("not attempted".to_owned(), json!({})),
        };
        features.push(json!({
            "type": "Feature",
            "properties": {"shape_id": id, "kind": "shape", "routes": shape.route_ids,
                           "trips": shape.trip_count, "problems": problems, "quality": quality},
            "geometry": {"type": "LineString", "coordinates": line},
        }));
        if let Some(Ok(m)) = &results[i] {
            let snapped: Vec<[f64; 2]> = m.snapped.iter().flatten().map(|p| [p.0, p.1]).collect();
            features.push(json!({
                "type": "Feature",
                "properties": {"shape_id": id, "kind": "snapped"},
                "geometry": {"type": "LineString", "coordinates": snapped},
            }));
            let unmatched: Vec<[f64; 2]> = lines[i]
                .points()
                .iter()
                .zip(&m.snapped)
                .filter(|(_, s)| s.is_none())
                .map(|(p, _)| [p.0, p.1])
                .collect();
            if !unmatched.is_empty() {
                features.push(json!({
                    "type": "Feature",
                    "properties": {"shape_id": id, "kind": "unmatched"},
                    "geometry": {"type": "MultiPoint", "coordinates": unmatched},
                }));
            }
        }
    }
    let mut f = BufWriter::new(File::create(path)?);
    serde_json::to_writer(
        &mut f,
        &json!({"type": "FeatureCollection", "features": features}),
    )?;
    f.flush()?;
    Ok(())
}
