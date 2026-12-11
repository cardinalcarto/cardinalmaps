//! The feed report (stage 5): each feed's survey and what share of its trips and stretches
//! counted, and each region's evidence ("Stage 5: write and check the files" in the design).
//!
//! - `feeds.csv`: one row per feed of the run, in name order, duplicates included (marked with
//!   the feed whose contents they share, and counted only there). Its status is `fitted`
//!   (the fit took a pattern of its), `only_held_out` (every pattern of its the fit would have
//!   taken was held out for the check), or why it added nothing; then what stage 2 says of its
//!   survey and matching, what stage 3 counted, and what stage 4 did with its placements.
//! - `regions.csv`: one row per curve region and class group the fit has a curve for: whether
//!   the image holds it, its patterns, its curve's, the feeds giving it fitted patterns, and
//!   for each class of the group its evidence, patterns, and three depths.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use valinor_trace_report::{ClassGroup, CurveRegion, RoadClass};

use crate::fit::{FitOutput, LeftOutReason};
use crate::fit_run::FeedEntry;
use crate::match_run::MatchOutcome;
use crate::times_run::{TimesOutcome, TimesRun};

/// A share for the table: `part` over `whole`, blank when the whole is nothing.
fn share(part: f64, whole: f64) -> String {
    if whole > 0.0 {
        format!("{:.4}", part / whole)
    } else {
        String::new()
    }
}

/// A count as a float, for shares. Counts here are far below 2^53.
#[expect(clippy::cast_precision_loss, reason = "counts far below 2^53")]
const fn float(count: u64) -> f64 {
    count as f64
}

/// What stage 4 did with one feed's placements.
#[derive(Default)]
struct FitCounts {
    used: u64,
    held_out: u64,
    left_out: BTreeMap<LeftOutReason, u64>,
}

/// A feed's status, when no stage failed it: `fitted` only when the fit took a pattern of
/// its; a pattern held out is scored by the check, and adds nothing to the fit.
fn status(fit: &FitCounts, agencies_passing: Option<u64>, placements: usize) -> &'static str {
    if fit.used > 0 {
        "fitted"
    } else if fit.held_out > 0 {
        "only_held_out"
    } else {
        nothing_status(agencies_passing, placements)
    }
}

/// Why a feed with no pattern the fit could take added nothing, when no stage failed it.
fn nothing_status(agencies_passing: Option<u64>, placements: usize) -> &'static str {
    if agencies_passing == Some(0) {
        "no_agency_passes"
    } else if placements == 0 {
        "nothing_placed"
    } else {
        "nothing_fitted"
    }
}

/// `feeds.csv`'s columns.
fn feeds_header() -> Vec<String> {
    let mut header: Vec<String> = [
        "feed",
        "sha256",
        "duplicate_of",
        "status",
        "agencies",
        "agencies_passing",
        "trips",
        "trips_without_shape",
        "weekly_km",
        "weekly_km_placed",
        "placed_share",
        "placements",
        "placements_timed",
        "stretches_timed",
        "stretches_without_shape",
        "stretches_not_placed",
        "stretches_without_time",
        "stretches_without_dates",
        "stretches_too_slow",
        "timed_share",
        "used",
        "held_out",
        "left_out",
        "used_share",
    ]
    .map(str::to_owned)
    .to_vec();
    header.extend(
        LeftOutReason::ALL
            .iter()
            .map(|r| format!("left_out_{}", r.name())),
    );
    header
}

/// What stage 2 says of a feed's survey and matching: 7 columns, blank if it failed.
fn stage_2_columns(outcome: &MatchOutcome) -> Vec<String> {
    match outcome {
        MatchOutcome::Matched(m) => {
            let s = &m.summary;
            vec![
                s.agencies.to_string(),
                s.agencies_passing.to_string(),
                s.trips.to_string(),
                s.trips_without_shape.to_string(),
                format!("{:.1}", s.weekly_km),
                format!("{:.1}", s.weekly_km_placed),
                share(s.weekly_km_placed, s.weekly_km),
            ]
        }
        MatchOutcome::Failed { .. } => vec![String::new(); 7],
    }
}

