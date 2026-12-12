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
//!
//! `valinor-schedule-priors fit` runs stage 4 (after stages 2 and 3, keeping their stored
//! results): one priors file (`valinor_speed_profile` version 4) from every feed, checked on
//! held-out patterns, with its report, in `--fit-out/<name>/`.
//!
//! `valinor-schedule-priors image` runs stage 5 (after stages 2 to 4, as `fit` runs them): the
//! same fit as one priors file per curve region, each enough on its own, packed in one squashfs
//! image (`priors.sqfs`, or `priors.refused.sqfs` when a check refuses it) and checked, against
//! `--previous` too if given, with stage 4's reports, the feed report, and the checks, in
//! `--image-out/<name>/`.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tracing::info;
use tracing_subscriber::EnvFilter;
use valinor_schedule_priors::SurveyOptions;
use valinor_schedule_priors::constants::{ASSUMED_DWELL_S, FIT_K_CURVE_HOUR_KM};
use valinor_schedule_priors::fit::{BaselineRule, EvidenceUnit, FitOptions, FlatRule};
use valinor_schedule_priors::fit_run::{FitConfig, WrittenAreas, run_fit};
use valinor_schedule_priors::image_run::{ImageConfig, run_image};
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
    /// Stage 4: fit one priors file from every feed (runs stages 2 and 3 first, keeping their
    /// stored results).
    Fit {
        #[command(flatten)]
        stages: Stages,
        /// Where the run's directory goes.
        #[arg(long)]
        fit_out: PathBuf,
        /// The run's directory name (letters, digits, `-`, `_`, `.`).
        #[arg(long)]
        name: String,
        #[command(flatten)]
        fit: FitArgs,
    },
    /// Stage 5: write the fit as one priors file per curve region, pack them in a squashfs
    /// image, and check it (runs stages 2 to 4 first, as `fit` does).
    Image {
        #[command(flatten)]
        stages: Stages,
        /// Where the run's directory goes.
        #[arg(long)]
        image_out: PathBuf,
        /// The run's directory name (letters, digits, `-`, `_`, `.`).
        #[arg(long)]
        name: String,
        /// An earlier image to compare with: its directory (holding `manifest.json`), or its
        /// `.sqfs` file.
        #[arg(long)]
        previous: Option<PathBuf>,
        #[command(flatten)]
        fit: FitArgs,
    },
}

/// How `fit` fits: its options, and which areas the file holds.
#[derive(clap::Args)]
struct FitArgs {
    /// Seconds of dwell taken out per stop inside a stretch (the design's 15; other values
    /// for the dwell check).
    #[arg(long, default_value_t = ASSUMED_DWELL_S)]
    dwell_s: f64,
    /// What evidence is counted in: `pattern_km` (the design's: a timetable repeats one
    /// plan, its trips are not separate measurements), or `trip_km` or `pattern_times`
    /// (for checks).
    #[arg(long, default_value = "pattern_km", value_parser = evidence_unit)]
    evidence: EvidenceUnit,
    /// Give patterns the survey finds flat no weight (the flat-routes check; not the
    /// design's rule).
    #[arg(long)]
    flat_no_weight: bool,
    /// Also write the tiles and districts whose values differ from their region's (for
    /// checks). By default the file holds curves and region values only; tiles and districts
    /// are still fitted and reported.
    #[arg(long)]
    cells: bool,
    /// What a pattern with a light-traffic time of its own takes as its baseline:
    /// `light_over_curve` (the design's: its light time over 1 + depth × its region's curve at
    /// the hours the light time was taken from), or `light` (its light time as it is; for
    /// checks).
    #[arg(long, default_value = "light_over_curve", value_parser = baseline_rule)]
    baseline: BaselineRule,
    /// Evidence at an hour, in pattern-kilometres, before a region's own curve counts as much
    /// as the run's there (other values for checks).
    #[arg(long, default_value_t = FIT_K_CURVE_HOUR_KM)]
    k_curve_hour_km: f64,
}

