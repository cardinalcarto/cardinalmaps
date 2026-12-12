//! Borrowing from larger areas: every unit's curve, level, and depths, shrunk toward its
//! parent's, and `k` estimated by holding data out.
//!
//! # The hierarchy
//!
//! | what | parent of a region | parent of a tile | parent of a district |
//! |---|---|---|---|
//! | curve (per class group) | the seed's curve, else the global one | the region's | the region's |
//! | level and depths (per class) | the seed's, else the global ones | the region's | the tile's |
//!
//! - **Curves** are fitted per curve region and class group over the region's tiles and
//!   classes ([`crate::model::shape_fit`]), and shrunk toward their parent hour by hour, with
//!   [`K_CURVE_HOUR_KM`] ([`crate::model::curve_of`]). The global curve, over every tile, has
//!   no parent. Tiles and districts use their region's curve: the trial found one curve per
//!   region is enough.
//! - **Levels and depths** of a class shrink toward their parent with `k`: [`K_SEED_KM`] or
//!   [`K_REGION_KM`] for a region, and `k` estimated from the data for tiles and for districts.
//!   The global values are the pooled fit of all driving, with no parent (no driving gives
//!   the default speed: level 1, depths 0). There is no hour tier: the trial found a cell's own
//!   value for a single hour added almost nothing.
//! - **Class groups.** The parent of a class's values is its area's parent's values for the
//!   class, moved by [`GROUP_CARRY`] of how the area's *other* classes of the same group differ
//!   from their own parents (their kilometre-weighted mean deviation, in log level and in
//!   depths, from a first fit with the plain parent). So a tile whose primary roads are slow
//!   expects its secondary roads to be slower than the region's too, before it has seen them;
//!   a class's own data is never counted twice, and nothing carries between groups (the trial
//!   found motorway and arterial deviations unrelated).
//!
//! Every fitted value is clamped to what a file may hold before it becomes a parent.
//!
//! Other evidence can fit by other [`FitRules`] (a fixed level, a smaller largest depth); every
//! value of such a fit keeps to them, and `k` can be estimated by them too.
//!
//! # Estimating `k`
//!
//! For tiles, then districts, each candidate `k` ([`K_TILE_CANDIDATES_KM`],
//! [`K_DISTRICT_CANDIDATES_KM`]) is fitted on one fold of weeks and scored on the other, both
//! ways round ([`crate::observe`] says why folds are whole weeks), and the candidate with the
//! smaller error wins (the first of equals). The error is [`crate::score`]'s: kilometre-weighted
//! relative travel-time error over the held-out fold's hours of units with driving in the
//! training fold. Districts are scored with tiles at the `k` just chosen. Each fold refits its own
//! curves and region values, so nothing scored is in what predicts it. Without data in both
//! folds, `k` stays at its fallback (the trial's 30 km and 10 km), and the file says so.

use std::collections::BTreeMap;

use serde::Serialize;
use valinor_sif::speed_profile::{MAX_DEPTH, TIME_FACTOR_RANGE};
use valinor_trace_report::{ClassGroup, CurveRegion, DistrictIndex, RoadClass, TileId};

use crate::constants::{
    GROUP_CARRY, K_CURVE_HOUR_KM, K_DISTRICT_CANDIDATES_KM, K_DISTRICT_FALLBACK_KM, K_REGION_KM,
    K_SEED_KM, K_TILE_CANDIDATES_KM, K_TILE_FALLBACK_KM,
};
use crate::model::{
    Deviation, Fitted, HOURS, HourObs, Level, PERIODS, Prior, curve_of, fit_unit_with, shape_fit,
};
use crate::observe::{Units, km_of};
use crate::score::ErrorSum;
use crate::seed::Seed;

/// A district's key: its tile and index.
pub type District = (TileId, DistrictIndex);

/// Weekly curves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curves {
    pub global: BTreeMap<ClassGroup, [f64; HOURS]>,
    pub regions: BTreeMap<(CurveRegion, ClassGroup), [f64; HOURS]>,
}

