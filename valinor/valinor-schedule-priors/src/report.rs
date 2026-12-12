//! The run's combined outputs: tables of feeds, agencies, and regions, and a summary,
//! each named with the survey's version (`feeds-v4.csv`, `summary-v4.txt`, ...).
//!
//! The verdict is per agency; a feed's evidence is its passing agencies' evidence. Everything
//! here is computed from the per-feed results in feed name order, so the same results give the
//! same files byte for byte. A feed whose contents duplicate an earlier feed's is listed but
//! left out of every count.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use crate::constants::{
    GRID_RATIOS, INTERPOLATED_MIN_SHARE, MIN_STRETCH_KMH, PASS_MIN_VARYING_KM_SHARE,
    REGION_MIN_PATTERNS, SURVEY_VERSION, VARIES_MIN_RATIO, WHOLE_MINUTE_MIN_SHARE,
};
use crate::distance::LatLon;
use crate::error::RunError;
use crate::patterns::Variation;
use crate::region::Region;
use crate::run::{FeedEntry, Outcome, write_atomically};
use crate::stats::Histogram;
use crate::survey::{AgencySurvey, FailReason, FeedSurvey, StretchStats};
use crate::time::Day;
use crate::timepoints::TimepointMode;

/// Large metropolitan areas, to name the ones a survey leaves without evidence.
/// Roughly the world's largest urban areas, one per country or region where several are close.
const LARGE_URBAN_AREAS: [(&str, f64, f64); 48] = [
    ("Tokyo", 35.69, 139.69),
    ("Delhi", 28.61, 77.21),
    ("Shanghai", 31.23, 121.47),
    ("Dhaka", 23.81, 90.41),
    ("São Paulo", -23.55, -46.63),
    ("Cairo", 30.04, 31.24),
    ("Mexico City", 19.43, -99.13),
    ("Beijing", 39.90, 116.41),
    ("Mumbai", 19.08, 72.88),
    ("Osaka", 34.69, 135.50),
    ("Chongqing", 29.56, 106.55),
    ("Karachi", 24.86, 67.01),
    ("Kinshasa", -4.44, 15.27),
    ("Lagos", 6.52, 3.38),
    ("Istanbul", 41.01, 28.98),
    ("Buenos Aires", -34.60, -58.38),
    ("Kolkata", 22.57, 88.36),
    ("Manila", 14.60, 120.98),
    ("Guangzhou", 23.13, 113.26),
    ("Tianjin", 39.34, 117.36),
    ("Lahore", 31.55, 74.34),
    ("Bangalore", 12.97, 77.59),
    ("Rio de Janeiro", -22.91, -43.17),
    ("Shenzhen", 22.54, 114.06),
    ("Moscow", 55.76, 37.62),
    ("Chennai", 13.08, 80.27),
    ("Bogotá", 4.71, -74.07),
    ("Jakarta", -6.21, 106.85),
    ("Lima", -12.05, -77.04),
    ("Bangkok", 13.76, 100.50),
    ("Seoul", 37.57, 126.98),
    ("Hyderabad", 17.39, 78.49),
    ("London", 51.51, -0.13),
    ("Tehran", 35.69, 51.39),
    ("Chicago", 41.88, -87.63),
    ("Ho Chi Minh City", 10.82, 106.63),
    ("Luanda", -8.84, 13.23),
    ("New York", 40.71, -74.01),
    ("Kuala Lumpur", 3.15, 101.71),
    ("Riyadh", 24.71, 46.68),
    ("Baghdad", 33.32, 44.37),
    ("Santiago", -33.45, -70.67),
    ("Madrid", 40.42, -3.70),
    ("Nairobi", -1.29, 36.82),
    ("Addis Ababa", 9.03, 38.74),
    ("Johannesburg", -26.20, 28.05),
    ("Los Angeles", 34.05, -118.24),
    ("Sydney", -33.87, 151.21),
];

/// The feed used as the survey's sanity check: King County Metro.
const CHECK_FEED: &str = "us-wa-Metro-Transit";

/// The bars on the trip-km share of varying testable patterns shown in the summary's grid.
const SHARE_BARS: [f64; 4] = [0.1, 0.2, 0.3, 0.5];

/// Writes the tables and the summary into `out`.
///
/// # Errors
///
/// If a file can't be written.
pub fn write_reports(
    out: &Path,
    entries: &[FeedEntry],
    feeds_dir: &Path,
    reference: Day,
) -> Result<(), RunError> {
    let name =
        |stem: &str, extension: &str| out.join(format!("{stem}-v{SURVEY_VERSION}.{extension}"));
    write_feeds_table(&name("feeds", "csv"), entries)?;
    write_agencies_table(&name("agencies", "csv"), entries)?;
    let regions = region_rows(entries);
    write_regions_table(&name("regions", "csv"), &regions)?;
    let summary = summary(entries, &regions, feeds_dir, reference);
    write_atomically(&name("summary", "txt"), summary.as_bytes())
}

fn fmt_option(value: Option<f64>) -> String {
    value.map_or_else(String::new, |v| format!("{v:.4}"))
}

fn csv_error(path: &Path) -> impl Fn(csv::Error) -> RunError + '_ {
    move |source| RunError::Table {
        path: path.to_owned(),
        source,
    }
}

fn finish_table(path: &Path, writer: csv::Writer<Vec<u8>>) -> Result<(), RunError> {
    let bytes = writer
        .into_inner()
        .map_err(|error| csv_error(path)(error.into_error().into()))?;
    write_atomically(path, &bytes)
}

fn mode_name(mode: Option<TimepointMode>) -> String {
    mode.map_or_else(String::new, |m| m.name().to_owned())
}

fn reasons(reasons: &[FailReason]) -> String {
    reasons
        .iter()
        .map(|r| r.name())
        .collect::<Vec<_>>()
        .join(" ")
}

