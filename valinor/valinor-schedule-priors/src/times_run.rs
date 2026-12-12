//! The stage 3 run: every feed stage 2 placed, timed by hour of the week.
//!
//! It runs stage 2 first ([`run_match`], which keeps every feed's stored result unless something
//! it depends on changed, or a failure in it may not recur), so the two always agree on the
//! tiles, the matcher's settings, and the reference date. Then, per feed:
//!
//! - **A feed cannot fail the run.** A feed stage 2 couldn't match, that can't be read again, or
//!   that panics while being timed gets a result saying why.
//! - **Results are kept per feed, keyed by everything they depend on:** the survey's, stage 2's,
//!   and this stage's versions, the tiles' build identity, the matcher's settings, the reference
//!   date, the feed's SHA-256, and the dwell cap ([`DWELL_CAP_SHARE`]; the dwell assumed a stop
//!   is the survey's too, and [`SURVEY_VERSION`] covers it). All but the cap are in the result's
//!   path, and all are checked in the result, so a rerun times only what changed. Times from a
//!   stage 2 result that will be matched again
//!   ([`FeedMatch::settled`](crate::matching::FeedMatch::settled)) are not kept: that match may
//!   place more. Nor is a failure that may not happen again
//!   ([`FeedError::may_not_recur`]): the feed is timed again.
//! - **Deterministic.** Results hold nothing about the run, and every list is in a fixed order.
//!
//! The memory budget: timing a feed holds its bus stop times and its shapes' points, so its
//! memory is about the size of its uncompressed `stop_times.txt` and `shapes.txt`. Each feed
//! reserves that much of the budget (all of it, for a feed larger than the budget) before it is
//! read, and the largest feeds start first. Stage 2's results for every feed, held for the run,
//! are outside the budget.

use std::collections::HashMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use valinor_gtfs::ZipSource;

use crate::constants::{DWELL_CAP_SHARE, MATCH_VERSION, SURVEY_VERSION, TIMES_VERSION};
use crate::error::{FeedError, RunError};
use crate::feed::read_feed_with_shapes;
use crate::match_run::{MatchConfig, MatchOutcome, MatchResult, MatchRun, run_match};
use crate::run::{Budget, in_parallel, list_feeds, memory_estimate, write_atomically};
use crate::time::Day;
use crate::times::{FeedTimes, time_feed};

/// The files of a feed stage 3 holds, by estimate: its bus stop times and its shapes' points.
const TIMES_HOLD: &[&str] = &["stop_times.txt", "shapes.txt"];

/// How stage 3 runs: how many feeds it times at once, and the memory they may hold.
#[derive(Clone, Copy, Debug)]
pub struct TimesJobs {
    /// Feeds timed at once.
    pub jobs: usize,
    /// Bytes of memory the feeds being timed may hold, by estimate (see the module
    /// documentation).
    pub memory_budget: u64,
}

/// A feed's stage 3 result, as stored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimesResult {
    pub survey_version: u32,
    pub match_version: u32,
    pub times_version: u32,
    pub reference_date: Day,
    pub sha256: String,
    pub tiles: String,
    pub settings: String,
    /// The dwell cap the result's times without dwell were taken with.
    pub dwell_cap_share: f64,
    #[serde(flatten)]
    pub outcome: TimesOutcome,
}

/// A feed's placements timed, or why they weren't.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TimesOutcome {
    Timed(Box<FeedTimes>),
    Failed { kind: String, message: String },
}

/// A feed of the run: its name, and its stage 2 and stage 3 results.
#[derive(Clone, Debug)]
pub struct TimesEntry {
    pub name: String,
    pub matched: MatchResult,
    pub times: TimesResult,
    /// For a feed with the same contents as one earlier in name order: that feed (whose results
    /// these are; it is left out of every count).
    pub duplicate_of: Option<String>,
}

/// What a run timed, against which tiles and settings.
#[derive(Clone, Debug)]
pub struct TimesRun {
    pub entries: Vec<TimesEntry>,
    pub tiles: String,
    pub settings: String,
}

/// Where a feed's result is kept.
fn result_path(out: &Path, matched: &MatchResult) -> PathBuf {
    out.join("results")
        .join(format!(
            "times-v{SURVEY_VERSION}.{MATCH_VERSION}.{TIMES_VERSION}"
        ))
        .join(format!("{}-{}", matched.tiles, matched.settings))
        .join(matched.reference_date.to_string())
        .join(format!("{}.json", matched.sha256))
}

