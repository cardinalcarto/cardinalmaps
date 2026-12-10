//! Stage 2's combined outputs: a table of feeds and a summary with a section per feed, named
//! with the survey's and this stage's versions (`match-feeds-vS.M.csv` and
//! `match-summary-vS.M.txt`, where S is [`SURVEY_VERSION`] and M is [`MATCH_VERSION`]).
//!
//! Stop placement methods are reported two ways (see [`crate::matching::MethodUse`]): the
//! summary counts every pattern on a shape whose end stops a method placed, and how many of
//! those were then placed; the table's `shape_dist_placed_share` counts placed ones only (the
//! share of placed patterns on shapes whose stops were placed by `shape_dist_traveled`).
//!
//! Everything is computed from the per-feed results in feed name order, so the same results give
//! the same files byte for byte. A feed whose contents duplicate an earlier feed's is listed but
//! left out of every count.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use crate::constants::{MATCH_VERSION, SURVEY_VERSION};
use crate::error::RunError;
use crate::match_run::{MatchEntry, MatchOutcome, MatchRun};
use crate::matching::{Distribution, Extreme, FeedMatch, MatchSummary};
use crate::run::write_atomically;

/// Writes the table of feeds and the summary.
///
/// # Errors
///
/// If a file can't be written.
pub fn write_match_reports(out: &Path, run: &MatchRun) -> Result<(), RunError> {
    let name = |stem: &str, extension: &str| {
        out.join(format!(
            "match-{stem}-v{SURVEY_VERSION}.{MATCH_VERSION}.{extension}"
        ))
    };
    let table = name("feeds", "csv");
    write_feeds_table(&table, &run.entries)?;
    write_atomically(&name("summary", "txt"), summary(run).as_bytes())
}

fn matched(entry: &MatchEntry) -> Option<&FeedMatch> {
    match &entry.result.outcome {
        MatchOutcome::Matched(matched) if entry.duplicate_of.is_none() => Some(matched),
        _ => None,
    }
}

