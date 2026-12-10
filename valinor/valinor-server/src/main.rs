//! `valinor-server`: Valhalla's HTTP API, served by `valinor-router` behind axum.
//!
//! ```text
//! valinor-server --config <valhalla.json> [--tiles <tarball-or-dir>...] [--listen <addr:port>]
//! ```
//!
//! It serves Valhalla's paths at the root (`/route`, `/locate`, `/status`, and so on),
//! with `GET ?json=` and POST, as mainline's httpd does; see [`app`] for the details.
//! `GET /status` is the health check. Logging follows `RUST_LOG`.
//! It writes no files, but for transit's cache directory.
//! With `--transit-build`, it also plans public transit at `/transit/...`; see [`transit`].
//! Transit then needs `--transit-cache`, a writable directory on local disk where it keeps its
//! service window (yesterday, today, and tomorrow's trips), which it builds before opening its
//! port and rebuilds in the background before each service day ends.
//! With `--speed-profile`, auto costing takes the speeds tiles lack from a regional speed
//! profile, and `valinor_control_delays` takes a region's own control delays where the profile
//! has them (a Valinor extension; see `valinor_sif::speed_profile`). The profile may be a local
//! file or an `http(s)` URL, and a profile or a pointer to one; with
//! `--speed-profile-reload-secs`, the server reloads it on that schedule (see
//! [`profile_source`]).
//! With `--control-scales`, auto costing's `valinor_control_delays` scales its delays per
//! approach (a Valinor extension; see `valinor_sif::control_scales`); the file must belong to
//! the tiles, which start-up checks.
//! With `--traffic-extract` and `--traffic-max-age-secs`, it checks the extract's update stamps
//! every 30 s and logs when live traffic goes stale and when it is fresh again, with a summary
//! every 10 minutes (see [`traffic_watch`]).

use anyhow::{Context, bail};
use clap::Parser;
use core::num::{NonZeroU64, NonZeroUsize};
use core::time::Duration;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use tracing::{info, warn};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};
use valinor_router::{Router, RouterConfig};
use valinor_sif::ControlScales;
use valinor_thor::SharedSpeedProfile;
use valinor_transit_plan::{
    LoadOptions, ServiceLimits, StateConfig, StreetConfig, StreetPlanner, TransitBuild,
};

mod app;
mod profile_source;
#[cfg(test)]
mod tests;
mod traffic_watch;
mod transit;

