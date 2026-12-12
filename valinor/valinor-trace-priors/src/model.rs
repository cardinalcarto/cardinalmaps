//! The model and its two estimators, ported from the trial (`valinor-traffic/eval/trace_priors`,
//! `model.py`):
//!
//! ```text
//! travel time / default travel time = level × (1 + depth for t's period × curve(t))
//! ```
//!
//! - [`shape_fit`] and [`curve_of`]: a weekly curve from many units' hours, by a rank-1 fit,
//!   normalised to 0 at free flow and 1 at each period's worst hour, and shrunk hour by hour
//!   toward a parent curve by kilometres.
//! - [`fit_unit`]: a unit's level and three depths, shrunk toward its parent's, as one
//!   penalised weighted least squares (a 4 × 4 linear system).
//!
//! A unit is an area and a road class; its observations are [`HourObs`]: for an hour of the
//! week, the typical ratio of travel time to default travel time
//! ([`crate::pace::PaceHistogram::typical_ratio`]) and the kilometres behind it.

use valinor_trace_report::keys::HOURS_PER_WEEK;
use valinor_trace_report::{HourOfWeek, Period};

use crate::pace::{ROBUST_ITERATIONS, robust_weight};

/// Hours in a week, as an index bound.
pub const HOURS: usize = HOURS_PER_WEEK as usize;
/// The number of depth periods.
pub const PERIODS: usize = 3;

/// The share of a curve's lowest hours whose mean is free flow (the trial's `FREE_SHARE`).
pub const FREE_SHARE: f64 = 0.10;
/// Rounds of the rank-1 fit's alternating estimates (the trial's).
pub const SHAPE_ITERATIONS: usize = 30;

/// A unit's typical ratio at an hour, and the kilometres behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HourObs {
    /// The hour of the week, from Sunday 00:00, as an index (0 to 167).
    pub hour: u8,
    /// The typical ratio of travel time to default travel time.
    pub ratio: f64,
    /// Kilometres, weighted by how much their weeks count.
    pub km: f64,
}

/// Each hour's period, as an index into [`Period::ALL`].
#[must_use]
pub fn period_index(hour: usize) -> usize {
    let hour = u8::try_from(hour)
        .ok()
        .and_then(|h| HourOfWeek::try_new(h).ok());
    match hour.map(HourOfWeek::period) {
        Some(Period::WeekdayAm) | None => 0,
        Some(Period::WeekdayPm) => 1,
        Some(Period::Weekend) => 2,
    }
}

/// [`period_index`] for every hour.
fn periods() -> [usize; HOURS] {
    core::array::from_fn(period_index)
}

/// A level and three depths (in [`Period::ALL`] order).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prior {
    pub level: f64,
    pub depths: [f64; PERIODS],
}

impl Prior {
    /// No traffic: the default speed at every hour.
    pub const FREE: Self = Self {
        level: 1.0,
        depths: [0.0; PERIODS],
    };

    /// The model's ratio at an hour, with a curve.
    #[inline]
    #[must_use]
    pub fn ratio(&self, curve: &[f64; HOURS], hour: usize) -> f64 {
        self.level * (1.0 + self.depths[period_index(hour)] * curve[hour])
    }

    /// The prior moved by a deviation: the level by a factor, the depths by an amount
    /// (depths stay at least 0).
    #[must_use]
    pub fn moved(&self, deviation: &Deviation, carry: f64) -> Self {
        Self {
            level: self.level * (carry * deviation.log_level).exp(),
            depths: core::array::from_fn(|p| {
                (self.depths[p] + carry * deviation.depths[p]).max(0.0)
            }),
        }
    }

    /// The prior within what a file may hold: the level from 1 to `max_factor`, each depth from
    /// 0 to `max_depth`, and no worst hour above `max_factor`.
    #[must_use]
    pub fn clamped(&self, max_factor: f64, max_depth: f64) -> Self {
        let level = if self.level.is_finite() {
            self.level.clamp(1.0, max_factor)
        } else {
            1.0
        };
        let depths = core::array::from_fn(|p| {
            let d = if self.depths[p].is_finite() {
                self.depths[p].clamp(0.0, max_depth)
            } else {
                0.0
            };
            d.min(max_factor / level - 1.0).max(0.0)
        });
        Self { level, depths }
    }
}

