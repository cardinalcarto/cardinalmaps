//! The stage 2 run: every feed of a directory, matched against one tile set.
//!
//! - **A feed cannot fail the run.** A feed that can't be read gets a result saying why; a panic
//!   while placing one is caught and reported the same way (a panic in one shape fails only that
//!   shape, see [`crate::matching`]).
//! - **Results are kept per feed, keyed by everything they depend on:** the survey's and this
//!   stage's versions, the tiles' build identity ([`tiles_identity`]), the matcher's settings
//!   (its config, its bus costing, and the shape settings), the reference date (which sets the
//!   survey window, and so which agencies pass and every pattern's weekly runs and light time),
//!   and the feed file's SHA-256. Each is in the result's path and checked in the result, so a
//!   rerun matches only the feeds (or tiles, settings, or date) that changed. What the code makes
//!   of a matched edge (whether it takes priors, its road class) has no key of its own: a change
//!   to it, here or in the crates it reads edges with, must raise [`MATCH_VERSION`].
//! - **A failure that may not happen again is not kept:** a feed that couldn't be read, or that
//!   panicked ([`FeedError::may_not_recur`]), or a shape whose tile couldn't be read, or that
//!   panicked ([`FeedMatch::settled`]), is matched again on the next run.
//! - **Deterministic.** Results hold nothing about the run (no times, no paths), every list in
//!   them is in a fixed order, and the combined files are written in feed name order.
//!
//! Feeds are matched one at a time, each on every thread: a feed's shapes are many and similar
//! in cost, so one feed keeps the threads busy, and memory stays one feed's.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use valhalla_graphtile::tile_provider::{GraphTileProviderError, TarballTileProvider};
use valinor_gtfs::ZipSource;
use valinor_meili::{MapMatcher, MapMatcherFactory};
use valinor_shape_match::shape_match::{MatchSettings, bus_matcher};

use crate::constants::{MATCH_VERSION, SURVEY_VERSION};
use crate::error::{FeedError, RunError};
use crate::matching::{FeedMatch, MatchOptions, match_feed};
use crate::run::{FeedFile, list_feeds, sha256_of, write_atomically};
use crate::survey::SurveyOptions;
use crate::time::Day;

/// What a stage 2 run needs.
#[derive(Clone, Debug)]
pub struct MatchConfig {
    /// A directory of feeds (`*.zip`; symbolic links are followed).
    pub feeds: PathBuf,
    /// The routing tiles: a tarball with its index (`tiles.tar`).
    pub tiles: PathBuf,
    /// A `valhalla.json` whose `meili` section configures the matcher.
    pub valhalla_json: PathBuf,
    /// Where results and the combined files go.
    pub out: PathBuf,
    pub survey: SurveyOptions,
    /// How many shapes to match at once.
    pub threads: usize,
    /// Match only feeds whose names contain one of these.
    pub only: Vec<String>,
}

/// A feed's stage 2 result, as stored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatchResult {
    pub survey_version: u32,
    pub match_version: u32,
    /// The reference date the feed was surveyed for ([`SurveyOptions::reference`]).
    pub reference_date: Day,
    pub sha256: String,
    pub bytes: u64,
    /// The tiles' build identity and the matcher settings' hash the result is for.
    pub tiles: String,
    pub settings: String,
    #[serde(flatten)]
    pub outcome: MatchOutcome,
}

/// A feed's placed patterns, or why there are none.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MatchOutcome {
    Matched(Box<FeedMatch>),
    Failed { kind: String, message: String },
}

/// A feed of the run: its name, and its result.
#[derive(Clone, Debug)]
pub struct MatchEntry {
    /// The file name without `.gtfs.zip` (or `.zip`).
    pub name: String,
    pub result: MatchResult,
    /// For a feed whose contents are those of a feed earlier in name order: that feed.
    /// Its result is that feed's, and it is left out of every count.
    pub duplicate_of: Option<String>,
}

/// What a run matched against, for the combined files.
#[derive(Clone, Debug)]
pub struct MatchRun {
    pub entries: Vec<MatchEntry>,
    pub tiles: String,
    pub settings: String,
}