/// Levels and depths at every level of area.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fits {
    pub global: BTreeMap<RoadClass, Prior>,
    pub regions: BTreeMap<(CurveRegion, RoadClass), Prior>,
    pub tiles: BTreeMap<(TileId, RoadClass), Prior>,
    pub districts: BTreeMap<(District, RoadClass), Prior>,
}

/// Each class group's units at a level of area, by area.
fn by_area_and_group<A: Ord + Copy>(
    units: &BTreeMap<(A, RoadClass), Vec<HourObs>>,
) -> BTreeMap<(A, ClassGroup), Vec<RoadClass>> {
    let mut out: BTreeMap<(A, ClassGroup), Vec<RoadClass>> = BTreeMap::new();
    for &(area, class) in units.keys() {
        out.entry((area, class.group())).or_default().push(class);
    }
    out
}

/// The curves of a variant's units: global per group, then per region with driving, and the
/// seed's where a region has none.
#[must_use]
pub fn curves(units: &Units, seed: &Seed) -> Curves {
    let mut by_group: BTreeMap<ClassGroup, Vec<&[HourObs]>> = BTreeMap::new();
    let mut by_region: BTreeMap<(CurveRegion, ClassGroup), Vec<&[HourObs]>> = BTreeMap::new();
    for (&(tile, class), obs) in &units.tiles {
        by_group.entry(class.group()).or_default().push(obs);
        by_region
            .entry((tile.curve_region(), class.group()))
            .or_default()
            .push(obs);
    }
    let global: BTreeMap<ClassGroup, [f64; HOURS]> = by_group
        .into_iter()
        .map(|(group, obs)| (group, curve_of(&shape_fit(&obs), None, 0.0)))
        .collect();
    let mut regions: BTreeMap<(CurveRegion, ClassGroup), [f64; HOURS]> = by_region
        .into_iter()
        .filter_map(|((region, group), obs)| {
            let parent = seed
                .curves
                .get(&(region, group))
                .or_else(|| global.get(&group))?;
            Some((
                (region, group),
                curve_of(&shape_fit(&obs), Some(parent), K_CURVE_HOUR_KM),
            ))
        })
        .collect();
    for (&key, curve) in &seed.curves {
        regions.entry(key).or_insert(*curve);
    }
    Curves { global, regions }
}

/// How every unit is fitted: whether levels are estimated, and the largest depth.
///
/// Every value of a fit by the rules, at every level of area, keeps to them: a seeded region
/// without driving and a class without global driving too ([`fit_all_with`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitRules {
    level: Level,
    /// Every depth is clamped to at most this (and to the file's range) before it becomes a
    /// parent or is written.
    max_depth: f64,
}

impl Default for FitRules {
    /// The nightly job's: levels estimated, depths up to what the file may hold.
    fn default() -> Self {
        Self {
            level: Level::Fitted,
            max_depth: MAX_DEPTH,
        }
    }
}

impl FitRules {
    /// Rules with a level rule and a depth cap, or none when a fit by them couldn't keep to
    /// them: a fixed level must be from 1 to `TIME_FACTOR_RANGE.1`, the levels a fit's value
    /// may hold (depths are fitted relative to the level, so one clamped afterwards would change
    /// what they predict), and the cap from 0 to [`MAX_DEPTH`].
    #[must_use]
    pub const fn new(level: Level, max_depth: f64) -> Option<Self> {
        let level_holds = match level {
            Level::Fitted => true,
            Level::Fixed(l) => l >= 1.0 && l <= TIME_FACTOR_RANGE.1,
        };
        if level_holds && max_depth >= 0.0 && max_depth <= MAX_DEPTH {
            Some(Self { level, max_depth })
        } else {
            None
        }
    }

    /// The level rule.
    #[must_use]
    pub const fn level(&self) -> Level {
        self.level
    }

    /// A fit's prior, clamped by the rules.
    fn clamp(&self, prior: &Prior) -> Prior {
        prior.clamped(TIME_FACTOR_RANGE.1, self.max_depth)
    }

    /// A unit's fit by the rules.
    fn fit(&self, obs: &[HourObs], curve: &[f64; HOURS], parent: &Prior, k: f64) -> Fitted {
        fit_unit_with(obs, curve, parent, k, k, self.level)
    }