fn share(part: f64, whole: f64) -> Option<f64> {
    (whole > 0.0).then(|| part / whole)
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn count_share(part: u64, whole: u64) -> Option<f64> {
    share(part as f64, whole as f64)
}

fn fmt_option(value: Option<f64>) -> String {
    value.map_or_else(String::new, |v| format!("{v:.4}"))
}

fn median(distribution: &Distribution) -> Option<f64> {
    distribution
        .quantiles
        .iter()
        .find(|(q, _)| (*q - 0.5).abs() < 1e-9)
        .map(|&(_, v)| v)
}

fn write_feeds_table(path: &Path, entries: &[MatchEntry]) -> Result<(), RunError> {
    let error = |source| RunError::Table {
        path: path.to_owned(),
        source,
    };
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record([
            "feed",
            "sha256",
            "status",
            "duplicate_of",
            "error",
            "agencies",
            "agencies_passing",
            "trips",
            "trips_without_shape",
            "shapes",
            "shapes_clean",
            "shapes_flagged",
            "shapes_failed",
            "pattern_shapes",
            "pattern_shapes_placed",
            "patterns",
            "patterns_placed",
            "weekly_km",
            "weekly_km_with_shape",
            "weekly_km_placed",
            "placed_km_share",
            "shape_dist_placed_share",
            "districts",
            "tiles",
            "light_over_default_p50",
            "matched_over_survey_p50",
        ])
        .map_err(error)?;
    for entry in entries {
        let mut row = vec![
            entry.name.clone(),
            entry.result.sha256.clone(),
            String::new(),
            entry.duplicate_of.clone().unwrap_or_default(),
            String::new(),
        ];
        if entry.duplicate_of.is_some() {
            // Its result is the original's, counted on the original's row.
            "duplicate".clone_into(&mut row[2]);
            row.extend(core::iter::repeat_n(String::new(), 21));
            writer.write_record(&row).map_err(error)?;
            continue;
        }
        match &entry.result.outcome {
            MatchOutcome::Failed { kind, message } => {
                "failed".clone_into(&mut row[2]);
                row[4] = format!("{kind}: {message}");
                row.extend(core::iter::repeat_n(String::new(), 21));
            }
            MatchOutcome::Matched(matched) => {
                "matched".clone_into(&mut row[2]);
                let s = &matched.summary;
                let shape_dist = s
                    .stop_methods
                    .get("shape_dist")
                    .map_or(0, |m| m.pattern_shapes_placed);
                let placed_methods: u64 = s
                    .stop_methods
                    .values()
                    .map(|m| m.pattern_shapes_placed)
                    .sum();
                row.extend([
                    s.agencies.to_string(),
                    s.agencies_passing.to_string(),
                    s.trips.to_string(),
                    s.trips_without_shape.to_string(),
                    s.shapes.to_string(),
                    s.shapes_clean.to_string(),
                    s.shapes_flagged.to_string(),
                    s.shapes_failed.to_string(),
                    s.pattern_shapes.to_string(),
                    s.pattern_shapes_placed.to_string(),
                    s.patterns.to_string(),
                    s.patterns_placed.to_string(),
                    format!("{:.1}", s.weekly_km),
                    format!("{:.1}", s.weekly_km_with_shape),
                    format!("{:.1}", s.weekly_km_placed),
                    fmt_option(share(s.weekly_km_placed, s.weekly_km)),
                    fmt_option(count_share(shape_dist, placed_methods)),
                    s.districts.to_string(),
                    s.tiles.to_string(),
                    fmt_option(median(&s.light_over_default)),
                    fmt_option(median(&s.matched_over_survey)),
                ]);
            }
        }
        writer.write_record(&row).map_err(error)?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|e| error(e.into_error().into()))?;
    write_atomically(path, &bytes)
}

fn percent(part: f64, whole: f64) -> String {
    share(part, whole).map_or_else(|| "–".to_owned(), |s| format!("{:.1}%", s * 100.0))
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn count_percent(part: u64, whole: u64) -> String {
    percent(part as f64, whole as f64)
}

fn reasons(counts: &BTreeMap<String, u64>) -> String {
    if counts.is_empty() {
        return "none".to_owned();
    }
    let mut sorted: Vec<(&String, &u64)> = counts.iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    sorted
        .iter()
        .map(|(reason, count)| format!("{reason} {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn distribution_line(label: &str, distribution: &Distribution) -> String {
    if distribution.count == 0 {
        return format!("{label}: none\n");
    }
    let quantiles: Vec<String> = distribution
        .quantiles
        .iter()
        .map(|(q, v)| format!("p{:.0} {v:.3}", q * 100.0))
        .collect();
    format!(
        "{label} (of {}): {}\n",
        distribution.count,
        quantiles.join(", ")
    )
}

fn extreme_lines(t: &mut String, label: &str, extremes: &[Extreme]) {
    if extremes.is_empty() {
        return;
    }
    let _ = writeln!(t, "  {label}:");
    for e in extremes {
        let offsets = [e.from_offset_m, e.to_offset_m]
            .map(|o| o.map_or_else(|| "–".to_owned(), |o| format!("{o:.0}")));
        let _ = writeln!(
            t,
            "    {:.3}  pattern {} ({} {} → {}) shape {}, {} trips: light {} s, default {:.0} s, \
             survey {} m, matched {:.0} m, stops by {} {}/{} m off, {:.0}% no priors",
            e.ratio,
            e.pattern,
            e.agency_id,
            e.from_stop_id,
            e.to_stop_id,
            e.shape_id,
            e.trips,
            e.light_seconds
                .map_or_else(|| "–".to_owned(), |s| s.to_string()),
            e.default_seconds,
            e.survey_metres
                .map_or_else(|| "–".to_owned(), |m| format!("{m:.0}")),
            e.matched_metres,
            crate::matching::method_name(e.stop_method),
            offsets[0],
            offsets[1],
            e.no_priors_share * 100.0,
        );
    }
}

#[expect(clippy::too_many_lines, reason = "a feed's sections, in order")]
fn feed_section(t: &mut String, name: &str, sha256: &str, s: &MatchSummary) {
    let _ = writeln!(t, "\n== {name} ({}) ==", &sha256[..sha256.len().min(12)]);
    let _ = writeln!(
        t,
        "Agencies: {} of {} with bus trips pass. Their trips with stretches: {}, of which {} \
         have no usable shape ({}).",
        s.agencies_passing,
        s.agencies,
        s.trips,
        s.trips_without_shape,
        count_percent(s.trips_without_shape, s.trips)
    );
    let _ = writeln!(
        t,
        "Shapes matched: {}: {} clean ({}), {} flagged, {} failed. Flagged for: {}.",
        s.shapes,
        s.shapes_clean,
        count_percent(s.shapes_clean, s.shapes),
        s.shapes_flagged,
        s.shapes_failed,
        reasons(&s.shape_problems)
    );
    let _ = writeln!(
        t,
        "Patterns on shapes: {}, placed {} ({}); left out: {}.",
        s.pattern_shapes,
        s.pattern_shapes_placed,
        count_percent(s.pattern_shapes_placed, s.pattern_shapes),
        reasons(&s.pattern_shapes_left_out)
    );
    let _ = writeln!(
        t,
        "Patterns: {}, placed on at least one shape {} ({}); left out, by their busiest shape's \
         reason: {}.",
        s.patterns,
        s.patterns_placed,
        count_percent(s.patterns_placed, s.patterns),
        reasons(&s.patterns_left_out)
    );
    let mut left: Vec<(&String, &f64)> = s.weekly_km_left_out.iter().collect();
    left.sort_by(|a, b| b.1.total_cmp(a.1).then(a.0.cmp(b.0)));
    let left: Vec<String> = left
        .iter()
        .map(|(reason, km)| format!("{reason} {}", percent(**km, s.weekly_km)))
        .collect();
    let _ = writeln!(
        t,
        "Trip-km a week: {:.0}; on trips with a shape {}; placed {} (of those with a shape, {}). \
         Left out: {}.",
        s.weekly_km,
        percent(s.weekly_km_with_shape, s.weekly_km),
        percent(s.weekly_km_placed, s.weekly_km),
        percent(s.weekly_km_placed, s.weekly_km_with_shape),
        if left.is_empty() {
            "none".to_owned()
        } else {
            left.join(", ")
        }
    );
    let stops_placed: u64 = s.stop_methods.values().map(|m| m.pattern_shapes).sum();
    for (method, used) in &s.stop_methods {
        let _ = write!(
            t,
            "Stops placed by {method}: {} patterns on shapes had both end stops placed this way \
             ({} of those with both placed), {} trips; {} of them were then placed ({} of all \
             placed). ",
            used.pattern_shapes,
            count_percent(used.pattern_shapes, stops_placed),
            used.trips,
            used.pattern_shapes_placed,
            count_percent(used.pattern_shapes_placed, s.pattern_shapes_placed),
        );
        t.push_str(&distribution_line(
            "End stops' metres from the shape",
            &used.stop_offsets_m,
        ));
    }
    let total = s.default_hours.values().fold(0.0, |sum, h| sum + h);
    let mut hours: Vec<(&String, &f64)> = s.default_hours.iter().collect();
    hours.sort_by(|a, b| b.1.total_cmp(a.1).then(a.0.cmp(b.0)));
    let hours: Vec<String> = hours
        .iter()
        .map(|(class, h)| format!("{class} {}", percent(**h, total)))
        .collect();
    let _ = writeln!(
        t,
        "Placed default time, {total:.0} hours a week (weighted by runs): {}.",
        hours.join(", ")
    );
    let _ = writeln!(
        t,
        "Cells with placed time: {} districts in {} tiles.",
        s.districts, s.tiles
    );
    t.push_str(&distribution_line(
        "Scheduled light time over default time",
        &s.light_over_default,
    ));
    t.push_str(&distribution_line(
        "Matched metres over survey metres",
        &s.matched_over_survey,
    ));
    extreme_lines(t, "Lowest light over default", &s.lowest_light_over_default);
    extreme_lines(
        t,
        "Highest light over default",
        &s.highest_light_over_default,
    );
    extreme_lines(
        t,
        "Lowest matched over survey",
        &s.lowest_matched_over_survey,
    );
    extreme_lines(
        t,
        "Highest matched over survey",
        &s.highest_matched_over_survey,
    );
    if s.bad_shape_points + s.duplicate_shape_points > 0 {
        let _ = writeln!(
            t,
            "Shape points left out: {} unusable, {} repeated sequences.",
            s.bad_shape_points, s.duplicate_shape_points
        );
    }
}

fn summary(run: &MatchRun) -> String {
    let mut t = String::new();
    let _ = writeln!(
        t,
        "Schedule priors, stage 2 (match shapes to roads): survey v{SURVEY_VERSION}, \
         match v{MATCH_VERSION}"
    );
    let _ = writeln!(t, "Tiles {}, matcher settings {}.", run.tiles, run.settings);
    let mut totals = MatchSummary::default();
    let (mut feeds, mut failed, mut duplicates, mut without) = (0, 0, 0, Vec::new());
    for entry in &run.entries {
        if entry.duplicate_of.is_some() {
            duplicates += 1;
            continue;
        }
        feeds += 1;
        match &entry.result.outcome {
            MatchOutcome::Failed { .. } => failed += 1,
            MatchOutcome::Matched(m) => {
                let s = &m.summary;
                if s.agencies_passing == 0 {
                    without.push(entry.name.as_str());
                }
                totals.shapes += s.shapes;
                totals.shapes_clean += s.shapes_clean;
                totals.shapes_flagged += s.shapes_flagged;
                totals.shapes_failed += s.shapes_failed;
                totals.pattern_shapes += s.pattern_shapes;
                totals.pattern_shapes_placed += s.pattern_shapes_placed;
                totals.patterns += s.patterns;
                totals.patterns_placed += s.patterns_placed;
                totals.weekly_km += s.weekly_km;
                totals.weekly_km_with_shape += s.weekly_km_with_shape;
                totals.weekly_km_placed += s.weekly_km_placed;
            }
        }
    }
    let _ = writeln!(
        t,
        "Feeds: {feeds} ({duplicates} duplicates left out), {failed} failed to read, {} with no \
         passing agency.",
        without.len()
    );
    let _ = writeln!(
        t,
        "Shapes: {}: {} clean, {} flagged, {} failed. Patterns on shapes placed: {} of {}. \
         Patterns placed: {} of {}. Trip-km placed: {} (of trip-km with a shape, {}).",
        totals.shapes,
        totals.shapes_clean,
        totals.shapes_flagged,
        totals.shapes_failed,
        totals.pattern_shapes_placed,
        totals.pattern_shapes,
        totals.patterns_placed,
        totals.patterns,
        percent(totals.weekly_km_placed, totals.weekly_km),
        percent(totals.weekly_km_placed, totals.weekly_km_with_shape),
    );
    for entry in &run.entries {
        match &entry.result.outcome {
            MatchOutcome::Failed { kind, message } if entry.duplicate_of.is_none() => {
                let _ = writeln!(t, "\n== {} == failed ({kind}): {message}", entry.name);
            }
            _ => {
                if let Some(m) = matched(entry)
                    && m.summary.agencies_passing > 0
                {
                    feed_section(&mut t, &entry.name, &entry.result.sha256, &m.summary);
                }
            }
        }
    }
    if !without.is_empty() {
        let _ = writeln!(t, "\nFeeds with no passing agency: {}.", without.join(", "));
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::match_run::MatchResult;
    use crate::time::Day;

    #[test]
    fn a_duplicate_feeds_row_counts_nothing() {
        let mut feed_match = FeedMatch::default();
        feed_match.summary.trips = 5;
        feed_match.summary.weekly_km = 12.0;
        let result = MatchResult {
            survey_version: SURVEY_VERSION,
            match_version: MATCH_VERSION,
            reference_date: Day(20_000),
            sha256: "f00d".to_owned(),
            bytes: 1,
            tiles: "t".to_owned(),
            settings: "s".to_owned(),
            outcome: MatchOutcome::Matched(Box::new(feed_match)),
        };
        let entries = [
            MatchEntry {
                name: "a".to_owned(),
                result: result.clone(),
                duplicate_of: None,
            },
            MatchEntry {
                name: "b".to_owned(),
                result,
                duplicate_of: Some("a".to_owned()),
            },
        ];
        let out = tempfile::tempdir().expect("a temporary directory");
        let path = out.path().join("feeds.csv");
        write_feeds_table(&path, &entries).expect("written");
        let mut reader = csv::Reader::from_path(&path).expect("a table");
        let header = reader.headers().expect("a header").clone();
        let rows: Vec<csv::StringRecord> =
            reader.records().collect::<Result<_, _>>().expect("rows");
        let column = |row: &csv::StringRecord, name: &str| {
            let index = header.iter().position(|h| h == name).expect(name);
            row[index].to_owned()
        };
        assert_eq!(column(&rows[0], "status"), "matched");
        assert_eq!(column(&rows[0], "trips"), "5");
        assert_eq!(column(&rows[1], "status"), "duplicate");
        assert_eq!(column(&rows[1], "duplicate_of"), "a");
        // Every count is blank, so a sum over the column counts the feed once.
        for name in header.iter().skip(5) {
            assert_eq!(column(&rows[1], name), "", "{name}");
        }
        assert_eq!(rows[1].len(), header.len());
    }
}