/// The tiles' build identity: the build ID most tiles carry, and a hash over every tile's ID,
/// build ID, and data hash (from its header), in ID order.
///
/// Valhalla's build ID is 16 bits, so two builds can share one; the hash of the tiles' own
/// hashes tells them apart, and changes when any tile does. Only headers are read (one page a
/// tile), and nothing is validated.
///
/// # Errors
///
/// If a tile's header can't be read.
pub fn tiles_identity<const CACHE: bool>(
    tiles: &TarballTileProvider<false, CACHE>,
) -> Result<String, GraphTileProviderError> {
    let mut ids: Vec<_> = tiles.tile_ids().copied().collect();
    ids.sort_by_key(valhalla_graphtile::GraphId::value);
    let mut hasher = Sha256::new();
    let mut builds: BTreeMap<u16, u64> = BTreeMap::new();
    for id in ids {
        let header = tiles.tile_header(id)?;
        let build = header.build_id().value();
        *builds.entry(build).or_default() += 1;
        hasher.update(id.value().to_le_bytes());
        hasher.update(build.to_le_bytes());
        hasher.update(header.tile_hash().value().to_le_bytes());
    }
    let majority = builds
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map_or(0, |(&build, _)| build);
    Ok(format!(
        "build{majority:04x}-{}",
        hex(&hasher.finalize())[..16].to_owned()
    ))
}

/// Bytes as lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A short hash of everything besides the feed and tiles that decides a match: the matcher (its
/// config, and the bus costing it matches with) and the shape settings, by their debug forms.
///
/// A debug form is a fixed function of the values for the bus matcher: its costing has no
/// edges to avoid or price, so none of its maps has entries to list in a varying order.
fn settings_hash(matcher: &MapMatcher, settings: &MatchSettings) -> String {
    let described = format!("{matcher:?}|{settings:?}");
    hex(&Sha256::digest(described.as_bytes()))[..12].to_owned()
}

/// Everything besides the feed a stored result depends on (with the versions, which are
/// constants).
#[derive(Clone, Copy, Debug)]
struct ResultKey<'a> {
    tiles: &'a str,
    settings: &'a str,
    reference: Day,
}

/// Where a feed's result is kept.
fn result_path(out: &Path, key: ResultKey<'_>, sha256: &str) -> PathBuf {
    out.join("results")
        .join(format!("match-v{SURVEY_VERSION}.{MATCH_VERSION}"))
        .join(format!("{}-{}", key.tiles, key.settings))
        .join(key.reference.to_string())
        .join(format!("{sha256}.json"))
}

/// A stored result for these versions, tiles, settings, reference date, and feed, if there is
/// one.
///
/// The path already names them all; the result is checked too, so a file copied or renamed
/// into the wrong place is matched again rather than trusted. A result whose failure may not
/// happen again, the feed's ([`FeedError::may_not_recur`]) or a shape's
/// ([`FeedMatch::settled`]), is matched again too.
fn cached(path: &Path, key: ResultKey<'_>, sha256: &str) -> Option<MatchResult> {
    let bytes = fs::read(path).ok()?;
    let result: MatchResult = serde_json::from_slice(&bytes).ok()?;
    let settled = match &result.outcome {
        MatchOutcome::Matched(feed_match) => feed_match.settled(),
        MatchOutcome::Failed { kind, .. } => !FeedError::may_not_recur(kind),
    };
    (result.survey_version == SURVEY_VERSION
        && result.match_version == MATCH_VERSION
        && result.tiles == key.tiles
        && result.settings == key.settings
        && result.reference_date == key.reference
        && result.sha256 == sha256
        && settled)
        .then_some(result)
}

/// Matches one feed, catching a panic as a failure.
fn match_one(
    path: &Path,
    options: &MatchOptions,
    matcher: &MapMatcher,
    tiles: &TarballTileProvider<false, false>,
) -> MatchOutcome {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let mut source =
            ZipSource::from_path(path).map_err(|error| FeedError::Archive(error.to_string()))?;
        match_feed(&mut source, options, matcher, tiles)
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
        Ok(feed_match) => MatchOutcome::Matched(Box::new(feed_match)),
        Err(error) => MatchOutcome::Failed {
            kind: error.kind().to_owned(),
            message: error.to_string(),
        },
    }
}

