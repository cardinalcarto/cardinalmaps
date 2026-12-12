//! The image's own checks (stage 5): that each region's file is enough on its own, and what
//! changed from the previous image ("Before the image is offered for publishing, the job
//! checks" in the design). [`crate::image_run`] runs them, with stage 4's check on held-out
//! patterns, on the image as written and read back.
//!
//! 1. **Each file is enough on its own** ([`self_sufficiency`]). Costing blends the four district
//!    centres around a point, so near a region's edge some of them are in the next region, and a
//!    file holds a rim of its neighbours' values for them. The check asks the question the rim
//!    is for: at points inside a region, does its file alone give every road class the speed the
//!    files together give it, bit for bit? The points are a lattice half a district apart within
//!    [`SELF_CHECK_EDGE_DISTRICTS`] of each edge, where the rim matters, and a point a tile
//!    further in; the times are [`SELF_CHECK_TIMES`]. Any difference refuses the image.
//! 2. **Against the previous image** ([`compare`]): region and class groups gained and lost, and
//!    changes in each region's depths by class and period, for regions both images hold. The
//!    largest [`PREVIOUS_LARGEST_CHANGES`] are listed, and every change above
//!    [`PREVIOUS_DEPTH_FLAG`] is flagged for a person to read. Nothing here refuses the image.
//!
//! [`ImageChecks`] holds every check's result and the verdict, for `checks.json`, and
//! [`checks_text`] says it for reading (`checks.txt`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;
use valhalla_graphtile::RoadClass as TileClass;
use valinor_sif::speed_profile::{Grid, Row, SpeedProfile};
use valinor_trace_priors::constants::round;
use valinor_trace_report::cell::{
    CURVE_REGION_COLUMNS, DISTRICT_DEGREES, DISTRICT_SPLIT, TILE_COLUMNS,
};
use valinor_trace_report::{CalendarDate, ClassGroup, CurveRegion, Period, RoadClass};

use crate::constants::{
    PREVIOUS_DEPTH_FLAG, PREVIOUS_LARGEST_CHANGES, SELF_CHECK_EDGE_DISTRICTS, SELF_CHECK_LISTED,
    SELF_CHECK_TIMES,
};
use crate::fit_run::HoldoutCheck;
use crate::image_run::FeedSet;

/// Half-district steps along a curve region's side: the fine lattice's.
const STEPS: u32 = 2 * (TILE_COLUMNS / CURVE_REGION_COLUMNS as u32) * DISTRICT_SPLIT as u32;
/// Half-district steps along a tile's side: the coarse lattice's spacing.
const TILE_STEPS: u32 = 2 * DISTRICT_SPLIT as u32;
/// The fine lattice's spacing, in degrees: half a district.
const STEP_DEGREES: f64 = DISTRICT_DEGREES / 2.0;
/// How far inside a region's edge a point on it is held, in degrees, so that it is the
/// region's.
const INSIDE: f64 = 1e-9;

const _: () = assert!(STEPS == 128 && TILE_STEPS == 8);

/// The points the check samples in a region: on a lattice half a district apart, those within
/// [`SELF_CHECK_EDGE_DISTRICTS`] of an edge, and one at the centre of each tile further in;
/// edges and corners included, each held just inside the region.
fn sample_points(region: CurveRegion) -> Vec<(f64, f64)> {
    let bounds = region.bounds();
    let band = 2 * SELF_CHECK_EDGE_DISTRICTS;
    let near_edge = |k: u32| k <= band || k >= STEPS - band;
    let at = |low: f64, high: f64, k: u32| {
        (low + f64::from(k) * STEP_DEGREES).clamp(low + INSIDE, high - INSIDE)
    };
    let mut points = Vec::new();
    for i in 0..=STEPS {
        for j in 0..=STEPS {
            let tile_centre = i % TILE_STEPS == TILE_STEPS / 2 && j % TILE_STEPS == TILE_STEPS / 2;
            if near_edge(i) || near_edge(j) || tile_centre {
                points.push((
                    at(bounds.west, bounds.east, i),
                    at(bounds.south, bounds.north, j),
                ));
            }
        }
    }
    points
}