#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    /// A mainline `valhalla.json`, for the stages' configuration
    /// (actions, service limits, defaults, and search parameters).
    #[arg(env, long)]
    config: PathBuf,

    /// The tile sets: mainline tile extracts (`.tar`) or tile directories, from one build.
    /// Without any, the config's `mjolnir.tile_extract`,
    /// relative to the config file's directory.
    #[arg(long, num_args = 1..)]
    tiles: Vec<PathBuf>,

    /// A live traffic extract (mainline's `traffic.tar`, made for these tiles and updated in
    /// place by another process), for live speeds and closures.
    /// Without one, the config's `mjolnir.traffic_extract`, relative to the config file's
    /// directory, if that file exists (as mainline, which goes without one it can't load);
    /// otherwise there is no live traffic.
    #[arg(env, long)]
    traffic_extract: Option<PathBuf>,

    /// Ignore a traffic tile last updated more than this many seconds ago
    /// (a Valinor extension; mainline uses a traffic tile however old it is).
    /// Without it, the config's `mjolnir.valinor_traffic_max_age_secs`, or no limit.
    #[arg(env, long)]
    traffic_max_age_secs: Option<u64>,

    /// A regional speed profile (`valinor_sif::speed_profile`'s JSON), for auto costing to take
    /// the speeds tiles lack from, by road class and time of week, and where a region carries
    /// them, the control delays of `valinor_control_delays` (a Valinor extension).
    /// Without one, speeds are mainline's and control delays the compiled-in table's.
    /// A local path or an http(s) URL, of a profile or of a pointer to one
    /// (`valinor_speed_profile_pointer`, whose file is relative to the pointer).
    #[arg(env, long)]
    speed_profile: Option<profile_source::Location>,

    /// Reload the speed profile every this many seconds. A profile that fails to load or to
    /// check is logged and skipped, and the one in service stays; a pointer naming the file
    /// already loaded reads nothing more. Without it, the profile is loaded once.
    #[arg(env, long, requires = "speed_profile")]
    speed_profile_reload_secs: Option<NonZeroU64>,

    /// The largest speed profile (or pointer) file to read, in bytes.
    #[arg(env, long, default_value = "268435456")]
    speed_profile_max_bytes: u64,

    /// Per-approach scales on the control delays of auto's `valinor_control_delays`
    /// (`valinor_sif::control_scales`' JSON, a Valinor extension), written for these tiles:
    /// start-up fails if they don't match. Without them, the delays are the table's.
    #[arg(env, long)]
    control_scales: Option<PathBuf>,

    /// The address to listen on.
    #[arg(env, long, default_value = "0.0.0.0:8002")]
    listen: SocketAddr,

    /// How many requests to route at once (default: one per core).
    /// Each has its own path search storage; more requests wait.
    #[arg(env, long)]
    workers: Option<NonZeroUsize>,

    /// How long a request may take, waiting for a worker included, before it is a 504.
    #[arg(env, long, default_value = "60")]
    timeout_seconds: u64,

    /// The largest request body, in bytes (larger ones are a 413).
    /// GTFS-RT ingest has its own limit, `--max-feed-bytes`.
    #[arg(env, long, default_value = "16777216")]
    max_body_bytes: usize,

    /// A transit build directory (`valinor-transit-build`), to serve `/transit/...`.
    /// Without one, those paths are unknown, as any others are.
    ///
    /// It's opened read-only and trusted (its checksums aren't checked), so it must have been
    /// prepared for these feeds and tiles with `valinor-transit-build prepare`.
    #[arg(env, long)]
    transit_build: Option<PathBuf>,

    /// A writable directory on local disk for transit's service window files (required with
    /// `--transit-build`). A window of the planet's feeds is about 12.5 GB, and two exist while
    /// one replaces the other. Files of other builds or feed sets are deleted at start;
    /// one server uses a directory at a time.
    #[arg(env, long)]
    transit_cache: Option<PathBuf>,

    /// The feeds to load from the build, comma-separated by ID
    /// (default: every feed that compiled; an empty value means the same).
    #[arg(env, long, default_value = "")]
    transit_feeds: FeedList,

    /// The shared secret for feeding GTFS-RT to `PUT /transit/feeds/...`.
    /// Without one, real-time data can't be ingested and transit serves the schedule.
    #[arg(env, long)]
    transit_ingest_token: Option<String>,

    /// The largest GTFS-RT message `PUT /transit/feeds/...` accepts, in bytes
    /// (larger ones are a 413). National feeds run to tens of megabytes.
    #[arg(env, long, default_value = "104857600")]
    max_feed_bytes: usize,

    /// How many GTFS-RT messages may be received and decoded at once; more wait, before their
    /// bodies are read. With `--max-feed-bytes`, this bounds the memory of ingest in flight.
    #[arg(env, long, default_value = "2")]
    transit_ingest_concurrency: NonZeroUsize,

    /// The most memory all stored GTFS-RT messages may hold together once decoded, in bytes.
    /// A message that would take the total past this is refused and reported as undecodable,
    /// and its feed serves the schedule.
    #[arg(env, long, default_value = "3221225472")]
    transit_max_feed_memory_bytes: usize,

    /// How often ingested GTFS-RT is applied, in seconds: the overlay is rebuilt at most this
    /// often, and only when something changed. Queries serve the previous overlay for up to
    /// six intervals (at least 30 s) and then rebuild it themselves.
    #[arg(env, long, default_value = "5")]
    transit_refresh_seconds: NonZeroU64,

    /// The longest access or egress leg a transit query may ask for, in seconds
    /// (longer ones are a 400), as Valhalla's service limits bound its other work.
    #[arg(env, long, default_value = "3600")]
    transit_max_walk_seconds: u32,
}

/// A comma-separated list of feed IDs; an empty value is no feeds at all, so no subset.
#[derive(Clone, Debug, Default)]
struct FeedList(Vec<String>);

impl FeedList {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn as_slice(&self) -> &[String] {
        &self.0
    }
}

impl FromStr for FeedList {
    type Err = core::convert::Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self(
            text.split(',')
                .filter(|feed| !feed.is_empty())
                .map(str::to_owned)
                .collect(),
        ))
    }
}

/// The tile sets to open: `--tiles`, or else the config's `mjolnir.tile_extract`
/// resolved against the config's directory.
fn tile_sets(cli: &Cli, config: &RouterConfig) -> anyhow::Result<Vec<PathBuf>> {
    if !cli.tiles.is_empty() {
        return Ok(cli.tiles.clone());
    }
    let directory = cli.config.parent().unwrap_or(Path::new("."));
    match config.tile_extract_in(directory) {
        Some(extract) => Ok(vec![extract]),
        None => bail!(
            "no tiles: pass --tiles, or name mjolnir.tile_extract in {}",
            cli.config.display()
        ),
    }
}

