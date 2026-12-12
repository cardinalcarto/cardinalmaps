//! The planet run: every feed of a directory, surveyed in parallel within a memory budget.
//!
//! - **A feed cannot fail the run.** A feed that can't be read gets a result saying why;
//!   a panic while surveying one is caught and reported the same way.
//! - **Results are kept per feed, keyed by the feed file's SHA-256,** the survey's version
//!   ([`SURVEY_VERSION`]), and the reference date (which sets the survey window, and so every
//!   weekly count, light time, and verdict), so a rerun surveys only feeds that changed, and a
//!   run for another date surveys every feed again. A failure the same bytes might not repeat
//!   (reading the archive, or a panic) is stored but not kept: the next run tries again.
//! - **Deterministic.** Results hold nothing about the run (no times, no paths), and the
//!   combined tables are written in feed name order.
//!
//! The memory budget: a feed's survey holds its bus stop times, so its memory is about the
//! size of its uncompressed `stop_times.txt`. Each survey reserves that much of the budget
//! (all of it, for a feed larger than the budget) before it starts, and the largest feeds
//! start first.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use valinor_gtfs::ZipSource;
use zip::ZipArchive;

use crate::constants::SURVEY_VERSION;
use crate::error::{FeedError, RunError};
use crate::survey::{FeedSurvey, SurveyOptions, survey_feed};
use crate::time::Day;

/// What a planet run needs.
#[derive(Clone, Debug)]
pub struct RunConfig {
    /// A directory of feeds (`*.zip`; symbolic links are followed).
    pub feeds: PathBuf,
    /// Where results, tables, and the summary go.
    pub out: PathBuf,
    pub options: SurveyOptions,
    /// How many feeds to survey at once.
    pub jobs: usize,
    /// Bytes of memory the surveys running at once may hold, by estimate.
    pub memory_budget: u64,
    /// Survey only feeds whose names contain one of these (for trying the job on a few).
    pub only: Vec<String>,
}

/// A feed's result, as stored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeedResult {
    pub survey_version: u32,
    /// The reference date the feed was surveyed for ([`SurveyOptions::reference`]).
    pub reference_date: Day,
    pub sha256: String,
    pub bytes: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// A feed's survey, or why there is none.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Surveyed(Box<FeedSurvey>),
    Failed { kind: String, message: String },
}

/// A feed of the run: its name, and its result.
#[derive(Clone, Debug)]
pub struct FeedEntry {
    /// The file name without `.gtfs.zip` (or `.zip`).
    pub name: String,
    pub result: FeedResult,
    /// For a feed whose contents are those of a feed earlier in name order: that feed.
    /// Its result is that feed's, and it is left out of every count.
    pub duplicate_of: Option<String>,
}

/// A feed file found in the directory.
#[derive(Clone, Debug)]
pub(crate) struct FeedFile {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) bytes: u64,
}

/// Lists the feeds in a directory, sorted by name.
pub(crate) fn list_feeds(directory: &Path, only: &[String]) -> Result<Vec<FeedFile>, RunError> {
    let error = |source| RunError::ListFeeds {
        path: directory.to_owned(),
        source,
    };
    let mut feeds = Vec::new();
    for entry in fs::read_dir(directory).map_err(error)? {
        let entry = entry.map_err(error)?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = file_name
            .strip_suffix(".gtfs.zip")
            .or_else(|| file_name.strip_suffix(".zip"))
        else {
            continue;
        };
        if !only.is_empty() && !only.iter().any(|o| name.contains(o.as_str())) {
            continue;
        }
        // Follows symbolic links; a broken link is a feed that fails to read.
        let bytes = fs::metadata(entry.path()).map_or(0, |m| m.len());
        feeds.push(FeedFile {
            name: name.to_owned(),
            path: entry.path(),
            bytes,
        });
    }
    feeds.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(feeds)
}

/// The SHA-256 of a file, in hex.
pub(crate) fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut reader = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// The files of a feed the survey holds, by estimate: its bus stop times.
const SURVEY_HOLDS: &[&str] = &["stop_times.txt"];

/// The estimated memory of reading a feed with `files` held: their uncompressed sizes, plus a
/// floor. The survey holds a feed's `stop_times.txt` ([`SURVEY_HOLDS`]).
///
/// Just the floor for a feed that can't be read as an archive, including one that makes the
/// archive reader panic: this reads the feed before the stage's own `catch_unwind`, and the
/// stage then reports why the feed can't be read.
pub(crate) fn memory_estimate(path: &Path, files: &[&str]) -> u64 {
    const FLOOR: u64 = 64 << 20;
    let held = catch_unwind(|| uncompressed_size(path, files))
        .ok()
        .flatten()
        .unwrap_or(0);
    held.saturating_add(FLOOR)
}

