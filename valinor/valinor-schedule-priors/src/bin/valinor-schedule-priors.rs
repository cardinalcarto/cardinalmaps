//! Traffic priors from static transit schedules.
//!
//! `valinor-schedule-priors survey` runs stage 1 on a directory of feeds:
//! one result per feed (kept by the feed's hash and the reference date), `feeds-vN.csv`,
//! `agencies-vN.csv`, `regions-vN.csv`, and `summary-vN.txt`, where N is the survey's version
//! (`SURVEY_VERSION`).

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tracing::info;
use tracing_subscriber::EnvFilter;
use valinor_schedule_priors::SurveyOptions;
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
    }
    Ok(())
}