/// How a unit differs from its parent: in log level, and in depths.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Deviation {
    pub log_level: f64,
    pub depths: [f64; PERIODS],
}

/// A unit's fit, with the evidence behind each value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fitted {
    pub prior: Prior,
    /// Kilometres behind the level: 0 for a fixed level ([`Level::Fixed`]), which no data
    /// estimates.
    pub level_km: f64,
    /// Kilometres times the curve squared behind each depth ("peak-equivalent" kilometres).
    pub depth_km: [f64; PERIODS],
}

impl Fitted {
    /// How the fit differs from a parent.
    #[must_use]
    pub fn deviation_from(&self, parent: &Prior) -> Deviation {
        Deviation {
            log_level: (self.prior.level / parent.level).ln(),
            depths: core::array::from_fn(|p| self.prior.depths[p] - parent.depths[p]),
        }
    }
}

/// A unit's level and depths, shrunk toward its parent's (the trial's `model.fit`), robust to a
/// few hours far off the rest.
///
/// Minimises, with `b_p = level × depth_p`,
///
/// ```text
/// Σ_t w_t km_t (y_t − level − b_p(t) curve_t)²
///   + k_level (level − parent level)²
///   + Σ_p k_depth (b_p − parent depth_p × level)²
/// ```
///
/// a 4 × 4 linear system. Its curvature in the level is `Σ w km` and in `b_p` is
/// `Σ_(t in p) w km curve²`, so each value is the design's `(n observed + k parent) / (n + k)`
/// given the others, solved jointly. The depth penalty is relative to the unit's own level,
/// so a level that moves carries the parent's depth with it. A direction with neither data nor a
/// penalty (`k` of 0 and no kilometres) takes the parent's value.
///
/// The weights `w_t` make it an M-estimate, by iteratively reweighted least squares from the
/// plain fit: each hour is weighted by [`robust_weight`] of its distance from the fit, with the
/// fit's ratio as the scale, so an hour up to twice the fit's slowness counts in full, one two to
/// three times as slow pulls as if twice, and one five times as slow or more not at all. It is
/// the protection [`crate::pace`] gives within an hour, across hours: where a unit is sparse, an
/// hour often holds a single session, and a pick-up alone in its hour would otherwise pull the
/// whole unit.
///
/// The result is not clamped; see [`Prior::clamped`].
#[must_use]
pub fn fit_unit(
    obs: &[HourObs],
    curve: &[f64; HOURS],
    parent: &Prior,
    k_level: f64,
    k_depth: f64,
) -> Fitted {
    fit_unit_with(obs, curve, parent, k_level, k_depth, Level::Fitted)
}

/// Whether a fit estimates the level or takes it as given.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Level {
    /// Estimated from the data, shrunk toward the parent's ([`fit_unit`]).
    #[default]
    Fitted,
    /// Fixed at this value for every unit: the depths are fitted given it, and a parent's level
    /// is ignored. For evidence that can say how a road's time varies over the week but not
    /// how slow it is in light traffic (the schedule-priors job, whose level is 1).
    ///
    /// The value must be finite and positive ([`fit_unit_with`] panics otherwise); to be
    /// written unchanged it must also be in the file's level range (`shrink::FitRules::new`).
    Fixed(f64),
}