/// What stage 3 counted for a feed: 9 columns, blank if it failed.
fn stage_3_columns(outcome: &TimesOutcome) -> Vec<String> {
    match outcome {
        TimesOutcome::Timed(t) => {
            let s = &t.summary;
            let left_out = s.stretches_without_shape
                + s.stretches_not_placed
                + s.stretches_without_time
                + s.stretches_without_dates
                + s.stretches_too_slow;
            vec![
                s.placements.to_string(),
                s.placements_timed.to_string(),
                s.stretches_timed.to_string(),
                s.stretches_without_shape.to_string(),
                s.stretches_not_placed.to_string(),
                s.stretches_without_time.to_string(),
                s.stretches_without_dates.to_string(),
                s.stretches_too_slow.to_string(),
                share(
                    float(s.stretches_timed),
                    float(s.stretches_timed + left_out),
                ),
            ]
        }
        TimesOutcome::Failed { .. } => vec![String::new(); 9],
    }
}

/// What stage 4 did with a feed's placements: used, held out, left out, the share used, and
/// those left out by each reason.
fn stage_4_columns(fit: &FitCounts) -> Vec<String> {
    let left_out: u64 = fit.left_out.values().sum();
    let mut columns = vec![
        fit.used.to_string(),
        fit.held_out.to_string(),
        left_out.to_string(),
        share(float(fit.used), float(fit.used + fit.held_out + left_out)),
    ];
    columns.extend(
        LeftOutReason::ALL
            .iter()
            .map(|r| fit.left_out.get(r).copied().unwrap_or(0).to_string()),
    );
    columns
}

/// What stage 4 did with each feed's placements, by the feed's index in stage 4's feeds.
fn fit_counts(feeds: usize, out: &FitOutput) -> Vec<FitCounts> {
    let mut counts: Vec<FitCounts> = (0..feeds).map(|_| FitCounts::default()).collect();
    for (p, _) in &out.used {
        if let Some(c) = counts.get_mut(p.feed) {
            c.used += 1;
        }
    }
    for p in &out.held_out {
        if let Some(c) = counts.get_mut(p.feed) {
            c.held_out += 1;
        }
    }
    for l in &out.left_out {
        if let Some(c) = counts.get_mut(l.feed) {
            *c.left_out.entry(l.reason).or_default() += 1;
        }
    }
    counts
}

/// `feeds.csv` (see the module documentation).
///
/// `feeds` and `out` are stage 4's: its feeds (the run's, without duplicates, in order) and the
/// fit, whose patterns name feeds by their index in `feeds`.
///
/// # Errors
///
/// If the table can't be written.
pub(crate) fn feeds_csv(
    run: &TimesRun,
    feeds: &[FeedEntry],
    out: &FitOutput,
) -> Result<Vec<u8>, csv::Error> {
    let counts = fit_counts(feeds.len(), out);
    let index: HashMap<&str, usize> = feeds
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut writer = csv::Writer::from_writer(Vec::new());
    let header = feeds_header();
    writer.write_record(&header)?;
    for entry in &run.entries {
        let mut row = vec![
            entry.name.clone(),
            entry.matched.sha256.clone(),
            entry.duplicate_of.clone().unwrap_or_default(),
        ];
        // A duplicate's results are the other feed's, and are counted there.
        let feed = index
            .get(entry.name.as_str())
            .filter(|_| entry.duplicate_of.is_none())
            .and_then(|&i| Some((feeds.get(i)?, counts.get(i)?)));
        let Some((feed, fit)) = feed else {
            row.push("duplicate".to_owned());
            row.resize(header.len(), String::new());
            writer.write_record(&row)?;
            continue;
        };
        let passing = match &entry.matched.outcome {
            MatchOutcome::Matched(m) => Some(m.summary.agencies_passing),
            MatchOutcome::Failed { .. } => None,
        };
        row.push(match &feed.left_out {
            Some(reason) => reason.clone(),
            None => status(fit, passing, feed.placements).to_owned(),
        });
        row.extend(stage_2_columns(&entry.matched.outcome));
        row.extend(stage_3_columns(&entry.times.outcome));
        row.extend(stage_4_columns(fit));
        writer.write_record(&row)?;
    }
    writer
        .into_inner()
        .map_err(|e| csv::Error::from(e.into_error()))
}