/// A speed a region's file alone gives otherwise than the files together.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mismatch {
    pub region: CurveRegion,
    pub class: &'static str,
    pub lon: f64,
    pub lat: f64,
    pub seconds_of_week: u32,
    /// The speed ratio from the region's file alone, and from the files together.
    pub alone: f32,
    pub together: f32,
}

/// The check that each region's file is enough on its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SelfSufficiency {
    /// Regions checked, points sampled in them, and speeds compared: each point, for each road
    /// class, at each time.
    pub regions: usize,
    pub points: usize,
    pub compared: usize,
    /// Speeds that differ, and the first [`SELF_CHECK_LISTED`] of them in region order.
    pub mismatches: usize,
    pub first_mismatches: Vec<Mismatch>,
}

impl SelfSufficiency {
    /// Why the check refuses the image, in plain words (`None` when it passes). A check that
    /// compared nothing refuses it: it says nothing for it.
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        if self.compared == 0 {
            return Some(
                "the check that each region's file is enough on its own compared nothing"
                    .to_owned(),
            );
        }
        let m = self.first_mismatches.first()?;
        Some(format!(
            "{} of {} speeds that a region's file alone gives in its own region differ from \
             what the files together give (the first: region {}, {} at {:.5}, {:.5}, {}: {} \
             alone, {} together)",
            self.mismatches,
            self.compared,
            m.region,
            m.class,
            m.lon,
            m.lat,
            time_of_week(m.seconds_of_week),
            m.alone,
            m.together
        ))
    }
}

/// Compares, at points inside each region (see the module documentation), the speed ratio its
/// file alone gives every road class with the one `together` gives, bit for bit.
#[must_use]
pub fn self_sufficiency(
    files: &BTreeMap<CurveRegion, SpeedProfile>,
    together: &SpeedProfile,
) -> SelfSufficiency {
    let mut check = SelfSufficiency {
        regions: files.len(),
        ..SelfSufficiency::default()
    };
    // As `valinor_trace_priors::score::predict` takes a class's row.
    let rows = RoadClass::ALL.map(|class| (class, Row::from(TileClass::from(class))));
    for (&region, alone) in files {
        let points = sample_points(region);
        check.points += points.len();
        for (lon, lat) in points {
            for (class, row) in rows {
                for seconds in SELF_CHECK_TIMES {
                    let one = alone.ratio(row, lon, lat, Some(seconds));
                    let all = together.ratio(row, lon, lat, Some(seconds));
                    check.compared += 1;
                    if one.to_bits() != all.to_bits() {
                        check.mismatches += 1;
                        if check.first_mismatches.len() < SELF_CHECK_LISTED {
                            check.first_mismatches.push(Mismatch {
                                region,
                                class: class.name(),
                                lon,
                                lat,
                                seconds_of_week: seconds,
                                alone: one,
                                together: all,
                            });
                        }
                    }
                }
            }
        }
    }
    check
}

/// An earlier image, as the comparison reads it.
#[derive(Clone, Debug)]
pub struct PreviousImage {
    /// Its date, and the regions it holds.
    pub published: CalendarDate,
    pub regions: Vec<CurveRegion>,
    /// Its files together.
    pub grid: Grid,
}

/// A region and class group, as the comparison lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RegionGroup {
    pub region: CurveRegion,
    pub group: ClassGroup,
}

/// A region's depth for a class and period, in the previous image and in this one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DepthChange {
    pub region: CurveRegion,
    pub class: RoadClass,
    pub period: Period,
    pub previous: f64,
    pub depth: f64,
    /// This image's depth less the previous one's, rounded.
    pub change: f64,
}

/// What changed from the previous image.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Comparison {
    /// The previous image's date, and how many regions it holds.
    pub published: CalendarDate,
    pub regions: usize,
    /// Region and class groups this image covers and the previous one didn't, and the reverse.
    pub gained: Vec<RegionGroup>,
    pub lost: Vec<RegionGroup>,
    /// Depths (by region, class, and period) both images hold, and those that changed.
    pub depths_compared: usize,
    pub depths_changed: usize,
    /// The largest changes, largest first, at most [`PREVIOUS_LARGEST_CHANGES`].
    pub largest: Vec<DepthChange>,
    /// Every change larger than `flag_above`, largest first: for a person to read.
    pub flag_above: f64,
    pub flagged: Vec<DepthChange>,
}

