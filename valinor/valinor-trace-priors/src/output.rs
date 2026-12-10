//! The priors file: the fits as a version 4 speed profile's grid, and the `latest` pointer.
//!
//! # What is written
//!
//! - **Curves and region values** for each curve region and class group that a seed covers, or
//!   that has [`MIN_REGION_GROUP_KM`] of driving: the file then covers the group in the region,
//!   and costing takes the grid's values there.
//! - **A tile's values** for a class where they differ from its region's by
//!   [`MIN_DIFFERENCE`] or more, and **a district's** where they differ from its tile's by as
//!   much ([`differs`]); a tile whose district is written is written too, as a file must have it.
//!   A cell left out takes its parent's values, which are within that difference, so the file is
//!   the same priors, smaller.
//! - **Control multipliers** for each tile, control, and movement with approaches.
//!
//! The `latest` pointer is `valinor_sif`'s [`SpeedProfilePointer`](valinor_sif::speed_profile::SpeedProfilePointer).
//!
//! Every value is rounded to [`crate::constants::DECIMALS`] decimals, after clamping, and the
//! rounded values are what the differences are measured on.

use std::collections::BTreeMap;

use serde::Serialize;
use valinor_sif::speed_profile::{
    ControlMultipliers, Curve, Entry, Grid, GridBuilder, GridProblem, PeriodValues,
    TIME_FACTOR_RANGE, Values,
};
use valinor_trace_report::{Cell, ClassGroup, Control, CurveRegion, Movement, RoadClass, TileId};

use crate::constants::{MIN_DIFFERENCE, MIN_REGION_GROUP_KM, round, round_down};
use crate::model::{HOURS, PERIODS, Prior};
use crate::shrink::{Curves, Fits};

/// A prior rounded for the file, still within its bounds.
#[must_use]
pub fn rounded(prior: &Prior) -> Prior {
    let max = TIME_FACTOR_RANGE.1;
    let level = round(prior.level).clamp(1.0, max);
    Prior {
        level,
        depths: prior.depths.map(|d| {
            let d = round(d).max(0.0);
            // Rounding up could put the worst hour a hair above the largest factor.
            if level * (1.0 + d) > max {
                round_down(max / level - 1.0).max(0.0)
            } else {
                d
            }
        }),
    }
}

/// Whether two values differ by [`MIN_DIFFERENCE`] or more at some hour of the week, as
/// relative travel time, on a curve.
#[must_use]
pub fn differs(a: &Prior, b: &Prior, curve: &[f64; HOURS]) -> bool {
    (0..HOURS).any(|t| (a.ratio(curve, t) / b.ratio(curve, t) - 1.0).abs() >= MIN_DIFFERENCE)
}

/// Values for each period, in [`valinor_trace_report::Period::ALL`] order.
const fn period_values(v: [f64; PERIODS]) -> PeriodValues {
    PeriodValues {
        weekday_am: v[0],
        weekday_pm: v[1],
        weekend: v[2],
    }
}

fn values(p: &Prior, entry: Entry) -> Result<Values, GridProblem> {
    Values::new(p.level, period_values(p.depths))
        .map_err(|problem| GridProblem::Values { entry, problem })
}

/// What went into the grid, for the file's source description.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Written {
    pub curves: usize,
    pub region_values: usize,
    pub tile_values: usize,
    pub district_values: usize,
    pub controls: usize,
}

/// The grid of the fits, with what was written.
///
/// # Errors
///
/// Fails if the grid is empty (no seed, and too little driving anywhere) or, which the fits'
/// clamping rules out, holds a value out of range.
pub fn grid(
    curves: &Curves,
    fits: &Fits,
    seeded: &BTreeMap<(CurveRegion, ClassGroup), [f64; HOURS]>,
    region_km: &BTreeMap<(CurveRegion, ClassGroup), f64>,
    controls: &BTreeMap<(TileId, Control, Movement), [f64; PERIODS]>,
) -> Result<(Grid, Written), GridProblem> {
    let mut b = GridBuilder::default();
    let mut written = Written::default();
    let covered: Vec<(CurveRegion, ClassGroup)> = curves
        .regions
        .keys()
        .copied()
        .filter(|key| {
            seeded.contains_key(key)
                || region_km
                    .get(key)
                    .is_some_and(|&km| km >= MIN_REGION_GROUP_KM)
        })
        .collect();
    for &(region, group) in &covered {
        let curve = curves.regions[&(region, group)].map(round);
        b.insert_curve(
            region,
            group,
            Curve::new(&curve).map_err(|problem| GridProblem::Curve {
                region,
                group,
                problem,
            })?,
        )?;
        written.curves += 1;
        for &class in group.classes() {
            let region_prior = rounded(fits.regions.get(&(region, class)).unwrap_or(&Prior::FREE));
            b.insert_region_values(
                region,
                class,
                values(&region_prior, Entry::Region(region, class))?,
            )?;
            written.region_values += 1;
        }
    }
    let covers =
        |region: CurveRegion, group: ClassGroup| covered.binary_search(&(region, group)).is_ok();
    // Districts first, so their tiles are known to be needed.
    let mut districts_by_tile: BTreeMap<(TileId, RoadClass), Vec<(Cell, Prior)>> = BTreeMap::new();
    for (&((tile, district), class), prior) in &fits.districts {
        let region = tile.curve_region();
        if !covers(region, class.group()) {
            continue;
        }
        let Some(tile_prior) = fits.tiles.get(&(tile, class)) else {
            continue;
        };
        let curve = &curves.regions[&(region, class.group())];
        let (d, t) = (rounded(prior), rounded(tile_prior));
        if differs(&d, &t, curve) {
            districts_by_tile
                .entry((tile, class))
                .or_default()
                .push((Cell::District(tile, district), d));
        }
    }
    for (&(tile, class), prior) in &fits.tiles {
        let region = tile.curve_region();
        if !covers(region, class.group()) {
            continue;
        }
        let curve = &curves.regions[&(region, class.group())];
        let t = rounded(prior);
        let r = rounded(fits.regions.get(&(region, class)).unwrap_or(&Prior::FREE));
        let districts = districts_by_tile.get(&(tile, class));
        if !differs(&t, &r, curve) && districts.is_none() {
            continue;
        }
        let cell = Cell::Tile(tile);
        b.insert_cell_values(cell, class, values(&t, Entry::Cell(cell, class))?)?;
        written.tile_values += 1;
        for &(cell, d) in districts.into_iter().flatten() {
            b.insert_cell_values(cell, class, values(&d, Entry::Cell(cell, class))?)?;
            written.district_values += 1;
        }
    }
    for (&(tile, control, movement), m) in controls {
        let multipliers =
            ControlMultipliers::new(period_values(m.map(round))).map_err(|(period, value)| {
                GridProblem::Multiplier {
                    tile,
                    control,
                    movement,
                    period,
                    value,
                }
            })?;
        b.insert_control_multipliers(tile, control, movement, multipliers)?;
        written.controls += 1;
    }
    Ok((b.build()?, written))
}
