//! Offline stages of the transit pipeline. See the crate docs and `docs/transit.md`.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use valinor_transit_build::compile::{self, CompileOptions, FeedOutcome};
use valinor_transit_build::feed_index::{self, FeedIndexOptions};
use valinor_transit_build::transfers::{self, DEFAULT_ZSTD_LEVEL, TransferOptions};
use valinor_transit_plan::StreetPlanner;
use valinor_walk::transfer_tile::TransferMode;
use valinor_walk::{DEFAULT_TRANSFER_SECONDS, SnapConfig};

/// Offline stages of the transit pipeline.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    stage: Stage,
    /// Threads to use; all cores by default.
    #[arg(long, global = true)]
    threads: Option<NonZeroUsize>,
}

#[derive(Subcommand, Debug)]
enum Stage {
    /// Compiles every fetched feed to its own timetable.
    Compile {
        /// The fetch stage's output: `feeds.json` and `feeds/`.
        #[arg(long)]
        input: PathBuf,
        /// Where to write timetables and `compile.json`.
        #[arg(long)]
        output: PathBuf,
        /// Recompile feeds that failed last time, even with unchanged input.
        #[arg(long)]
        retry_failed: bool,
        /// The longest wait that two consecutive trips of one `block_id` merge across, in seconds.
        #[arg(long, default_value_t = valinor_gtfs::DEFAULT_SEATED_WAIT_SECONDS)]
        seated_wait_seconds: i32,
    },
    /// Computes tiled transfers between every stop of every compiled feed.
    Transfers {
        /// The compile stage's output.
        #[arg(long)]
        compiled: PathBuf,
        /// The street network: a `build_extract` tarball or a tile directory.
        #[arg(long)]
        street_tiles: PathBuf,
        /// Where to publish `transfers/`, holding tiles, reports, and `manifest.json`.
        #[arg(long)]
        output: PathBuf,
        /// The bound for walking transfers, in seconds.
        #[arg(long, default_value_t = DEFAULT_TRANSFER_SECONDS)]
        max_seconds_walking: u32,
        /// The bound for cycling transfers, in seconds.
        #[arg(long, default_value_t = DEFAULT_TRANSFER_SECONDS)]
        max_seconds_cycling: u32,
        /// The bound for wheelchair transfers, in seconds.
        #[arg(long, default_value_t = DEFAULT_TRANSFER_SECONDS)]
        max_seconds_wheelchair: u32,
        /// The zstd level of the tiles.
        #[arg(long, default_value_t = DEFAULT_ZSTD_LEVEL)]
        zstd_level: i32,
        /// The modes to build; all three by default.
        #[arg(long, value_enum, num_args = 1.., default_values_t = [Mode::Walking, Mode::Cycling, Mode::Wheelchair])]
        modes: Vec<Mode>,
        /// Keep every walk, including those no plan can use (dominated by a walk upstream on
        /// every pattern its target serves); for comparing with the default.
        #[arg(long)]
        no_prune_dominated: bool,
    },
    /// Writes what clients fetch to choose and install feeds: a zoom 6 index of where each
    /// feed's stops are, feed summaries, the manifest split by feed, and GTFS-RT sources.
    FeedIndex {
        /// A finished build: `compile.json`, `timetables/`, and `transfers/manifest.json`.
        #[arg(long)]
        build: PathBuf,
        /// Where to write the files; it must not exist yet.
        #[arg(long)]
        output: PathBuf,
        /// Replace `output` if it exists.
        #[arg(long)]
        replace: bool,
    },
    /// Writes what a planner maps at open under the build's `prepared/`: each mode's flat
    /// transfer table and stop bindings, for one feed set and the street tiles plans will use.
    /// A build opened read-only (a server's image) needs it; a phone's first open does it.
    Prepare {
        /// A finished build: `timetables/` and `transfers/manifest.json`.
        #[arg(long)]
        build: PathBuf,
        /// The street tiles plans will use: `build_extract` tarballs or tile directories.
        #[arg(long, num_args = 1.., required = true)]
        street_tiles: Vec<PathBuf>,
        /// The feeds plans will load, by ID; every compiled feed when neither this nor
        /// `--feeds-file` is given.
        #[arg(long, num_args = 1..)]
        feeds: Vec<String>,
        /// A file of feed IDs, one per line, added to `--feeds`.
        #[arg(long)]
        feeds_file: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Mode {
    Walking,
    Cycling,
    Wheelchair,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn core::error::Error>> {
    let threads = cli
        .threads
        .or_else(|| std::thread::available_parallelism().ok())
        .unwrap_or(NonZeroUsize::MIN);
    match cli.stage {
        Stage::Compile {
            input,
            output,
            retry_failed,
            seated_wait_seconds,
        } => {
            let report = compile::run(&CompileOptions {
                input,
                output,
                threads,
                retry_failed,
                seated_wait_seconds,
            })?;
            let failed = report
                .feeds
                .iter()
                .filter(|feed| matches!(feed.outcome, FeedOutcome::Failed { .. }))
                .count();
            println!(
                "{} feeds: {} compiled, {failed} failed",
                report.feeds.len(),
                report.feeds.len() - failed
            );
        }
        Stage::Transfers {
            compiled,
            street_tiles,
            output,
            max_seconds_walking,
            max_seconds_cycling,
            max_seconds_wheelchair,
            zstd_level,
            modes,
            no_prune_dominated,
        } => {
            let manifest = transfers::run(&TransferOptions {
                compiled,
                street_tiles,
                output,
                threads,
                max_seconds_walking,
                max_seconds_cycling,
                max_seconds_wheelchair,
                zstd_level,
                snap: SnapConfig::default(),
                prune_dominated: !no_prune_dominated,
                modes: modes
                    .into_iter()
                    .map(|mode| match mode {
                        Mode::Walking => TransferMode::Walking,
                        Mode::Cycling => TransferMode::Cycling,
                        Mode::Wheelchair => TransferMode::Wheelchair,
                    })
                    .collect(),
            })?;
            println!("{}", serde_json::to_string_pretty(&manifest.totals)?);
        }
        Stage::FeedIndex {
            build,
            output,
            replace,
        } => {
            let report = feed_index::run(&FeedIndexOptions {
                build,
                output,
                replace,
                threads,
            })?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Stage::Prepare {
            build,
            street_tiles,
            feeds,
            feeds_file,
        } => prepare(&build, &street_tiles, feeds, feeds_file)?,
    }
    Ok(())
}

/// The `prepare` stage: feeds from `--feeds` and `--feeds-file`, or every compiled feed.
fn prepare(
    build: &Path,
    street_tiles: &[PathBuf],
    mut feeds: Vec<String>,
    feeds_file: Option<PathBuf>,
) -> Result<(), Box<dyn core::error::Error>> {
    if let Some(path) = feeds_file {
        let listed = std::fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        feeds.extend(
            listed
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned),
        );
    }
    let feeds = (!feeds.is_empty()).then_some(feeds);
    let report = StreetPlanner::prepare(build, feeds.as_deref(), street_tiles)?;
    println!(
        "prepared: walks {:?}, transfer tiles {:?} ({:?} absent), stops bound {:?} \
         (walking, cycling, wheelchair)",
        report.build.walks,
        report.build.tiles_read,
        report.build.tiles_absent,
        report.attached_stops
    );
    Ok(())
}