/// The check against the previous image.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PreviousCheck {
    /// No previous image was given.
    NotGiven,
    /// What changed from it.
    Compared(Comparison),
}

impl PreviousCheck {
    /// How many changes were flagged, if a previous image was given.
    #[must_use]
    pub fn flagged(&self) -> Option<usize> {
        match self {
            Self::NotGiven => None,
            Self::Compared(c) => Some(c.flagged.len()),
        }
    }
}

/// What changed from `previous` to an image of `regions` whose files together are `grid` (see
/// the module documentation).
#[must_use]
pub fn compare(previous: &PreviousImage, regions: &[CurveRegion], grid: &Grid) -> Comparison {
    let before: BTreeSet<CurveRegion> = previous.regions.iter().copied().collect();
    let now: BTreeSet<CurveRegion> = regions.iter().copied().collect();
    let (mut gained, mut lost) = (Vec::new(), Vec::new());
    for &region in before.union(&now) {
        for group in ClassGroup::ALL {
            match (
                previous.grid.covers(region, group),
                grid.covers(region, group),
            ) {
                (false, true) => gained.push(RegionGroup { region, group }),
                (true, false) => lost.push(RegionGroup { region, group }),
                _ => {}
            }
        }
    }
    let mut compared = 0;
    let mut changes = Vec::new();
    for &region in before.intersection(&now) {
        for class in RoadClass::ALL {
            let (Some(old), Some(new)) = (
                previous.grid.region_values(region, class),
                grid.region_values(region, class),
            ) else {
                continue;
            };
            for period in Period::ALL {
                compared += 1;
                let (was, is) = (old.depths().get(period), new.depths().get(period));
                // Rounded, so a change the files' own rounding can't show is none.
                let change = round(is - was);
                if change != 0.0 {
                    changes.push(DepthChange {
                        region,
                        class,
                        period,
                        previous: was,
                        depth: is,
                        change,
                    });
                }
            }
        }
    }
    // Largest first; ties stay in region, class, and period order.
    changes.sort_by(|a, b| b.change.abs().total_cmp(&a.change.abs()));
    let flagged = changes
        .iter()
        .filter(|c| c.change.abs() > PREVIOUS_DEPTH_FLAG)
        .cloned()
        .collect();
    Comparison {
        published: previous.published,
        regions: before.len(),
        gained,
        lost,
        depths_compared: compared,
        depths_changed: changes.len(),
        largest: changes.into_iter().take(PREVIOUS_LARGEST_CHANGES).collect(),
        flag_above: PREVIOUS_DEPTH_FLAG,
        flagged,
    }
}

/// A region's file in an image, as the checks list it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImageFile {
    pub region: CurveRegion,
    /// The neighbouring regions whose values it holds.
    pub rim: Vec<CurveRegion>,
    pub bytes: usize,
}

/// Every check of an image, and the verdict.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImageChecks {
    /// The image's date, feed set, and files.
    pub published: CalendarDate,
    pub feed_set: FeedSet,
    pub files: Vec<ImageFile>,
    /// Every file reads through every check the routing server applies on load, and the files
    /// together are the grid the fit made. Always true: a run whose image doesn't fails.
    pub loads: bool,
    pub self_sufficiency: SelfSufficiency,
    /// Stage 4's check on held-out patterns, scored with the files as read back.
    pub held_out: HoldoutCheck,
    pub previous: PreviousCheck,
    /// Whether a check refuses the image, and why, in plain words.
    pub refused: bool,
    pub refusals: Vec<String>,
}

impl ImageChecks {
    /// The checks, with their verdict: the image is refused when its files aren't each enough
    /// on their own, or they don't pass the check on held-out patterns. The comparison with
    /// the previous image refuses nothing.
    #[must_use]
    pub fn new(
        published: CalendarDate,
        feed_set: FeedSet,
        files: Vec<ImageFile>,
        self_sufficiency: SelfSufficiency,
        held_out: HoldoutCheck,
        previous: PreviousCheck,
    ) -> Self {
        let mut refusals = Vec::new();
        if let Some(reason) = self_sufficiency.refusal() {
            refusals.push(reason);
        }
        if !held_out.passes {
            refusals.push(format!(
                "on held-out patterns, {}",
                held_out
                    .refusal
                    .as_deref()
                    .unwrap_or("the check doesn't pass")
            ));
        }
        Self {
            published,
            feed_set,
            files,
            loads: true,
            self_sufficiency,
            held_out,
            previous,
            refused: !refusals.is_empty(),
            refusals,
        }
    }
}