/// The result stage 3 would make for this stage 2 result, before its outcome.
fn header(matched: &MatchResult, outcome: TimesOutcome) -> TimesResult {
    TimesResult {
        survey_version: SURVEY_VERSION,
        match_version: MATCH_VERSION,
        times_version: TIMES_VERSION,
        reference_date: matched.reference_date,
        sha256: matched.sha256.clone(),
        tiles: matched.tiles.clone(),
        settings: matched.settings.clone(),
        dwell_cap_share: DWELL_CAP_SHARE,
        outcome,
    }
}

/// Whether a stored result is for exactly this stage 2 result and this dwell cap.
fn is_for(result: &TimesResult, matched: &MatchResult) -> bool {
    result.survey_version == SURVEY_VERSION
        && result.match_version == MATCH_VERSION
        && result.times_version == TIMES_VERSION
        && result.reference_date == matched.reference_date
        && result.sha256 == matched.sha256
        && result.tiles == matched.tiles
        && result.settings == matched.settings
        && result.dwell_cap_share.to_bits() == DWELL_CAP_SHARE.to_bits()
}

/// Whether times from this stage 2 result are kept: it placed the feed, and matching again would
/// place it the same way (no shape failed in a way that may not recur).
fn keeps(matched: &MatchResult) -> bool {
    matches!(&matched.outcome, MatchOutcome::Matched(feed_match) if feed_match.settled())
}

/// A stored result for this stage 2 result, if there is one (checked, not just found), times
/// from it are kept ([`keeps`]), and it isn't a failure that may not happen again
/// ([`FeedError::may_not_recur`]).
fn cached(path: &Path, matched: &MatchResult) -> Option<TimesResult> {
    if !keeps(matched) {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let result: TimesResult = serde_json::from_slice(&bytes).ok()?;
    let settled = match &result.outcome {
        TimesOutcome::Timed(_) => true,
        TimesOutcome::Failed { kind, .. } => !FeedError::may_not_recur(kind),
    };
    (is_for(&result, matched) && settled).then_some(result)
}

/// Times one feed, catching a panic as a failure.
fn time_one(path: &Path, matched: &MatchResult) -> TimesOutcome {
    let MatchOutcome::Matched(feed_match) = &matched.outcome else {
        return TimesOutcome::Failed {
            kind: "not_matched".to_owned(),
            message: "stage 2 has no placements for the feed".to_owned(),
        };
    };
    let reference = matched.reference_date;
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let mut source =
            ZipSource::from_path(path).map_err(|error| FeedError::Archive(error.to_string()))?;
        let (feed, shapes) = read_feed_with_shapes(&mut source)?;
        Ok::<_, FeedError>(time_feed(
            &feed,
            &shapes,
            crate::survey::SurveyOptions { reference },
            &feed_match.placed,
        ))
    }));
    let result = caught.unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".to_owned());
        Err(FeedError::Panic(message))
    });
    match result {
        Ok(times) => TimesOutcome::Timed(Box::new(times)),
        Err(error) => TimesOutcome::Failed {
            kind: error.kind().to_owned(),
            message: error.to_string(),
        },
    }
}

/// Runs stage 2 (keeping stored results), then times every feed it placed ([`time_matched`]).
///
/// # Errors
///
/// As [`run_match`] and [`time_matched`].
pub fn run_times(config: &MatchConfig, jobs: TimesJobs) -> Result<TimesRun, RunError> {
    let matched = run_match(config)?;
    time_matched(config, &matched, jobs)
}