    /// The values of a unit with no driving of its own, clamped: its parent's, at the fixed
    /// level if there is one. A fit with no observations gives the same ([`Self::fit`] up to
    /// rounding), whatever its `k`.
    fn without_data(&self, parent: &Prior) -> Prior {
        let prior = match self.level {
            Level::Fitted => *parent,
            Level::Fixed(level) => Prior { level, ..*parent },
        };
        self.clamp(&prior)
    }
}

/// A unit's parent values and the `k` it is shrunk toward them with.
#[derive(Clone, Copy, Debug)]
struct Parent {
    prior: Prior,
    k: f64,
}

/// The kilometre-weighted mean of deviations, or none without evidence.
fn mean_deviation(devs: &[(Deviation, f64, [f64; PERIODS])]) -> Deviation {
    let mut out = Deviation::default();
    let (mut n, mut nd) = (0.0, [0.0; PERIODS]);
    for (d, level_km, depth_km) in devs {
        out.log_level += level_km * d.log_level;
        n += level_km;
        for p in 0..PERIODS {
            out.depths[p] += depth_km[p] * d.depths[p];
            nd[p] += depth_km[p];
        }
    }
    if n > 0.0 {
        out.log_level /= n;
    }
    for (d, n) in out.depths.iter_mut().zip(nd) {
        if n > 0.0 {
            *d /= n;
        }
    }
    out
}

/// One level of area: each area's class values, shrunk toward their parents, with the class
/// group's carry (see the module documentation).
///
/// Every class of a group gets values in an area where any class of the group has driving
/// and the group has a curve; `parent` and `curve` say where those come from.
fn fit_level<A: Ord + Copy>(
    rules: FitRules,
    units: &BTreeMap<(A, RoadClass), Vec<HourObs>>,
    mut parent: impl FnMut(A, RoadClass) -> Option<Parent>,
    mut curve: impl FnMut(A, ClassGroup) -> Option<[f64; HOURS]>,
) -> BTreeMap<(A, RoadClass), Prior> {
    let mut out = BTreeMap::new();
    let empty: Vec<HourObs> = Vec::new();
    for (area, group) in by_area_and_group(units).into_keys() {
        let Some(curve) = curve(area, group) else {
            continue;
        };
        let classes = group.classes();
        let parents: Vec<Option<Parent>> = classes.iter().map(|&c| parent(area, c)).collect();
        // First fits, with the plain parents: each class's deviation and its evidence.
        let mut first: Vec<Option<(Deviation, f64, [f64; PERIODS])>> = Vec::new();
        for (&class, p) in classes.iter().zip(&parents) {
            first.push(match (units.get(&(area, class)), p) {
                (Some(obs), Some(p)) => {
                    let f = rules.fit(obs, &curve, &p.prior, p.k);
                    let clamped = rules.clamp(&f.prior);
                    let fitted = Fitted {
                        prior: clamped,
                        ..f
                    };
                    Some((fitted.deviation_from(&p.prior), f.level_km, f.depth_km))
                }
                _ => None,
            });
        }
        for (i, (&class, p)) in classes.iter().zip(&parents).enumerate() {
            let Some(p) = p else { continue };
            let others: Vec<_> = first
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .filter_map(|(_, d)| *d)
                .collect();
            let moved = p.prior.moved(&mean_deviation(&others), GROUP_CARRY);
            let obs = units.get(&(area, class)).unwrap_or(&empty);
            let f = rules.fit(obs, &curve, &moved, p.k);
            out.insert((area, class), rules.clamp(&f.prior));
        }
    }
    out
}