/// The uncompressed size of a feed's `files`, as its archive's directory says (for each, the
/// largest entry whose name ends with it).
fn uncompressed_size(path: &Path, files: &[&str]) -> Option<u64> {
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(BufReader::new(file)).ok()?;
    let mut sizes = vec![0_u64; files.len()];
    for index in 0..archive.len() {
        if let Ok(entry) = archive.by_index_raw(index)
            && let Ok(name) = entry.name()
        {
            for (file, size) in files.iter().zip(&mut sizes) {
                if name.ends_with(file) {
                    *size = (*size).max(entry.size());
                }
            }
        }
    }
    Some(sizes.iter().fold(0, |sum, &size| sum.saturating_add(size)))
}

/// A budget of memory, reserved and released by the feeds a stage reads at once.
pub(crate) struct Budget {
    free: Mutex<u64>,
    released: Condvar,
    total: u64,
}

impl Budget {
    /// A budget of `total` bytes, all free.
    pub(crate) const fn new(total: u64) -> Self {
        Self {
            free: Mutex::new(total),
            released: Condvar::new(),
            total,
        }
    }

    /// Waits until `amount` is free (all of the budget, for more than it), and takes it,
    /// returning what was taken.
    pub(crate) fn reserve(&self, amount: u64) -> u64 {
        let amount = amount.min(self.total);
        let mut free = self
            .free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *free < amount {
            free = self
                .released
                .wait(free)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *free -= amount;
        amount
    }

    /// Gives back what [`Self::reserve`] took.
    pub(crate) fn release(&self, amount: u64) {
        let mut free = self
            .free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *free += amount;
        self.released.notify_all();
    }
}

/// Where a feed's result is kept: by the survey's version, the reference date, and the feed's
/// hash.
fn result_path(out: &Path, reference: Day, sha256: &str) -> PathBuf {
    out.join("results")
        .join(format!("v{SURVEY_VERSION}"))
        .join(reference.to_string())
        .join(format!("{sha256}.json"))
}

/// Numbers temporary files apart.
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// Writes a file whole, so a run that stops never leaves a partial one under its name.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), RunError> {
    let error = |source| RunError::Write {
        path: path.to_owned(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(error)?;
    }
    // Two feeds with the same contents may finish at once; each writes its own temporary.
    let unique = TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("{}.{unique}.partial", std::process::id()));
    let mut file = File::create(&temporary).map_err(error)?;
    file.write_all(bytes).map_err(error)?;
    file.sync_all().map_err(error)?;
    fs::rename(&temporary, path).map_err(error)
}

/// A stored result, if there is one from this version of the survey, for this reference date
/// and feed.
///
/// The path already names all three; the result is checked too, so a file copied or renamed
/// into the wrong place is surveyed again rather than trusted. A failure that may not happen
/// again ([`FeedError::may_not_recur`]) is surveyed again too.
fn cached(path: &Path, reference: Day, sha256: &str) -> Option<FeedResult> {
    let bytes = fs::read(path).ok()?;
    let result: FeedResult = serde_json::from_slice(&bytes).ok()?;
    let settled = match &result.outcome {
        Outcome::Surveyed(_) => true,
        Outcome::Failed { kind, .. } => !FeedError::may_not_recur(kind),
    };
    (result.survey_version == SURVEY_VERSION
        && result.reference_date == reference
        && result.sha256 == sha256
        && settled)
        .then_some(result)
}

/// Surveys one feed, catching a panic as a failure.
fn survey_one(path: &Path, options: SurveyOptions) -> Outcome {
    let surveyed = catch_unwind(AssertUnwindSafe(|| {
        let mut source =
            ZipSource::from_path(path).map_err(|error| FeedError::Archive(error.to_string()))?;
        survey_feed(&mut source, options)
    }));
    let result = surveyed.unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".to_owned());
        Err(FeedError::Panic(message))
    });
    match result {
        Ok(survey) => Outcome::Surveyed(Box::new(survey)),
        Err(error) => Outcome::Failed {
            kind: error.kind().to_owned(),
            message: error.to_string(),
        },
    }
}

/// A failed result for a feed whose file can't be read, so has no hash to key a result by.
fn unreadable(file: &FeedFile, reference: Day, error: std::io::Error) -> FeedResult {
    warn!(feed = file.name, %error, "can't read the feed");
    FeedResult {
        survey_version: SURVEY_VERSION,
        reference_date: reference,
        sha256: String::new(),
        bytes: file.bytes,
        outcome: Outcome::Failed {
            kind: "io".to_owned(),
            message: FeedError::Io(error).to_string(),
        },
    }
}