const FEED_COLUMNS: [&str; 71] = [
    "routes",
    "bus_routes",
    "bus_trips",
    "trips_with_shape",
    "trips_shape_missing",
    "trips_without_shape",
    "trips_without_stop_times",
    "timezones",
    "calendar_first",
    "calendar_last",
    "window_first",
    "window_last",
    "frequency_trips",
    "bus_stop_times",
    "stop_times_with_dist_share",
    "shape_points_with_dist_share",
    "distance_unit",
    "trip_units",
    "detour_ratio",
    "agencies",
    "timepoint_mode",
    "trips_by_mode",
    "timepoint_share",
    "whole_minutes",
    "whole_minute_share",
    "approximate_share",
    "untimed_share",
    "interpolated_share",
    "stretches",
    "stretches_shape_dist",
    "stretches_great_circle",
    "stretches_shape_dist_rejected",
    "stretches_unknown_length",
    "trips_out_of_order",
    "trips_too_few_timepoints",
    "trips_without_dates",
    "slow_runs",
    "slow_trips",
    "slow_weekly_km",
    "zone_converted_trip_dates",
    "zone_moved_trip_dates",
    "zone_moved_weekly_km",
    "unknown_zones",
    "raw_metres_p50",
    "raw_seconds_p50",
    "raw_stops_p50",
    "merged_metres_p50",
    "merged_seconds_p50",
    "merged_stops_p50",
    "dwell_capped_stretch_share",
    "dwell_capped_time_share",
    "patterns",
    "merged_patterns_without_runs",
    "testable_patterns",
    "varying_patterns",
    "varying_share",
    "varying_km_share",
    "null_varying_km_share",
    "night_testable_patterns",
    "night_varying_share",
    "null_night_varying_share",
    "slowest_over_light_p50",
    "weekly_trip_km",
    "no_night_km_share",
    "testable_km_share",
    "agencies_with_trips",
    "passing_agencies",
    "all_agencies_pass",
    "passing_trips",
    "passing_weekly_trip_km",
    "reasons",
];

fn write_feeds_table(path: &Path, entries: &[FeedEntry]) -> Result<(), RunError> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    let mut header: Vec<String> = [
        "feed",
        "sha256",
        "bytes",
        "status",
        "duplicate_of",
        "error_kind",
        "error",
    ]
    .map(str::to_owned)
    .to_vec();
    header.extend(FEED_COLUMNS.map(str::to_owned));
    header.push("regions".to_owned());
    writer.write_record(&header).map_err(csv_error(path))?;
    for entry in entries {
        let mut row: Vec<String> = vec![
            entry.name.clone(),
            entry.result.sha256.clone(),
            entry.result.bytes.to_string(),
        ];
        if let Some(original) = &entry.duplicate_of {
            row.extend(["duplicate".to_owned(), original.clone()]);
            row.resize(header.len(), String::new());
        } else {
            match &entry.result.outcome {
                Outcome::Failed { kind, message } => {
                    row.extend([
                        "failed".to_owned(),
                        String::new(),
                        kind.clone(),
                        message.clone(),
                    ]);
                    row.resize(header.len(), String::new());
                }
                Outcome::Surveyed(survey) => {
                    row.extend([
                        "surveyed".to_owned(),
                        String::new(),
                        String::new(),
                        String::new(),
                    ]);
                    row.extend(survey_cells(survey));
                }
            }
        }
        writer.write_record(&row).map_err(csv_error(path))?;
    }
    finish_table(path, writer)
}

fn survey_cells(s: &FeedSurvey) -> Vec<String> {
    let day = |day: Option<Day>| {
        day.and_then(Day::to_date)
            .map_or_else(String::new, |d| d.to_string())
    };
    let v = &s.variation;
    vec![
        s.routes.to_string(),
        s.bus_routes.to_string(),
        s.bus_trips.to_string(),
        s.trips_with_shape.to_string(),
        s.trips_shape_missing.to_string(),
        s.trips_without_shape.to_string(),
        s.trips_without_stop_times.to_string(),
        s.timezones.join(" "),
        day(s.calendar_span.map(|(a, _)| a)),
        day(s.calendar_span.map(|(_, b)| b)),
        day(s.window.map(|w| w.start)),
        day(s.window.map(|w| w.end)),
        s.frequency_trips.to_string(),
        s.bus_stop_times.to_string(),
        fmt_option(s.stop_times_with_dist_share),
        fmt_option(s.shape_points_with_dist_share),
        s.distance_unit
            .map_or_else(String::new, |u| format!("{u:?}").to_lowercase()),
        s.trip_units
            .iter()
            .map(|(unit, count)| format!("{unit}:{count}"))
            .collect::<Vec<_>>()
            .join(" "),
        fmt_option(s.detour_ratio),
        s.agencies.len().to_string(),
        mode_name(s.timepoint_mode),
        s.trips_by_mode
            .iter()
            .map(|(mode, trips)| format!("{mode}:{trips}"))
            .collect::<Vec<_>>()
            .join(" "),
        fmt_option(s.timepoint_share),
        s.whole_minutes.to_string(),
        fmt_option(s.whole_minute_share),
        fmt_option(s.approximate_share),
        fmt_option(s.untimed_share),
        fmt_option(s.interpolated_share),
        s.stretches.count.to_string(),
        s.stretches.length_shape_dist.to_string(),
        s.stretches.length_great_circle.to_string(),
        s.stretches.length_shape_dist_rejected.to_string(),
        s.stretches.length_unknown.to_string(),
        s.trips_out_of_order.to_string(),
        s.trips_too_few_timepoints.to_string(),
        s.trips_without_dates.to_string(),
        s.slow_runs.to_string(),
        s.slow_trips.to_string(),
        format!("{:.1}", s.slow_weekly_km),
        s.zone_converted_trip_dates.to_string(),
        s.zone_moved_trip_dates.to_string(),
        format!("{:.1}", s.zone_moved_weekly_km),
        s.unknown_zones.join(" "),
        fmt_option(s.stretches.metres_quantiles.median()),
        fmt_option(s.stretches.seconds_quantiles.median()),
        fmt_option(s.stretches.stops_quantiles.median()),
        fmt_option(s.merged.metres_quantiles.median()),
        fmt_option(s.merged.seconds_quantiles.median()),
        fmt_option(s.merged.stops_quantiles.median()),
        fmt_option(s.dwell_cap.stretch_share),
        fmt_option(s.dwell_cap.time_share),
        v.patterns.to_string(),
        s.merged_patterns_without_runs.to_string(),
        v.testable.to_string(),
        v.varying.to_string(),
        fmt_option(v.varying_share),
        fmt_option(v.varying_km_share),
        fmt_option(v.null_varying_km_share),
        v.night_testable.to_string(),
        fmt_option(v.night_varying_share),
        fmt_option(v.null_night_varying_share),
        fmt_option(v.slowest_over_light.quantile(0.5)),
        format!("{:.1}", v.weekly_km),
        fmt_option(v.no_night_km_share),
        fmt_option(v.testable_km_share),
        s.passing.agencies_with_trips.to_string(),
        s.passing.agencies.to_string(),
        s.all_agencies_pass.to_string(),
        s.passing.trips.to_string(),
        format!("{:.1}", s.passing.variation.weekly_km),
        reasons(&s.verdict.reasons),
        s.regions.len().to_string(),
    ]
}