/// The live traffic extract: `--traffic-extract`, or the config's `mjolnir.traffic_extract`
/// (relative to the config file's directory) if that file exists.
///
/// Mainline's configs name a traffic extract whether or not there is one, and mainline goes
/// without one it can't load, so a config's extract that doesn't exist is only logged.
fn traffic_extract(cli: &Cli, config: &RouterConfig) -> Option<PathBuf> {
    if let Some(path) = &cli.traffic_extract {
        return Some(path.clone());
    }
    let directory = cli.config.parent().unwrap_or(Path::new("."));
    let path = config.traffic_extract_in(directory)?;
    if path.is_file() {
        Some(path)
    } else {
        warn!(
            "the config's mjolnir.traffic_extract ({}) doesn't exist: no live traffic",
            path.display()
        );
        None
    }
}

/// Opens transit, if a build was given, over the same tile sets as the router.
fn open_transit(cli: &Cli, tiles: &[PathBuf]) -> anyhow::Result<Option<transit::Transit>> {
    let Some(path) = cli.transit_build.as_deref() else {
        return Ok(None);
    };
    let Some(cache) = cli.transit_cache.clone() else {
        bail!(
            "--transit-build needs --transit-cache: a writable directory on local disk for \
             transit's service window files"
        );
    };
    let feeds = (!cli.transit_feeds.is_empty()).then_some(cli.transit_feeds.as_slice());
    // A server trusts its image, whose SHA-256 was checked when it was downloaded, and writes
    // nothing into it: what it maps at open was made by `valinor-transit-build prepare`.
    let options = LoadOptions {
        write_prepared: false,
        verify_checksums: false,
        ..LoadOptions::default()
    };
    let build = TransitBuild::load_with_options(path, feeds, options)
        .with_context(|| format!("load the transit build {}", path.display()))?;
    // Absent tiles are expected for a device's partial download, not for a server.
    info!(
        "transit build {}: walking {} tiles read, {} absent, cycling {} read, {} absent",
        path.display(),
        build.report.tiles_read[0],
        build.report.tiles_absent[0],
        build.report.tiles_read[1],
        build.report.tiles_absent[1]
    );
    if build.report.tiles_absent.iter().any(|&absent| absent > 0) {
        warn!("some transfer tiles the loaded feeds need are absent: their stops have no walks");
    }
    let config = StreetConfig {
        limits: ServiceLimits {
            max_walk_seconds: cli.transit_max_walk_seconds,
            ..ServiceLimits::default()
        },
        window_cache: Some(cache.clone()),
        state: StateConfig {
            max_feed_lag: Some(max_feed_lag(cli.transit_refresh_seconds)),
            feed_limits: valinor_gtfs_rt::DecodeLimits {
                max_feed_bytes: cli.max_feed_bytes,
                ..valinor_gtfs_rt::DecodeLimits::server()
            },
            max_stored_feed_bytes: Some(cli.transit_max_feed_memory_bytes),
            overlay: valinor_gtfs_rt::OverlayOptions {
                budgets: valinor_gtfs_rt::OverlayBudgets::server(),
                ..valinor_gtfs_rt::OverlayOptions::default()
            },
        },
        ..StreetConfig::default()
    };
    let started = std::time::Instant::now();
    let planner =
        StreetPlanner::from_build(build, tiles, config).context("open transit over the tiles")?;
    info!(
        "transit service window ready in {} after {:.1} s",
        cache.display(),
        started.elapsed().as_secs_f64()
    );
    info!(
        "transit: {} feeds, from {}",
        planner.state().feeds().len(),
        path.display()
    );
    let transit = transit::Transit::new(
        planner,
        transit::Ingest {
            token: cli.transit_ingest_token.clone(),
            max_feed_bytes: cli.max_feed_bytes,
            concurrency: cli.transit_ingest_concurrency,
        },
    );
    transit
        .spawn_refresh_thread(Duration::from_secs(cli.transit_refresh_seconds.get()))
        .context("start the transit refresh thread")?;
    Ok(Some(transit))
}

/// How long queries may serve an overlay behind on ingested messages: several refresh
/// intervals, so they rebuild it themselves only if the refresh thread has fallen far behind.
fn max_feed_lag(refresh_seconds: NonZeroU64) -> i64 {
    i64::try_from(refresh_seconds.get())
        .unwrap_or(i64::MAX)
        .saturating_mul(6)
        .max(30)
}

/// What [`open`] opened: the router, its workers, its tile sets, and the speed profile's
/// loader and slot, to reload it (if a profile was given).
type Opened = (
    Router,
    usize,
    Vec<PathBuf>,
    Option<(profile_source::Loader, SharedSpeedProfile)>,
);