/// `regions.csv` (see the module documentation).
///
/// # Errors
///
/// If the table can't be written.
pub(crate) fn regions_csv(out: &FitOutput) -> Result<Vec<u8>, csv::Error> {
    let mut contributing: BTreeMap<(CurveRegion, ClassGroup), BTreeSet<usize>> = BTreeMap::new();
    for (p, _) in &out.used {
        contributing
            .entry((p.region, p.group))
            .or_default()
            .insert(p.feed);
    }
    let mut writer = csv::Writer::from_writer(Vec::new());
    let mut header: Vec<String> = [
        "region",
        "west",
        "south",
        "group",
        "in_image",
        "patterns",
        "curve_patterns",
        "curve",
        "feeds",
    ]
    .map(str::to_owned)
    .to_vec();
    for class in RoadClass::ALL {
        for column in [
            "evidence",
            "patterns",
            "weekday_am",
            "weekday_pm",
            "weekend",
        ] {
            header.push(format!("{}_{column}", class.name()));
        }
    }
    writer.write_record(&header)?;
    for (&(region, group), curve) in &out.region_curves {
        let bounds = region.bounds();
        let mut row = vec![
            region.to_string(),
            bounds.west.to_string(),
            bounds.south.to_string(),
            group.name().to_owned(),
            out.covered.contains_key(&(region, group)).to_string(),
            curve.patterns.to_string(),
            curve.curve_patterns.to_string(),
            if curve.own { "own" } else { "run" }.to_owned(),
            contributing
                .get(&(region, group))
                .map_or(0, BTreeSet::len)
                .to_string(),
        ];
        for class in RoadClass::ALL {
            let evidence = out.region_evidence.get(&(region, class));
            let prior = out.fits.regions.get(&(region, class));
            if class.group() != group {
                row.extend(core::iter::repeat_n(String::new(), 5));
                continue;
            }
            row.push(evidence.map_or_else(String::new, |e| format!("{:.3}", e.evidence)));
            row.push(evidence.map_or_else(String::new, |e| e.patterns.to_string()));
            for depth in 0..3 {
                row.push(prior.map_or_else(String::new, |p| format!("{:.4}", p.depths[depth])));
            }
        }
        writer.write_record(&row)?;
    }
    writer
        .into_inner()
        .map_err(|e| csv::Error::from(e.into_error()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fit::{FitOptions, LeftOut, fit};
    use crate::fit_run::collect;
    use crate::match_run::MatchResult;
    use crate::times_run::{TimesEntry, TimesResult};

    /// A feed of a run, matched and timed with nothing in either, or failed to match with
    /// `failed`'s kind; a duplicate of another if `duplicate_of` names it.
    pub(crate) fn entry(
        name: &str,
        sha256: &str,
        duplicate_of: Option<&str>,
        failed: Option<&str>,
    ) -> TimesEntry {
        let (matched, timed) = match failed {
            None => (
                MatchOutcome::Matched(Box::default()),
                TimesOutcome::Timed(Box::default()),
            ),
            Some(kind) => (
                MatchOutcome::Failed {
                    kind: kind.to_owned(),
                    message: "x".to_owned(),
                },
                TimesOutcome::Failed {
                    kind: "not_matched".to_owned(),
                    message: "x".to_owned(),
                },
            ),
        };
        let matched = MatchResult {
            survey_version: 0,
            match_version: 0,
            reference_date: crate::time::Day(20_000),
            sha256: sha256.to_owned(),
            bytes: 1,
            tiles: "t".to_owned(),
            settings: "s".to_owned(),
            outcome: matched,
        };
        TimesEntry {
            name: name.to_owned(),
            times: TimesResult {
                survey_version: 0,
                match_version: 0,
                times_version: 0,
                reference_date: matched.reference_date,
                sha256: sha256.to_owned(),
                tiles: "t".to_owned(),
                settings: "s".to_owned(),
                dwell_cap_share: 0.5,
                outcome: timed,
            },
            matched,
            duplicate_of: duplicate_of.map(str::to_owned),
        }
    }

    #[test]
    fn a_feed_that_added_nothing_says_why() {
        assert_eq!(nothing_status(Some(0), 0), "no_agency_passes");
        assert_eq!(nothing_status(Some(2), 0), "nothing_placed");
        assert_eq!(nothing_status(Some(2), 5), "nothing_fitted");
    }

    #[test]
    fn a_feed_is_fitted_only_when_the_fit_took_a_pattern_of_its() {
        let counts = |used, held_out| FitCounts {
            used,
            held_out,
            left_out: BTreeMap::new(),
        };
        assert_eq!(status(&counts(1, 0), Some(2), 5), "fitted");
        assert_eq!(status(&counts(3, 1), Some(2), 5), "fitted");
        // Every pattern the fit would have taken was held out.
        assert_eq!(status(&counts(0, 2), Some(2), 5), "only_held_out");
        assert_eq!(status(&counts(0, 0), Some(2), 5), "nothing_fitted");
        assert_eq!(status(&counts(0, 0), Some(0), 0), "no_agency_passes");
    }

    #[test]
    fn every_feed_has_a_row_and_a_duplicate_is_counted_once() {
        let run = TimesRun {
            entries: vec![
                entry("a", "h1", None, None),
                entry("b", "h1", Some("a"), None),
                entry("c", "", None, Some("io")),
            ],
            tiles: "t".to_owned(),
            settings: "s".to_owned(),
        };
        let (feeds, _) = collect(&run);
        let mut out = fit(&[], &FitOptions::design(15.0));
        // Feed `a` (stage 4's first feed) has a pattern left out.
        out.left_out.push(LeftOut {
            feed: 0,
            pattern: 1,
            shape_id: "s".to_owned(),
            reason: LeftOutReason::MixedMotorway,
            weekly_trip_km: 1.0,
            held_out: false,
        });
        let csv = String::from_utf8(feeds_csv(&run, &feeds, &out).expect("a table")).expect("text");
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let header = reader.headers().expect("a header").clone();
        for reason in LeftOutReason::ALL {
            assert!(
                header
                    .iter()
                    .any(|h| h == format!("left_out_{}", reason.name())),
                "{header:?}"
            );
        }
        let rows: Vec<csv::StringRecord> = reader.records().map(|r| r.expect("a row")).collect();
        let column = |row: &csv::StringRecord, name: &str| {
            let i = header.iter().position(|h| h == name).expect(name);
            row[i].to_owned()
        };
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(row.len(), header.len());
        }
        // `a` matched and was timed, but no agency in it passes.
        assert_eq!(column(&rows[0], "status"), "no_agency_passes");
        assert_eq!(column(&rows[0], "agencies_passing"), "0");
        assert_eq!(column(&rows[0], "left_out"), "1");
        assert_eq!(column(&rows[0], "left_out_mixed_motorway"), "1");
        assert_eq!(column(&rows[0], "used_share"), "0.0000");
        // `b` has `a`'s bytes: marked, and counted only there.
        assert_eq!(column(&rows[1], "duplicate_of"), "a");
        assert_eq!(column(&rows[1], "status"), "duplicate");
        assert_eq!(column(&rows[1], "agencies"), "");
        // `c` couldn't be read.
        assert_eq!(column(&rows[2], "status"), "not_matched:io");
        assert_eq!(column(&rows[2], "trips"), "");
        assert_eq!(column(&rows[2], "used"), "0");
    }

    #[test]
    fn the_region_table_has_columns_for_every_class() {
        let out = fit(&[], &FitOptions::design(15.0));
        let regions = String::from_utf8(regions_csv(&out).expect("a table")).expect("text");
        assert!(
            regions.starts_with("region,west,south,group,in_image"),
            "{regions}"
        );
        for class in RoadClass::ALL {
            assert!(
                regions.contains(&format!("{}_weekend", class.name())),
                "{regions}"
            );
        }
    }
}
