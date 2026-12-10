//! `valinor-live-traffic-conflate`: keeps a live traffic extract up to date beside a router.
//!
//! ```text
//! valinor-live-traffic-conflate --tiles <dir or tar> \
//!     --traffic-extract <traffic.tar> --source <URL prefix or directory> \
//!     [--interval-secs 30] [--once] [--create-extract] [--cache-dir <dir>]
//! ```
//!
//! With `--match-report <dir>` it instead matches the source's documents once and writes
//! a report for checking by hand (text, JSON, and `GeoJSON` for a GIS), touching no extract.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use clap::Parser;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::{
    DirectoryGraphTileProvider, GraphTileProvider, TarballTileProvider,
};
use valinor_live_traffic::FeedKind;
use valinor_live_traffic_conflate::carriageway::TileGraph;
use valinor_live_traffic_conflate::chain::direction_name;
use valinor_live_traffic_conflate::closure::{ClosureKind, is_active_closure, match_closures};
use valinor_live_traffic_conflate::closure_lines::KnownLines;
use valinor_live_traffic_conflate::conflator::{Conflator, CycleReport, Unused};
use valinor_live_traffic_conflate::extract::{TrafficExtract, create_extract};
use valinor_live_traffic_conflate::graph::edges_near;
use valinor_live_traffic_conflate::knowledge::knowledge_for;
use valinor_live_traffic_conflate::line_report::{lines_geojson, lines_json, lines_report};
use valinor_live_traffic_conflate::placement_report::placement_report;
use valinor_live_traffic_conflate::report::{
    check_match, closures_geojson, match_geojson, match_report,
};
use valinor_live_traffic_conflate::settings::Settings;
use valinor_live_traffic_conflate::source::{Feeds, Source};
use valinor_live_traffic_conflate::static_match::{build_static_match, match_key};
use valinor_live_traffic_conflate::tiles::survey;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// The router's graph tiles: a tile directory, or a tile extract (`.tar`).
    #[arg(long)]
    tiles: PathBuf,
    /// A JSON file of conflation settings (any subset; see the `settings` module).
    #[arg(long)]
    settings: Option<PathBuf>,
    /// The live traffic extract to write.
    #[arg(long)]
    traffic_extract: Option<PathBuf>,
    /// Where the documents are published: an http(s) URL prefix, or a directory.
    #[arg(long)]
    source: Option<String>,
    /// Seconds between cycles. Documents are fetched no more often than their own interval.
    #[arg(long, default_value_t = 30)]
    interval_secs: u64,
    /// Run one cycle and exit.
    #[arg(long)]
    once: bool,
    /// Make the traffic extract (all unknown) if it doesn't exist.
    #[arg(long)]
    create_extract: bool,
    /// Where static matches are kept between runs.
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Match the documents once, write a report to this directory, and exit.
    #[arg(long)]
    match_report: Option<PathBuf>,
    /// After each cycle, read the whole extract back and compare it with what was meant.
    #[arg(long)]
    verify: bool,
    /// The time to take as now, in Unix seconds (for replaying saved documents).
    #[arg(long)]
    now: Option<i64>,
    /// Threads for building lines (default: all).
    #[arg(long)]
    threads: Option<NonZeroUsize>,
    /// The share of free-flow speed that "free flow" means (provisional default 1.0).
    #[arg(long)]
    free_flow_fraction: Option<f64>,
    /// The share of free-flow speed that "moderate" means (provisional default 0.75).
    #[arg(long)]
    moderate_fraction: Option<f64>,
    /// The share of free-flow speed that "heavy" means (provisional default 0.5).
    #[arg(long)]
    heavy_fraction: Option<f64>,
    /// The share of free-flow speed that "stop and go" means (provisional default 0.2).
    #[arg(long)]
    stop_and_go_fraction: Option<f64>,
    /// List the edges within 60 m of `lat,lon` and exit (for checking a match by hand).
    #[arg(long, value_name = "LAT,LON")]
    edges_near: Option<String>,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let settings = settings(&args)?;
    if args.tiles.is_dir() {
        let cache = NonZeroUsize::new(4096).unwrap_or(NonZeroUsize::MIN);
        let provider = DirectoryGraphTileProvider::new(args.tiles.clone(), cache);
        let ids = provider.tile_ids().context("listing the tiles")?;
        run(&args, &settings, &provider, ids)
    } else {
        let provider = TarballTileProvider::<false, false>::new_readonly(&args.tiles)
            .with_context(|| format!("opening {}", args.tiles.display()))?;
        let ids: Vec<GraphId> = provider.tile_ids().copied().collect();
        run(&args, &settings, &provider, ids)
    }
}