/// Times every feed of a stage 2 run (or finds its stored result), as `jobs` says, returning
/// them in name order.
///
/// `matched` must be [`run_match`]'s run for the same `config`: the caller runs stage 2 itself
/// to write its reports too.
///
/// # Errors
///
/// If the feeds can't be listed again, or a result can't be written. No feed's contents can fail
/// the run.
pub fn time_matched(
    config: &MatchConfig,
    matched: &MatchRun,
    jobs: TimesJobs,
) -> Result<TimesRun, RunError> {
    let paths: HashMap<String, PathBuf> = list_feeds(&config.feeds, &config.only)?
        .into_iter()
        .map(|f| (f.name, f.path))
        .collect();
    let budget = Budget::new(jobs.memory_budget);
    // Largest first, so the long feeds overlap the many short ones.
    let mut to_time: Vec<usize> = (0..matched.entries.len())
        .filter(|&i| matched.entries[i].duplicate_of.is_none())
        .collect();
    to_time.sort_by(|&a, &b| {
        let bytes = |i: usize| matched.entries[i].result.bytes;
        bytes(b).cmp(&bytes(a)).then(a.cmp(&b))
    });
    let timed = in_parallel(matched.entries.len(), to_time, jobs.jobs, |index| {
        let entry = &matched.entries[index];
        let result_at = result_path(&config.out, &entry.result);
        if let Some(result) = cached(&result_at, &entry.result) {
            info!(feed = entry.name, "unchanged; keeping its times");
            return Ok(result);
        }
        let started = Instant::now();
        let outcome = match paths.get(&entry.name) {
            Some(path) => {
                let reserved = budget.reserve(memory_estimate(path, TIMES_HOLD));
                let outcome = time_one(path, &entry.result);
                budget.release(reserved);
                outcome
            }
            None => TimesOutcome::Failed {
                kind: "io".to_owned(),
                message: "the feed is no longer in the directory".to_owned(),
            },
        };
        match &outcome {
            TimesOutcome::Timed(times) => info!(
                feed = entry.name,
                seconds = started.elapsed().as_secs_f32(),
                placements = times.summary.placements_timed,
                "timed"
            ),
            TimesOutcome::Failed { message, .. } => {
                warn!(feed = entry.name, message, "not timed");
            }
        }
        let result = header(&entry.result, outcome);
        // A feed stage 2 couldn't match has nothing to keep (stage 2 keeps why), and one stage 2
        // will match again next run may place more then.
        if keeps(&entry.result) {
            let json = serde_json::to_vec(&result).map_err(|source| RunError::Encode {
                path: result_at.clone(),
                source,
            })?;
            write_atomically(&result_at, &json)?;
        }
        Ok(result)
    });
    let mut by_name: HashMap<&str, TimesResult> = HashMap::new();
    let mut entries = Vec::with_capacity(matched.entries.len());
    for (entry, result) in matched.entries.iter().zip(timed) {
        if let Some(result) = result {
            by_name.insert(entry.name.as_str(), result?);
        }
    }
    for entry in &matched.entries {
        let source = entry.duplicate_of.as_deref().unwrap_or(&entry.name);
        if let Some(times) = by_name.get(source) {
            entries.push(TimesEntry {
                name: entry.name.clone(),
                matched: entry.result.clone(),
                times: times.clone(),
                duplicate_of: entry.duplicate_of.clone(),
            });
        }
    }
    Ok(TimesRun {
        entries,
        tiles: matched.tiles.clone(),
        settings: matched.settings.clone(),
    })
}