/// A time of the week (seconds from Sunday 00:00), for reading: `Wed 17:15`.
fn time_of_week(seconds: u32) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let day = DAYS
        .get(usize::try_from(seconds / 86_400).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or("?");
    let minutes = seconds % 86_400 / 60;
    format!("{day} {:02}:{:02}", minutes / 60, minutes % 60)
}

fn fmt_option(v: Option<f64>) -> String {
    v.map_or_else(|| "-".to_owned(), |v| format!("{v:.4}"))
}

/// Region and class groups, for reading.
fn groups_text(groups: &[RegionGroup]) -> String {
    if groups.is_empty() {
        return "none".to_owned();
    }
    groups
        .iter()
        .map(|g| format!("{} {}", g.region, g.group.name()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn change_line(s: &mut String, c: &DepthChange) {
    let _ = writeln!(
        s,
        "    region {} {} {}: {:.4} to {:.4} ({:+.4})",
        c.region,
        c.class.name(),
        c.period.name(),
        c.previous,
        c.depth,
        c.change
    );
}

/// The check that each file is enough on its own, for reading.
fn self_sufficiency_text(s: &mut String, c: &SelfSufficiency) {
    let _ = writeln!(
        s,
        "\nEach file is enough on its own: {} speeds compared at {} points in {} regions \
         ({} road classes at {} times of the week); {} differ.",
        c.compared,
        c.points,
        c.regions,
        RoadClass::ALL.len(),
        SELF_CHECK_TIMES.len(),
        c.mismatches
    );
    for m in &c.first_mismatches {
        let _ = writeln!(
            s,
            "  region {} {} at {:.5}, {:.5}, {}: {} alone, {} together",
            m.region,
            m.class,
            m.lon,
            m.lat,
            time_of_week(m.seconds_of_week),
            m.alone,
            m.together
        );
    }
}

/// The check against the previous image, for reading.
fn previous_text(s: &mut String, previous: &PreviousCheck) {
    let p = match previous {
        PreviousCheck::NotGiven => {
            let _ = writeln!(s, "\nPrevious image: none was given.");
            return;
        }
        PreviousCheck::Compared(p) => p,
    };
    let _ = writeln!(
        s,
        "\nPrevious image (published {}, {} regions): gained {}; lost {}; {} depths in both, {} \
         changed.",
        p.published,
        p.regions,
        groups_text(&p.gained),
        groups_text(&p.lost),
        p.depths_compared,
        p.depths_changed
    );
    if !p.largest.is_empty() {
        let _ = writeln!(s, "  Largest changes:");
        for c in &p.largest {
            change_line(s, c);
        }
    }
    let _ = writeln!(
        s,
        "  Flagged for a person to read (moved by more than {}): {}.",
        p.flag_above,
        if p.flagged.is_empty() {
            "none".to_owned()
        } else {
            p.flagged.len().to_string()
        }
    );
    for c in &p.flagged {
        change_line(s, c);
    }
}

/// The checks, for reading (`checks.txt`).
#[must_use]
pub fn checks_text(name: &str, checks: &ImageChecks) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Schedule priors, stage 5 (image): {name}");
    let with_rim = checks.files.iter().filter(|f| !f.rim.is_empty()).count();
    let _ = writeln!(
        s,
        "{} region files, published {}, from {} feeds (feed set {}); {} hold a rim of their \
         neighbours' values.",
        checks.files.len(),
        checks.published,
        checks.feed_set.feeds,
        checks.feed_set.sha256,
        with_rim
    );
    for f in checks.files.iter().filter(|f| !f.rim.is_empty()) {
        let rim: Vec<String> = f.rim.iter().map(ToString::to_string).collect();
        let _ = writeln!(s, "  region {}: rim {}", f.region, rim.join(", "));
    }
    let _ = writeln!(
        s,
        "\nLoads: every file reads through every check the routing server applies on load, and \
         the files together are the grid the fit made."
    );
    self_sufficiency_text(&mut s, &checks.self_sufficiency);
    let h = &checks.held_out;
    let _ = writeln!(
        s,
        "\nHeld-out check ({} patterns scored, {} in covered regions; {} with no trips to \
         score): week-shape error, files {} vs no time of day {} (all held out: {} vs {}); by \
         group: {:?}. Passes: {}.",
        h.patterns,
        h.covered_patterns,
        h.unscored,
        fmt_option(h.file),
        fmt_option(h.no_time_of_day),
        fmt_option(h.file_all),
        fmt_option(h.no_time_of_day_all),
        h.by_group,
        h.passes
    );
    previous_text(&mut s, &checks.previous);
    if checks.refused {
        let _ = writeln!(s, "\nREFUSED:");
        for r in &checks.refusals {
            let _ = writeln!(s, "  - {r}.");
        }
    } else {
        let _ = writeln!(s, "\nPasses.");
    }
    s
}

#[cfg(test)]
mod tests {
    use valinor_sif::speed_profile::{Curve, PeriodValues, Values, split};
    use valinor_trace_report::TileId;

    use super::*;

    fn region(id: u16) -> CurveRegion {
        CurveRegion::try_new(id).expect("a curve region")
    }

    /// Rounded as a writer rounds.
    fn short(value: f64) -> f64 {
        (value * 1e4).round() / 1e4
    }

    fn values(depth: f64) -> Values {
        Values::new(
            1.0,
            PeriodValues {
                weekday_am: short(depth),
                weekday_pm: short(depth * 1.5),
                weekend: short(depth / 2.0),
            },
        )
        .expect("values")
    }

    /// A curve that peaks on weekday mornings and afternoons, to a height.
    fn curve(height: f64) -> Curve {
        let hours: Vec<f64> = (0..168)
            .map(|t| {
                let (day, hour) = (t / 24, t % 24);
                if (1..=5).contains(&day) && [7, 8, 16, 17].contains(&hour) {
                    1.0
                } else {
                    short(height / 4.0)
                }
            })
            .collect();
        Curve::new(&hours).expect("a curve")
    }

    /// A grid covering some regions' arterial and local roads, each at its own depth.
    fn grid(regions: &[(CurveRegion, f64)]) -> Grid {
        let mut b = Grid::builder();
        for &(of, depth) in regions {
            for group in [ClassGroup::Arterial, ClassGroup::Local] {
                b.insert_curve(of, group, curve(depth)).expect("a curve");
                for &class in group.classes() {
                    b.insert_region_values(of, class, values(depth))
                        .expect("values");
                }
            }
        }
        b.build().expect("a grid")
    }

    fn profile(grid: Grid) -> SpeedProfile {
        let day = CalendarDate::new(2026, 12, 5).expect("a date");
        SpeedProfile::from_grid(day, None, None, grid)
    }

    /// Seattle's region and the one south of it (Portland's).
    fn seattle_and_portland() -> [CurveRegion; 2] {
        [region(34 * 90 + 14), region(33 * 90 + 14)]
    }

    #[test]
    fn the_points_sampled_are_inside_the_region_and_dense_at_its_edges() {
        let [home, _] = seattle_and_portland();
        let points = sample_points(home);
        // The band of the 129 × 129 lattice within four steps of an edge, and a point a tile
        // in the 14 × 14 tiles further in.
        assert_eq!(points.len(), 129 * 129 - 119 * 119 + 14 * 14);
        for &(lon, lat) in &points {
            assert_eq!(
                CurveRegion::containing(lon, lat).expect("on the grid"),
                home
            );
        }
        let b = home.bounds();
        // Every corner, held inside.
        assert!(points.contains(&(b.west + INSIDE, b.south + INSIDE)));
        assert!(points.contains(&(b.east - INSIDE, b.north - INSIDE)));
        // An interior point is at a tile's centre, not on a tile's border.
        let tile = TileId::containing(b.west + 2.125, b.south + 2.125).expect("a tile");
        assert!(points.contains(&tile.bounds().centre()));
    }

    #[test]
    fn each_file_of_adjacent_regions_is_enough_on_its_own() {
        let [home, south] = seattle_and_portland();
        let whole = grid(&[(home, 0.3), (south, 0.6)]);
        let files: BTreeMap<CurveRegion, SpeedProfile> = split(&whole)
            .expect("files")
            .into_iter()
            .map(|(r, g)| (r, profile(g)))
            .collect();
        let check = self_sufficiency(&files, &profile(whole));
        assert_eq!(check.regions, 2);
        assert_eq!(
            check.compared,
            check.points * RoadClass::ALL.len() * SELF_CHECK_TIMES.len()
        );
        assert_eq!(check.mismatches, 0, "{:?}", check.first_mismatches);
        assert_eq!(check.refusal(), None);
    }

    #[test]
    fn a_file_whose_rim_was_removed_is_caught() {
        let [home, south] = seattle_and_portland();
        let whole = grid(&[(home, 0.3), (south, 0.6)]);
        let mut files: BTreeMap<CurveRegion, SpeedProfile> = split(&whole)
            .expect("files")
            .into_iter()
            .map(|(r, g)| (r, profile(g)))
            .collect();
        // Home's own part alone: what its file holds without the rim.
        files.insert(home, profile(grid(&[(home, 0.3)])));
        let check = self_sufficiency(&files, &profile(whole));
        assert!(check.mismatches > 0);
        assert_eq!(check.first_mismatches.len(), SELF_CHECK_LISTED);
        // Only home's southern edge differs: the blend there takes Portland's centres.
        for m in &check.first_mismatches {
            assert_eq!(m.region, home);
            assert!(m.lat < home.bounds().south + DISTRICT_DEGREES, "{m:?}");
        }
        let refusal = check.refusal().expect("refused");
        assert!(
            refusal.contains("differ from what the files together give"),
            "{refusal}"
        );
    }

    #[test]
    fn a_check_that_compared_nothing_refuses_the_image() {
        let check = self_sufficiency(&BTreeMap::new(), &profile(grid(&[(region(1), 0.3)])));
        assert_eq!(check.compared, 0);
        assert!(
            check
                .refusal()
                .expect("refused")
                .contains("compared nothing")
        );
    }

    fn previous(regions: &[(CurveRegion, f64)]) -> PreviousImage {
        PreviousImage {
            published: CalendarDate::new(2026, 11, 5).expect("a date"),
            regions: regions.iter().map(|&(r, _)| r).collect(),
            grid: grid(regions),
        }
    }

    #[test]
    fn the_comparison_lists_groups_gained_and_lost() {
        let (a, b, c) = (region(100), region(200), region(300));
        let before = previous(&[(a, 0.3), (b, 0.3)]);
        // Region c gained; region b lost; and region a keeps its arterial roads and loses its
        // local ones.
        let mut builder = Grid::builder();
        for of in [a, c] {
            builder
                .insert_curve(of, ClassGroup::Arterial, curve(0.3))
                .expect("a curve");
            for &class in ClassGroup::Arterial.classes() {
                builder
                    .insert_region_values(of, class, values(0.3))
                    .expect("values");
            }
        }
        let now = builder.build().expect("a grid");
        let comparison = compare(&before, &[a, c], &now);
        let group = |region, group| RegionGroup { region, group };
        assert_eq!(comparison.gained, [group(c, ClassGroup::Arterial)]);
        assert_eq!(
            comparison.lost,
            [
                group(a, ClassGroup::Local),
                group(b, ClassGroup::Arterial),
                group(b, ClassGroup::Local)
            ]
        );
        // Only region a is in both, and only its arterial classes, unchanged.
        assert_eq!(
            comparison.depths_compared,
            ClassGroup::Arterial.classes().len() * Period::ALL.len()
        );
        assert_eq!(comparison.depths_changed, 0);
        assert!(comparison.largest.is_empty() && comparison.flagged.is_empty());
        assert_eq!(comparison.regions, 2);
    }

    #[test]
    fn the_comparison_lists_the_largest_changes_and_flags_large_ones() {
        // Many regions, each a little deeper than before, and one much deeper.
        let regions: Vec<CurveRegion> = (0..30).map(|i| region(1000 + i * 2)).collect();
        let before: Vec<(CurveRegion, f64)> = regions.iter().map(|&r| (r, 0.2)).collect();
        let now: Vec<(CurveRegion, f64)> = regions
            .iter()
            .enumerate()
            .map(|(i, &r)| {
                let step = f64::from(u8::try_from(i).expect("few")) * 0.001;
                (r, if i == 7 { 0.5 } else { 0.2 + step })
            })
            .collect();
        let comparison = compare(&previous(&before), &regions, &grid(&now));
        assert!(comparison.gained.is_empty() && comparison.lost.is_empty());
        // Every class of both groups, three periods, in every region.
        let classes = ClassGroup::Arterial.classes().len() + ClassGroup::Local.classes().len();
        assert_eq!(comparison.depths_compared, 30 * classes * 3);
        // Region 0 is unchanged.
        assert_eq!(comparison.depths_changed, 29 * classes * 3);
        assert_eq!(comparison.largest.len(), PREVIOUS_LARGEST_CHANGES);
        // Largest first: region 7's afternoons (0.3 × 1.5 = 0.45 more), then its mornings.
        let first = &comparison.largest[0];
        assert_eq!(
            (first.region, first.period),
            (regions[7], Period::WeekdayPm)
        );
        assert!((first.change - 0.45).abs() < 1e-9, "{first:?}");
        assert!(
            comparison
                .largest
                .windows(2)
                .all(|w| w[0].change.abs() >= w[1].change.abs())
        );
        // Flagged: region 7's weekday changes (0.3 is not above the flag; 0.45 is), for every
        // class. Its weekend change (0.15) is not.
        assert_eq!(comparison.flagged.len(), classes);
        assert!(comparison.flagged.iter().all(|c| c.region == regions[7]
            && c.period == Period::WeekdayPm
            && c.change > PREVIOUS_DEPTH_FLAG));
        let checks = ImageChecks::new(
            CalendarDate::new(2026, 12, 5).expect("a date"),
            FeedSet::of_hashes(["a"]),
            Vec::new(),
            SelfSufficiency {
                regions: 1,
                points: 1,
                compared: 1,
                ..SelfSufficiency::default()
            },
            HoldoutCheck {
                passes: true,
                ..HoldoutCheck::default()
            },
            PreviousCheck::Compared(comparison),
        );
        // Flags refuse nothing.
        assert!(!checks.refused, "{:?}", checks.refusals);
        assert_eq!(checks.previous.flagged(), Some(classes));
        let text = checks_text("n", &checks);
        assert!(text.contains("Flagged for a person to read"), "{text}");
    }

    #[test]
    fn the_image_is_refused_by_either_check_and_says_why() {
        let refused = |self_ok: bool, held_out_ok: bool| {
            let checks = ImageChecks::new(
                CalendarDate::new(2026, 12, 5).expect("a date"),
                FeedSet::of_hashes(["a"]),
                Vec::new(),
                SelfSufficiency {
                    regions: 1,
                    points: 1,
                    compared: 1,
                    mismatches: usize::from(!self_ok),
                    first_mismatches: if self_ok {
                        Vec::new()
                    } else {
                        vec![Mismatch {
                            region: region(1),
                            class: "primary",
                            lon: 0.0,
                            lat: 0.0,
                            seconds_of_week: 3 * 86_400 + 17 * 3_600 + 900,
                            alone: 1.0,
                            together: 0.9,
                        }]
                    },
                },
                HoldoutCheck {
                    passes: held_out_ok,
                    refusal: (!held_out_ok).then(|| "no better".to_owned()),
                    ..HoldoutCheck::default()
                },
                PreviousCheck::NotGiven,
            );
            (checks.refused, checks.refusals.len())
        };
        assert_eq!(refused(true, true), (false, 0));
        assert_eq!(refused(false, true), (true, 1));
        assert_eq!(refused(true, false), (true, 1));
        assert_eq!(refused(false, false), (true, 2));
    }

    #[test]
    fn times_of_the_week_read_as_days_and_hours() {
        assert_eq!(time_of_week(SELF_CHECK_TIMES[3]), "Wed 17:15");
        assert_eq!(time_of_week(SELF_CHECK_TIMES[4]), "Sat 13:15");
    }
}
