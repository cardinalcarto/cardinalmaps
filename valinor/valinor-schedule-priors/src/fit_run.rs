//! The stage 4 run: every feed's timed placements fitted into one priors file, with its report.
//!
//! It runs stages 2 and 3 first ([`run_times`], keeping their stored results), so the file
//! always rests on the tiles, settings, and reference date it names. Then:
//!
//! 1. Every placement of every feed that was matched and timed goes into the fit
//!    ([`crate::fit::fit`]).
//! 2. The fit becomes a `valinor_speed_profile` version 4 grid with the nightly job's writer
//!    ([`grid`]: curves and region values where the file covers a region and group, a tile or
//!    district only where it changes some hour by 2% or more from its parent), and the file is
//!    read back through every check `valinor-sif` applies on load. With
//!    [`WrittenAreas::RegionsOnly`] (the default) the file holds the curves and region values
//!    alone: tiles and districts are still fitted and reported, but not written (the region
//!    values don't depend on them: the hierarchy fits regions first, from their own
//!    observations).
//! 3. **The check:** the held-out patterns' week shapes, predicted by the file as costing reads
//!    it ([`predict`]) and by no time of day, each with the pattern's own scale. A file that
//!    predicts them no better than no time of day, or whose check could score no held-out
//!    pattern in a region and group it covers, is written as `priors.refused.json`, with the
//!    reason in the report.
//! 4. The report: `report.json` (everything), `report.txt` (for reading), and `patterns.csv`
//!    (one row per placement: what became of it).
//!
//! The files are written in an order that keeps a run's directory readable whatever happens: an
//! earlier run's priors file (of either name) is removed first, then the reports are written, and
//! the priors file last. So the directory never holds both `priors.json` and
//! `priors.refused.json`, and a run that stops partway leaves no priors file beside reports that
//! aren't its own.
//!
//! Everything goes to `OUT/<name>/`. The same stored results and options always give the same
//! files, byte for byte: nothing in them is about the run.
//!
//! Stage 5 ([`crate::image_run`]) runs the same stages and fit ([`Fitted`]), and writes the same
//! reports, before it writes the files by region.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;
use thiserror::Error;
use valinor_sif::speed_profile::{Grid, GridProblem, SpeedProfile, SpeedProfileError};
use valinor_trace_priors::constants::{
    GROUP_CARRY, K_DISTRICT_FALLBACK_KM, K_REGION_KM, K_TILE_FALLBACK_KM, MIN_DIFFERENCE, round,
};
use valinor_trace_priors::model::{HOURS, Prior};
use valinor_trace_priors::output::{Written, grid};
use valinor_trace_priors::score::{ErrorSum, predict};
use valinor_trace_priors::shrink::{Curves, Fits};
use valinor_trace_report::{CalendarDate, Cell, ClassGroup, CurveRegion};

use crate::constants::{
    ALL_DAY_MIN_WEEKDAY_HOURS, CONGESTED_LIGHT_CURVE, CURVE_MIN_PATTERNS, DWELL_CAP_SHARE,
    FIT_K_CURVE_HOUR_KM, FIT_LEVEL, FIT_MAX_DEPTH, FIT_VERSION, HOLDOUT_ONE_IN, MATCH_VERSION,
    MIN_HOUR_SERVICE_SHARE, MIN_STRETCH_KMH, MOTORWAY_SIDE_MIN_SHARE, QUANTILES,
    REGION_MIN_PATTERNS, SURVEY_VERSION, TIMES_VERSION,
};
use crate::error::RunError;
use crate::fit::{
    CellShare, FitOptions, FitOutput, GroupCurve, PatternInput, Prepared, fit, light_curve_mean,
    week_shape_error,
};
use crate::match_run::{MatchConfig, MatchOutcome};
use crate::run::write_atomically;
use crate::times_run::{TimesJobs, TimesOutcome, TimesRun, run_times};

/// What a stage 4 run needs.
#[derive(Clone, Debug)]
pub struct FitConfig {
    /// Stages 2 and 3's inputs and where their results are kept.
    pub stages: MatchConfig,
    /// How many feeds stage 3 times at once, and the memory they may hold.
    pub jobs: TimesJobs,
    /// Where the run's directory goes, and its name.
    pub out: PathBuf,
    pub name: String,
    pub options: FitOptions,
    /// Which areas' values the file holds.
    pub areas: WrittenAreas,
}

/// Which areas' values a priors file holds.
///
/// Either way the fit is the same, and the report lists every tile and district fitted, marking
/// those written; only the file differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WrittenAreas {
    /// Region values where the file covers a region and group, and tiles and districts where
    /// they differ enough from their parents (for checks).
    RegionsAndCells,
    /// Region values only: the design's, and the default. Tiles' and districts' depths barely
    /// agree with ones measured from bus positions, and a file without them predicts measured
    /// bus times as well.
    #[default]
    RegionsOnly,
}

impl WrittenAreas {
    /// The name in the file's source and the report.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::RegionsAndCells => "regions_and_cells",
            Self::RegionsOnly => "regions_only",
        }
    }
}

/// The file's grid from the fit's curves and values, holding the areas `areas` asks for.
///
/// # Errors
///
/// As [`grid`].
fn file_grid(
    curves: &Curves,
    fits: &Fits,
    covered: &BTreeMap<(CurveRegion, ClassGroup), [f64; HOURS]>,
    areas: WrittenAreas,
) -> Result<(Grid, Written), GridProblem> {
    let regions_only;
    let fits = match areas {
        WrittenAreas::RegionsAndCells => fits,
        WrittenAreas::RegionsOnly => {
            // The writer writes a tile or district only from these maps, so emptying them
            // leaves curves and region values exactly as they would otherwise be written.
            regions_only = Fits {
                global: fits.global.clone(),
                regions: fits.regions.clone(),
                tiles: BTreeMap::new(),
                districts: BTreeMap::new(),
            };
            &regions_only
        }
    };
    grid(curves, fits, covered, &BTreeMap::new(), &BTreeMap::new())
}