/// Writes `times-feeds-v{versions}.csv`: one row per feed, what stage 3 timed.
///
/// # Errors
///
/// If the table can't be written.
pub fn write_times_table(out: &Path, run: &TimesRun) -> Result<(), RunError> {
    let path = out.join(format!(
        "times-feeds-v{SURVEY_VERSION}.{MATCH_VERSION}.{TIMES_VERSION}.csv"
    ));
    let error = |source| RunError::Table {
        path: path.clone(),
        source,
    };
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record([
            "feed",
            "duplicate_of",
            "status",
            "placements",
            "placements_timed",
            "stretches_timed",
            "trip_dates",
            "stretches_without_shape",
            "stretches_not_placed",
            "stretches_without_time",
            "stretches_without_dates",
            "stretches_too_slow",
            "dwell_capped",
            "window_weeks",
            "message",
        ])
        .map_err(error)?;
    for entry in &run.entries {
        let duplicate = entry.duplicate_of.clone().unwrap_or_default();
        let row: Vec<String> = match &entry.times.outcome {
            TimesOutcome::Timed(t) => {
                let s = &t.summary;
                vec![
                    entry.name.clone(),
                    duplicate,
                    "timed".to_owned(),
                    s.placements.to_string(),
                    s.placements_timed.to_string(),
                    s.stretches_timed.to_string(),
                    s.trip_dates.to_string(),
                    s.stretches_without_shape.to_string(),
                    s.stretches_not_placed.to_string(),
                    s.stretches_without_time.to_string(),
                    s.stretches_without_dates.to_string(),
                    s.stretches_too_slow.to_string(),
                    s.dwell_capped.to_string(),
                    format!("{:.4}", t.window_weeks),
                    String::new(),
                ]
            }
            TimesOutcome::Failed { kind, message } => {
                let mut row = vec![entry.name.clone(), duplicate, kind.clone()];
                row.extend(core::iter::repeat_n(String::new(), 11));
                row.push(message.clone());
                row
            }
        };
        writer.write_record(&row).map_err(error)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|e| error(csv::Error::from(e.into_error())))?;
    write_atomically(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matched() -> MatchResult {
        MatchResult {
            survey_version: SURVEY_VERSION,
            match_version: MATCH_VERSION,
            reference_date: Day(20_000),
            sha256: "f00d".to_owned(),
            bytes: 1,
            tiles: "build0001-aa".to_owned(),
            settings: "s1".to_owned(),
            outcome: MatchOutcome::Matched(Box::default()),
        }
    }

    #[test]
    fn a_stored_result_is_kept_only_for_its_own_stage_2_result() {
        let out = tempfile::tempdir().expect("a temporary directory");
        let m = matched();
        let path = result_path(out.path(), &m);
        assert_eq!(
            path,
            out.path().join(format!(
                "results/times-v{SURVEY_VERSION}.{MATCH_VERSION}.{TIMES_VERSION}/build0001-aa-s1/\
                 2024-10-04/f00d.json"
            ))
        );
        let result = header(&m, TimesOutcome::Timed(Box::default()));
        write_atomically(&path, &serde_json::to_vec(&result).expect("encodes")).expect("written");
        assert!(cached(&path, &m).is_some());
        // Any part of the key changed: timed again.
        let changes: [fn(&mut MatchResult); 4] = [
            |m| m.tiles = "build0002-aa".to_owned(),
            |m| m.settings = "s2".to_owned(),
            |m| m.reference_date = Day(20_007),
            |m| m.sha256 = "beef".to_owned(),
        ];
        for change in changes {
            let mut other = matched();
            change(&mut other);
            assert!(cached(&path, &other).is_none());
        }
        // Another dwell cap: timed again.
        let mut stale = result.clone();
        stale.dwell_cap_share = 0.25;
        assert!(!is_for(&stale, &m));
        // A stage 2 result with a shape that panicked, which stage 2 matches again next run (and
        // may then place more): timed again too.
        let mut unsettled = crate::matching::FeedMatch::default();
        unsettled.shapes.push(crate::matching::ShapeRecord {
            shape_id: "s".to_owned(),
            trips: 1,
            weekly_runs: 1.0,
            status: crate::matching::ShapeStatus::Failed,
            problems: Vec::new(),
            error: Some("internal error: x".to_owned()),
            error_kind: Some("internal_error".to_owned()),
            points: 0,
            matched: 0,
            interpolated: 0,
            unmatched: 0,
            discontinuities: 0,
            shape_length_m: 0.0,
            path_length_m: 0.0,
            offset_p50_m: 0.0,
            offset_p95_m: 0.0,
            offset_max_m: 0.0,
        });
        let mut other = matched();
        other.outcome = MatchOutcome::Matched(Box::new(unsettled));
        assert!(cached(&path, &other).is_none());
    }

    #[test]
    fn a_failure_that_may_not_recur_is_timed_again() {
        let out = tempfile::tempdir().expect("a temporary directory");
        let m = matched();
        let path = result_path(out.path(), &m);
        let stored = |kind: &str| {
            let failed = TimesOutcome::Failed {
                kind: kind.to_owned(),
                message: "x".to_owned(),
            };
            let json = serde_json::to_vec(&header(&m, failed)).expect("encodes");
            write_atomically(&path, &json).expect("written");
        };
        for kind in ["io", "archive", "internal_error"] {
            stored(kind);
            assert!(cached(&path, &m).is_none(), "{kind}");
        }
        // The feed's own fault happens again to the same bytes: kept.
        stored("missing_column");
        assert!(cached(&path, &m).is_some());
    }

    #[test]
    fn a_feed_stage_2_could_not_match_is_not_timed() {
        let mut m = matched();
        m.outcome = MatchOutcome::Failed {
            kind: "io".to_owned(),
            message: "x".to_owned(),
        };
        let outcome = time_one(Path::new("/nonexistent.zip"), &m);
        assert!(matches!(outcome, TimesOutcome::Failed { kind, .. } if kind == "not_matched"));
        // A feed that can't be read fails alone.
        let outcome = time_one(Path::new("/nonexistent.zip"), &matched());
        assert!(matches!(outcome, TimesOutcome::Failed { .. }));
    }
}