fn settings(args: &Args) -> anyhow::Result<Settings> {
    let mut settings = match &args.settings {
        Some(path) => {
            let bytes =
                std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?
        }
        None => Settings::default(),
    };
    for (flag, target) in [
        (args.free_flow_fraction, &mut settings.levels.free_flow),
        (args.moderate_fraction, &mut settings.levels.moderate),
        (args.heavy_fraction, &mut settings.levels.heavy),
        (args.stop_and_go_fraction, &mut settings.levels.stop_and_go),
    ] {
        if let Some(fraction) = flag {
            *target = fraction;
        }
    }
    settings.check()?;
    Ok(settings)
}

fn unix_now(args: &Args) -> i64 {
    args.now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
            .unwrap_or(0)
    })
}

fn run<P: GraphTileProvider + Sync>(
    args: &Args,
    settings: &Settings,
    provider: &P,
    ids: Vec<GraphId>,
) -> anyhow::Result<()> {
    if let Some(point) = &args.edges_near {
        return list_edges_near(provider, point);
    }
    let threads = args
        .threads
        .or_else(|| std::thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get);
    let (tiles, fingerprint) = survey(provider, ids).context("reading the tiles")?;
    tracing::info!(
        "{} road tiles, {} directed edges",
        tiles.len(),
        tiles
            .iter()
            .map(|tile| u64::from(tile.directed_edge_count))
            .sum::<u64>()
    );

    if let Some(out) = &args.match_report {
        let source = args.source.as_deref().context("--source is required")?;
        return write_match_report(args, settings, provider, &fingerprint, source, out, threads);
    }
    let Some(extract_path) = &args.traffic_extract else {
        bail!("--traffic-extract is required (or --match-report)");
    };
    if args.create_extract && !extract_path.exists() {
        create_extract(extract_path, &tiles)?;
        tracing::info!("made {}", extract_path.display());
    }
    let Some(source) = args.source.as_deref() else {
        // Only asked to make the extract.
        if args.create_extract {
            return Ok(());
        }
        bail!("--source is required");
    };
    let extract = TrafficExtract::open(extract_path, &tiles)?;
    let mut conflator = Conflator::new(
        provider,
        extract,
        fingerprint,
        *settings,
        args.cache_dir.clone(),
        threads,
    )?;
    tracing::info!("reset {} to unknown", extract_path.display());
    let mut feeds = Feeds::new(Source::new(source));
    loop {
        match feeds.poll() {
            Ok(changed) => tracing::debug!("{changed} documents changed"),
            // Without a manifest there is nothing to write: the extract stays unknown,
            // and a cycle with nothing to write stamps nothing.
            Err(error) if args.once => return Err(error).context("fetching the manifest"),
            Err(error) => tracing::warn!("no manifest yet: failed to {error}"),
        }
        let report = conflator.cycle(feeds.feeds(), unix_now(args))?;
        log_cycle(&report);
        if args.verify {
            verify(&conflator, &report)?;
        }
        if args.once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(args.interval_secs.max(1)));
    }
}

/// Meters as kilometers, for logs.
fn kilometers(meters: u64) -> f64 {
    f64::from(u32::try_from(meters).unwrap_or(u32::MAX)) / 1000.0
}

/// `; not used: <why>`, for a feed's line, if it wasn't used.
fn unused(why: Option<&Unused>) -> String {
    why.map_or_else(String::new, |why| format!("; not used: {}", why.describe()))
}