fn write_agencies_table(path: &Path, entries: &[FeedEntry]) -> Result<(), RunError> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record([
            "feed",
            "agency_id",
            "routes",
            "trips",
            "trips_with_shape",
            "stop_times",
            "timepoint_mode",
            "timepoint_share",
            "whole_minute_share",
            "half_minute_share",
            "five_seconds_share",
            "approximate_share",
            "untimed_share",
            "interpolated_share",
            "seconds_in_runs_share",
            "minutes_in_runs_share",
            "minute_gaps",
            "minute_gaps_within_1s_share",
            "minute_gaps_within_15s_share",
            "patterns",
            "testable_patterns",
            "varying_patterns",
            "varying_share",
            "null_varying_share",
            "night_varying_share",
            "testable_km",
            "varying_km_share",
            "null_varying_km_share",
            "weekly_trip_km",
            "passes",
            "reasons",
        ])
        .map_err(csv_error(path))?;
    for (entry, survey) in surveys(entries) {
        for a in &survey.agencies {
            writer
                .write_record([
                    entry.name.clone(),
                    a.agency_id.clone(),
                    a.routes.to_string(),
                    a.trips.to_string(),
                    a.trips_with_shape.to_string(),
                    a.stop_times.to_string(),
                    mode_name(a.timepoint_mode),
                    fmt_option(a.timepoint_share),
                    fmt_option(a.whole_minute_share),
                    fmt_option(a.half_minute_share),
                    fmt_option(a.five_seconds_share),
                    fmt_option(a.approximate_share),
                    fmt_option(a.untimed_share),
                    fmt_option(a.interpolated_share),
                    fmt_option(a.seconds_in_runs_share),
                    fmt_option(a.minutes_in_runs_share),
                    a.minute_gaps.to_string(),
                    fmt_option(a.minute_gaps_within_1s_share),
                    fmt_option(a.minute_gaps_within_15s_share),
                    a.patterns.to_string(),
                    a.testable.to_string(),
                    a.varying.to_string(),
                    fmt_option(a.varying_share),
                    fmt_option(a.null_varying_share),
                    fmt_option(a.night_varying_share),
                    format!("{:.1}", a.testable_km),
                    fmt_option(a.varying_km_share),
                    fmt_option(a.null_varying_km_share),
                    format!("{:.1}", a.weekly_km),
                    a.verdict.passes.to_string(),
                    reasons(&a.verdict.reasons),
                ])
                .map_err(csv_error(path))?;
        }
    }
    finish_table(path, writer)
}

/// One region's evidence over the planet.
#[derive(Clone, Debug, Default)]
pub struct RegionRow {
    pub region: Region,
    pub feeds: u64,
    /// Feeds with a passing agency's pattern in the region.
    pub passing_feeds: u64,
    pub patterns: u64,
    pub passing_patterns: u64,
    pub weekly_km: f64,
    pub passing_weekly_km: f64,
}

/// The surveyed feeds, duplicates left out.
fn surveys(entries: &[FeedEntry]) -> impl Iterator<Item = (&FeedEntry, &FeedSurvey)> {
    entries
        .iter()
        .filter_map(|entry| match &entry.result.outcome {
            Outcome::Surveyed(survey) if entry.duplicate_of.is_none() => {
                Some((entry, survey.as_ref()))
            }
            _ => None,
        })
}

fn region_rows(entries: &[FeedEntry]) -> Vec<RegionRow> {
    let mut rows: BTreeMap<Region, RegionRow> = BTreeMap::new();
    for (_, survey) in surveys(entries) {
        for evidence in &survey.regions {
            let row = rows.entry(evidence.region).or_insert(RegionRow {
                region: evidence.region,
                ..RegionRow::default()
            });
            row.feeds += 1;
            row.patterns += evidence.patterns;
            row.weekly_km += evidence.weekly_km;
            if evidence.passing_patterns > 0 {
                row.passing_feeds += 1;
            }
            row.passing_patterns += evidence.passing_patterns;
            row.passing_weekly_km += evidence.passing_weekly_km;
        }
    }
    rows.into_values().collect()
}

fn write_regions_table(path: &Path, rows: &[RegionRow]) -> Result<(), RunError> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record([
            "south",
            "west",
            "tile_id",
            "feeds",
            "passing_feeds",
            "patterns",
            "passing_patterns",
            "weekly_trip_km",
            "passing_weekly_trip_km",
        ])
        .map_err(csv_error(path))?;
    for row in rows {
        writer
            .write_record([
                row.region.south.to_string(),
                row.region.west.to_string(),
                row.region.tile_id().to_string(),
                row.feeds.to_string(),
                row.passing_feeds.to_string(),
                row.patterns.to_string(),
                row.passing_patterns.to_string(),
                format!("{:.1}", row.weekly_km),
                format!("{:.1}", row.passing_weekly_km),
            ])
            .map_err(csv_error(path))?;
    }
    finish_table(path, writer)
}