/// Opens the tiles and the matcher, and matches every feed (or finds its stored result),
/// returning them in name order.
///
/// Feeds are hashed first; a feed whose contents are byte for byte those of a feed earlier in
/// name order is listed as its duplicate and not matched again.
///
/// # Errors
///
/// If the directory can't be listed or holds no feeds, the tiles or the matcher's config can't
/// be read, or a result can't be written. No feed's contents can fail the run.
#[expect(
    clippy::too_many_lines,
    reason = "one pass over the run's steps, in order"
)]
pub fn run_match(config: &MatchConfig) -> Result<MatchRun, RunError> {
    let files = list_feeds(&config.feeds, &config.only)?;
    if files.is_empty() {
        return Err(RunError::NoFeeds(config.feeds.clone()));
    }
    let tiles_error = |source| RunError::Tiles {
        path: config.tiles.clone(),
        source,
    };
    let tarball =
        TarballTileProvider::<false, false>::new_readonly(&config.tiles).map_err(tiles_error)?;
    let started = Instant::now();
    let tiles = tiles_identity(&tarball).map_err(tiles_error)?;
    info!(
        tiles,
        count = tarball.tile_count(),
        seconds = started.elapsed().as_secs_f32(),
        "tiles"
    );
    let config_error = |message: String| RunError::MatcherConfig {
        path: config.valhalla_json.clone(),
        message,
    };
    let json = fs::read_to_string(&config.valhalla_json)
        .map_err(|error| config_error(error.to_string()))?;
    let factory =
        MapMatcherFactory::from_valhalla_json(&json).map_err(|e| config_error(e.to_string()))?;
    let matcher = bus_matcher(*factory.config()).map_err(|e| config_error(e.to_string()))?;
    let settings = MatchSettings::default();
    let settings_id = settings_hash(&matcher, &settings);
    let options = MatchOptions {
        survey: config.survey,
        settings,
        threads: config.threads.max(1),
    };
    let key = ResultKey {
        tiles: &tiles,
        settings: &settings_id,
        reference: config.survey.reference,
    };

    let mut first_with: HashMap<String, usize> = HashMap::new();
    let mut results: Vec<Option<MatchResult>> = vec![None; files.len()];
    let mut original: Vec<Option<usize>> = vec![None; files.len()];
    for (index, file) in files.iter().enumerate() {
        let sha256 = match sha256_of(&file.path) {
            Ok(sha256) => sha256,
            Err(error) => {
                results[index] = Some(unreadable(file, key, &error));
                continue;
            }
        };
        if let Some(&first) = first_with.get(&sha256) {
            original[index] = Some(first);
            continue;
        }
        first_with.insert(sha256.clone(), index);
        let path = result_path(&config.out, key, &sha256);
        if let Some(result) = cached(&path, key, &sha256) {
            info!(feed = file.name, "unchanged; keeping its result");
            results[index] = Some(result);
            continue;
        }
        let started = Instant::now();
        let outcome = match_one(&file.path, &options, &matcher, &tarball);
        match &outcome {
            MatchOutcome::Matched(feed_match) => info!(
                feed = file.name,
                seconds = started.elapsed().as_secs_f32(),
                shapes = feed_match.summary.shapes,
                placed = feed_match.summary.pattern_shapes_placed,
                "matched"
            ),
            MatchOutcome::Failed { message, .. } => warn!(
                feed = file.name,
                seconds = started.elapsed().as_secs_f32(),
                message,
                "failed"
            ),
        }
        let result = MatchResult {
            survey_version: SURVEY_VERSION,
            match_version: MATCH_VERSION,
            reference_date: key.reference,
            sha256,
            bytes: file.bytes,
            tiles: tiles.clone(),
            settings: settings_id.clone(),
            outcome,
        };
        let json = serde_json::to_vec(&result).map_err(|source| RunError::Encode {
            path: path.clone(),
            source,
        })?;
        write_atomically(&path, &json)?;
        results[index] = Some(result);
    }
    let mut entries = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let (result, duplicate_of) = match original[index] {
            Some(first) => (results[first].clone(), Some(files[first].name.clone())),
            None => (results[index].clone(), None),
        };
        if let Some(result) = result {
            entries.push(MatchEntry {
                name: file.name.clone(),
                result,
                duplicate_of,
            });
        }
    }
    Ok(MatchRun {
        entries,
        tiles,
        settings: settings_id,
    })
}