/// The global and region values of a variant's units.
fn fit_top(
    rules: FitRules,
    units: &Units,
    curves: &Curves,
    seed: &Seed,
) -> (
    BTreeMap<RoadClass, Prior>,
    BTreeMap<(CurveRegion, RoadClass), Prior>,
) {
    let global: BTreeMap<RoadClass, Prior> = RoadClass::ALL
        .into_iter()
        .map(|class| {
            let prior = match (units.global.get(&class), curves.global.get(&class.group())) {
                (Some(obs), Some(curve)) => {
                    rules.clamp(&rules.fit(obs, curve, &Prior::FREE, 0.0).prior)
                }
                _ => rules.without_data(&Prior::FREE),
            };
            (class, prior)
        })
        .collect();
    let mut regions = fit_level(
        rules,
        &units.regions,
        |region, class| {
            Some(match seed.values.get(&(region, class)) {
                Some(&prior) => Parent {
                    prior,
                    k: K_SEED_KM,
                },
                None => Parent {
                    prior: global[&class],
                    k: K_REGION_KM,
                },
            })
        },
        |region, group| curves.regions.get(&(region, group)).copied(),
    );
    // Seeded regions without driving take the seed, and the classes it doesn't profile (kept at
    // their default by a polygon) the global values, which is what driving would shrink toward;
    // either by the rules, as a fit without data would.
    for &(region, group) in seed.curves.keys() {
        for &class in group.classes() {
            let parent = seed
                .values
                .get(&(region, class))
                .copied()
                .unwrap_or(global[&class]);
            regions
                .entry((region, class))
                .or_insert_with(|| rules.without_data(&parent));
        }
    }
    (global, regions)
}

fn fit_tiles(
    rules: FitRules,
    units: &Units,
    curves: &Curves,
    regions: &BTreeMap<(CurveRegion, RoadClass), Prior>,
    k: f64,
) -> BTreeMap<(TileId, RoadClass), Prior> {
    fit_level(
        rules,
        &units.tiles,
        |tile, class| {
            regions
                .get(&(tile.curve_region(), class))
                .map(|&prior| Parent { prior, k })
        },
        |tile, group| curves.regions.get(&(tile.curve_region(), group)).copied(),
    )
}

fn fit_districts(
    rules: FitRules,
    units: &Units,
    curves: &Curves,
    tiles: &BTreeMap<(TileId, RoadClass), Prior>,
    k: f64,
) -> BTreeMap<(District, RoadClass), Prior> {
    fit_level(
        rules,
        &units.districts,
        |(tile, _), class| tiles.get(&(tile, class)).map(|&prior| Parent { prior, k }),
        |(tile, _), group| curves.regions.get(&(tile.curve_region(), group)).copied(),
    )
}

/// A level's `k`: the candidates' scores, and the one chosen.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KChoice {
    /// The `k` used, in kilometres.
    pub km: f64,
    /// Whether it was estimated (else it is the fallback: no units in both folds).
    pub estimated: bool,
    /// Each candidate and its held-out error (relative RMS, kilometre-weighted), both folds.
    pub candidates: Vec<(f64, f64)>,
    /// Held-out kilometres scored.
    pub scored_km: f64,
}

/// The `k` for tiles and districts.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KEstimate {
    pub tile: KChoice,
    pub district: KChoice,
}

impl KEstimate {
    /// `k` given, not estimated.
    #[must_use]
    pub fn fixed(tile_km: f64, district_km: f64) -> Self {
        let given = |km| KChoice {
            km,
            estimated: false,
            candidates: Vec::new(),
            scored_km: 0.0,
        };
        Self {
            tile: given(tile_km),
            district: given(district_km),
        }
    }
}

/// What a fold's fit needs that doesn't depend on `k`.
struct Fold<'a> {
    train: &'a Units,
    test: &'a Units,
    curves: Curves,
    regions: BTreeMap<(CurveRegion, RoadClass), Prior>,
}

/// The error of a level's values on held-out units' hours, for units with values.
fn level_error<K: Ord + Copy>(
    values: &BTreeMap<(K, RoadClass), Prior>,
    test: &BTreeMap<(K, RoadClass), Vec<HourObs>>,
    region_of: impl Fn(K) -> CurveRegion,
    curves: &Curves,
) -> ErrorSum {
    let mut sum = ErrorSum::default();
    for (&(area, class), obs) in test {
        let (Some(v), Some(curve)) = (
            values.get(&(area, class)),
            curves.regions.get(&(region_of(area), class.group())),
        ) else {
            continue;
        };
        for o in obs {
            sum.add(v.ratio(curve, usize::from(o.hour)), o.ratio, o.km);
        }
    }
    sum
}