fn percent(part: f64, whole: f64) -> String {
    if whole > 0.0 {
        format!("{:.1}%", 100.0 * part / whole)
    } else {
        "n/a".to_owned()
    }
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn count_percent(part: u64, whole: u64) -> String {
    percent(part as f64, whole as f64)
}

fn quantile_line(label: &str, histogram: &Histogram, digits: usize) -> String {
    let cells: Vec<String> = histogram
        .quantiles()
        .0
        .iter()
        .map(|q| q.map_or_else(|| "-".to_owned(), |v| format!("{v:.digits$}")))
        .collect();
    format!(
        "    {label:<10} p10 {:>8}  p25 {:>8}  p50 {:>8}  p75 {:>8}  p90 {:>8}",
        cells[0], cells[1], cells[2], cells[3], cells[4]
    )
}

/// The given quantiles of a list of values, as text.
fn picked_quantiles(values: &mut [f64], quantiles: &[f64]) -> String {
    values.sort_unstable_by(f64::total_cmp);
    if values.is_empty() {
        return "-".to_owned();
    }
    quantiles
        .iter()
        .map(|&q| {
            #[expect(clippy::cast_possible_truncation, reason = "an index")]
            #[expect(clippy::cast_sign_loss, reason = "q is in 0..1")]
            #[expect(clippy::cast_precision_loss, reason = "a small count")]
            let index = ((values.len() - 1) as f64 * q).round() as usize;
            format!("p{} {:.2}", q * 100.0, values[index])
        })
        .collect::<Vec<_>>()
        .join("  ")
}

/// Counts of shares in `bins` equal bins from 0 to 1, with their weights.
fn share_histogram(values: &[(f64, u64)], bins: usize) -> Vec<(u64, u64)> {
    let mut counts = vec![(0_u64, 0_u64); bins];
    for &(share, weight) in values {
        #[expect(clippy::cast_possible_truncation, reason = "a bin")]
        #[expect(clippy::cast_sign_loss, reason = "a share is not negative")]
        #[expect(clippy::cast_precision_loss, reason = "a small count")]
        let bin = ((share * bins as f64).floor() as usize).min(bins - 1);
        counts[bin].0 += 1;
        counts[bin].1 += weight;
    }
    counts
}

fn write_share_histogram(t: &mut String, values: &[(f64, u64)], bins: usize, unit: &str) {
    let width = 100 / bins;
    for (bin, (count, weight)) in share_histogram(values, bins).iter().enumerate() {
        let _ = writeln!(
            t,
            "      {:>3}-{:>3}%  {count:>5} agencies {weight:>10} {unit}",
            bin * width,
            (bin + 1) * width
        );
    }
}

/// Whether an agency fails for nothing but its variation.
fn only_flat(reasons: &[FailReason]) -> bool {
    reasons.iter().all(|&r| r == FailReason::Flat)
}

/// The share of an agency's testable trip-km varying at the `ratio`-th grid ratio, in the
/// data or in the null.
fn share_at(agency: &AgencySurvey, ratio: usize, null: bool) -> Option<f64> {
    let (varying, testable) = if null {
        (
            agency.null_varying_km_at.get(ratio)?,
            agency.null_testable_km,
        )
    } else {
        (agency.varying_km_at.get(ratio)?, agency.testable_km)
    };
    (testable > 0.0).then(|| varying / testable)
}

type Read<'a> = (&'a FeedEntry, &'a FeedSurvey);
type Agency<'a> = (&'a FeedEntry, &'a FeedSurvey, &'a AgencySurvey);

fn write_stretches(t: &mut String, label: &str, raw: &StretchStats, merged: &StretchStats) {
    let _ = writeln!(t, "Stretches, {label} (each trip's stretches once)");
    let _ = writeln!(t, "  before merging ({} stretches)", raw.metres.count());
    let _ = writeln!(t, "{}", quantile_line("metres", &raw.metres, 0));
    let _ = writeln!(t, "{}", quantile_line("seconds", &raw.seconds, 0));
    let _ = writeln!(t, "{}", quantile_line("stops", &raw.stops, 0));
    let _ = writeln!(
        t,
        "  after merging to 4 min and 1 km ({} stretches)",
        merged.metres.count()
    );
    let _ = writeln!(t, "{}", quantile_line("metres", &merged.metres, 0));
    let _ = writeln!(t, "{}", quantile_line("seconds", &merged.seconds, 0));
    let _ = writeln!(t, "{}", quantile_line("stops", &merged.stops, 0));
    let total = merged.length_shape_dist
        + merged.length_great_circle
        + merged.length_shape_dist_rejected
        + merged.length_unknown;
    let _ = writeln!(
        t,
        "  merged lengths (by their least-trusted part) from shape_dist_traveled {}, great-circle {}, shape_dist_traveled rejected {}, unknown {}; unmerged shape_dist_traveled rejected {}",
        count_percent(merged.length_shape_dist, total),
        count_percent(merged.length_great_circle, total),
        count_percent(merged.length_shape_dist_rejected, total),
        count_percent(merged.length_unknown, total),
        count_percent(raw.length_shape_dist_rejected, raw.count)
    );
}

/// How many feeds' lines a summary list holds.
const SUMMARY_FEEDS: usize = 12;