/// Surveys (or finds the stored result of) one feed by its hash, and stores the result.
fn process(
    file: &FeedFile,
    sha256: &str,
    config: &RunConfig,
    budget: &Budget,
) -> Result<FeedResult, RunError> {
    let reference = config.options.reference;
    let path = result_path(&config.out, reference, sha256);
    if let Some(result) = cached(&path, reference, sha256) {
        info!(feed = file.name, "unchanged; keeping its result");
        return Ok(result);
    }
    let reserved = budget.reserve(memory_estimate(&file.path, SURVEY_HOLDS));
    let started = Instant::now();
    let outcome = survey_one(&file.path, config.options);
    budget.release(reserved);
    match &outcome {
        Outcome::Surveyed(survey) => info!(
            feed = file.name,
            seconds = started.elapsed().as_secs_f32(),
            passes = survey.verdict.passes,
            "surveyed"
        ),
        Outcome::Failed { message, .. } => warn!(
            feed = file.name,
            seconds = started.elapsed().as_secs_f32(),
            message,
            "failed"
        ),
    }
    let result = FeedResult {
        survey_version: SURVEY_VERSION,
        reference_date: reference,
        sha256: sha256.to_owned(),
        bytes: file.bytes,
        outcome,
    };
    let json = serde_json::to_vec(&result).map_err(|source| RunError::Encode {
        path: path.clone(),
        source,
    })?;
    write_atomically(&path, &json)?;
    Ok(result)
}