/// [`fit_unit`] with a [`Level`] rule.
///
/// With [`Level::Fixed`] `L`, each period's `b_p` is its own penalised least squares given `L`,
///
/// ```text
/// b_p = (Σ_(t in p) w_t km_t (y_t − L) curve_t + k_depth × parent depth_p × L)
///       / (Σ_(t in p) w_t km_t curve_t² + k_depth)
/// ```
///
/// (the parent's depth where neither data nor a penalty pins it), with the same robust weights;
/// `k_level` is unused, and no kilometres are behind the level.
///
/// # Panics
///
/// With a [`Level::Fixed`] value that is not finite and positive: depths are relative to it.
#[must_use]
pub fn fit_unit_with(
    obs: &[HourObs],
    curve: &[f64; HOURS],
    parent: &Prior,
    k_level: f64,
    k_depth: f64,
    level: Level,
) -> Fitted {
    if let Level::Fixed(l) = level {
        assert!(
            l.is_finite() && l > 0.0,
            "a fixed level must be finite and positive, not {l}"
        );
    }
    let solve_with = |weights: &[f64]| match level {
        Level::Fitted => fit_weighted(obs, weights, curve, parent, k_level, k_depth),
        Level::Fixed(l) => fit_weighted_fixed(obs, weights, curve, parent, k_depth, l),
    };
    let mut weights = vec![1.0f64; obs.len()];
    let mut fit = solve_with(&weights);
    for _ in 0..ROBUST_ITERATIONS {
        let mut changed = false;
        for (o, w) in obs.iter().zip(weights.iter_mut()) {
            let predicted = fit.prior.ratio(curve, usize::from(o.hour)).max(1.0);
            let new = robust_weight(o.ratio - predicted, predicted);
            changed |= (new - *w).abs() > 1e-9;
            *w = new;
        }
        if !changed {
            break;
        }
        fit = solve_with(&weights);
    }
    fit
}

/// [`fit_unit_with`]'s fit for a fixed level `l` (finite and positive), each hour's kilometres
/// times its weight.
fn fit_weighted_fixed(
    obs: &[HourObs],
    weights: &[f64],
    curve: &[f64; HOURS],
    parent: &Prior,
    k_depth: f64,
    l: f64,
) -> Fitted {
    let mut num = [0.0f64; PERIODS];
    let mut den = [0.0f64; PERIODS];
    for (o, w) in obs.iter().zip(weights) {
        let t = usize::from(o.hour);
        let km = o.km * w;
        let (p, c) = (period_index(t), curve[t]);
        num[p] += km * (o.ratio - l) * c;
        den[p] += km * c * c;
    }
    let depths = core::array::from_fn(|p| {
        let d = den[p] + k_depth;
        let b = if d > 0.0 {
            (num[p] + k_depth * parent.depths[p] * l) / d
        } else {
            parent.depths[p] * l
        };
        if b.is_finite() {
            b / l
        } else {
            parent.depths[p]
        }
    });
    Fitted {
        prior: Prior { level: l, depths },
        level_km: 0.0,
        depth_km: den,
    }
}

/// [`fit_unit`]'s penalised least squares, each hour's kilometres times its weight.
fn fit_weighted(
    obs: &[HourObs],
    weights: &[f64],
    curve: &[f64; HOURS],
    parent: &Prior,
    k_level: f64,
    k_depth: f64,
) -> Fitted {
    const N: usize = 1 + PERIODS;
    let mut a = [[0.0f64; N]; N];
    let mut r = [0.0f64; N];
    for (o, w) in obs.iter().zip(weights) {
        let t = usize::from(o.hour);
        let km = o.km * w;
        let mut x = [0.0; N];
        x[0] = 1.0;
        x[1 + period_index(t)] = curve[t];
        for i in 0..N {
            r[i] += km * o.ratio * x[i];
            for j in 0..N {
                a[i][j] += km * x[i] * x[j];
            }
        }
    }
    let level_km = a[0][0];
    let depth_km = core::array::from_fn(|p| a[1 + p][1 + p]);
    a[0][0] += k_level;
    r[0] += k_level * parent.level;
    for p in 0..PERIODS {
        // k (b_p − D_p L)² = k cᵀ a aᵀ c with c = e_(1+p) − D_p e_0.
        let d = parent.depths[p];
        a[1 + p][1 + p] += k_depth;
        a[0][1 + p] -= k_depth * d;
        a[1 + p][0] -= k_depth * d;
        a[0][0] += k_depth * d * d;
    }
    for i in 0..N {
        if a[i][i] <= 0.0 {
            a[i][i] = 1.0;
            if i == 0 {
                r[0] = parent.level;
            } else {
                // b_p − D_p L = 0.
                a[i][0] = -parent.depths[i - 1];
                r[i] = 0.0;
            }
        }
    }
    let prior = match solve(a, r) {
        Some(x) if x[0] > 0.0 && x.iter().all(|v| v.is_finite()) => Prior {
            level: x[0],
            depths: core::array::from_fn(|p| x[1 + p] / x[0]),
        },
        // Singular only with no data and no penalty in some direction already pinned; keep
        // the parent rather than guess.
        _ => *parent,
    };
    Fitted {
        prior,
        level_km,
        depth_km,
    }
}

