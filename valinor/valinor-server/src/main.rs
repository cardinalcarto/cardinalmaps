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
//! path or an `http(s)` URL, and a priors image (one file per region, packed as squashfs), one
//! profile file, or a pointer to either. It is read and checked once, before the port opens,
//! and a start-up that can't read it fails: a new one is rolled out by restarting the server
//! (see [`profile_source`]).
//! Auto costing charges signals and stop signs a delay by movement (`valinor_control_delays`,
//! a Valinor extension; see `valinor_sif::control_delay`) unless a request names another mode
//! or `off`; `--control-delays` sets what a request that names none gets.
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
use valinor_router::{Router, RouterConfig, ValinorControlDelays};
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

/// The value of the setting that asked for speed profile reloads: there is none.
#[derive(Clone, Debug)]
enum NoReload {}

/// Refuses any value for the reload setting (see [`Cli`]'s `speed_profile_reload_secs`).
fn no_reload(_: &str) -> Result<NoReload, &'static str> {
    Err(
        "the speed profile is no longer reloaded: it is read once, as the server starts. \
         Remove this setting, and restart the server to load a new profile",
    )
}

/// A mode of `valinor_control_delays`, by the name requests give it.
fn control_delays(name: &str) -> Result<ValinorControlDelays, &'static str> {
    match name {
        "off" => Ok(ValinorControlDelays::Off),
        "by_movement" => Ok(ValinorControlDelays::ByMovement),
        "straight_through" => Ok(ValinorControlDelays::StraightThrough),
        _ => Err("expected off, by_movement, or straight_through"),
    }
}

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

    /// Regional speed profiles (`valinor_sif::speed_profile`), for auto costing to take the
    /// speeds tiles lack from, by road class and time of week, and where a region carries
    /// them, the control delays of `valinor_control_delays` (a Valinor extension).
    /// Without them, speeds are mainline's and control delays the compiled-in table's.
    /// A local path or an http(s) URL, of a priors image (`priors.sqfs`, a squashfs image of
    /// one profile per region with a manifest; or locally, its unpacked directory), of one
    /// profile file, or of a pointer to an image or a profile
    /// (`valinor_speed_profile_pointer`, whose file is relative to the pointer).
    /// Read once, before the port opens; if it can't be read or fails a check, start-up fails.
    #[arg(env, long)]
    speed_profile: Option<profile_source::Location>,

    /// The most bytes to read from a speed profile's file (an image, a profile, or a
    /// pointer), and the most an image's files may come to together (unpacked, for a packed
    /// image).
    #[arg(env, long, default_value = "268435456")]
    speed_profile_max_bytes: u64,

    /// Gone: the speed profile is no longer reloaded. Kept so that a server still set to
    /// reload, by the flag or by `SPEED_PROFILE_RELOAD_SECS`, fails to start and says why,
    /// where it would otherwise serve its first profile for good without a word.
    #[arg(env, long, hide = true, value_parser = no_reload)]
    speed_profile_reload_secs: Option<NoReload>,

    /// What auto costing charges at signals and stop signs for a request that names no
    /// `valinor_control_delays` of its own (a Valinor extension; see
    /// `valinor_sif::control_delay`): `by_movement`, `straight_through`, or `off`
    /// (mainline's light penalty and turn time). A request that names a mode gets that mode.
    #[arg(env, long, default_value = "by_movement", value_parser = control_delays)]
    control_delays: ValinorControlDelays,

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

/// What [`open`] opened: the router, its workers, and its tile sets.
type Opened = (Router, usize, Vec<PathBuf>);

fn open(cli: &Cli) -> anyhow::Result<Opened> {
    let json = std::fs::read_to_string(&cli.config)
        .with_context(|| format!("read {}", cli.config.display()))?;
    let mut config = RouterConfig::from_valhalla_json(&json)
        .with_context(|| format!("parse {}", cli.config.display()))?;
    if let Some(workers) = cli.workers {
        config.workspaces = workers;
    }
    let workers = config.workspaces.get();
    config.control_delays = cli.control_delays;
    info!(
        "control delays: {} unless a request names a mode",
        match config.control_delays {
            ValinorControlDelays::Off => "off",
            ValinorControlDelays::ByMovement => "by movement",
            ValinorControlDelays::StraightThrough => "straight through",
        }
    );
    if let Some(source) = &cli.speed_profile {
        let started = std::time::Instant::now();
        let fetcher = profile_source::Fetcher::new(cli.speed_profile_max_bytes);
        let loaded = profile_source::load(source, &fetcher).context("load the speed profile")?;
        info!(
            "speed profile {}{}: {} (loaded in {:.1} ms)",
            loaded.file,
            loaded
                .image_files
                .map_or_else(String::new, |n| format!(", an image of {n} region files")),
            profile_source::describe(&loaded.profile),
            started.elapsed().as_secs_f64() * 1000.0
        );
        config.thor.speed_profile = SharedSpeedProfile::new(Some(Arc::new(loaded.profile)));
    }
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
    Ok((router, workers, tiles))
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

    let (router, workers, tiles) = open(&cli)?;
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