/// Runs `work` on each index of `order` with `jobs` threads, returning results by index.
pub(crate) fn in_parallel<T: Send>(
    count: usize,
    order: Vec<usize>,
    jobs: usize,
    work: impl Fn(usize) -> T + Sync,
) -> Vec<Option<T>> {
    let queue = Mutex::new(order.into_iter());
    let results: Mutex<Vec<Option<T>>> = Mutex::new((0..count).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1) {
            scope.spawn(|| {
                loop {
                    let next = queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .next();
                    let Some(index) = next else {
                        break;
                    };
                    let result = work(index);
                    results
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)[index] = Some(result);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Surveys every feed, returning them in name order.
///
/// Feeds are hashed first. A feed whose contents are byte for byte those of a feed earlier in
/// name order is not surveyed again: it is listed as a duplicate of that feed, so its evidence
/// is not counted twice.
///
/// # Errors
///
/// If the directory can't be listed, holds no feeds, or a result can't be written.
/// No feed's contents can fail the run.
pub fn run(config: &RunConfig) -> Result<Vec<FeedEntry>, RunError> {
    let files = list_feeds(&config.feeds, &config.only)?;
    if files.is_empty() {
        return Err(RunError::NoFeeds(config.feeds.clone()));
    }
    info!(feeds = files.len(), "hashing");
    let hashes = in_parallel(
        files.len(),
        (0..files.len()).collect(),
        config.jobs,
        |index| sha256_of(&files[index].path),
    );
    // The first feed in name order with each hash is surveyed; the rest are its duplicates.
    let mut first_with: HashMap<String, usize> = HashMap::new();
    let mut original: Vec<Option<usize>> = vec![None; files.len()];
    for (index, hash) in hashes.iter().enumerate() {
        if let Some(Ok(hash)) = hash {
            match first_with.get(hash) {
                Some(&first) => original[index] = Some(first),
                None => {
                    first_with.insert(hash.clone(), index);
                }
            }
        }
    }
    let budget = Budget::new(config.memory_budget);
    // Largest first, so the long surveys overlap the many short ones.
    let mut order: Vec<usize> = (0..files.len())
        .filter(|&index| original[index].is_none())
        .collect();
    order.sort_by(|&a, &b| files[b].bytes.cmp(&files[a].bytes).then(a.cmp(&b)));
    info!(feeds = order.len(), "surveying");
    let results = in_parallel(files.len(), order, config.jobs, |index| {
        match hashes[index].as_ref() {
            Some(Ok(sha256)) => process(&files[index], sha256, config, &budget),
            Some(Err(error)) => Ok(unreadable(
                &files[index],
                config.options.reference,
                std::io::Error::new(error.kind(), error.to_string()),
            )),
            None => Ok(unreadable(
                &files[index],
                config.options.reference,
                std::io::Error::other("not hashed"),
            )),
        }
    });
    let mut surveyed: Vec<Option<FeedResult>> = Vec::with_capacity(files.len());
    for result in results {
        surveyed.push(result.transpose()?);
    }
    let mut entries = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let (result, duplicate_of) = match original[index] {
            Some(first) => (surveyed[first].clone(), Some(files[first].name.clone())),
            None => (surveyed[index].clone(), None),
        };
        // Every surveyed index was taken from the queue by a worker that ran to completion.
        let Some(result) = result else {
            continue;
        };
        entries.push(FeedEntry {
            name: file.name.clone(),
            result,
            duplicate_of,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_clamps_large_reservations() {
        let budget = Budget::new(100);
        let reserved = budget.reserve(1_000);
        assert_eq!(reserved, 100);
        budget.release(reserved);
        assert_eq!(budget.reserve(30), 30);
    }

    #[test]
    fn a_result_reads_back_as_written() {
        let mut survey = FeedSurvey::default();
        survey.stretches.metres.add(1_234.0, 3);
        survey.calendar_span = Some((crate::time::Day(20_000), crate::time::Day(20_100)));
        survey.timepoint_mode = Some(crate::timepoints::TimepointMode::Column);
        survey.variation.weekday_curve = vec![Some(1.0), None];
        let result = FeedResult {
            survey_version: SURVEY_VERSION,
            reference_date: crate::time::Day(20_000),
            sha256: "ab".to_owned(),
            bytes: 1,
            outcome: Outcome::Surveyed(Box::new(survey)),
        };
        let json = serde_json::to_string(&result).expect("encodes");
        let back: FeedResult = serde_json::from_str(&json).expect("decodes");
        assert_eq!(serde_json::to_string(&back).expect("encodes"), json);
    }

    #[test]
    fn a_broken_feed_is_a_result() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("xx-broken.gtfs.zip");
        fs::write(&path, b"not a zip").expect("written");
        let outcome = survey_one(
            &path,
            SurveyOptions {
                reference: crate::time::Day(20_000),
            },
        );
        assert!(matches!(outcome, Outcome::Failed { ref kind, .. } if kind == "archive"));
    }
    #[test]
    fn byte_identical_feeds_are_surveyed_once() {
        let feeds = tempfile::tempdir().expect("a temporary directory");
        let out = tempfile::tempdir().expect("a temporary directory");
        for (name, bytes) in [
            ("b-copy.zip", &b"not a zip"[..]),
            ("a-first.zip", b"not a zip"),
            ("c-other.zip", b"also not a zip"),
        ] {
            fs::write(feeds.path().join(name), bytes).expect("written");
        }
        let config = RunConfig {
            feeds: feeds.path().to_owned(),
            out: out.path().to_owned(),
            options: SurveyOptions {
                reference: crate::time::Day(20_000),
            },
            jobs: 2,
            memory_budget: 1 << 30,
            only: Vec::new(),
        };
        let entries = run(&config).expect("runs");
        let found: Vec<(&str, Option<&str>)> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.duplicate_of.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                ("a-first", None),
                ("b-copy", Some("a-first")),
                ("c-other", None)
            ]
        );
        assert_eq!(entries[0].result.sha256, entries[1].result.sha256);
        // One stored result for the two copies, one for the other feed.
        let stored = fs::read_dir(
            out.path()
                .join(format!("results/v{SURVEY_VERSION}/2024-10-04")),
        )
        .expect("a results directory")
        .count();
        assert_eq!(stored, 2);
    }

    /// Replaces every stored result under `out` with one that says `marker`, so a later run
    /// that keeps a stored result can be told from one that surveys again.
    fn plant(out: &Path, marker: &str) -> usize {
        let mut planted = 0;
        let mut directories = vec![out.join("results")];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(&directory).expect("a results directory") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    directories.push(path);
                    continue;
                }
                let mut result: FeedResult =
                    serde_json::from_slice(&fs::read(&path).expect("read")).expect("decodes");
                result.outcome = Outcome::Failed {
                    kind: "planted".to_owned(),
                    message: marker.to_owned(),
                };
                fs::write(&path, serde_json::to_vec(&result).expect("encodes")).expect("written");
                planted += 1;
            }
        }
        planted
    }

    fn is_planted(entry: &FeedEntry) -> bool {
        matches!(&entry.result.outcome, Outcome::Failed { kind, .. } if kind == "planted")
    }

    #[test]
    fn an_unchanged_run_keeps_results_and_a_new_reference_date_surveys_again() {
        let feeds = tempfile::tempdir().expect("a temporary directory");
        let out = tempfile::tempdir().expect("a temporary directory");
        fs::write(feeds.path().join("a.zip"), b"not a zip").expect("written");
        let config = |reference| RunConfig {
            feeds: feeds.path().to_owned(),
            out: out.path().to_owned(),
            options: SurveyOptions {
                reference: crate::time::Day(reference),
            },
            jobs: 1,
            memory_budget: 1 << 30,
            only: Vec::new(),
        };
        let first = run(&config(20_000)).expect("runs");
        assert_eq!(first[0].result.reference_date, crate::time::Day(20_000));
        assert!(!is_planted(&first[0]));
        assert_eq!(plant(out.path(), "kept"), 1);

        // The same feed and date: the stored result is kept.
        let again = run(&config(20_000)).expect("runs");
        assert!(is_planted(&again[0]), "{:?}", again[0].result.outcome);

        // Another date: surveyed again, and stored beside the first date's result.
        let later = run(&config(20_007)).expect("runs");
        assert!(!is_planted(&later[0]), "{:?}", later[0].result.outcome);
        assert_eq!(later[0].result.reference_date, crate::time::Day(20_007));
        let stored = |date| {
            out.path()
                .join(format!("results/v{SURVEY_VERSION}/{date}"))
                .join(format!("{}.json", later[0].result.sha256))
        };
        assert!(stored("2024-10-04").is_file());
        assert!(stored("2024-10-11").is_file());
    }

    #[test]
    fn a_stored_result_for_another_date_or_feed_is_not_trusted() {
        let out = tempfile::tempdir().expect("a temporary directory");
        let reference = crate::time::Day(20_000);
        let path = result_path(out.path(), reference, "ab");
        let result = FeedResult {
            survey_version: SURVEY_VERSION,
            reference_date: reference,
            sha256: "ab".to_owned(),
            bytes: 1,
            outcome: Outcome::Failed {
                kind: "missing_file".to_owned(),
                message: "find stop_times.txt in the feed".to_owned(),
            },
        };
        write_atomically(&path, &serde_json::to_vec(&result).expect("encodes")).expect("written");
        assert!(cached(&path, reference, "ab").is_some());
        // The same file, read for another date or another feed's hash (as if moved there).
        assert!(cached(&path, crate::time::Day(20_001), "ab").is_none());
        assert!(cached(&path, reference, "cd").is_none());
        // A result from before the reference date was stored has no date: surveyed again.
        let mut old = serde_json::to_value(&result).expect("encodes");
        old.as_object_mut()
            .expect("an object")
            .remove("reference_date");
        fs::write(&path, serde_json::to_vec(&old).expect("encodes")).expect("written");
        assert!(cached(&path, reference, "ab").is_none());
        assert_ne!(
            result_path(out.path(), reference, "ab"),
            result_path(out.path(), crate::time::Day(20_001), "ab")
        );
    }

    #[test]
    fn a_failure_that_may_not_recur_is_surveyed_again() {
        let out = tempfile::tempdir().expect("a temporary directory");
        let reference = crate::time::Day(20_000);
        let path = result_path(out.path(), reference, "ab");
        for (kind, kept) in [
            ("io", false),
            ("archive", false),
            ("internal_error", false),
            ("missing_file", true),
            ("missing_column", true),
            ("csv", true),
            ("too_many_stop_times", true),
        ] {
            let result = FeedResult {
                survey_version: SURVEY_VERSION,
                reference_date: reference,
                sha256: "ab".to_owned(),
                bytes: 1,
                outcome: Outcome::Failed {
                    kind: kind.to_owned(),
                    message: String::new(),
                },
            };
            write_atomically(&path, &serde_json::to_vec(&result).expect("encodes"))
                .expect("written");
            assert_eq!(cached(&path, reference, "ab").is_some(), kept, "{kind}");
        }
    }

    #[test]
    fn a_feed_that_is_not_an_archive_is_estimated_at_the_floor() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("xx-broken.gtfs.zip");
        fs::write(&path, b"not a zip").expect("written");
        assert_eq!(memory_estimate(&path, SURVEY_HOLDS), 64 << 20);
        assert_eq!(
            memory_estimate(&directory.path().join("missing.zip"), SURVEY_HOLDS),
            64 << 20
        );
    }

    #[test]
    fn a_feed_is_estimated_at_the_files_held() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("xx-feed.gtfs.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).expect("created"));
        for (name, size) in [
            ("stop_times.txt", 3_000),
            ("shapes.txt", 500),
            ("trips.txt", 70),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .expect("started");
            zip.write_all(&vec![b'x'; size]).expect("written");
        }
        zip.finish().expect("finished");
        assert_eq!(memory_estimate(&path, SURVEY_HOLDS), (64 << 20) + 3_000);
        assert_eq!(
            memory_estimate(&path, &["stop_times.txt", "shapes.txt"]),
            (64 << 20) + 3_500
        );
    }
}