/// Solves `a x = r` by Gaussian elimination with partial pivoting, or `None` if singular.
fn solve<const N: usize>(mut a: [[f64; N]; N], mut r: [f64; N]) -> Option<[f64; N]> {
    for col in 0..N {
        let pivot = (col..N).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() < 1e-300 {
            return None;
        }
        a.swap(col, pivot);
        r.swap(col, pivot);
        let pivot_row = a[col];
        for row in col + 1..N {
            let f = a[row][col] / pivot_row[col];
            for (value, &p) in a[row].iter_mut().zip(&pivot_row).skip(col) {
                *value -= f * p;
            }
            r[row] -= f * r[col];
        }
    }
    let mut x = [0.0; N];
    for row in (0..N).rev() {
        let mut s = r[row];
        for c in row + 1..N {
            s -= a[row][c] * x[c];
        }
        x[row] = s / a[row][row];
    }
    Some(x)
}

/// A region's pooled hourly profile, from the rank-1 fit.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    /// Each hour's pace relative to the units' own factors, where some unit has driving.
    pub relative: [Option<f64>; HOURS],
    /// Kilometres at each hour, over every unit.
    pub km: [f64; HOURS],
}

/// The trial's rank-1 fit of many units' hours, `y[u, t] ≈ a[u] × R[t]`, by alternating
/// ratio estimates weighted by kilometres, so that which units were driven at which hours
/// doesn't leak into `R`.
#[must_use]
pub fn shape_fit(units: &[&[HourObs]]) -> Profile {
    let mut factor = vec![1.0f64; units.len()];
    let mut relative = [0.0f64; HOURS];
    let mut km = [0.0f64; HOURS];
    for u in units {
        for o in *u {
            km[usize::from(o.hour)] += o.km;
        }
    }
    for _ in 0..SHAPE_ITERATIONS {
        let mut num = [0.0f64; HOURS];
        let mut den = [0.0f64; HOURS];
        for (u, a) in units.iter().zip(&factor) {
            for o in *u {
                let t = usize::from(o.hour);
                num[t] += o.km * o.ratio;
                den[t] += o.km * a;
            }
        }
        for t in 0..HOURS {
            relative[t] = if den[t] > 0.0 { num[t] / den[t] } else { 0.0 };
        }
        for (u, a) in units.iter().zip(factor.iter_mut()) {
            let (mut n, mut d) = (0.0, 0.0);
            for o in *u {
                let t = usize::from(o.hour);
                n += o.km * o.ratio;
                d += o.km * relative[t];
            }
            if d > 0.0 {
                *a = n / d;
            }
        }
    }
    Profile {
        relative: core::array::from_fn(|t| (km[t] > 0.0).then_some(relative[t])),
        km,
    }
}

/// Each hour's excess over free flow, where seen: `max(R / R_free − 1, 0)`, with free flow the
/// mean of the lowest [`FREE_SHARE`] of seen hours.
fn excess(profile: &Profile) -> [Option<f64>; HOURS] {
    let mut seen: Vec<f64> = profile.relative.iter().flatten().copied().collect();
    if seen.is_empty() {
        return [None; HOURS];
    }
    seen.sort_by(f64::total_cmp);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a count of at most 168 hours"
    )]
    let lowest = ((FREE_SHARE * seen.len() as f64).round() as usize).max(1);
    #[expect(clippy::cast_precision_loss, reason = "at most 168")]
    let free = seen[..lowest].iter().sum::<f64>() / lowest as f64;
    profile
        .relative
        .map(|r| r.map(|r| (r / free - 1.0).max(0.0)))
}

/// Scales each period so that its largest value is 1, or `None` for a period with none above 0.
fn normalise(values: &[f64; HOURS]) -> [Option<f64>; PERIODS] {
    let period = periods();
    let mut top = [0.0f64; PERIODS];
    for t in 0..HOURS {
        top[period[t]] = top[period[t]].max(values[t]);
    }
    top.map(|m| (m > 0.0).then_some(m))
}