/// A failure of the run as a whole.
#[derive(Debug, Error)]
pub enum FitError {
    #[error(transparent)]
    Run(#[from] RunError),
    /// Nothing to write, or a value out of range (which the fit's clamping rules out).
    #[error("build the priors file's grid: {0}")]
    Grid(#[from] GridProblem),
    /// The file doesn't pass `valinor-sif`'s checks.
    #[error("write the priors file: {0}")]
    Profile(#[from] SpeedProfileError),
    #[error("the reference date {0} is outside the dates a priors file may hold")]
    Date(String),
    #[error("encode the report: {0}")]
    Encode(#[from] serde_json::Error),
    #[error("name the run's directory: {0:?} is not a plain name")]
    Name(String),
}

/// The check on held-out patterns.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct HoldoutCheck {
    /// Held-out patterns scored, and those of them in regions and groups the file covers.
    pub patterns: usize,
    pub covered_patterns: usize,
    /// Held-out patterns that couldn't be scored (no trips a week at any hour), counted nowhere
    /// else in the check.
    pub unscored: usize,
    /// Relative RMS error of their week shapes (trip-km weighted), by the file and by no time of
    /// day, over the covered patterns (the check) and over all.
    pub file: Option<f64>,
    pub no_time_of_day: Option<f64>,
    pub file_all: Option<f64>,
    pub no_time_of_day_all: Option<f64>,
    /// The same by class group, covered patterns only: (file, no time of day, patterns).
    pub by_group: BTreeMap<String, (Option<f64>, Option<f64>, usize)>,
    /// Whether the file predicts the covered held-out patterns better than no time of day.
    /// A check that could score none of them refuses the file: it says nothing for it.
    pub passes: bool,
    /// Why the check refuses the file, in plain words (`None` when it passes).
    pub refusal: Option<String>,
}

/// The check's verdict on the covered held-out patterns' errors, by the file and by no time
/// of day, as computed (not rounded as the report shows them): `Ok` when the file predicts
/// better, else the reason it is refused.
fn verdict(file: Option<f64>, no_time_of_day: Option<f64>) -> Result<(), String> {
    match (file, no_time_of_day) {
        (Some(f), Some(n)) if f < n => Ok(()),
        (Some(f), Some(n)) => Err(format!(
            "the file predicts the held-out patterns' week shapes no better than no time of day \
             (error {f:.4} against {n:.4})"
        )),
        _ => Err(
            "no held-out pattern in a region and class group the file covers could be \
             scored, so the check has nothing to judge the file by"
                .to_owned(),
        ),
    }
}

/// What a run made.
#[derive(Clone, Debug)]
pub struct FitRunOutput {
    /// The file written, and whether the check refused it.
    pub path: PathBuf,
    pub refused: bool,
    pub check: HoldoutCheck,
    pub written: Written,
}

/// A feed that went into the fit.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct FeedEntry {
    pub(crate) name: String,
    pub(crate) sha256: String,
    window_weeks: f64,
    pub(crate) placements: usize,
    /// Trips' runs over its placements left out as too slow (stage 3's `stretches_too_slow`).
    stretches_too_slow: u64,
    /// Why a feed added nothing: not matched, not timed, or stage 3's placements don't line up
    /// with stage 2's.
    pub(crate) left_out: Option<String>,
}

/// The run's feeds and their placements as fit inputs.
pub(crate) fn collect(run: &TimesRun) -> (Vec<FeedEntry>, Vec<PatternInput<'_>>) {
    let mut feeds = Vec::new();
    let mut inputs = Vec::new();
    for entry in run.entries.iter().filter(|e| e.duplicate_of.is_none()) {
        let mut feed = FeedEntry {
            name: entry.name.clone(),
            sha256: entry.matched.sha256.clone(),
            window_weeks: 0.0,
            placements: 0,
            stretches_too_slow: 0,
            left_out: None,
        };
        match (&entry.matched.outcome, &entry.times.outcome) {
            (MatchOutcome::Matched(m), TimesOutcome::Timed(t)) => {
                let lines_up = m.placed.len() == t.placements.len()
                    && m.placed
                        .iter()
                        .zip(&t.placements)
                        .all(|(p, q)| p.pattern == q.pattern && p.shape_id == q.shape_id);
                if lines_up {
                    feed.window_weeks = t.window_weeks;
                    feed.placements = m.placed.len();
                    feed.stretches_too_slow = t.summary.stretches_too_slow;
                    let index = feeds.len();
                    inputs.extend(m.placed.iter().zip(&t.placements).map(|(placed, times)| {
                        PatternInput {
                            feed: index,
                            feed_sha256: &entry.matched.sha256,
                            window_weeks: t.window_weeks,
                            placed,
                            times,
                        }
                    }));
                } else {
                    feed.left_out = Some("times_mismatch".to_owned());
                }
            }
            (MatchOutcome::Failed { kind, .. }, _) => {
                feed.left_out = Some(format!("not_matched:{kind}"));
            }
            (_, TimesOutcome::Failed { kind, .. }) => {
                feed.left_out = Some(format!("not_timed:{kind}"));
            }
        }
        feeds.push(feed);
    }
    (feeds, inputs)
}

/// An error for the report, rounded.
fn rms(sum: &ErrorSum) -> Option<f64> {
    sum.relative_rms().map(round)
}

/// Scores the held-out patterns with `file`, the file's ratio for a cell at an hour as costing
/// reads it (see the module documentation).
pub(crate) fn check(out: &FitOutput, file_ratio: impl Fn(&CellShare, u8) -> f64) -> HoldoutCheck {
    let mut file = ErrorSum::default();
    let mut none = ErrorSum::default();
    let mut file_all = ErrorSum::default();
    let mut none_all = ErrorSum::default();
    let mut groups: BTreeMap<ClassGroup, (ErrorSum, ErrorSum, usize)> = BTreeMap::new();
    let (mut patterns, mut covered_patterns, mut unscored) = (0, 0, 0);
    for p in &out.held_out {
        let f = week_shape_error(p, &file_ratio);
        let n = week_shape_error(p, |_, _| 1.0);
        if f.km() <= 0.0 || n.km() <= 0.0 {
            unscored += 1;
            continue;
        }
        patterns += 1;
        file_all.merge(&f);
        none_all.merge(&n);
        if out.covered.contains_key(&(p.region, p.group)) {
            covered_patterns += 1;
            file.merge(&f);
            none.merge(&n);
            let g = groups.entry(p.group).or_default();
            g.0.merge(&f);
            g.1.merge(&n);
            g.2 += 1;
        }
    }
    let verdict = verdict(file.relative_rms(), none.relative_rms());
    HoldoutCheck {
        patterns,
        covered_patterns,
        unscored,
        file: rms(&file),
        no_time_of_day: rms(&none),
        file_all: rms(&file_all),
        no_time_of_day_all: rms(&none_all),
        by_group: groups
            .iter()
            .map(|(g, (f, n, count))| (g.name().to_owned(), (rms(f), rms(n), *count)))
            .collect(),
        passes: verdict.is_ok(),
        refusal: verdict.err(),
    }
}

/// A prior for the report.
fn prior_json(p: &Prior) -> serde_json::Value {
    json!({"level": round(p.level), "depths": p.depths.map(round)})
}

fn curve_json(c: &GroupCurve) -> serde_json::Value {
    json!({
        "own": c.own,
        "patterns": c.patterns,
        "curve_patterns": c.curve_patterns,
        "placements": c.placements,
        "curve_placements": c.curve_placements,
        "zeroed_hours": c.zeroed_hours,
        "pooled_depths": c.depths.map(round),
        "curve_evidence": round(c.evidence),
        "curve": c.curve.iter().map(|&v| round(v)).collect::<Vec<_>>(),
    })
}

/// The constants a file was fitted with.
fn constants_json() -> serde_json::Value {
    json!({
        "level": FIT_LEVEL,
        "max_depth": FIT_MAX_DEPTH,
        "motorway_side_min_share": MOTORWAY_SIDE_MIN_SHARE,
        "all_day_min_weekday_hours": ALL_DAY_MIN_WEEKDAY_HOURS,
        "min_hour_service_share": MIN_HOUR_SERVICE_SHARE,
        "curve_min_patterns": CURVE_MIN_PATTERNS,
        "region_min_patterns": REGION_MIN_PATTERNS,
        "holdout_one_in": HOLDOUT_ONE_IN,
        "dwell_cap_share": DWELL_CAP_SHARE,
        "min_stretch_kmh": MIN_STRETCH_KMH,
        "k_tile_km": K_TILE_FALLBACK_KM,
        "k_district_km": K_DISTRICT_FALLBACK_KM,
        "k_region_km": K_REGION_KM,
        "default_k_curve_hour_km": FIT_K_CURVE_HOUR_KM,
        "group_carry": GROUP_CARRY,
        "min_difference": MIN_DIFFERENCE,
    })
}

/// Left-out patterns and their weekly trip-km, by reason.
fn left_out_json(out: &FitOutput) -> serde_json::Value {
    let mut by: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
    for l in &out.left_out {
        let e = by.entry(l.reason.name()).or_default();
        e.0 += 1;
        e.1 += l.weekly_trip_km;
    }
    by.into_iter()
        .map(|(reason, (patterns, km))| {
            (
                reason.to_owned(),
                json!({"patterns": patterns, "weekly_trip_km": round(km)}),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The pattern-km weighted quantile `q` of `(value, weight)` pairs sorted by value: the first
/// value whose cumulative weight reaches `q` of the total.
fn weighted_quantile(sorted: &[(f64, f64)], q: f64) -> Option<f64> {
    let total: f64 = sorted.iter().map(|&(_, w)| w).sum();
    if total <= 0.0 {
        return None;
    }
    let mut cumulative = 0.0;
    for &(value, weight) in sorted {
        cumulative += weight;
        if cumulative >= q * total {
            return Some(value);
        }
    }
    sorted.last().map(|&(value, _)| value)
}

/// A pattern's region curve's mean over the hours its light time was taken from.
fn light_curve_of(out: &FitOutput, p: &Prepared) -> Option<f64> {
    let curve = out.region_curves.get(&(p.region, p.group))?;
    light_curve_mean(p, &curve.curve)
}

/// Over the patterns fitted with their own light time, by class group and in all: the
/// distribution of their region curve's mean over the hours the light time was taken from,
/// weighted by pattern-km (each survey pattern's length once, however many shapes it is placed
/// on), and the share of pattern-km where it is above [`CONGESTED_LIGHT_CURVE`].
fn light_hours_json(out: &FitOutput) -> serde_json::Value {
    let mut by: BTreeMap<String, Vec<(f64, f64)>> = BTreeMap::new();
    for (p, _) in &out.used {
        if let Some(c) = light_curve_of(out, p) {
            by.entry(p.group.name().to_owned())
                .or_default()
                .push((c, p.pattern_km));
            by.entry("all".to_owned())
                .or_default()
                .push((c, p.pattern_km));
        }
    }
    by.into_iter()
        .map(|(group, mut values)| {
            values.sort_by(|a, b| a.0.total_cmp(&b.0));
            let total: f64 = values.iter().map(|&(_, w)| w).sum();
            let above: f64 = values
                .iter()
                .filter(|&&(c, _)| c > CONGESTED_LIGHT_CURVE)
                .map(|&(_, w)| w)
                .sum();
            let quantiles: Vec<Option<f64>> = QUANTILES
                .iter()
                .map(|&q| weighted_quantile(&values, q).map(round))
                .collect();
            (
                group,
                json!({
                    "patterns": values.len(),
                    "pattern_km": round(total),
                    "quantiles": QUANTILES,
                    "values": quantiles,
                    "share_above": CONGESTED_LIGHT_CURVE,
                    "pattern_km_share_above": (total > 0.0).then(|| round(above / total)),
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// What the fit used.
fn used_json(out: &FitOutput) -> serde_json::Value {
    let all_day = out.used.iter().filter(|(p, _)| p.all_day).count();
    let own_light = out.used.iter().filter(|(p, _)| p.light.is_some()).count();
    let km: f64 = out.used.iter().map(|(p, _)| p.weekly_trip_km).sum();
    let held_km: f64 = out.held_out.iter().map(|p| p.weekly_trip_km).sum();
    json!({
        "patterns": out.used.len(),
        "all_day": all_day,
        "not_all_day": out.used.len() - all_day,
        "own_light_baseline": own_light,
        "fitted_baseline": out.used.len() - own_light,
        "weekly_trip_km": round(km),
        "held_out_patterns": out.held_out.len(),
        "held_out_weekly_trip_km": round(held_km),
        "light_hours_curve": light_hours_json(out),
    })
}

/// The report's region, tile, and district tables.
fn tables_json(out: &FitOutput, written: &[(u32, Option<u8>, String)]) -> serde_json::Value {
    let regions: Vec<serde_json::Value> = out
        .region_curves
        .iter()
        .map(|(&(region, group), curve)| {
            let classes: Vec<serde_json::Value> = group
                .classes()
                .iter()
                .map(|&class| {
                    json!({
                        "class": class.name(),
                        "prior": out.fits.regions.get(&(region, class)).map(prior_json),
                        "evidence": out.region_evidence.get(&(region, class)),
                    })
                })
                .collect();
            json!({
                "region": region.into_inner(),
                "group": group.name(),
                "covered": out.covered.contains_key(&(region, group)),
                "curve": curve_json(curve),
                "classes": classes,
            })
        })
        .collect();
    let is_written = |tile: u32, district: Option<u8>, class: &str| {
        written
            .iter()
            .any(|(t, d, c)| *t == tile && *d == district && c == class)
    };
    let tiles: Vec<serde_json::Value> = out
        .fits
        .tiles
        .iter()
        .map(|(&(tile, class), prior)| {
            json!({
                "tile": tile.into_inner(),
                "class": class.name(),
                "prior": prior_json(prior),
                "evidence": out.tile_evidence.get(&(tile, class)),
                "written": is_written(tile.into_inner(), None, class.name()),
            })
        })
        .collect();
    let districts: Vec<serde_json::Value> = out
        .fits
        .districts
        .iter()
        .map(|(&((tile, district), class), prior)| {
            json!({
                "tile": tile.into_inner(),
                "district": district.into_inner(),
                "class": class.name(),
                "prior": prior_json(prior),
                "evidence": out.district_evidence.get(&((tile, district), class)),
                "written": is_written(tile.into_inner(), Some(district.into_inner()), class.name()),
            })
        })
        .collect();
    json!({
        "groups": out
            .group_curves
            .iter()
            .map(|(g, c)| json!({"group": g.name(), "curve": curve_json(c)}))
            .collect::<Vec<_>>(),
        "regions": regions,
        "tiles": tiles,
        "districts": districts,
    })
}

/// The cells a file's JSON holds, as (tile, district, class).
fn written_cells(file_json: &str) -> Vec<(u32, Option<u8>, String)> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(file_json) else {
        return Vec::new();
    };
    value
        .pointer("/grid/cells")
        .and_then(serde_json::Value::as_array)
        .map(|cells| {
            cells
                .iter()
                .filter_map(|c| {
                    let tile = u32::try_from(c.get("tile")?.as_u64()?).ok()?;
                    let district = c
                        .get("district")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|d| u8::try_from(d).ok());
                    let class = c.get("class")?.as_str()?.to_owned();
                    Some((tile, district, class))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One row per placement: what became of it.
fn patterns_csv(feeds: &[FeedEntry], out: &FitOutput) -> Result<Vec<u8>, csv::Error> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record([
        "feed",
        "pattern",
        "shape_id",
        "status",
        "region",
        "group",
        "all_day",
        "km",
        "weekly_trip_km",
        "dwell_s",
        "light_s",
        "light_curve_mean",
        "baseline_s",
        "varies",
        "hours",
        "main_tile",
        "main_class",
    ])?;
    let feed_name = |i: usize| feeds.get(i).map_or("", |f| f.name.as_str());
    let mut rows: Vec<(usize, u32, String, Vec<String>)> = Vec::new();
    let mut prepared_row = |p: &Prepared, status: &str, baseline: Option<f64>| {
        let main = p
            .cells
            .iter()
            .max_by(|a, b| a.share.total_cmp(&b.share))
            .map(|c| (c.tile.into_inner().to_string(), c.class.name().to_owned()))
            .unwrap_or_default();
        rows.push((
            p.feed,
            p.pattern,
            p.shape_id.clone(),
            vec![
                feed_name(p.feed).to_owned(),
                p.pattern.to_string(),
                p.shape_id.clone(),
                status.to_owned(),
                p.region.into_inner().to_string(),
                p.group.name().to_owned(),
                p.all_day.to_string(),
                format!("{:.3}", p.km),
                format!("{:.3}", p.weekly_trip_km),
                format!("{:.1}", p.dwell),
                p.light.map_or_else(String::new, |l| format!("{l:.1}")),
                light_curve_of(out, p).map_or_else(String::new, |c| format!("{c:.4}")),
                baseline.map_or_else(String::new, |b| format!("{b:.1}")),
                p.varies.map_or_else(String::new, |v| v.to_string()),
                p.hours.len().to_string(),
                main.0,
                main.1,
            ],
        ));
    };
    for (p, b) in &out.used {
        prepared_row(p, "used", Some(*b));
    }
    for p in &out.held_out {
        prepared_row(p, "held_out", None);
    }
    for l in &out.left_out {
        let mut row = vec![
            feed_name(l.feed).to_owned(),
            l.pattern.to_string(),
            l.shape_id.clone(),
            format!("left_out:{}", l.reason.name()),
        ];
        row.extend(core::iter::repeat_n(String::new(), 4));
        row.push(format!("{:.3}", l.weekly_trip_km));
        row.extend(core::iter::repeat_n(String::new(), 8));
        rows.push((l.feed, l.pattern, l.shape_id.clone(), row));
    }
    rows.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    for (_, _, _, row) in rows {
        writer.write_record(&row)?;
    }
    writer
        .into_inner()
        .map_err(|e| csv::Error::from(e.into_error()))
}

/// Hourly values of a curve for one day (Sunday 0), for reading.
fn day_line(curve: &[f64], day: usize) -> String {
    (0..24)
        .map(|h| format!("{:.2}", curve.get(day * 24 + h).copied().unwrap_or(0.0)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn fmt_option(v: Option<f64>) -> String {
    v.map_or_else(|| "-".to_owned(), |v| format!("{v:.4}"))
}

/// The report for reading.
fn report_text(
    config: &FitConfig,
    run: &TimesRun,
    feeds: &[FeedEntry],
    out: &FitOutput,
    check: &HoldoutCheck,
    written: &Written,
    refusal: Option<&str>,
) -> String {
    let mut s = String::new();
    let o = &config.options;
    let _ = writeln!(
        s,
        "Schedule priors, stage 4 (fit): {} — survey v{SURVEY_VERSION}, match v{MATCH_VERSION}, \
         times v{TIMES_VERSION}, fit v{FIT_VERSION}",
        config.name
    );
    let _ = writeln!(
        s,
        "Reference date {}, tiles {}, matcher settings {}.",
        config.stages.survey.reference, run.tiles, run.settings
    );
    let _ = writeln!(
        s,
        "Options: dwell {} s a stop (cap {DWELL_CAP_SHARE} of the fastest time), evidence {}, \
         flat patterns {:?}, areas written {}, baseline {}, curve k {} a region-hour.",
        o.dwell_per_stop_s,
        o.evidence.name(),
        o.flat,
        config.areas.name(),
        o.baseline.name(),
        o.k_curve_hour_km
    );
    for f in feeds {
        let _ = writeln!(
            s,
            "Feed {} ({}): {} placements, window {:.2} weeks, {} runs too slow{}",
            f.name,
            &f.sha256[..f.sha256.len().min(12)],
            f.placements,
            f.window_weeks,
            f.stretches_too_slow,
            f.left_out
                .as_ref()
                .map_or_else(String::new, |r| format!(", left out: {r}"))
        );
    }
    let _ = writeln!(
        s,
        "Runs over placed stretches slower than {MIN_STRETCH_KMH} km/h, left out: {} in {} feeds.",
        feeds.iter().map(|f| f.stretches_too_slow).sum::<u64>(),
        feeds.iter().filter(|f| f.stretches_too_slow > 0).count()
    );
    let all_day = out.used.iter().filter(|(p, _)| p.all_day).count();
    let own_light = out.used.iter().filter(|(p, _)| p.light.is_some()).count();
    let _ = writeln!(
        s,
        "\nPatterns fitted: {} ({} running most of the day; {} with their own light time as \
         baseline, {} with a fitted baseline); held out: {}.",
        out.used.len(),
        all_day,
        own_light,
        out.used.len() - own_light,
        out.held_out.len()
    );
    let _ = writeln!(
        s,
        "Region curve over the hours own light times were taken from (patterns fitted with their \
         own light time, pattern-km weighted): {}",
        light_hours_json(out)
    );
    let _ = writeln!(s, "Left out: {}", left_out_json(out));
    let _ = writeln!(
        s,
        "Written: {} curves, {} region values, {} tile values, {} district values.{}",
        written.curves,
        written.region_values,
        written.tile_values,
        written.district_values,
        refusal.map_or_else(String::new, |r| format!(" {r}"))
    );
    let _ = writeln!(
        s,
        "Held-out check ({} patterns scored, {} in covered regions; {} with no trips to score): \
         week-shape error, file {} vs no time of day {} (all held out: {} vs {}); by group: \
         {:?}. Passes: {}.{}",
        check.patterns,
        check.covered_patterns,
        check.unscored,
        fmt_option(check.file),
        fmt_option(check.no_time_of_day),
        fmt_option(check.file_all),
        fmt_option(check.no_time_of_day_all),
        check.by_group,
        check.passes,
        check
            .refusal
            .as_ref()
            .map_or_else(String::new, |r| format!(" Refused: {r}."))
    );
    regions_text(&mut s, out);
    s
}

/// The report's section per region and class group: its curve, then its classes' values at
/// every level.
fn regions_text(s: &mut String, out: &FitOutput) {
    for (&(region, group), curve) in &out.region_curves {
        let _ = writeln!(
            s,
            "\n== region {} {} ({}): {} survey patterns giving observations ({} all day giving \
             the curve observations; in placements before baselines {} and {}), curve {}, \
             pooled depths am/pm/weekend {:.3}/{:.3}/{:.3}, zeroed hours {}",
            region.into_inner(),
            group.name(),
            if out.covered.contains_key(&(region, group)) {
                "in the file"
            } else {
                "too few patterns: not in the file"
            },
            curve.patterns,
            curve.curve_patterns,
            curve.placements,
            curve.curve_placements,
            if curve.own { "own" } else { "the run's" },
            curve.depths[0],
            curve.depths[1],
            curve.depths[2],
            curve.zeroed_hours.len()
        );
        let _ = writeln!(s, "  Wednesday: {}", day_line(&curve.curve, 3));
        let _ = writeln!(s, "  Saturday:  {}", day_line(&curve.curve, 6));
        for &class in group.classes() {
            if let (Some(p), Some(e)) = (
                out.fits.regions.get(&(region, class)),
                out.region_evidence.get(&(region, class)),
            ) {
                let _ = writeln!(
                    s,
                    "  {:<14} depths {:.3}/{:.3}/{:.3}, evidence {:.1} ({} patterns)",
                    class.name(),
                    p.depths[0],
                    p.depths[1],
                    p.depths[2],
                    e.evidence,
                    e.patterns
                );
            }
        }
        let tiles: Vec<_> = out
            .fits
            .tiles
            .iter()
            .filter(|((t, c), _)| t.curve_region() == region && c.group() == group)
            .collect();
        for (&(tile, class), p) in tiles {
            if let Some(e) = out.tile_evidence.get(&(tile, class)) {
                let _ = writeln!(
                    s,
                    "    tile {} {:<14} depths {:.3}/{:.3}/{:.3}, evidence {:.1} ({} patterns)",
                    tile.into_inner(),
                    class.name(),
                    p.depths[0],
                    p.depths[1],
                    p.depths[2],
                    e.evidence,
                    e.patterns
                );
            }
        }
    }
}

/// The priors file's names in a run's directory: as passed, and as refused by the check.
const PRIORS_FILE: &str = "priors.json";
const REFUSED_PRIORS_FILE: &str = "priors.refused.json";
/// What `report.txt` says of a priors file the check refused.
const REFUSED_BY_THE_CHECK: &str = "REFUSED by the check.";

/// Writes a run's files into its directory: first removes any priors file an earlier run left
/// (of either name), then writes the reports, and the priors file last, under the name the check
/// gives it. Returns the priors file's path.
///
/// So the directory never holds both priors files, and a run that stops partway leaves no priors
/// file at all, never one beside reports of another run: a priors file is there only once the
/// reports beside it are its own.
///
/// # Errors
///
/// If a file can't be written, or an earlier priors file can't be removed (one that isn't there
/// is fine).
fn write_run(
    dir: &Path,
    refused: bool,
    priors: &[u8],
    reports: &[(&str, &[u8])],
) -> Result<PathBuf, RunError> {
    for name in [PRIORS_FILE, REFUSED_PRIORS_FILE] {
        let path = dir.join(name);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(RunError::Remove { path, source }),
        }
    }
    for (name, bytes) in reports {
        write_atomically(&dir.join(name), bytes)?;
    }
    let path = dir.join(if refused {
        REFUSED_PRIORS_FILE
    } else {
        PRIORS_FILE
    });
    write_atomically(&path, priors)?;
    Ok(path)
}

/// Every priors file's description, and every image's.
pub(crate) const DESCRIPTION: &str = "Traffic priors from static transit schedules";

/// Checks a run's name is a plain name for its directory: letters, digits, `-`, `_`, and `.`,
/// not starting with `.`.
///
/// # Errors
///
/// [`FitError::Name`] if it isn't.
pub(crate) fn check_name(name: &str) -> Result<(), FitError> {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.');
    if plain {
        Ok(())
    } else {
        Err(FitError::Name(name.to_owned()))
    }
}

/// A run's fit, before its check: what `fit` and `image` share (steps 1 and 2 of the module
/// documentation).
pub(crate) struct Fitted {
    /// Stages 2 and 3's run, and its feeds as the fit took them.
    pub(crate) run: TimesRun,
    pub(crate) feeds: Vec<FeedEntry>,
    pub(crate) out: FitOutput,
    /// The fit as one grid, holding the areas the run asks for, and what it holds.
    pub(crate) grid: Grid,
    pub(crate) written: Written,
    /// The reference date, which every file carries as its date.
    pub(crate) published: CalendarDate,
}

/// Runs stages 2 and 3 (keeping stored results) and fits the priors into a grid.
///
/// # Errors
///
/// If the run's name isn't plain; as [`run_times`]; if there is nothing to write; if the
/// reference date can't be a file's date.
pub(crate) fn fit_stages(config: &FitConfig) -> Result<Fitted, FitError> {
    check_name(&config.name)?;
    let run = run_times(&config.stages, config.jobs)?;
    let (feeds, out) = {
        let (feeds, inputs) = collect(&run);
        let out = fit(&inputs, &config.options);
        (feeds, out)
    };
    let (grid, written) = file_grid(&out.curves, &out.fits, &out.covered, config.areas)?;
    let reference = config.stages.survey.reference.to_string();
    let published: CalendarDate = reference
        .parse()
        .map_err(|_| FitError::Date(reference.clone()))?;
    Ok(Fitted {
        run,
        feeds,
        out,
        grid,
        written,
        published,
    })
}

impl Fitted {
    /// What every file of the run says it came from: the job, the stages' versions, the
    /// reference date, the tiles, the matcher's settings, and the fit's options.
    pub(crate) fn provenance(
        &self,
        config: &FitConfig,
    ) -> serde_json::Map<String, serde_json::Value> {
        let value = json!({
            "job": "valinor-schedule-priors",
            "versions": {
                "survey": SURVEY_VERSION,
                "match": MATCH_VERSION,
                "times": TIMES_VERSION,
                "fit": FIT_VERSION,
            },
            "reference_date": config.stages.survey.reference.to_string(),
            "tiles": self.run.tiles,
            "matcher_settings": self.run.settings,
            "options": {
                "dwell_per_stop_s": config.options.dwell_per_stop_s,
                "evidence": config.options.evidence.name(),
                "flat": config.options.flat,
                "areas": config.areas.name(),
                "baseline": config.options.baseline.name(),
                "k_curve_hour_km": config.options.k_curve_hour_km,
            },
        });
        match value {
            serde_json::Value::Object(map) => map,
            _ => unreachable!("json! of an object is an object"),
        }
    }

    /// The one priors file's source: the provenance, every feed, the constants, the patterns
    /// used, what was written, and the check once there is one.
    fn source(&self, config: &FitConfig, check: Option<&HoldoutCheck>) -> serde_json::Value {
        let mut source = self.provenance(config);
        let feeds: Vec<serde_json::Value> = self
            .feeds
            .iter()
            .map(|f| {
                json!({
                    "name": f.name,
                    "sha256": f.sha256,
                    "window_weeks": round(f.window_weeks),
                    "placements": f.placements,
                    "stretches_too_slow": f.stretches_too_slow,
                    "left_out": f.left_out,
                })
            })
            .collect();
        source.insert("feeds".to_owned(), feeds.into());
        source.insert("constants".to_owned(), constants_json());
        source.insert("patterns".to_owned(), used_json(&self.out));
        source.insert("written".to_owned(), json!(self.written));
        source.insert("held_out_check".to_owned(), json!(check));
        source.into()
    }

    /// The one priors file as JSON, and as read back from it through every check `valinor-sif`
    /// applies on load.
    ///
    /// # Errors
    ///
    /// If the file doesn't pass those checks.
    pub(crate) fn file(
        &self,
        config: &FitConfig,
        check: Option<&HoldoutCheck>,
    ) -> Result<(String, SpeedProfile), FitError> {
        let json = SpeedProfile::from_grid(
            self.published,
            Some(DESCRIPTION.to_owned()),
            Some(self.source(config, check)),
            self.grid.clone(),
        )
        .to_json_pretty()?;
        let profile = SpeedProfile::from_json(&json)?;
        Ok((json, profile))
    }

    /// The fit's reports, by name: `report.json`, `report.txt`, and `patterns.csv`, for the
    /// one priors file `file_json` and its check.
    ///
    /// `refusal` is the run's verdict on what it writes, which is the caller's: `fit` refuses
    /// its file by the check alone ([`REFUSED_BY_THE_CHECK`]), `image` refuses its image by
    /// other checks too. With one, `report.json` says `refused`, and `report.txt` carries it
    /// as a note.
    ///
    /// # Errors
    ///
    /// If a report can't be encoded.
    pub(crate) fn reports(
        &self,
        config: &FitConfig,
        check: &HoldoutCheck,
        file_json: &str,
        refusal: Option<&str>,
    ) -> Result<Vec<(&'static str, Vec<u8>)>, FitError> {
        let refused = refusal.is_some();
        let out = &self.out;
        let report = json!({
            "run": self.source(config, Some(check)),
            "left_out": left_out_json(out),
            "used": used_json(out),
            "tables": tables_json(out, &written_cells(file_json)),
            "refused": refused,
        });
        let report_json = serde_json::to_string_pretty(&report)?;
        let text = report_text(
            config,
            &self.run,
            &self.feeds,
            out,
            check,
            &self.written,
            refusal,
        );
        let csv = patterns_csv(&self.feeds, out).map_err(|source| RunError::Table {
            path: config.out.join(&config.name).join("patterns.csv"),
            source,
        })?;
        Ok(vec![
            ("report.json", report_json.into_bytes()),
            ("report.txt", text.into_bytes()),
            ("patterns.csv", csv),
        ])
    }
}

/// Runs stages 2 and 3 (keeping stored results) and fits the priors (see the module
/// documentation).
///
/// # Errors
///
/// As [`run_times`]; if there is nothing to write; if a file or report can't be written.
pub fn run_fit(config: &FitConfig) -> Result<FitRunOutput, FitError> {
    let fitted = fit_stages(config)?;
    // Scored as written: built, read back through every check, then scored.
    let (_, draft) = fitted.file(config, None)?;
    let check = check(&fitted.out, |c, hour| {
        predict(&draft, Cell::District(c.tile, c.district), c.class, hour)
    });
    let (file_json, _) = fitted.file(config, Some(&check))?;
    let refused = !check.passes;
    let reports = fitted.reports(
        config,
        &check,
        &file_json,
        refused.then_some(REFUSED_BY_THE_CHECK),
    )?;
    let reports: Vec<(&str, &[u8])> = reports
        .iter()
        .map(|(name, bytes)| (*name, bytes.as_slice()))
        .collect();
    let path = write_run(
        &config.out.join(&config.name),
        refused,
        file_json.as_bytes(),
        &reports,
    )?;
    Ok(FitRunOutput {
        path,
        refused,
        check,
        written: fitted.written,
    })
}

#[cfg(test)]
mod tests {
    use valinor_trace_report::{DistrictIndex, RoadClass, TileId};

    use super::*;
    use crate::time::Day;

    #[test]
    fn a_run_name_must_be_plain() {
        let config = |name: &str| FitConfig {
            stages: MatchConfig {
                feeds: PathBuf::from("/nonexistent"),
                tiles: PathBuf::from("/nonexistent"),
                valhalla_json: PathBuf::from("/nonexistent"),
                out: PathBuf::from("/nonexistent"),
                survey: crate::survey::SurveyOptions {
                    reference: Day(20_000),
                },
                threads: 1,
                only: Vec::new(),
            },
            jobs: TimesJobs {
                jobs: 1,
                memory_budget: 1 << 30,
            },
            out: PathBuf::from("/nonexistent"),
            name: name.to_owned(),
            options: FitOptions {
                evidence: crate::fit::EvidenceUnit::TripKm,
                ..FitOptions::design(15.0)
            },
            areas: WrittenAreas::RegionsAndCells,
        };
        for bad in ["", "../x", "a/b", ".hidden"] {
            assert!(
                matches!(run_fit(&config(bad)), Err(FitError::Name(_))),
                "{bad}"
            );
        }
        // A plain name gets as far as listing the (missing) feeds.
        assert!(matches!(run_fit(&config("kcm")), Err(FitError::Run(_))));
    }

    #[test]
    fn a_check_that_scores_nothing_refuses_the_file() {
        // No patterns at all: nothing held out, nothing covered, nothing to score.
        let out = fit(&[], &FitOptions::design(15.0));
        let check = check(&out, |_, _| 1.0);
        assert_eq!((check.patterns, check.covered_patterns), (0, 0));
        assert!(!check.passes);
        let refusal = check.refusal.expect("a reason");
        assert!(refusal.contains("could be scored"), "{refusal}");
    }

    #[test]
    fn the_verdict_needs_the_file_to_do_better_than_no_time_of_day() {
        assert_eq!(verdict(Some(0.10), Some(0.12)), Ok(()));
        let worse = verdict(Some(0.12), Some(0.12)).expect_err("no better");
        assert!(worse.contains("no better than no time of day"), "{worse}");
        for (file, none) in [(None, Some(0.12)), (Some(0.1), None), (None, None)] {
            let nothing = verdict(file, none).expect_err("nothing scored");
            assert!(nothing.contains("could be scored"), "{nothing}");
        }
    }

    #[test]
    fn the_verdict_compares_errors_before_they_are_rounded() {
        // Both round to 0.123456 in the report; the file is still better.
        let (file, none) = (0.123_456_1, 0.123_456_3);
        assert_eq!(round(file).to_bits(), round(none).to_bits());
        assert_eq!(verdict(Some(file), Some(none)), Ok(()));
    }

    #[test]
    fn a_held_out_pattern_with_no_trips_is_not_scored() {
        use crate::fit::{EvidenceUnit, PreparedHour};

        let tile = TileId::try_new(792_230).expect("tile");
        let region = tile.curve_region();
        let group = ClassGroup::Arterial;
        let p = |pattern: u32, trips_per_week: f64| Prepared {
            feed: 0,
            pattern,
            shape_id: "s".to_owned(),
            held_out: true,
            region,
            group,
            all_day: false,
            light: None,
            light_hours: Vec::new(),
            hours: [(32, 300.0), (35, 240.0)]
                .map(|(hour, seconds)| PreparedHour {
                    hour,
                    seconds,
                    trips_per_week,
                    evidence: 1.0,
                })
                .to_vec(),
            cells: vec![CellShare {
                tile,
                district: DistrictIndex::try_new(5).expect("district"),
                class: RoadClass::Primary,
                share: 1.0,
            }],
            km: 3.0,
            pattern_km: 3.0,
            weekly_trip_km: 0.0,
            varies: None,
            dwell: 0.0,
        };
        let mut out = fit(
            &[],
            &FitOptions {
                evidence: EvidenceUnit::TripKm,
                ..FitOptions::design(15.0)
            },
        );
        out.covered.insert((region, group), [0.0; HOURS]);
        // One with trips (as from a feed whose window is 0 weeks, which gives none).
        out.held_out = vec![p(1, 2.0), p(2, 0.0)];
        let both = check(&out, |_, _| 1.0);
        assert_eq!(
            (both.patterns, both.covered_patterns, both.unscored),
            (1, 1, 1)
        );
        assert_eq!(both.by_group["arterial"].2, 1);
        // Only the unscored one: nothing scored, and the check says so.
        out.held_out = vec![p(2, 0.0)];
        let unscored = check(&out, |_, _| 1.0);
        assert_eq!(
            (
                unscored.patterns,
                unscored.covered_patterns,
                unscored.unscored
            ),
            (0, 0, 1)
        );
        assert!(
            unscored
                .refusal
                .expect("refused")
                .contains("could be scored")
        );
    }

    #[test]
    fn a_run_directory_never_holds_both_priors_files() {
        let dir = tempfile::tempdir().expect("a directory");
        let (passed, refused) = (
            dir.path().join(PRIORS_FILE),
            dir.path().join(REFUSED_PRIORS_FILE),
        );
        let reports: &[(&str, &[u8])] = &[("report.json", b"{}")];
        // A first run's file passes; no earlier file is fine.
        assert_eq!(
            write_run(dir.path(), false, b"a", reports).expect("written"),
            passed
        );
        assert!(passed.exists() && !refused.exists());
        // A rerun refused removes the file that passed before.
        assert_eq!(
            write_run(dir.path(), true, b"b", reports).expect("written"),
            refused
        );
        assert!(!passed.exists() && refused.exists());
        // And the reverse.
        assert_eq!(
            write_run(dir.path(), false, b"c", reports).expect("written"),
            passed
        );
        assert!(passed.exists() && !refused.exists());
        assert_eq!(fs::read(&passed).expect("reads"), b"c");
    }

    #[test]
    fn a_run_that_fails_partway_leaves_no_priors_file() {
        let dir = tempfile::tempdir().expect("a directory");
        let passed = dir.path().join(PRIORS_FILE);
        write_run(dir.path(), false, b"a", &[("report.json", b"{}")]).expect("written");
        // A directory where a report goes: its write fails, as a full disk's would.
        fs::create_dir(dir.path().join("report.txt")).expect("a directory");
        let reports: &[(&str, &[u8])] = &[("report.json", b"{\"new\":1}"), ("report.txt", b"x")];
        assert!(write_run(dir.path(), false, b"b", reports).is_err());
        // The earlier file is gone, and this run's was never written.
        assert!(!passed.exists());
        assert!(!dir.path().join(REFUSED_PRIORS_FILE).exists());
    }

    #[test]
    fn a_regions_only_file_drops_tiles_and_districts_and_keeps_region_values() {
        // One region's arterial curve (a weekday-afternoon peak) and values: a tile and one of
        // its districts deeper than the region, which the full file writes.
        let tile = TileId::try_new(792_230).expect("tile");
        let elsewhere = TileId::try_new(792_232).expect("tile");
        let region = tile.curve_region();
        assert_eq!(elsewhere.curve_region(), region);
        let curve: [f64; HOURS] = core::array::from_fn(|t| {
            let (day, hour) = (t / 24, t % 24);
            if (1..=5).contains(&day) && (15..19).contains(&hour) {
                1.0
            } else {
                0.0
            }
        });
        let key = (region, ClassGroup::Arterial);
        let curves = Curves {
            global: BTreeMap::from([(ClassGroup::Arterial, curve)]),
            regions: BTreeMap::from([(key, curve)]),
        };
        let prior = |depth: f64| Prior {
            level: 1.0,
            depths: [depth; 3],
        };
        let class = RoadClass::Primary;
        let district = DistrictIndex::try_new(5).expect("district");
        let fits = Fits {
            global: BTreeMap::from([(class, prior(0.2))]),
            regions: BTreeMap::from([((region, class), prior(0.3))]),
            tiles: BTreeMap::from([((tile, class), prior(0.6))]),
            districts: BTreeMap::from([(((tile, district), class), prior(0.9))]),
        };
        let covered = BTreeMap::from([(key, curve)]);
        let profile = |areas| {
            let (grid, written) = file_grid(&curves, &fits, &covered, areas).expect("a grid");
            let day = CalendarDate::new(2026, 12, 5).expect("a date");
            let json = SpeedProfile::from_grid(day, None, None, grid)
                .to_json_pretty()
                .expect("encodes");
            (SpeedProfile::from_json(&json).expect("passes"), written)
        };
        let (full, full_written) = profile(WrittenAreas::RegionsAndCells);
        let (regions, regions_written) = profile(WrittenAreas::RegionsOnly);
        assert_eq!(
            (full_written.tile_values, full_written.district_values),
            (1, 1)
        );
        assert_eq!(
            (regions_written.tile_values, regions_written.district_values),
            (0, 0)
        );
        assert_eq!(
            (regions_written.curves, regions_written.region_values),
            (full_written.curves, full_written.region_values)
        );
        // Wednesday 17:00 (Sunday-first hour of the week).
        let peak = 3 * 24 + 17;
        // Compared bit for bit: the same values must give the same factor exactly.
        let at = |p: &SpeedProfile, tile, hour| {
            predict(p, Cell::District(tile, district), class, hour).to_bits()
        };
        // Away from the written cells both files give the region's value; on them only the
        // full file differs.
        for hour in [peak, 3 * 24 + 3] {
            assert_eq!(at(&full, elsewhere, hour), at(&regions, elsewhere, hour));
            assert_eq!(at(&regions, tile, hour), at(&regions, elsewhere, hour));
        }
        let value = |p: &SpeedProfile| f64::from_bits(at(p, tile, peak));
        assert!((value(&regions) - 1.3).abs() < 1e-3, "{}", value(&regions));
        assert!((value(&full) - 1.9).abs() < 1e-3, "{}", value(&full));
    }

    #[test]
    fn day_lines_read_a_day_of_a_curve() {
        let curve: Vec<f64> = (0..168).map(|t| f64::from(t) / 100.0).collect();
        assert!(day_line(&curve, 1).starts_with("0.24 0.25"));
    }
}