/// A failed result for a feed whose file can't be read, so has no hash to key a result by.
fn unreadable(file: &FeedFile, key: ResultKey<'_>, error: &std::io::Error) -> MatchResult {
    warn!(feed = file.name, %error, "can't read the feed");
    MatchResult {
        survey_version: SURVEY_VERSION,
        match_version: MATCH_VERSION,
        reference_date: key.reference,
        sha256: String::new(),
        bytes: file.bytes,
        tiles: key.tiles.to_owned(),
        settings: key.settings.to_owned(),
        outcome: MatchOutcome::Failed {
            kind: "io".to_owned(),
            message: FeedError::Io(std::io::Error::new(error.kind(), error.to_string()))
                .to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_reads_back_as_written() {
        let result = MatchResult {
            survey_version: SURVEY_VERSION,
            match_version: MATCH_VERSION,
            reference_date: Day(20_000),
            sha256: "ab".to_owned(),
            bytes: 1,
            tiles: "build0001-00".to_owned(),
            settings: "cd".to_owned(),
            outcome: MatchOutcome::Matched(Box::default()),
        };
        let json = serde_json::to_string(&result).expect("encodes");
        let back: MatchResult = serde_json::from_str(&json).expect("decodes");
        assert_eq!(serde_json::to_string(&back).expect("encodes"), json);
    }

    const KEY: ResultKey<'static> = ResultKey {
        tiles: "build0001-aa",
        settings: "s1",
        reference: Day(20_000),
    };

    /// The key with one part changed: the tiles, the settings, or the reference date.
    fn changed() -> [ResultKey<'static>; 3] {
        [
            ResultKey {
                tiles: "build0002-aa",
                ..KEY
            },
            ResultKey {
                settings: "s2",
                ..KEY
            },
            ResultKey {
                reference: Day(20_007),
                ..KEY
            },
        ]
    }

    #[test]
    fn results_are_kept_by_tiles_settings_and_reference_date() {
        let out = Path::new("/out");
        let a = result_path(out, KEY, "f00d");
        assert_eq!(
            a,
            Path::new(&format!(
                "/out/results/match-v{SURVEY_VERSION}.{MATCH_VERSION}/build0001-aa-s1/2024-10-04/\
                 f00d.json"
            ))
        );
        for key in changed() {
            assert_ne!(a, result_path(out, key, "f00d"), "{key:?}");
        }
        assert_ne!(a, result_path(out, KEY, "beef"));
    }

    #[test]
    fn a_stored_result_is_kept_only_for_its_own_key() {
        let out = tempfile::tempdir().expect("a temporary directory");
        let path = result_path(out.path(), KEY, "f00d");
        let result = MatchResult {
            survey_version: SURVEY_VERSION,
            match_version: MATCH_VERSION,
            reference_date: KEY.reference,
            sha256: "f00d".to_owned(),
            bytes: 1,
            tiles: KEY.tiles.to_owned(),
            settings: KEY.settings.to_owned(),
            outcome: MatchOutcome::Matched(Box::default()),
        };
        write_atomically(&path, &serde_json::to_vec(&result).expect("encodes")).expect("written");
        assert!(cached(&path, KEY, "f00d").is_some());
        // The same file, read under a key with any one part changed (as if moved there), or for
        // another feed: matched again.
        for key in changed() {
            assert!(cached(&path, key, "f00d").is_none(), "{key:?}");
        }
        assert!(cached(&path, KEY, "beef").is_none());
        // A result from before the reference date was stored has none: matched again.
        let mut old = serde_json::to_value(&result).expect("encodes");
        old.as_object_mut()
            .expect("an object")
            .remove("reference_date");
        fs::write(&path, serde_json::to_vec(&old).expect("encodes")).expect("written");
        assert!(cached(&path, KEY, "f00d").is_none());
    }

    #[test]
    fn a_failure_that_may_not_recur_is_matched_again() {
        let out = tempfile::tempdir().expect("a temporary directory");
        let path = result_path(out.path(), KEY, "f00d");
        let kept = |outcome: MatchOutcome| {
            let result = MatchResult {
                survey_version: SURVEY_VERSION,
                match_version: MATCH_VERSION,
                reference_date: KEY.reference,
                sha256: "f00d".to_owned(),
                bytes: 1,
                tiles: KEY.tiles.to_owned(),
                settings: KEY.settings.to_owned(),
                outcome,
            };
            write_atomically(&path, &serde_json::to_vec(&result).expect("encodes"))
                .expect("written");
            cached(&path, KEY, "f00d").is_some()
        };
        // The feed's failure.
        for (kind, expected) in [
            ("io", false),
            ("archive", false),
            ("internal_error", false),
            ("missing_file", true),
            ("missing_column", true),
            ("csv", true),
            ("too_many_stop_times", true),
        ] {
            let outcome = MatchOutcome::Failed {
                kind: kind.to_owned(),
                message: String::new(),
            };
            assert_eq!(kept(outcome), expected, "{kind}");
        }
        // A shape's failure, in a feed that matched.
        for (kind, expected) in [
            ("tile_read", false),
            ("internal_error", false),
            ("match", true),
            ("too_many_points", true),
        ] {
            let mut feed_match = FeedMatch::default();
            let shape = crate::matching::ShapeRecord {
                shape_id: "s".to_owned(),
                trips: 1,
                weekly_runs: 1.0,
                status: crate::matching::ShapeStatus::Failed,
                problems: Vec::new(),
                error: Some(String::new()),
                error_kind: Some(kind.to_owned()),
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
            };
            feed_match.shapes.push(shape);
            assert_eq!(
                kept(MatchOutcome::Matched(Box::new(feed_match))),
                expected,
                "{kind}"
            );
        }
    }

    #[test]
    fn the_settings_hash_is_stable_and_covers_the_costing() {
        let settings = MatchSettings::default();
        let bus = || bus_matcher(valinor_meili::MeiliConfig::default()).expect("a matcher");
        // Two matchers built alike hash alike (no map in them lists its entries in a varying
        // order).
        assert_eq!(
            settings_hash(&bus(), &settings),
            settings_hash(&bus(), &settings)
        );
        // What is hashed holds the costing, its access included.
        let described = format!("{:?}", bus());
        assert!(
            described.contains("AutoCost") && described.contains("Bus"),
            "{described}"
        );
    }

    /// Replaces every stored result under `out` with one that says it was planted, so a later
    /// run that keeps a stored result can be told from one that matches again.
    fn plant(out: &Path) -> usize {
        let mut planted = 0;
        let mut directories = vec![out.join("results")];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(&directory).expect("a results directory") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    directories.push(path);
                    continue;
                }
                let mut result: MatchResult =
                    serde_json::from_slice(&fs::read(&path).expect("read")).expect("decodes");
                result.outcome = MatchOutcome::Failed {
                    kind: "planted".to_owned(),
                    message: String::new(),
                };
                fs::write(&path, serde_json::to_vec(&result).expect("encodes")).expect("written");
                planted += 1;
            }
        }
        planted
    }

    fn is_planted(run: &MatchRun) -> bool {
        matches!(
            &run.entries[0].result.outcome,
            MatchOutcome::Failed { kind, .. } if kind == "planted"
        )
    }

    #[test]
    fn a_run_keeps_results_unless_its_date_or_settings_change() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures");
        let feeds = tempfile::tempdir().expect("a temporary directory");
        let out = tempfile::tempdir().expect("a temporary directory");
        // A feed that can't be read still has a stored result. Its own (an `archive` failure)
        // is matched again on every run, as one that may not recur; the planted one stands in
        // for a result that is kept.
        fs::write(feeds.path().join("a.zip"), b"not a zip").expect("written");
        let plain = feeds.path().join("plain.json");
        let wider = feeds.path().join("wider.json");
        fs::write(&plain, "{}").expect("written");
        fs::write(&wider, r#"{"meili": {"default": {"search_radius": 40}}}"#).expect("written");
        let config = |valhalla_json: &Path, reference| MatchConfig {
            feeds: feeds.path().to_owned(),
            tiles: fixtures.join("andorra-tiles.tar"),
            valhalla_json: valhalla_json.to_owned(),
            out: out.path().to_owned(),
            survey: SurveyOptions {
                reference: Day(reference),
            },
            threads: 1,
            only: vec!["a".to_owned()],
        };
        let first = run_match(&config(&plain, 20_000)).expect("runs");
        assert_eq!(first.entries.len(), 1);
        assert!(!is_planted(&first));
        assert_eq!(first.entries[0].result.reference_date, Day(20_000));
        assert_eq!(plant(out.path()), 1);

        // Unchanged: the stored result is kept.
        assert!(is_planted(
            &run_match(&config(&plain, 20_000)).expect("runs")
        ));
        // Another reference date: matched again.
        let later = run_match(&config(&plain, 20_007)).expect("runs");
        assert!(!is_planted(&later));
        assert_eq!(later.entries[0].result.reference_date, Day(20_007));
        // Other matcher settings: matched again.
        let wide = run_match(&config(&wider, 20_000)).expect("runs");
        assert!(!is_planted(&wide));
        assert_ne!(wide.settings, first.settings);
        // And the first key's planted result is still there for it.
        assert!(is_planted(
            &run_match(&config(&plain, 20_000)).expect("runs")
        ));
    }

    #[test]
    fn identity_is_stable_and_names_the_build() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures");
        let plain =
            TarballTileProvider::<false, false>::new_readonly(fixtures.join("andorra-tiles.tar"))
                .expect("the Andorra fixture");
        let first = tiles_identity(&plain).expect("an identity");
        assert_eq!(first, tiles_identity(&plain).expect("an identity"));
        assert!(first.starts_with("build"), "{first}");
        assert_eq!(first.len(), "build0000-".len() + 16, "{first}");
    }
}