/// A curve from a pooled profile, hour by hour shrunk toward a parent curve.
///
/// With a parent, per period:
///
/// - the size of the region's peak `A` is its excess over free flow measured against the
///   parent's curve: the square root of their kilometre-weighted mean squares,
///   `sqrt(Σ km e² / Σ km parent²)`, so that hours with little driving count little and a shape
///   unlike the parent's still has a size (or the largest excess, where the parent's curve is 0
///   all period);
/// - an hour's own value on the curve's scale is its excess over `A`, and its evidence is its
///   kilometres times `A²`, peak-equivalent kilometres, as for a depth: an hour in a region
///   with no peak says nothing about the shape of one;
/// - each hour is `(evidence × own + k × parent) / (evidence + k)`, with `k_hour_km`, which is
///   `(km A e + k parent) / (km A² + k)`, and the parent's value where it has no driving;
/// - the period is then scaled so that its worst hour is 1.
///
/// Shrinking before scaling means a noisy hour with little driving can't become a period's
/// worst hour and squash the rest. A period with no excess anywhere takes the parent's curve
/// (its depth will be near 0, so its curve matters little).
///
/// Without a parent (the global curve), each hour is the region's own excess, hours without
/// driving taking the mean of their seen neighbours (as the trial's `shape_fit` does), else 0,
/// and then each period is scaled to a worst hour of 1.
#[must_use]
pub fn curve_of(profile: &Profile, parent: Option<&[f64; HOURS]>, k_hour_km: f64) -> [f64; HOURS] {
    let own = excess(profile);
    let period = periods();
    let mut shrunk = [0.0f64; HOURS];
    match parent {
        Some(parent) => {
            let mut num = [0.0f64; PERIODS];
            let mut den = [0.0f64; PERIODS];
            let mut top = [0.0f64; PERIODS];
            for t in 0..HOURS {
                if let Some(e) = own[t] {
                    num[period[t]] += profile.km[t] * e * e;
                    den[period[t]] += profile.km[t] * parent[t] * parent[t];
                    top[period[t]] = top[period[t]].max(e);
                }
            }
            let size: [f64; PERIODS] = core::array::from_fn(|p| {
                if den[p] > 0.0 {
                    (num[p] / den[p]).sqrt()
                } else {
                    top[p]
                }
            });
            for t in 0..HOURS {
                let a = size[period[t]];
                shrunk[t] = match own[t] {
                    Some(e) if a > 0.0 => {
                        let km = profile.km[t];
                        (km * a * e + k_hour_km * parent[t]) / (km * a * a + k_hour_km)
                    }
                    _ => parent[t],
                };
            }
        }
        None => {
            for t in 0..HOURS {
                shrunk[t] = own[t].unwrap_or_else(|| {
                    let neighbours = [own[(t + HOURS - 1) % HOURS], own[(t + 1) % HOURS]];
                    let seen: Vec<f64> = neighbours.into_iter().flatten().collect();
                    if seen.is_empty() {
                        0.0
                    } else {
                        #[expect(clippy::cast_precision_loss, reason = "1 or 2")]
                        let n = seen.len() as f64;
                        seen.iter().sum::<f64>() / n
                    }
                });
            }
        }
    }
    let top = normalise(&shrunk);
    core::array::from_fn(|t| match top[period[t]] {
        Some(m) => (shrunk[t] / m).clamp(0.0, 1.0),
        None => parent.map_or(0.0, |c| c[t]),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::*;

    /// The trial's planted shape (`plant.py`): a weekday double peak and a weekend hump,
    /// 0 to 1 per period, from Sunday 00:00.
    pub(crate) fn planted_curve() -> [f64; HOURS] {
        let period = periods();
        let mut c: [f64; HOURS] = core::array::from_fn(|t| {
            let (day, h) = (t / 24, f64::from(u8::try_from(t % 24).expect("an hour")));
            let weekend = day == 0 || day == 6;
            if weekend {
                (-0.5 * ((h - 14.0) / 3.0).powi(2)).exp()
            } else {
                (-0.5 * ((h - 8.0) / 1.3).powi(2)).exp() + (-0.5 * ((h - 17.0) / 1.6).powi(2)).exp()
            }
        });
        let top = normalise(&c);
        for t in 0..HOURS {
            c[t] /= top[period[t]].expect("a peak");
            if c[t] < 0.02 {
                c[t] = 0.0;
            }
        }
        c
    }

    fn obs_of(prior: &Prior, curve: &[f64; HOURS], km: f64) -> Vec<HourObs> {
        (0..HOURS)
            .map(|t| HourObs {
                hour: u8::try_from(t).expect("hour"),
                ratio: prior.ratio(curve, t),
                km,
            })
            .collect()
    }

    #[test]
    fn periods_start_on_sunday() {
        assert_eq!(period_index(0), 2);
        assert_eq!(period_index(24 + 8), 0);
        assert_eq!(period_index(24 + 13), 1);
        assert_eq!(period_index(6 * 24 + 23), 2);
    }

    #[test]
    fn an_exact_unit_is_recovered_without_shrinkage() {
        let curve = planted_curve();
        let truth = Prior {
            level: 1.3,
            depths: [0.4, 0.7, 0.2],
        };
        let f = fit_unit(&obs_of(&truth, &curve, 2.0), &curve, &Prior::FREE, 0.0, 0.0);
        assert!((f.prior.level - 1.3).abs() < 1e-9, "{f:?}");
        for p in 0..PERIODS {
            assert!((f.prior.depths[p] - truth.depths[p]).abs() < 1e-9, "{f:?}");
        }
        assert!((f.level_km - 336.0).abs() < 1e-9);
    }

    #[test]
    fn no_data_is_the_parent() {
        let curve = planted_curve();
        let parent = Prior {
            level: 1.2,
            depths: [0.3, 0.5, 0.1],
        };
        for k in [0.0, 10.0] {
            let f = fit_unit(&[], &curve, &parent, k, k);
            assert!((f.prior.level - 1.2).abs() < 1e-12, "{f:?}");
            for p in 0..PERIODS {
                assert!(
                    (f.prior.depths[p] - parent.depths[p]).abs() < 1e-12,
                    "{f:?}"
                );
            }
        }
    }

    #[test]
    fn shrinkage_is_the_design_s_weighted_mean() {
        // Hours where the curve is 0 inform only the level: with n km of them at ratio y,
        // the level is (n y + k parent) / (n + k), the depths stay relative to it.
        let curve = planted_curve();
        let night: Vec<HourObs> = (0..HOURS)
            .filter(|&t| curve[t] == 0.0)
            .take(5)
            .map(|t| HourObs {
                hour: u8::try_from(t).expect("hour"),
                ratio: 1.5,
                km: 2.0,
            })
            .collect();
        let parent = Prior {
            level: 1.1,
            depths: [0.3, 0.5, 0.1],
        };
        let f = fit_unit(&night, &curve, &parent, 30.0, 30.0);
        let expected = (10.0 * 1.5 + 30.0 * 1.1) / 40.0;
        assert!((f.prior.level - expected).abs() < 1e-9, "{f:?}");
        for p in 0..PERIODS {
            assert!((f.prior.depths[p] - parent.depths[p]).abs() < 1e-9, "{f:?}");
        }
    }

    #[test]
    fn peak_only_driving_moves_the_peak_s_depth_not_the_others() {
        let curve = planted_curve();
        let parent = Prior {
            level: 1.2,
            depths: [0.3, 0.2, 0.1],
        };
        // Tuesday 16:00 to 17:59, much slower than the parent says.
        let pm: Vec<HourObs> = [2 * 24 + 16, 2 * 24 + 17]
            .into_iter()
            .map(|t: usize| HourObs {
                hour: u8::try_from(t).expect("hour"),
                ratio: 2.2,
                km: 40.0,
            })
            .collect();
        let f = fit_unit(&pm, &curve, &parent, 30.0, 30.0);
        // A drive at the peak can't tell a slow level from a deep peak: both move.
        assert!(f.prior.depths[1] > parent.depths[1] + 0.1, "{f:?}");
        assert!(f.prior.level > parent.level + 0.1, "{f:?}");
        assert!((f.prior.depths[0] - parent.depths[0]).abs() < 1e-9, "{f:?}");
        assert!((f.prior.depths[2] - parent.depths[2]).abs() < 1e-9, "{f:?}");
    }

    #[test]
    fn the_shape_fit_recovers_a_planted_curve() {
        let curve = planted_curve();
        // Units of different levels and depths, each seen at a different subset of hours.
        let units: Vec<Vec<HourObs>> = (0..12usize)
            .map(|u| {
                let prior = Prior {
                    level: 1.1 + 0.05 * f64::from(u8::try_from(u).expect("small")),
                    depths: [0.5, 0.5, 0.5],
                };
                obs_of(&prior, &curve, 1.0)
                    .into_iter()
                    .filter(|o| !(usize::from(o.hour) + u).is_multiple_of(3))
                    .collect()
            })
            .collect();
        let refs: Vec<&[HourObs]> = units.iter().map(Vec::as_slice).collect();
        let profile = shape_fit(&refs);
        let got = curve_of(&profile, None, 0.0);
        for t in 0..HOURS {
            assert!(
                (got[t] - curve[t]).abs() < 0.02,
                "hour {t}: {} vs {}",
                got[t],
                curve[t]
            );
        }
    }

    #[test]
    fn a_sparse_region_takes_its_parent_s_curve() {
        let curve = planted_curve();
        let flat_peaks: [f64; HOURS] =
            core::array::from_fn(|t| if t % 24 == 12 { 1.0 } else { 0.0 });
        // One unit with a hundredth of a kilometre an hour following another curve.
        let unit = obs_of(
            &Prior {
                level: 1.2,
                depths: [0.5; 3],
            },
            &flat_peaks,
            0.01,
        );
        let profile = shape_fit(&[unit.as_slice()]);
        let got = curve_of(&profile, Some(&curve), 50.0);
        for t in 0..HOURS {
            assert!(
                (got[t] - curve[t]).abs() < 0.05,
                "hour {t}: {} vs {}",
                got[t],
                curve[t]
            );
        }
        // With a great deal of driving, its own where it has peaks (noon is in the weekday
        // morning period and the weekend); a period with none takes the parent's, which a
        // depth of 0 makes moot.
        let unit = obs_of(
            &Prior {
                level: 1.2,
                depths: [0.5; 3],
            },
            &flat_peaks,
            1e6,
        );
        let got = curve_of(&shape_fit(&[unit.as_slice()]), Some(&curve), 50.0);
        for t in 0..HOURS {
            let want = if period_index(t) == 1 {
                curve[t]
            } else {
                flat_peaks[t]
            };
            assert!(
                (got[t] - want).abs() < 0.01,
                "hour {t}: {} vs {want}",
                got[t]
            );
        }
    }

    #[test]
    fn a_fixed_level_fits_depths_given_it() {
        let curve = planted_curve();
        let truth = Prior {
            level: 1.0,
            depths: [0.4, 0.7, 0.2],
        };
        let obs = obs_of(&truth, &curve, 2.0);
        let f = fit_unit_with(&obs, &curve, &Prior::FREE, 0.0, 0.0, Level::Fixed(1.0));
        assert!((f.prior.level - 1.0).abs() < 1e-15, "{f:?}");
        for p in 0..PERIODS {
            assert!((f.prior.depths[p] - truth.depths[p]).abs() < 1e-9, "{f:?}");
        }
        // No data estimated the level.
        assert!(
            f.level_km == 0.0 && f.depth_km.iter().all(|&km| km > 0.0),
            "{f:?}"
        );
        // Light hours a little slow move no depth and no level: the level is given.
        let mut slow = obs.clone();
        for o in &mut slow {
            if curve[usize::from(o.hour)] == 0.0 {
                o.ratio = 1.05;
            }
        }
        let g = fit_unit_with(&slow, &curve, &Prior::FREE, 0.0, 0.0, Level::Fixed(1.0));
        assert_eq!(g.prior, f.prior);
        // The fitted level would have moved.
        let h = fit_unit(&slow, &curve, &Prior::FREE, 0.0, 0.0);
        assert!(h.prior.level > 1.0, "{h:?}");
    }

    #[test]
    fn a_fixed_level_shrinks_depths_toward_the_parent() {
        let curve = planted_curve();
        let parent = Prior {
            level: 1.3,
            depths: [0.3, 0.5, 0.1],
        };
        // No data: the parent's depths, at the fixed level (the parent's level is ignored).
        let f = fit_unit_with(&[], &curve, &parent, 10.0, 10.0, Level::Fixed(1.0));
        assert_eq!(
            f.prior,
            Prior {
                level: 1.0,
                depths: parent.depths
            }
        );
        // One period's peak hour, n km at a ratio: the design's (n × own + k × parent) / (n + k)
        // for that period alone (its curve is 1 there).
        let t = (0..HOURS)
            .find(|&t| period_index(t) == 1 && (curve[t] - 1.0).abs() < 1e-12)
            .expect("a pm peak");
        let obs = [HourObs {
            hour: u8::try_from(t).expect("hour"),
            ratio: 1.9,
            km: 30.0,
        }];
        let f = fit_unit_with(&obs, &curve, &parent, 10.0, 10.0, Level::Fixed(1.0));
        let want = (30.0 * 0.9 + 10.0 * 0.5) / 40.0;
        assert!((f.prior.depths[1] - want).abs() < 1e-12, "{f:?}");
        assert!((f.prior.depths[0] - 0.3).abs() < 1e-12, "{f:?}");
        assert!((f.depth_km[1] - 30.0).abs() < 1e-12, "{f:?}");
    }

    #[test]
    fn a_fixed_level_must_be_finite_and_positive() {
        let curve = planted_curve();
        for l in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let fit = std::panic::catch_unwind(|| {
                fit_unit_with(&[], &curve, &Prior::FREE, 0.0, 0.0, Level::Fixed(l))
            });
            assert!(fit.is_err(), "{l}");
        }
    }

    #[test]
    fn clamping_keeps_values_in_range() {
        let p = Prior {
            level: 0.9,
            depths: [-0.1, 5.0, 0.3],
        }
        .clamped(10.0, 4.0);
        assert!((p.level - 1.0).abs() < 1e-15);
        assert!(p.depths[0].abs() < 1e-15);
        assert!((p.depths[1] - 4.0).abs() < 1e-15);
        let p = Prior {
            level: 6.0,
            depths: [1.0, 0.0, 0.0],
        }
        .clamped(10.0, 4.0);
        assert!(p.level * (1.0 + p.depths[0]) <= 10.0 + 1e-12);
        let p = Prior {
            level: f64::NAN,
            depths: [f64::NAN; 3],
        }
        .clamped(10.0, 4.0);
        assert_eq!(p, Prior::FREE);
    }

    proptest! {
        #[test]
        fn noiseless_units_are_recovered(
            level in 1.0f64..2.5,
            d0 in 0.0f64..1.5, d1 in 0.0f64..1.5, d2 in 0.0f64..1.5,
            km in 0.1f64..100.0,
            k in 0.0f64..100.0,
        ) {
            // With the parent equal to the truth, any k gives the truth.
            let curve = planted_curve();
            let truth = Prior { level, depths: [d0, d1, d2] };
            let f = fit_unit(&obs_of(&truth, &curve, km), &curve, &truth, k, k);
            prop_assert!((f.prior.level - level).abs() < 1e-9);
            for p in 0..PERIODS {
                prop_assert!((f.prior.depths[p] - truth.depths[p]).abs() < 1e-8);
            }
        }

        #[test]
        fn a_level_is_the_design_s_shrinkage(
            n in 0.0f64..500.0, k in 0.0f64..500.0, y in 1.0f64..1.9, parent in 1.0f64..1.9,
        ) {
            // Driving where the curve is 0 informs the level alone, by the design's formula
            // (within twice the fit's slowness, where every hour counts in full).
            let curve = planted_curve();
            let hour = u8::try_from((0..HOURS).find(|&t| curve[t] == 0.0).expect("a night"))
                .expect("hour");
            let obs = [HourObs { hour, ratio: y, km: n }];
            let p = Prior { level: parent, depths: [0.2, 0.3, 0.1] };
            let f = fit_unit(&obs, &curve, &p, k, k);
            let expected = if n + k > 0.0 { (n * y + k * parent) / (n + k) } else { parent };
            prop_assert!((f.prior.level - expected).abs() < 1e-9 * expected);
        }
    }
}