/// The summary's section on runs left out as too slow and hours moved to stops' time zones.
fn slow_and_zones(t: &mut String, read: &[Read<'_>]) {
    let slow_runs: u64 = read.iter().map(|(_, s)| s.slow_runs).sum();
    let slow_trips: u64 = read.iter().map(|(_, s)| s.slow_trips).sum();
    let slow_km: f64 = read.iter().map(|(_, s)| s.slow_weekly_km).sum();
    let mut slow: Vec<&Read<'_>> = read.iter().filter(|(_, s)| s.slow_runs > 0).collect();
    slow.sort_by(|a, b| {
        b.1.slow_runs
            .cmp(&a.1.slow_runs)
            .then(a.0.name.cmp(&b.0.name))
    });
    let _ = writeln!(
        t,
        "Runs over merged stretches slower than {MIN_STRETCH_KMH} km/h, left out: {slow_runs} in \
         {slow_trips} trips and {} feeds, {slow_km:.1} trip-km a week",
        slow.len()
    );
    for (entry, survey) in slow.iter().take(SUMMARY_FEEDS) {
        let _ = writeln!(
            t,
            "  {:<50} {:>8} runs in {:>6} trips, {:>10.1} trip-km a week",
            entry.name, survey.slow_runs, survey.slow_trips, survey.slow_weekly_km
        );
    }
    let converted: u64 = read.iter().map(|(_, s)| s.zone_converted_trip_dates).sum();
    let moved: u64 = read.iter().map(|(_, s)| s.zone_moved_trip_dates).sum();
    let moved_km: f64 = read.iter().map(|(_, s)| s.zone_moved_weekly_km).sum();
    let mut moving: Vec<&Read<'_>> = read
        .iter()
        .filter(|(_, s)| s.zone_moved_trip_dates > 0)
        .collect();
    moving.sort_by(|a, b| {
        b.1.zone_moved_weekly_km
            .total_cmp(&a.1.zone_moved_weekly_km)
            .then(a.0.name.cmp(&b.0.name))
    });
    let _ = writeln!(
        t,
        "Trip-dates at stops in another time zone than the agency's, converted to local hours: \
         {converted}; hour of the week moved: {moved} in {} feeds, {moved_km:.1} trip-km a week",
        moving.len()
    );
    for (entry, survey) in moving.iter().take(SUMMARY_FEEDS) {
        let _ = writeln!(
            t,
            "  {:<50} {:>10} of {:>10} trip-dates moved, {:>10.1} trip-km a week",
            entry.name,
            survey.zone_moved_trip_dates,
            survey.zone_converted_trip_dates,
            survey.zone_moved_weekly_km
        );
    }
    let mut unknown: Vec<&str> = read
        .iter()
        .flat_map(|(_, s)| s.unknown_zones.iter().map(String::as_str))
        .collect();
    unknown.sort_unstable();
    unknown.dedup();
    let _ = writeln!(t, "Time zone names not known: {}", unknown.join(" "));
    let _ = writeln!(t);
}

#[expect(clippy::too_many_lines, reason = "the summary's sections, in order")]
fn summary(
    entries: &[FeedEntry],
    regions: &[RegionRow],
    feeds_dir: &Path,
    reference: Day,
) -> String {
    let mut text = String::new();
    let t = &mut text;
    let date = reference
        .to_date()
        .map_or_else(|| reference.0.to_string(), |d| d.to_string());
    let _ = writeln!(t, "Schedule priors, stage 1: the survey");
    let _ = writeln!(t, "Feeds: {}", feeds_dir.display());
    let _ = writeln!(t, "Reference date: {date}; survey version {SURVEY_VERSION}");
    let _ = writeln!(
        t,
        "Verdict per agency: bus trips with shapes, and at least {:.0}% of the weekly trip-km on its testable patterns on patterns whose peak is {:.0}% or more over their light time (each pattern's fastest off-peak hours, ranked by their neighbours). A feed's evidence is its passing agencies'.",
        PASS_MIN_VARYING_KM_SHARE * 100.0,
        (VARIES_MIN_RATIO - 1.0) * 100.0
    );
    let _ = writeln!(t);

    // Feeds.
    let duplicates: Vec<&FeedEntry> = entries
        .iter()
        .filter(|e| e.duplicate_of.is_some())
        .collect();
    let failed = entries
        .iter()
        .filter(|e| e.duplicate_of.is_none() && matches!(e.result.outcome, Outcome::Failed { .. }))
        .count();
    let read: Vec<Read<'_>> = surveys(entries).collect();
    let with_bus = read.iter().filter(|(_, s)| s.stretches.count > 0).count();
    let _ = writeln!(t, "Feeds");
    let _ = writeln!(t, "  in the directory:       {}", entries.len());
    let _ = writeln!(t, "  duplicates skipped:     {}", duplicates.len());
    let _ = writeln!(t, "  read:                   {}", read.len());
    let _ = writeln!(t, "  failed to read:         {failed}");
    let _ = writeln!(t, "  with bus service:       {with_bus}");
    let any_pass = read.iter().filter(|(_, s)| s.verdict.passes).count();
    let all_pass = read.iter().filter(|(_, s)| s.all_agencies_pass).count();
    let _ = writeln!(t, "  with at least one passing agency: {any_pass}");
    let _ = writeln!(t, "  where every agency with bus trips passes: {all_pass}");
    let _ = writeln!(t, "  skipped as byte-identical to an earlier feed:");
    for entry in &duplicates {
        let _ = writeln!(
            t,
            "    {} = {}",
            entry.name,
            entry.duplicate_of.as_deref().unwrap_or("")
        );
    }
    let _ = writeln!(t);
    slow_and_zones(t, &read);

    // Agencies.
    let agencies: Vec<Agency<'_>> = read
        .iter()
        .flat_map(|&(entry, survey)| survey.agencies.iter().map(move |a| (entry, survey, a)))
        .filter(|(_, _, a)| a.trips > 0)
        .collect();
    let passing: Vec<&Agency<'_>> = agencies
        .iter()
        .filter(|(_, _, a)| a.verdict.passes)
        .collect();
    let trips = |set: &[&Agency<'_>]| set.iter().map(|(_, _, a)| a.trips).sum::<u64>();
    let km = |set: &[&Agency<'_>]| set.iter().map(|(_, _, a)| a.weekly_km).sum::<f64>();
    let all: Vec<&Agency<'_>> = agencies.iter().collect();
    let (all_trips, all_km) = (trips(&all), km(&all));
    let without_shapes: Vec<&Agency<'_>> = agencies
        .iter()
        .filter(|(_, _, a)| a.verdict.passes_without_shapes)
        .collect();
    let _ = writeln!(t, "Agencies");
    let _ = writeln!(t, "  with bus trips:         {}", agencies.len());
    let _ = writeln!(t, "  passing:                {}", passing.len());
    let _ = writeln!(
        t,
        "  passing share of bus trips:            {} (of {all_trips} trips)",
        count_percent(trips(&passing), all_trips)
    );
    let _ = writeln!(
        t,
        "  passing share of bus trip-km per week: {} (of {all_km:.0} km)",
        percent(km(&passing), all_km)
    );
    let _ = writeln!(
        t,
        "  passing if shapes were not required:   {} agencies, {} of trips, {} of trip-km",
        without_shapes.len(),
        count_percent(trips(&without_shapes), all_trips),
        percent(km(&without_shapes), all_km)
    );
    let mut main: BTreeMap<FailReason, (u64, u64)> = BTreeMap::new();
    let mut any: BTreeMap<FailReason, u64> = BTreeMap::new();
    for (_, _, agency) in &agencies {
        if let Some(&first) = agency.verdict.reasons.first() {
            let slot = main.entry(first).or_default();
            slot.0 += 1;
            slot.1 += agency.trips;
        }
        for &reason in &agency.verdict.reasons {
            *any.entry(reason).or_default() += 1;
        }
    }
    let _ = writeln!(
        t,
        "  why agencies do not pass (main reason: agencies, bus trips; any reason: agencies)"
    );
    for (reason, (count, trips)) in &main {
        let _ = writeln!(
            t,
            "    {:<22} {count:>5} agencies {trips:>10} trips   any: {:>5}",
            reason.name(),
            any.get(reason).copied().unwrap_or(0)
        );
    }
    let _ = writeln!(t);

    // The bar against the null.
    let judged: Vec<&Agency<'_>> = agencies
        .iter()
        .filter(|(_, _, a)| only_flat(&a.verdict.reasons))
        .collect();
    let mut observed: Vec<f64> = judged
        .iter()
        .filter_map(|(_, _, a)| a.varying_km_share)
        .collect();
    let mut null: Vec<f64> = judged
        .iter()
        .filter_map(|(_, _, a)| a.null_varying_km_share)
        .collect();
    let null_passing: Vec<&Agency<'_>> = judged
        .iter()
        .copied()
        .filter(|(_, _, a)| {
            a.null_varying_km_share
                .is_some_and(|s| s >= PASS_MIN_VARYING_KM_SHARE)
        })
        .collect();
    let both: Vec<&Agency<'_>> = passing
        .iter()
        .copied()
        .filter(|(_, _, a)| {
            a.null_varying_km_share
                .is_some_and(|s| s >= PASS_MIN_VARYING_KM_SHARE)
        })
        .collect();
    let _ = writeln!(
        t,
        "The bar against the null (each pattern's times shuffled among its hours; agencies with shapes and testable trip-km: {})",
        judged.len()
    );
    let _ = writeln!(
        t,
        "  trip-km share of testable patterns varying, real: {}",
        picked_quantiles(&mut observed, &[0.1, 0.25, 0.5, 0.75, 0.9, 0.99])
    );
    let _ = writeln!(
        t,
        "  the same in the null:                             {}",
        picked_quantiles(&mut null, &[0.1, 0.25, 0.5, 0.75, 0.9, 0.99])
    );
    let _ = writeln!(
        t,
        "  agencies passing: real {} ({} of trips, {} of trip-km); null {} ({} of trips, {} of trip-km)",
        passing.len(),
        count_percent(trips(&passing), all_trips),
        percent(km(&passing), all_km),
        null_passing.len(),
        count_percent(trips(&null_passing), all_trips),
        percent(km(&null_passing), all_km)
    );
    let _ = writeln!(
        t,
        "  passing agencies that also pass in the null: {} ({} of passing trip-km)",
        both.len(),
        percent(km(&both), km(&passing))
    );
    let _ = writeln!(
        t,
        "  grid (exact ratios): agencies passing, share of trips, share of trip-km; real | null"
    );
    for (index, &ratio) in GRID_RATIOS.iter().enumerate() {
        for bar in SHARE_BARS {
            let pick = |null: bool| -> Vec<&Agency<'_>> {
                judged
                    .iter()
                    .copied()
                    .filter(|(_, _, a)| share_at(a, index, null).is_some_and(|s| s >= bar))
                    .collect()
            };
            let (observed, null) = (pick(false), pick(true));
            let current = (ratio - VARIES_MIN_RATIO).abs() < 1e-9
                && (bar - PASS_MIN_VARYING_KM_SHARE).abs() < 1e-9;
            let _ = writeln!(
                t,
                "    peak >= {ratio:.2} x light on >= {:>2.0}% of trip-km: {:>5} {:>6} {:>6} | {:>5} {:>6} {:>6}{}",
                bar * 100.0,
                observed.len(),
                count_percent(trips(&observed), all_trips),
                percent(km(&observed), all_km),
                null.len(),
                count_percent(trips(&null), all_trips),
                percent(km(&null), all_km),
                if current { "  (current)" } else { "" }
            );
        }
    }
    let _ = writeln!(t);

    // Small passing agencies.
    let passing_km = km(&passing);
    let _ = writeln!(
        t,
        "Passing agencies by size (agencies, share of passing trip-km)"
    );
    for (label, keep) in [
        (
            "1 bus route",
            (|a| a.routes <= 1) as fn(&AgencySurvey) -> bool,
        ),
        ("2-3 bus routes", |a| (2..=3).contains(&a.routes)),
        ("4-9 bus routes", |a| (4..=9).contains(&a.routes)),
        ("10+ bus routes", |a| a.routes >= 10),
        ("1-4 testable patterns", |a| a.testable < 5),
        ("5-19 testable patterns", |a| (5..20).contains(&a.testable)),
        ("20+ testable patterns", |a| a.testable >= 20),
    ] {
        let set: Vec<&Agency<'_>> = passing
            .iter()
            .copied()
            .filter(|(_, _, a)| keep(a))
            .collect();
        let _ = writeln!(
            t,
            "  {label:<24} {:>5} agencies {:>7} of passing trip-km",
            set.len(),
            percent(km(&set), passing_km)
        );
    }
    let _ = writeln!(t);

    // Timepoint modes.
    let mut modes: BTreeMap<TimepointMode, (u64, u64, u64, f64)> = BTreeMap::new();
    for (_, _, agency) in &agencies {
        let Some(mode) = agency.timepoint_mode else {
            continue;
        };
        let slot = modes.entry(mode).or_default();
        slot.0 += 1;
        slot.1 += agency.trips;
        if agency.verdict.passes {
            slot.2 += 1;
            slot.3 += agency.weekly_km;
        }
    }
    let _ = writeln!(
        t,
        "Timepoint modes, by agency (agencies, bus trips, passing agencies, share of passing trip-km)"
    );
    for (mode, (count, trips, passing, km)) in &modes {
        let _ = writeln!(
            t,
            "  {:<16} {count:>5} agencies {trips:>10} trips {passing:>5} passing {:>7}",
            mode.name(),
            percent(*km, passing_km)
        );
    }
    let _ = writeln!(t);

    // How agencies that mark nothing time their stops: reporting only.
    let unmarked: Vec<&Agency<'_>> = agencies
        .iter()
        .filter(|(_, _, a)| {
            matches!(
                a.timepoint_mode,
                Some(
                    TimepointMode::Interpolated
                        | TimepointMode::WholeMinutes
                        | TimepointMode::NotFound
                )
            )
        })
        .collect();
    let shares = |field: fn(&AgencySurvey) -> Option<f64>| -> Vec<(f64, u64)> {
        unmarked
            .iter()
            .filter_map(|(_, _, a)| field(a).map(|s| (s, a.trips)))
            .collect()
    };
    let _ = writeln!(
        t,
        "Agencies that time every stop and mark nothing ({} agencies; reporting only)",
        unmarked.len()
    );
    let _ = writeln!(
        t,
        "  every timed stop outside the constant-pace runs found is a timepoint; labels: interpolated if >= {:.0}% of stop times are in runs, else whole_minutes if >= {:.0}% are whole minutes, else not_found",
        INTERPOLATED_MIN_SHARE * 100.0,
        WHOLE_MINUTE_MIN_SHARE * 100.0
    );
    let _ = writeln!(t, "  share of stop times inside constant-pace runs:");
    write_share_histogram(t, &shares(|a| a.interpolated_share), 10, "trips");
    let _ = writeln!(t, "  share of timed stop times on a whole minute:");
    write_share_histogram(t, &shares(|a| a.whole_minute_share), 10, "trips");
    let _ = writeln!(t, "  share of timed stop times on a multiple of 5 s:");
    write_share_histogram(t, &shares(|a| a.five_seconds_share), 10, "trips");
    let with_runs: u64 = read.iter().map(|(_, s)| s.merged_patterns).sum();
    let without_runs: u64 = read
        .iter()
        .map(|(_, s)| s.merged_patterns_without_runs)
        .sum();
    let _ = writeln!(
        t,
        "  merged patterns with timepoints from the runs: {with_runs}; if every timed stop were a timepoint: {without_runs} ({} more)",
        count_percent(without_runs.saturating_sub(with_runs), with_runs)
    );
    let _ = writeln!(t);

    // Stretches.
    let mut all_raw = StretchStats::default();
    let mut all_merged = StretchStats::default();
    let mut passing_raw = StretchStats::default();
    let mut passing_merged = StretchStats::default();
    for (raw, merged, source) in [
        (&mut all_raw, &mut all_merged, false),
        (&mut passing_raw, &mut passing_merged, true),
    ] {
        raw.metres = Histogram::new(crate::constants::LENGTH_BIN_M);
        raw.seconds = Histogram::whole();
        raw.stops = Histogram::whole();
        merged.metres = Histogram::new(crate::constants::LENGTH_BIN_M);
        merged.seconds = Histogram::whole();
        merged.stops = Histogram::whole();
        for (_, survey) in &read {
            let (r, m) = if source {
                (&survey.passing.stretches, &survey.passing.merged)
            } else {
                (&survey.stretches, &survey.merged)
            };
            for (into, from) in [(&mut *raw, r), (&mut *merged, m)] {
                into.count += from.count;
                into.metres.merge(&from.metres);
                into.seconds.merge(&from.seconds);
                into.stops.merge(&from.stops);
                into.length_shape_dist += from.length_shape_dist;
                into.length_great_circle += from.length_great_circle;
                into.length_shape_dist_rejected += from.length_shape_dist_rejected;
                into.length_unknown += from.length_unknown;
            }
        }
    }
    write_stretches(t, "all feeds with bus service", &all_raw, &all_merged);
    let dwell = |passing: bool| {
        let (mut capped, mut all) = (0_u64, 0_u64);
        for (_, survey) in &read {
            let cap = if passing {
                &survey.passing.dwell_cap
            } else {
                &survey.dwell_cap
            };
            capped += cap.capped_stretches;
            all += cap.stretches;
        }
        count_percent(capped, all)
    };
    let _ = writeln!(
        t,
        "  dwell cap (15 s a stop over half the fastest time): {} of merged stretches",
        dwell(false)
    );
    let _ = writeln!(t);
    write_stretches(t, "passing agencies", &passing_raw, &passing_merged);
    let _ = writeln!(
        t,
        "  dwell cap (15 s a stop over half the fastest time): {} of merged stretches",
        dwell(true)
    );
    let _ = writeln!(t);

    // Testability and variation.
    let pooled =
        |field: fn(&Variation) -> u64| read.iter().map(|(_, s)| field(&s.variation)).sum::<u64>();
    let pooled_km = |field: fn(&Variation) -> f64, passing: bool| {
        read.iter()
            .map(|(_, s)| {
                field(if passing {
                    &s.passing.variation
                } else {
                    &s.variation
                })
            })
            .sum::<f64>()
    };
    let _ = writeln!(
        t,
        "Testable patterns (peak service, and at least 3 off-peak hours ranked by service within 3 hours)"
    );
    let _ = writeln!(
        t,
        "  patterns with service: {}; testable: {}; testable against weekday nights (v2): {}",
        pooled(|v| v.patterns),
        pooled(|v| v.testable),
        pooled(|v| v.night_testable)
    );
    let _ = writeln!(
        t,
        "  trip-km on testable patterns: {}; on patterns with no weekday night (21-05) service: {}",
        percent(
            pooled_km(|v| v.testable_km, false),
            pooled_km(|v| v.weekly_km, false)
        ),
        percent(
            read.iter()
                .map(|(_, s)| s.variation.no_night_km_share.unwrap_or(0.0) * s.variation.weekly_km)
                .sum::<f64>(),
            pooled_km(|v| v.weekly_km, false)
        )
    );
    let _ = writeln!(
        t,
        "  testable trip-km varying, pooled: all {} (null {}); passing agencies {} (null {})",
        percent(
            pooled_km(|v| v.varying_km, false),
            pooled_km(|v| v.testable_km, false)
        ),
        percent(
            pooled_km(|v| v.null_varying_km, false),
            pooled_km(|v| v.null_testable_km, false)
        ),
        percent(
            pooled_km(|v| v.varying_km, true),
            pooled_km(|v| v.testable_km, true)
        ),
        percent(
            pooled_km(|v| v.null_varying_km, true),
            pooled_km(|v| v.null_testable_km, true)
        ),
    );
    let _ = writeln!(
        t,
        "  testable patterns varying, pooled: {} (null {}); against weekday nights {} (null {})",
        count_percent(pooled(|v| v.varying), pooled(|v| v.testable)),
        count_percent(pooled(|v| v.null_varying), pooled(|v| v.null_testable)),
        count_percent(pooled(|v| v.night_varying), pooled(|v| v.night_testable)),
        count_percent(
            pooled(|v| v.null_night_varying),
            pooled(|v| v.null_night_testable)
        ),
    );
    let mut slowest = Histogram::new(crate::constants::RATIO_BIN);
    for (_, survey) in &read {
        slowest.merge(&survey.passing.variation.slowest_over_light);
    }
    let _ = writeln!(
        t,
        "{}",
        quantile_line(
            "slowest hour over light time, passing agencies' patterns:",
            &slowest,
            3
        )
        .replacen("    ", "  ", 1)
    );
    let mut curve_rows = Vec::new();
    for hour in 0..24 {
        let (mut weighted, mut weight) = (0.0, 0.0);
        for (_, survey) in &read {
            let v = &survey.passing.variation;
            if let Some(value) = v.weekday_curve.get(hour).copied().flatten() {
                weighted += value * v.testable_km;
                weight += v.testable_km;
            }
        }
        curve_rows.push((weight > 0.0).then(|| weighted / weight));
    }
    let _ = writeln!(
        t,
        "  weekday hour-of-day curve of passing agencies' testable patterns, trip-km-weighted mean of time / light time:"
    );
    let line: Vec<String> = curve_rows
        .iter()
        .enumerate()
        .map(|(hour, value)| {
            format!(
                "{hour:02} {}",
                value.map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"))
            )
        })
        .collect();
    for chunk in line.chunks(6) {
        let _ = writeln!(t, "    {}", chunk.join("   "));
    }
    let _ = writeln!(t);

    // Regions.
    let with_passing = regions.iter().filter(|r| r.passing_patterns > 0).count();
    let well_covered = regions
        .iter()
        .filter(|r| r.passing_patterns >= REGION_MIN_PATTERNS)
        .count();
    let _ = writeln!(
        t,
        "Regions (4° squares, named by their south-west corner; passing = patterns of passing agencies)"
    );
    let _ = writeln!(t, "  squares with any evidence:          {}", regions.len());
    let _ = writeln!(t, "  squares with passing evidence:      {with_passing}");
    let _ = writeln!(
        t,
        "  squares with >= {REGION_MIN_PATTERNS} passing patterns:  {well_covered}"
    );
    let mut top: Vec<&RegionRow> = regions.iter().collect();
    top.sort_by(|a, b| {
        b.passing_patterns
            .cmp(&a.passing_patterns)
            .then(b.passing_weekly_km.total_cmp(&a.passing_weekly_km))
            .then(a.region.cmp(&b.region))
    });
    let _ = writeln!(t, "  the 20 squares with the most passing patterns:");
    let _ = writeln!(
        t,
        "    {:<10} {:>5} {:>7} {:>9} {:>9} {:>13} {:>13}",
        "square", "feeds", "passing", "patterns", "passing", "km/wk", "passing km/wk"
    );
    for row in top.iter().take(20) {
        let _ = writeln!(
            t,
            "    {:<10} {:>5} {:>7} {:>9} {:>9} {:>13.0} {:>13.0}",
            row.region.to_string(),
            row.feeds,
            row.passing_feeds,
            row.patterns,
            row.passing_patterns,
            row.weekly_km,
            row.passing_weekly_km
        );
    }
    let by_region: BTreeMap<Region, &RegionRow> = regions.iter().map(|r| (r.region, r)).collect();
    let _ = writeln!(t, "  large urban areas:");
    for (name, lat, lon) in LARGE_URBAN_AREAS {
        let Some(position) = LatLon::new(lat, lon) else {
            continue;
        };
        let region = Region::of(position);
        let note = by_region.get(&region).map_or_else(
            || "no feed at all".to_owned(),
            |r| {
                format!(
                    "{} feeds, {} patterns, {} passing",
                    r.feeds, r.patterns, r.passing_patterns
                )
            },
        );
        let _ = writeln!(t, "    {name:<18} {:<10} {note}", region.to_string());
    }
    let _ = writeln!(t);

    // The sanity check.
    let _ = writeln!(t, "Sanity check: {CHECK_FEED} (King County Metro)");
    match read.iter().find(|(e, _)| e.name == CHECK_FEED) {
        None => {
            let _ = writeln!(t, "  not surveyed");
        }
        Some((_, s)) => {
            let _ = writeln!(
                t,
                "  timepoint mode {}, timepoint share {}, whole minutes {}",
                mode_name(s.timepoint_mode),
                fmt_option(s.timepoint_share),
                s.whole_minutes
            );
            for a in s.agencies.iter().filter(|a| a.trips > 0) {
                let _ = writeln!(
                    t,
                    "  agency {:?}: {} routes, {} trips, mode {}, testable {} of {} patterns, varying trip-km share {} (null {}), passes {}",
                    a.agency_id,
                    a.routes,
                    a.trips,
                    mode_name(a.timepoint_mode),
                    a.testable,
                    a.patterns,
                    fmt_option(a.varying_km_share),
                    fmt_option(a.null_varying_km_share),
                    a.verdict.passes
                );
            }
            let _ = writeln!(
                t,
                "  unmerged stretch medians: {} m, {} stops, {} s",
                fmt_option(s.stretches.metres_quantiles.median()),
                fmt_option(s.stretches.stops_quantiles.median()),
                fmt_option(s.stretches.seconds_quantiles.median())
            );
            let _ = writeln!(
                t,
                "  merged stretch medians:   {} m, {} stops, {} s",
                fmt_option(s.merged.metres_quantiles.median()),
                fmt_option(s.merged.stops_quantiles.median()),
                fmt_option(s.merged.seconds_quantiles.median())
            );
            let v = &s.variation;
            let _ = writeln!(
                t,
                "  patterns {}, testable {}, varying {} ({} of patterns, {} of trip-km); against nights {} of {}; slowest hour over light p50 {}",
                v.patterns,
                v.testable,
                v.varying,
                fmt_option(v.varying_share),
                fmt_option(v.varying_km_share),
                fmt_option(v.night_varying_share),
                v.night_testable,
                fmt_option(v.slowest_over_light.quantile(0.5))
            );
            let _ = writeln!(
                t,
                "  distance unit {:?}, detour {}, dwell cap {} of stretches",
                s.distance_unit,
                fmt_option(s.detour_ratio),
                fmt_option(s.dwell_cap.stretch_share)
            );
        }
    }
    let _ = writeln!(t);
    let zones: BTreeSet<&str> = read
        .iter()
        .flat_map(|(_, s)| s.timezones.iter().map(String::as_str))
        .collect();
    let _ = writeln!(t, "Time zones: {} distinct", zones.len());
    text
}
