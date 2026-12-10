//! Traffic priors from static transit schedules.
//!
//! `valinor-schedule-priors survey` runs stage 1 on a directory of feeds:
//! one result per feed (kept by the feed's hash and the reference date), `feeds-vN.csv`,
//! `agencies-vN.csv`, `regions-vN.csv`, and `summary-vN.txt`, where N is the survey's version
//! (`SURVEY_VERSION`).
//!
//! `valinor-schedule-priors match` runs stage 2: it matches the passing agencies' bus shapes to
//! a tile set and places the survey's patterns on them, one result per feed (kept by the feed's
//! hash, the tiles' build, the matcher's settings, and the reference date),
//! `match-feeds-vN.M.csv`, and `match-summary-vN.M.txt`, where M is the match's version
//! (`MATCH_VERSION`).

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tracing::info;
use tracing_subscriber::EnvFilter;
use valinor_schedule_priors::SurveyOptions;
use valinor_schedule_priors::match_report::write_match_reports;
use valinor_schedule_priors::match_run::{MatchConfig, run_match};
use valinor_schedule_priors::report::write_reports;
use valinor_schedule_priors::run::{RunConfig, run};
use valinor_schedule_priors::time::parse_date;

#[derive(Parser)]
#[command(about = "Traffic priors from static transit schedules")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Stage 1: survey every feed of a directory.
    Survey {
        /// A directory of GTFS feeds (`*.gtfs.zip` or `*.zip`).
        #[arg(long)]
        feeds: PathBuf,
        /// Where results, tables, and the summary go.
        #[arg(long)]
        out: PathBuf,
        /// The planet build's date (YYYYMMDD or YYYY-MM-DD): each feed's year of service is
        /// counted from it.
        #[arg(long)]
        reference_date: String,
        /// How many feeds to survey at once.
        #[arg(long, default_value_t = 16)]
        jobs: usize,
        /// GiB of memory the running surveys may hold, by estimate.
        #[arg(long, default_value_t = 10)]
        memory_budget_gib: u64,
        /// Survey only feeds whose names contain this (repeatable).
        #[arg(long)]
        only: Vec<String>,
    },
    /// Stage 2: match the passing agencies' bus shapes to roads, and place their patterns.
    Match {
        /// A directory of GTFS feeds (`*.gtfs.zip` or `*.zip`).
        #[arg(long)]
        feeds: PathBuf,
        /// The routing tiles: a tarball with its index (`tiles.tar`), read memory-mapped.
        #[arg(long)]
        tiles: PathBuf,
        /// A `valhalla.json` whose `meili` section configures the matcher (the tiles' own).
        #[arg(long)]
        valhalla_json: PathBuf,
        /// Where results, the table, and the summary go.
        #[arg(long)]
        out: PathBuf,
        /// The planet build's date (YYYYMMDD or YYYY-MM-DD), as for `survey`.
        #[arg(long)]
        reference_date: String,
        /// How many shapes to match at once (default: every core).
        #[arg(long)]
        threads: Option<usize>,
        /// Match only feeds whose names contain this (repeatable).
        #[arg(long)]
        only: Vec<String>,
    },
}

fn reference(date: &str) -> anyhow::Result<valinor_schedule_priors::time::Day> {
    match parse_date(&date.replace('-', "")) {
        Some(day) => Ok(day),
        None => bail!("--reference-date {date:?} is not a date"),
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Survey {
            feeds,
            out,
            reference_date,
            jobs,
            memory_budget_gib,
            only,
        } => {
            let reference = reference(&reference_date)?;
            let config = RunConfig {
                feeds,
                out,
                options: SurveyOptions { reference },
                jobs,
                memory_budget: memory_budget_gib << 30,
                only,
            };
            let started = Instant::now();
            let entries = run(&config).context("survey the feeds")?;
            write_reports(&config.out, &entries, &config.feeds, reference)
                .context("write the reports")?;
            info!(
                feeds = entries.len(),
                seconds = started.elapsed().as_secs_f32(),
                "done"
            );
        }
        Command::Match {
            feeds,
            tiles,
            valhalla_json,
            out,
            reference_date,
            threads,
            only,
        } => {
            let config = MatchConfig {
                feeds,
                tiles,
                valhalla_json,
                out,
                survey: SurveyOptions {
                    reference: reference(&reference_date)?,
                },
                threads: threads
                    .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
                    .unwrap_or(1),
                only,
            };
            let started = Instant::now();
            let run = run_match(&config).context("match the feeds")?;
            write_match_reports(&config.out, &run).context("write the reports")?;
            info!(
                feeds = run.entries.len(),
                seconds = started.elapsed().as_secs_f32(),
                "done"
            );
        }
    }
    Ok(())
}