fn open(cli: &Cli) -> anyhow::Result<Opened> {
    let json = std::fs::read_to_string(&cli.config)
        .with_context(|| format!("read {}", cli.config.display()))?;
    let mut config = RouterConfig::from_valhalla_json(&json)
        .with_context(|| format!("parse {}", cli.config.display()))?;
    if let Some(workers) = cli.workers {
        config.workspaces = workers;
    }
    let workers = config.workspaces.get();
    let profile = match &cli.speed_profile {
        Some(source) => {
            let started = std::time::Instant::now();
            let mut loader = profile_source::Loader::new(
                source.clone(),
                profile_source::Fetcher::new(cli.speed_profile_max_bytes),
            );
            // A first load always finds a profile, or fails.
            let profile_source::Outcome::New(profile, found) =
                loader.load().context("load the speed profile")?
            else {
                bail!("load the speed profile: the first load found nothing new");
            };
            info!(
                "speed profile {}: {} (loaded in {:.1} ms)",
                found.file(),
                profile_source::describe(&profile),
                started.elapsed().as_secs_f64() * 1000.0
            );
            // The router's config and the reloads share the slot.
            config.thor.speed_profile = SharedSpeedProfile::new(Some(Arc::from(profile)));
            loader.loaded(found);
            Some((loader, config.thor.speed_profile.clone()))
        }
        None => None,
    };
    let scales = match &cli.control_scales {
        Some(path) => {
            let started = std::time::Instant::now();
            let scales = Arc::new(ControlScales::read(path).context("load the control scales")?);
            info!(
                "control scales {}: {} approaches for tile build {} (loaded in {:.1} ms)",
                path.display(),
                scales.len(),
                scales.tile_build_id(),
                started.elapsed().as_secs_f64() * 1000.0
            );
            config.thor.control_scales = Some(Arc::clone(&scales));
            Some(scales)
        }
        None => None,
    };
    let tiles = tile_sets(cli, &config)?;
    if cli.traffic_max_age_secs.is_some() {
        config.traffic_max_age_secs = cli.traffic_max_age_secs;
    }
    let traffic_max_age = config.traffic_max_age_secs;
    let traffic = traffic_extract(cli, &config);
    let router = Router::open_with_traffic(config, &tiles, None, traffic.as_deref())
        .context("open the tiles")?;
    if let Some(path) = &traffic {
        info!(
            "live traffic from {} ({})",
            path.display(),
            match traffic_max_age {
                Some(seconds) => format!("ignoring tiles updated more than {seconds} s ago"),
                None => "however old its tiles are".to_owned(),
            }
        );
    } else {
        info!("no live traffic");
    }
    if let Some(scales) = scales {
        let started = std::time::Instant::now();
        scales
            .verify(
                &router.tiles(),
                u64::from(router.tiles().build_id().value()),
            )
            .context("check the control scales against the tiles")?;
        info!(
            "control scales match the tiles (checked in {:.1} ms)",
            started.elapsed().as_secs_f64() * 1000.0
        );
        if !scales.has_tile_hashes() {
            warn!(
                "the control scales list no tile hashes, so nothing checks that these tiles' \
                 speeds were written with them (valinor-traffic stamp-control-scales)"
            );
        }
    }
    info!(
        "opened {} tiles of build {} from {}",
        router.tiles().tile_ids().count(),
        router.tiles().build_id().value(),
        tiles
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok((router, workers, tiles, profile))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                // Colors only for a terminal, not in a container's log.
                .with_ansi(std::io::stderr().is_terminal())
                .with_writer(std::io::stderr)
                .with_filter(EnvFilter::from_default_env()),
        )
        .init();

    let (router, workers, tiles, profile) = open(&cli)?;
    if let (Some((loader, slot)), Some(secs)) = (profile, cli.speed_profile_reload_secs) {
        info!(
            "reloading the speed profile from {} every {secs} s",
            loader.source()
        );
        profile_source::spawn_reloads(loader, slot, Duration::from_secs(secs.get()))?;
    }
    let transit = open_transit(&cli, &tiles)?;
    let state = Arc::new(
        app::AppState::new(router, workers, Duration::from_secs(cli.timeout_seconds))
            .with_transit(transit),
    );
    traffic_watch::spawn(Arc::clone(state.router()))?;
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("listen on {}", cli.listen))?;
    info!("listening on {} with {workers} workers", cli.listen);
    axum::serve(listener, app::app(state, cli.max_body_bytes))
        .with_graceful_shutdown(shutdown())
        .await
        .context("serve")
}

/// Resolves on Ctrl-C or SIGTERM (what Kubernetes sends), for a graceful shutdown.
async fn shutdown() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            core::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => core::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = core::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => info!("Ctrl-C received; shutting down"),
        () = terminate => info!("SIGTERM received; shutting down"),
    }
}