fn log_cycle(report: &CycleReport) {
    for feed in &report.readings {
        tracing::info!(
            "{}: used={} stations level={} speed={} silent={} stale={} missing={}; edges by kind \
             {:?}; {:.1} km with a speed ({:.1} km because neighbors agree); {} simplified{}{}",
            feed.feed,
            feed.used,
            feed.values.level,
            feed.values.speed,
            feed.values.silent,
            feed.values.stale,
            feed.values.missing,
            feed.edges,
            kilometers(feed.known_m),
            kilometers(feed.agreed_m),
            feed.simplified,
            feed.static_match_s
                .map_or_else(String::new, |seconds| format!(
                    "; static match {seconds:.2} s{}",
                    if feed.static_match_from_cache {
                        " (from the cache)"
                    } else {
                        ""
                    }
                )),
            unused(feed.unused.as_ref()),
        );
    }
    for feed in &report.events {
        let closed = feed
            .closures
            .iter()
            .filter(|closure| closure.skipped.is_none())
            .count();
        tracing::info!(
            "{}: used={} closures in force={} placed={} skipped={}{}",
            feed.feed,
            feed.used,
            feed.closures.len(),
            closed,
            feed.closures.len() - closed,
            unused(feed.unused.as_ref())
        );
        for closure in feed
            .closures
            .iter()
            .filter(|closure| closure.skipped.is_some())
        {
            let ramp = match closure.kind {
                ClosureKind::OffRamp => " (off-ramp)",
                ClosureKind::OnRamp => " (on-ramp)",
                ClosureKind::Stretch | ClosureKind::Point => "",
            };
            tracing::info!(
                "  closure {}{ramp} on {} {} skipped: {}",
                closure.event,
                closure.road.as_deref().unwrap_or("an unnamed road"),
                direction_name(closure.direction),
                closure.skipped.map_or("", |reason| reason.describe())
            );
        }
    }
    let feeds = report.readings.len() + report.events.len();
    let used = report.readings.iter().filter(|feed| feed.used).count()
        + report.events.iter().filter(|feed| feed.used).count();
    if used == 0 {
        // Not an idle conflator: one that has nothing it may write. It stamps only the tiles
        // it clears, so a router with a maximum age takes the extract as stale once that passes.
        tracing::warn!(
            "cycle at {}: no usable documents ({}), so no live traffic was written; {} edges \
             cleared, {} tiles stamped, {:.3} s",
            report.now,
            if feeds == 0 {
                "no manifest yet, or one that lists no documents".to_owned()
            } else {
                format!("none of {feeds} feeds is usable; see their lines above")
            },
            report.edges_cleared,
            report.tiles_stamped,
            report.seconds
        );
        return;
    }
    tracing::info!(
        "cycle at {}: {} edges written ({} closed; {} shortcuts with a speed, {} shortcuts closed \
         for an edge under them), {} cleared, {} tiles stamped, {:.3} s",
        report.now,
        report.edges_written,
        report.edges_closed,
        report.shortcuts_with_speed,
        report.shortcuts_closed,
        report.edges_cleared,
        report.tiles_stamped,
        report.seconds
    );
}

/// Reads the whole extract back with a plain reader and checks that it holds exactly what
/// the conflator has written: every record and every tile's stamp
/// ([`Conflator::verify`]), and as many records and closures as the cycle reports.
fn verify<P: GraphTileProvider + Sync>(
    conflator: &Conflator<'_, P>,
    report: &CycleReport,
) -> anyhow::Result<()> {
    let found = conflator.verify()?;
    tracing::info!(
        "read back {} records in {} tiles: {} hold a speed or a closure ({} closed); {} records \
         and {} stamps differ from what was written",
        found.records,
        found.tiles,
        found.held,
        found.closed,
        found.wrong_records,
        found.wrong_stamps
    );
    for difference in &found.examples {
        tracing::error!("  {difference}");
    }
    if !found.holds() {
        bail!(
            "the extract differs from what was written: {} records and {} stamps",
            found.wrong_records,
            found.wrong_stamps
        );
    }
    if found.held != report.edges_written || found.closed != report.edges_closed {
        bail!(
            "the extract holds {} records ({} closed); the cycle reports {} ({} closed)",
            found.held,
            found.closed,
            report.edges_written,
            report.edges_closed
        );
    }
    tracing::info!("the extract holds exactly what was written: every record and every stamp");
    Ok(())
}