/// Picks the candidate with the smallest error (the first of equals), or the fallback.
fn choose(scores: &[(f64, ErrorSum)], fallback: f64) -> KChoice {
    let scored_km = scores.first().map_or(0.0, |(_, s)| s.km());
    let best = scores
        .iter()
        .filter_map(|(k, s)| s.relative_rms().map(|e| (*k, e)))
        .fold(None, |best: Option<(f64, f64)>, (k, e)| match best {
            Some((_, b)) if b <= e => best,
            _ => Some((k, e)),
        });
    KChoice {
        km: best.map_or(fallback, |(k, _)| k),
        estimated: best.is_some(),
        candidates: scores
            .iter()
            .filter_map(|(k, s)| s.relative_rms().map(|e| (*k, e)))
            .collect(),
        scored_km,
    }
}

/// Estimates `k` for tiles, then districts, from the two folds (see the module documentation).
#[must_use]
pub fn estimate_k(folds: [&Units; 2], seed: &Seed) -> KEstimate {
    estimate_k_with(FitRules::default(), folds, seed)
}

/// [`estimate_k`] by other [`FitRules`]: each candidate is scored by the fit
/// [`fit_all_with`] makes with the same rules.
#[must_use]
pub fn estimate_k_with(rules: FitRules, folds: [&Units; 2], seed: &Seed) -> KEstimate {
    let prepared: Vec<Fold<'_>> = [(0, 1), (1, 0)]
        .into_iter()
        .map(|(a, b)| {
            let curves = curves(folds[a], seed);
            let (_, regions) = fit_top(rules, folds[a], &curves, seed);
            Fold {
                train: folds[a],
                test: folds[b],
                curves,
                regions,
            }
        })
        .collect();
    let tile_scores: Vec<(f64, ErrorSum)> = K_TILE_CANDIDATES_KM
        .into_iter()
        .map(|k| {
            let mut sum = ErrorSum::default();
            for f in &prepared {
                let tiles = fit_tiles(rules, f.train, &f.curves, &f.regions, k);
                sum.merge(&level_error(
                    &tiles,
                    &f.test.tiles,
                    TileId::curve_region,
                    &f.curves,
                ));
            }
            (k, sum)
        })
        .collect();
    let tile = choose(&tile_scores, K_TILE_FALLBACK_KM);
    let tiles: Vec<_> = prepared
        .iter()
        .map(|f| fit_tiles(rules, f.train, &f.curves, &f.regions, tile.km))
        .collect();
    let district_scores: Vec<(f64, ErrorSum)> = K_DISTRICT_CANDIDATES_KM
        .into_iter()
        .map(|k| {
            let mut sum = ErrorSum::default();
            for (f, tiles) in prepared.iter().zip(&tiles) {
                let districts = fit_districts(rules, f.train, &f.curves, tiles, k);
                sum.merge(&level_error(
                    &districts,
                    &f.test.districts,
                    |(t, _): District| t.curve_region(),
                    &f.curves,
                ));
            }
            (k, sum)
        })
        .collect();
    let district = choose(&district_scores, K_DISTRICT_FALLBACK_KM);
    KEstimate { tile, district }
}

/// Every level's values for a variant's units, with the given `k`.
#[must_use]
pub fn fit_all(units: &Units, curves: &Curves, seed: &Seed, k: &KEstimate) -> Fits {
    fit_all_with(FitRules::default(), units, curves, seed, k)
}

/// [`fit_all`] by other [`FitRules`]: for evidence other than users' driving, which builds its
/// own [`Units`] and [`Curves`] and borrows exactly as the nightly job does ([`estimate_k_with`]
/// estimates `k` by the same rules).
#[must_use]
pub fn fit_all_with(
    rules: FitRules,
    units: &Units,
    curves: &Curves,
    seed: &Seed,
    k: &KEstimate,
) -> Fits {
    let (global, regions) = fit_top(rules, units, curves, seed);
    let tiles = fit_tiles(rules, units, curves, &regions, k.tile.km);
    let districts = fit_districts(rules, units, curves, &tiles, k.district.km);
    Fits {
        global,
        regions,
        tiles,
        districts,
    }
}

