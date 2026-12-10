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
//!
//! `valinor-schedule-priors times` runs stage 3 (after stage 2, whose stored results it keeps,
//! and whose table and summary it writes again): each placed pattern's scheduled seconds by hour
//! of the week, with and without dwell, one result per feed (kept by everything stage 2's is, and
//! the dwell cap), and `times-feeds-vN.M.T.csv`, where T is the times' version (`TIMES_VERSION`).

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
use valinor_schedule_priors::times_run::{TimesJobs, time_matched, write_times_table};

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
        #[command(flatten)]
        matching: Matching,
    },
    /// Stage 3: time each placed pattern by hour of the week (runs stage 2 first, keeping its
    /// stored results and writing its table and summary again).
    Times {
        #[command(flatten)]
        stages: Stages,
    },
}

/// What stage 2 reads and where it writes, for `match` and every later stage (each runs stage 2
/// first), so all of them key stage 2's results the same way.
#[derive(clap::Args)]
struct Matching {
    /// A directory of GTFS feeds (`*.gtfs.zip` or `*.zip`).
    #[arg(long)]
    feeds: PathBuf,
    /// The routing tiles: a tarball with its index (`tiles.tar`), read memory-mapped.
    #[arg(long)]
    tiles: PathBuf,
    /// A `valhalla.json` whose `meili` section configures the matcher (the tiles' own).
    #[arg(long)]
    valhalla_json: PathBuf,
    /// Where stage 2's results, table, and summary go, and those of the stages after it.
    #[arg(long)]
    out: PathBuf,
    /// The planet build's date (YYYYMMDD or YYYY-MM-DD), as for `survey`.
    #[arg(long)]
    reference_date: String,
    /// How many shapes to match at once (default: every core).
    #[arg(long)]
    threads: Option<usize>,
    /// Only feeds whose names contain this (repeatable).
    #[arg(long)]
    only: Vec<String>,
}

impl Matching {
    fn config(&self) -> anyhow::Result<MatchConfig> {
        Ok(MatchConfig {
            feeds: self.feeds.clone(),
            tiles: self.tiles.clone(),
            valhalla_json: self.valhalla_json.clone(),
            out: self.out.clone(),
            survey: SurveyOptions {
                reference: reference(&self.reference_date)?,
            },
            threads: self
                .threads
                .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
                .unwrap_or(1),
            only: self.only.clone(),
        })
    }
}

/// What stages 3 and on read and where they write: stage 2's, and how stage 3 runs.
#[derive(clap::Args)]
struct Stages {
    #[command(flatten)]
    matching: Matching,
    /// How many feeds to time at once.
    #[arg(long, default_value_t = 4)]
    jobs: usize,
    /// GiB of memory the feeds being timed may hold, by estimate.
    #[arg(long, default_value_t = 10)]
    memory_budget_gib: u64,
}

impl Stages {
    fn match_config(&self) -> anyhow::Result<MatchConfig> {
        self.matching.config()
    }

    const fn times_jobs(&self) -> TimesJobs {
        TimesJobs {
            jobs: self.jobs,
            memory_budget: self.memory_budget_gib << 30,
        }
    }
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
        Command::Match { matching } => {
            let config = matching.config()?;
            let started = Instant::now();
            let run = run_match(&config).context("match the feeds")?;
            write_match_reports(&config.out, &run).context("write the reports")?;
            info!(
                feeds = run.entries.len(),
                seconds = started.elapsed().as_secs_f32(),
                "done"
            );
        }
        Command::Times { stages } => {
            let config = stages.match_config()?;
            let started = Instant::now();
            let matched = run_match(&config).context("match the feeds")?;
            write_match_reports(&config.out, &matched).context("write stage 2's reports")?;
            let run =
                time_matched(&config, &matched, stages.times_jobs()).context("time the feeds")?;
            write_times_table(&config.out, &run).context("write the table")?;
            info!(
                feeds = run.entries.len(),
                seconds = started.elapsed().as_secs_f32(),
                "done"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stage_reads_stage_2_the_same_way() {
        let config = |command: &'static str| {
            let args = [
                "valinor-schedule-priors",
                command,
                "--feeds",
                "f",
                "--tiles",
                "t",
                "--valhalla-json",
                "v",
                "--out",
                "o",
                "--reference-date",
                "2026-12-05",
                "--only",
                "x",
            ];
            let config = match Cli::try_parse_from(args).expect("parses").command {
                Command::Match { matching } => matching.config(),
                Command::Times { stages } => stages.match_config(),
                Command::Survey { .. } => panic!("not a stage 2 command"),
            };
            format!("{:?}", config.expect("a config"))
        };
        assert_eq!(config("match"), config("times"));
    }
}