fn list_edges_near<P: GraphTileProvider>(provider: &P, point: &str) -> anyhow::Result<()> {
    let (lat, lon) = point
        .split_once(',')
        .and_then(|(lat, lon)| Some((lat.trim().parse().ok()?, lon.trim().parse().ok()?)))
        .context("--edges-near takes LAT,LON")?;
    let near = edges_near(
        provider,
        PointLL::new(lon, lat),
        60.0,
        |edge| !edge.is_shortcut(),
        |_| true,
    )?;
    for edge in near {
        let facts = &edge.facts;
        println!(
            "{:6.1} m  {}  along {:.2}  heading {:5.1}  {:?}{}{}{}  {} km/h (free flow {:?})  \
             {} m  refs [{}] names [{}]",
            edge.distance_m,
            facts.id.value(),
            edge.along,
            facts.heading_deg().unwrap_or(f64::NAN),
            facts.class,
            if facts.link { " link" } else { "" },
            if facts.hov_only { " hov" } else { "" },
            if facts.drivable { "" } else { " not-drivable" },
            facts.speed_kph,
            facts.free_flow_kph,
            facts.length_m,
            facts.route_numbers.join("; "),
            facts.names.join("; "),
        );
    }
    Ok(())
}

fn write_match_report<P: GraphTileProvider + Sync>(
    args: &Args,
    settings: &Settings,
    provider: &P,
    fingerprint: &str,
    source: &str,
    out: &Path,
    threads: usize,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(out)?;
    let mut feeds = Feeds::new(Source::new(source));
    feeds.poll().context("fetching the documents")?;
    let now = unix_now(args);
    // Each provider's readings feeds' lines, for its closures: readings come first in a
    // source's manifest.
    let mut known: HashMap<String, Vec<KnownLines>> = HashMap::new();
    for feed in feeds.feeds() {
        let (Some(document), Some(knowledge)) =
            (&feed.document, knowledge_for(&feed.entry.provider))
        else {
            tracing::warn!("skipping {}/{}", feed.entry.provider, feed.entry.feed);
            continue;
        };
        let name = format!("{}-{}", feed.entry.provider, feed.entry.feed);
        match feed.entry.kind {
            FeedKind::Readings => {
                let key = match_key(
                    &document.provider,
                    &document.readings,
                    fingerprint,
                    &settings.matching,
                );
                let started = std::time::Instant::now();
                let (matched, detail) = build_static_match(
                    &format!("{}/{}", feed.entry.provider, feed.entry.feed),
                    provider,
                    key,
                    &document.readings,
                    knowledge,
                    &settings.matching,
                    threads,
                )?;
                let seconds = started.elapsed().as_secs_f64();
                tracing::info!("{name}: static match in {seconds:.2} s on {threads} threads");
                let checks = check_match(provider, &matched)?;
                let mut graph = TileGraph::new(provider);
                let text = format!(
                    "{}static match: {seconds:.2} s on {threads} threads\n\n{}\n{}",
                    match_report(&matched, Some(&checks)),
                    lines_report(&mut graph, &detail.lines, knowledge.milepost_unit_m())?,
                    placement_report(&detail.lines, &detail.placed),
                );
                std::fs::write(out.join(format!("{name}-match.txt")), text)?;
                std::fs::write(
                    out.join(format!("{name}-match.geojson")),
                    serde_json::to_vec(&match_geojson(provider, &matched)?)?,
                )?;
                std::fs::write(
                    out.join(format!("{name}-match.json")),
                    serde_json::to_vec(&matched)?,
                )?;
                std::fs::write(
                    out.join(format!("{name}-lines.geojson")),
                    serde_json::to_vec(&lines_geojson(&mut graph, &detail.lines)?)?,
                )?;
                std::fs::write(
                    out.join(format!("{name}-lines.json")),
                    serde_json::to_vec(&lines_json(&detail.lines, &detail.placed))?,
                )?;
                known
                    .entry(feed.entry.provider.clone())
                    .or_default()
                    .push(KnownLines::new(&detail.lines, &matched));
            }
            FeedKind::Events => {
                let mut closures = Vec::new();
                let lines: Vec<&KnownLines> = known
                    .get(&feed.entry.provider)
                    .into_iter()
                    .flatten()
                    .collect();
                for event in &document.events {
                    if is_active_closure(event, now) {
                        closures.extend(match_closures(
                            provider,
                            event,
                            knowledge,
                            &lines,
                            &settings.matching,
                        ));
                    }
                }
                std::fs::write(
                    out.join(format!("{name}-closures.json")),
                    serde_json::to_vec_pretty(&closures)?,
                )?;
                std::fs::write(
                    out.join(format!("{name}-closures.geojson")),
                    serde_json::to_vec(&closures_geojson(provider, &closures)?)?,
                )?;
            }
            FeedKind::Corridors => {}
        }
    }
    tracing::info!("wrote the report to {}", out.display());
    Ok(())
}