impl FitArgs {
    /// The fit's options, checked.
    fn options(&self) -> anyhow::Result<FitOptions> {
        let dwell_s = self.dwell_s;
        if !(dwell_s.is_finite() && dwell_s >= 0.0) {
            bail!("--dwell-s {dwell_s} is not a number of seconds");
        }
        let k = self.k_curve_hour_km;
        if !(k.is_finite() && k >= 0.0) {
            bail!("--k-curve-hour-km {k} is not a non-negative number");
        }
        Ok(FitOptions {
            dwell_per_stop_s: dwell_s,
            evidence: self.evidence,
            flat: if self.flat_no_weight {
                FlatRule::NoWeight
            } else {
                FlatRule::Count
            },
            baseline: self.baseline,
            k_curve_hour_km: k,
        })
    }

    fn areas(&self) -> WrittenAreas {
        if self.cells {
            WrittenAreas::RegionsAndCells
        } else {
            WrittenAreas::RegionsOnly
        }
    }
}

fn baseline_rule(name: &str) -> Result<BaselineRule, String> {
    BaselineRule::ALL
        .into_iter()
        .find(|r| r.name() == name)
        .ok_or_else(|| format!("{name:?} is not light or light_over_curve"))
}

fn evidence_unit(name: &str) -> Result<EvidenceUnit, String> {
    EvidenceUnit::ALL
        .into_iter()
        .find(|u| u.name() == name)
        .ok_or_else(|| format!("{name:?} is not trip_km, pattern_km, or pattern_times"))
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

/// What `fit` and `image` fit with, and where the run's directory goes.
fn fit_config(
    stages: &Stages,
    out: PathBuf,
    name: String,
    args: &FitArgs,
) -> anyhow::Result<FitConfig> {
    Ok(FitConfig {
        stages: stages.match_config()?,
        jobs: stages.times_jobs(),
        out,
        name,
        options: args.options()?,
        areas: args.areas(),
    })
}

/// Runs `fit`.
fn fit(stages: &Stages, fit_out: PathBuf, name: String, args: &FitArgs) -> anyhow::Result<()> {
    let config = fit_config(stages, fit_out, name, args)?;
    let started = Instant::now();
    let output = run_fit(&config).context("fit the priors")?;
    info!(
        file = %output.path.display(),
        refused = output.refused,
        held_out_file = ?output.check.file,
        held_out_no_time_of_day = ?output.check.no_time_of_day,
        tiles = output.written.tile_values,
        districts = output.written.district_values,
        seconds = started.elapsed().as_secs_f32(),
        "done"
    );
    Ok(())
}

/// Runs `image`.
fn image(
    stages: &Stages,
    image_out: PathBuf,
    name: String,
    previous: Option<PathBuf>,
    args: &FitArgs,
) -> anyhow::Result<()> {
    let config = ImageConfig {
        fit: fit_config(stages, image_out, name, args)?,
        previous,
    };
    let started = Instant::now();
    let output = run_image(&config).context("write and check the image")?;
    let checks = &output.checks;
    info!(
        image = %output.path.display(),
        tree = %output.tree.display(),
        refused = output.refused,
        bytes = output.bytes,
        regions = checks.files.len(),
        with_rim = checks.files.iter().filter(|f| !f.rim.is_empty()).count(),
        speeds_compared = checks.self_sufficiency.compared,
        speeds_differing = checks.self_sufficiency.mismatches,
        held_out_files = ?checks.held_out.file,
        held_out_no_time_of_day = ?checks.held_out.no_time_of_day,
        previous = %checks
            .previous
            .flagged()
            .map_or_else(|| "none given".to_owned(), |n| format!("{n} flagged")),
        seconds = started.elapsed().as_secs_f32(),
        "done"
    );
    Ok(())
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
        Command::Fit {
            stages,
            fit_out,
            name,
            fit: args,
        } => fit(&stages, fit_out, name, &args)?,
        Command::Image {
            stages,
            image_out,
            name,
            previous,
            fit: args,
        } => image(&stages, image_out, name, previous, &args)?,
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

    /// The arguments every stage after the survey reads, for stage 2.
    const STAGE_2: [&str; 12] = [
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

    #[test]
    fn every_stage_reads_stage_2_the_same_way() {
        let config = |command: &'static str, extra: &[&'static str]| {
            let mut args = vec!["valinor-schedule-priors", command];
            args.extend(STAGE_2);
            args.extend_from_slice(extra);
            let config = match Cli::try_parse_from(args).expect("parses").command {
                Command::Match { matching } => matching.config(),
                Command::Times { stages }
                | Command::Fit { stages, .. }
                | Command::Image { stages, .. } => stages.match_config(),
                Command::Survey { .. } => panic!("not a stage 2 command"),
            };
            format!("{:?}", config.expect("a config"))
        };
        let matched = config("match", &[]);
        assert_eq!(matched, config("times", &[]));
        assert_eq!(matched, config("fit", &["--fit-out", "x", "--name", "n"]));
        assert_eq!(
            matched,
            config("image", &["--image-out", "x", "--name", "n"])
        );
    }

    #[test]
    fn image_takes_what_fit_takes_and_a_previous_image() {
        let parse = |command: &'static str, extra: &[&'static str]| {
            let mut args = vec!["valinor-schedule-priors", command];
            args.extend(STAGE_2);
            args.extend_from_slice(extra);
            Cli::try_parse_from(args)
        };
        let options = ["--dwell-s", "30", "--evidence", "trip_km", "--cells"];
        let fit_args =
            |args: &FitArgs| format!("{:?} {:?}", args.options().expect("options"), args.areas());
        let mut fit_extra = vec!["--fit-out", "x", "--name", "n"];
        fit_extra.extend(options);
        let fitted = match parse("fit", &fit_extra).expect("parses").command {
            Command::Fit { fit, .. } => fit_args(&fit),
            _ => panic!("not fit"),
        };
        let mut image_extra = vec!["--image-out", "x", "--name", "n", "--previous", "p.sqfs"];
        image_extra.extend(options);
        match parse("image", &image_extra).expect("parses").command {
            Command::Image {
                image_out,
                name,
                previous,
                fit,
                ..
            } => {
                assert_eq!(fit_args(&fit), fitted);
                assert_eq!(
                    (image_out, name, previous),
                    (
                        PathBuf::from("x"),
                        "n".to_owned(),
                        Some(PathBuf::from("p.sqfs"))
                    )
                );
            }
            _ => panic!("not image"),
        }
        // `--previous` is optional; `--image-out` is not, and `--fit-out` isn't `image`'s.
        assert!(parse("image", &["--image-out", "x", "--name", "n"]).is_ok());
        assert!(parse("image", &["--name", "n"]).is_err());
        assert!(parse("image", &["--fit-out", "x", "--name", "n"]).is_err());
    }

    #[test]
    fn fit_counts_evidence_in_pattern_kilometres_by_default() {
        let args = |extra: &[&'static str]| {
            let mut args: Vec<&'static str> = vec!["valinor-schedule-priors", "fit"];
            args.extend(STAGE_2);
            args.extend_from_slice(&["--fit-out", "x", "--name", "n"]);
            args.extend_from_slice(extra);
            args
        };
        let evidence = |extra: &[&'static str]| match Cli::try_parse_from(args(extra))
            .expect("parses")
            .command
        {
            Command::Fit { fit, .. } => fit.evidence,
            _ => panic!("not fit"),
        };
        assert_eq!(evidence(&[]), EvidenceUnit::PatternKm);
        assert_eq!(evidence(&["--evidence", "trip_km"]), EvidenceUnit::TripKm);
        assert_eq!(
            evidence(&["--evidence", "pattern_times"]),
            EvidenceUnit::PatternTimes
        );
        // The baseline rule and the curve's k default to the design's.
        let checks = |extra: &[&'static str]| match Cli::try_parse_from(args(extra))
            .expect("parses")
            .command
        {
            Command::Fit { fit, .. } => (fit.baseline, fit.k_curve_hour_km),
            _ => panic!("not fit"),
        };
        assert_eq!(
            checks(&[]),
            (BaselineRule::LightOverCurve, FIT_K_CURVE_HOUR_KM)
        );
        assert_eq!(
            checks(&["--baseline", "light", "--k-curve-hour-km", "50"]),
            (BaselineRule::Light, 50.0)
        );
        assert!(Cli::try_parse_from(args(&["--baseline", "night"])).is_err());
    }
}