/// Kilometres of each class group's driving in each curve region.
#[must_use]
pub fn region_group_km(units: &Units) -> BTreeMap<(CurveRegion, ClassGroup), f64> {
    let mut out = BTreeMap::new();
    for (&(region, class), obs) in &units.regions {
        *out.entry((region, class.group())).or_insert(0.0) += km_of(obs);
    }
    out
}

#[cfg(test)]
mod tests {
    use valinor_trace_report::{DistrictIndex, TileId};

    use super::*;
    use crate::model::tests::planted_curve;

    /// A tile's worth of hours following a prior on the planted curve, in one district.
    fn units_of(prior: &Prior, km: f64) -> (Units, Curves, TileId) {
        let curve = planted_curve();
        let tile = TileId::try_new(792_230).expect("tile");
        let district = DistrictIndex::try_new(5).expect("district");
        let obs: Vec<HourObs> = (0..HOURS)
            .map(|t| HourObs {
                hour: u8::try_from(t).expect("hour"),
                ratio: prior.ratio(&curve, t),
                km,
            })
            .collect();
        let class = RoadClass::Primary;
        let region = tile.curve_region();
        let mut units = Units::default();
        units.global.insert(class, obs.clone());
        units.regions.insert((region, class), obs.clone());
        units.tiles.insert((tile, class), obs.clone());
        units.districts.insert(((tile, district), class), obs);
        let mut curves = Curves::default();
        curves.global.insert(class.group(), curve);
        curves.regions.insert((region, class.group()), curve);
        (units, curves, tile)
    }

    #[test]
    fn fixed_level_rules_hold_every_level_and_cap_every_depth() {
        let truth = Prior {
            level: 1.0,
            depths: [0.4, 3.6, 0.2],
        };
        let (units, curves, tile) = units_of(&truth, 5.0);
        let rules = FitRules::new(Level::Fixed(1.0), 3.0).expect("rules");
        let fits = fit_all_with(
            rules,
            &units,
            &curves,
            &Seed::default(),
            &KEstimate::fixed(30.0, 10.0),
        );
        let all = fits
            .global
            .values()
            .chain(fits.regions.values())
            .chain(fits.tiles.values())
            .chain(fits.districts.values());
        for prior in all {
            assert!((prior.level - 1.0).abs() < 1e-15, "{prior:?}");
            assert!(prior.depths.iter().all(|&d| d <= 3.0), "{prior:?}");
        }
        let t = fits.tiles[&(tile, RoadClass::Primary)];
        assert!((t.depths[0] - 0.4).abs() < 1e-9, "{t:?}");
        assert!((t.depths[1] - 3.0).abs() < 1e-12, "{t:?}");
        // The nightly job's rules on the same units fit the level too (here exactly 1) and let a
        // depth reach the file's limit.
        let nightly = fit_all(
            &units,
            &curves,
            &Seed::default(),
            &KEstimate::fixed(30.0, 10.0),
        );
        let n = nightly.tiles[&(tile, RoadClass::Primary)];
        assert!((n.depths[1] - 3.6).abs() < 1e-6, "{n:?}");
    }

    #[test]
    fn fixed_level_rules_hold_values_without_data_too() {
        let (units, curves, tile) = units_of(&Prior::FREE, 5.0);
        let rules = FitRules::new(Level::Fixed(1.2), 3.0).expect("rules");
        // A seeded region without driving, its primary roads deeper than the cap at their own
        // level, and no seed values for the group's other classes.
        let seeded = TileId::try_new(0).expect("tile").curve_region();
        assert_ne!(seeded, tile.curve_region());
        let mut seed = Seed::default();
        seed.curves
            .insert((seeded, ClassGroup::Arterial), planted_curve());
        seed.values.insert(
            (seeded, RoadClass::Primary),
            Prior {
                level: 1.3,
                depths: [0.2, 3.8, 0.1],
            },
        );
        let fits = fit_all_with(rules, &units, &curves, &seed, &KEstimate::fixed(30.0, 10.0));
        let all = fits
            .global
            .values()
            .chain(fits.regions.values())
            .chain(fits.tiles.values())
            .chain(fits.districts.values());
        for prior in all {
            assert!((prior.level - 1.2).abs() < 1e-15, "{prior:?}");
            assert!(
                prior.depths.iter().all(|&d| (0.0..=3.0).contains(&d)),
                "{prior:?}"
            );
        }
        assert_eq!(
            fits.regions[&(seeded, RoadClass::Primary)],
            Prior {
                level: 1.2,
                depths: [0.2, 3.0, 0.1],
            }
        );
        // A class without global driving: no time of day, at the fixed level.
        assert!(!units.global.contains_key(&RoadClass::Tertiary));
        for at in [
            fits.global[&RoadClass::Tertiary],
            fits.regions[&(seeded, RoadClass::Tertiary)],
        ] {
            assert_eq!(
                at,
                Prior {
                    level: 1.2,
                    depths: [0.0; PERIODS],
                }
            );
        }
    }

    #[test]
    fn values_without_data_are_a_fit_without_observations() {
        let curve = planted_curve();
        let parent = Prior {
            level: 1.3,
            depths: [0.2, 3.8, 0.1],
        };
        for rules in [
            FitRules::default(),
            FitRules::new(Level::Fixed(1.2), 3.0).expect("rules"),
        ] {
            for k in [0.0, 10.0] {
                let fit = rules.clamp(&rules.fit(&[], &curve, &parent, k).prior);
                let closed = rules.without_data(&parent);
                assert!(
                    (fit.level - closed.level).abs() < 1e-12,
                    "{fit:?} {closed:?}"
                );
                for p in 0..PERIODS {
                    assert!(
                        (fit.depths[p] - closed.depths[p]).abs() < 1e-12,
                        "{rules:?} {k}"
                    );
                }
            }
        }
    }

    #[test]
    fn fit_rules_must_keep_to_what_a_file_holds() {
        assert_eq!(
            FitRules::new(Level::Fitted, MAX_DEPTH),
            Some(FitRules::default())
        );
        assert!(FitRules::new(Level::Fixed(1.0), 0.0).is_some());
        assert!(FitRules::new(Level::Fixed(TIME_FACTOR_RANGE.1), 3.0).is_some());
        for level in [0.8, 0.0, -1.0, 10.5, f64::NAN, f64::INFINITY] {
            assert_eq!(FitRules::new(Level::Fixed(level), 3.0), None, "{level}");
        }
        for max_depth in [-1.0, MAX_DEPTH + 0.5, f64::NAN, f64::INFINITY] {
            assert_eq!(FitRules::new(Level::Fitted, max_depth), None, "{max_depth}");
        }
    }

    #[test]
    fn k_is_scored_by_the_fit_of_the_same_rules() {
        // Driving 30% slower than default at every hour: a fitted level finds it, a level fixed
        // at 1 can't.
        let truth = Prior {
            level: 1.3,
            depths: [0.4, 0.7, 0.2],
        };
        let (a, ..) = units_of(&truth, 5.0);
        let (b, ..) = units_of(&truth, 5.0);
        let seed = Seed::default();
        let fitted = estimate_k([&a, &b], &seed);
        assert_eq!(
            fitted,
            estimate_k_with(FitRules::default(), [&a, &b], &seed)
        );
        let rules = FitRules::new(Level::Fixed(1.0), MAX_DEPTH).expect("rules");
        let fixed = estimate_k_with(rules, [&a, &b], &seed);
        for (scores, of_fixed) in [
            (&fitted.tile.candidates, &fixed.tile.candidates),
            (&fitted.district.candidates, &fixed.district.candidates),
        ] {
            assert_eq!(scores.len(), of_fixed.len());
            for ((k, error), (_, error_fixed)) in scores.iter().zip(of_fixed) {
                assert!(error + 0.05 < *error_fixed, "{k}: {error} {error_fixed}");
            }
        }
    }
}
