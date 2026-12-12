//! The grid section of a version 4 speed profile: traffic priors by cell of the 0.25° grid,
//! as the nightly job of `docs/traffic-priors-from-traces.md` writes them.
//!
//! The cells, road classes, groups, periods, controls, and movements are
//! `valinor_trace_report`'s, so the file means what the phone measured.
//! See "Version 4: the grid" in the [parent module's documentation](super) for the format,
//! what each value means, and how costing uses it.
//!
//! The in-memory form ([`Grid`]) is a few hash maps keyed by what a file names (a cell and
//! class, a curve region and group, a tile, control, and movement), for checking, looking up,
//! and writing. Costing reads dense tables made from it instead (`grid_index`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use valinor_trace_report::keys::HOURS_PER_WEEK;
use valinor_trace_report::{
    Cell, ClassGroup, Control, CurveRegion, DistrictIndex, HourOfWeek, Movement, Period, RoadClass,
    TileId,
};

use super::TIME_FACTOR_RANGE;

/// The largest depth a file may hold: at the worst hour of a period, a road takes at most this
/// much longer than in light traffic, relative to its level. Provisional: 4 is five times the
/// light-traffic time, beyond any period's typical peak.
pub const MAX_DEPTH: f64 = 4.0;
/// The smallest and largest control-delay multiplier a file may hold. Provisional.
pub const CONTROL_MULTIPLIER_RANGE: (f64, f64) = (0.0, 10.0);

/// Hours in a week, as an index bound.
const HOURS: usize = HOURS_PER_WEEK as usize;

/// A value for each depth period.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeriodValues {
    pub weekday_am: f64,
    pub weekday_pm: f64,
    pub weekend: f64,
}

impl PeriodValues {
    /// The value for a period.
    #[inline]
    #[must_use]
    pub const fn get(&self, period: Period) -> f64 {
        match period {
            Period::WeekdayAm => self.weekday_am,
            Period::WeekdayPm => self.weekday_pm,
            Period::Weekend => self.weekend,
        }
    }

    /// The values with their periods, in [`Period::ALL`] order.
    fn each(&self) -> [(Period, f64); 3] {
        Period::ALL.map(|p| (p, self.get(p)))
    }
}

/// A weekly curve: for each hour of the week (from Sunday 00:00), from 0 to 1, how congested the
/// hour is compared with the worst hour of its period.
#[derive(Clone, Debug, PartialEq)]
pub struct Curve(Box<[f64; HOURS]>);

/// What is wrong with a curve.
#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum CurveProblem {
    /// It doesn't have a value for each of the 168 hours.
    #[error("it has {0} values, not one for each of the 168 hours of the week")]
    Length(usize),
    /// A value isn't a number from 0 to 1.
    #[error("its value {value} at hour {hour} isn't from 0 to 1")]
    Value { hour: HourOfWeek, value: f64 },
}

impl Curve {
    /// A curve from its 168 hourly values.
    ///
    /// # Errors
    ///
    /// Fails if there aren't 168 values, or one isn't from 0 to 1.
    pub fn new(values: &[f64]) -> Result<Self, CurveProblem> {
        let values: [f64; HOURS] = values
            .try_into()
            .map_err(|_| CurveProblem::Length(values.len()))?;
        for (hour, &value) in HourOfWeek::all().zip(&values) {
            if !(0.0..=1.0).contains(&value) {
                return Err(CurveProblem::Value { hour, value });
            }
        }
        Ok(Self(Box::new(values)))
    }

    /// The curve's value at an hour.
    #[inline]
    #[must_use]
    pub fn at(&self, hour: HourOfWeek) -> f64 {
        self.0[usize::from(hour.into_inner())]
    }

    /// The curve's values, from Sunday 00:00.
    #[inline]
    #[must_use]
    pub fn values(&self) -> &[f64; HOURS] {
        &self.0
    }
}

/// A level and three depths: the values of a cell, or of a curve region, for a road class.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Values {
    level: f64,
    depths: PeriodValues,
}

/// What is wrong with a level and depths.
#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum ValuesProblem {
    /// The level isn't from 1 to the largest time factor.
    #[error("its level {0} isn't from 1 to {max}", max = TIME_FACTOR_RANGE.1)]
    Level(f64),
    /// A depth isn't from 0 to [`MAX_DEPTH`].
    #[error("its {period} depth {value} isn't from 0 to {MAX_DEPTH}")]
    Depth { period: Period, value: f64 },
    /// The worst hour's time factor, `level × (1 + depth)`, is above the largest a file may hold.
    #[error(
        "its worst hour in {period} takes {value} times the default time, more than {}",
        TIME_FACTOR_RANGE.1
    )]
    TimeFactor { period: Period, value: f64 },
}

impl Values {
    /// A level and depths, checked: the level is from 1 (free flow is never faster than the
    /// default speed) to the largest time factor a file may hold, each depth from 0 to
    /// [`MAX_DEPTH`], and the worst hour's time factor no more than the largest either,
    /// so every time factor the values give is in [`TIME_FACTOR_RANGE`].
    ///
    /// # Errors
    ///
    /// Names the value out of range.
    pub fn new(level: f64, depths: PeriodValues) -> Result<Self, ValuesProblem> {
        let max = TIME_FACTOR_RANGE.1;
        if !(1.0..=max).contains(&level) {
            return Err(ValuesProblem::Level(level));
        }
        for (period, value) in depths.each() {
            if !(0.0..=MAX_DEPTH).contains(&value) {
                return Err(ValuesProblem::Depth { period, value });
            }
            let worst = level * (1.0 + value);
            if worst > max {
                return Err(ValuesProblem::TimeFactor {
                    period,
                    value: worst,
                });
            }
        }
        Ok(Self { level, depths })
    }

    /// How slow the class is in light traffic: its time factor (time over default time) at
    /// any hour where the curve is 0.
    #[inline]
    #[must_use]
    pub const fn level(&self) -> f64 {
        self.level
    }

    /// How much slower the worst hour of each period is than light traffic, relative to the
    /// level.
    #[inline]
    #[must_use]
    pub const fn depths(&self) -> PeriodValues {
        self.depths
    }

    /// The time factor (running time over default time) for an hour of the week, with a curve:
    /// `level × (1 + depth for the hour's period × curve at the hour)`.
    ///
    /// This is the mean over the hour; how to interpolate within an hour is costing's to decide
    /// (see "Version 4: the grid" in the module documentation).
    #[inline]
    #[must_use]
    pub fn time_factor(&self, curve: &Curve, hour: HourOfWeek) -> f64 {
        self.level * (1.0 + self.depths.get(hour.period()) * curve.at(hour))
    }
}

/// Control-delay multipliers for each period, checked to be in [`CONTROL_MULTIPLIER_RANGE`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlMultipliers(PeriodValues);

impl ControlMultipliers {
    /// The multipliers, checked.
    ///
    /// # Errors
    ///
    /// Names the period whose multiplier is out of range, with the multiplier.
    pub fn new(multipliers: PeriodValues) -> Result<Self, (Period, f64)> {
        let (low, high) = CONTROL_MULTIPLIER_RANGE;
        for (period, value) in multipliers.each() {
            if !(low..=high).contains(&value) {
                return Err((period, value));
            }
        }
        Ok(Self(multipliers))
    }

    /// The multiplier for a period.
    #[inline]
    #[must_use]
    pub const fn get(&self, period: Period) -> f64 {
        self.0.get(period)
    }

    /// The multipliers.
    #[inline]
    #[must_use]
    pub const fn values(&self) -> PeriodValues {
        self.0
    }
}

/// What a level and depths belong to, in messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A curve region's values for a class.
    Region(CurveRegion, RoadClass),
    /// A cell's values for a class.
    Cell(Cell, RoadClass),
}

impl core::fmt::Display for Entry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Region(r, c) => write!(f, "curve region {r}'s {c} values"),
            Self::Cell(cell, c) => write!(f, "{cell}'s {c} values"),
        }
    }
}

/// What is wrong with a grid.
#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum GridProblem {
    /// The grid has no curves, so nothing in it can apply.
    #[error("it has no curves")]
    NoCurves,
    /// A curve is invalid.
    #[error("curve region {region}'s {group} curve: {problem}")]
    Curve {
        region: CurveRegion,
        group: ClassGroup,
        problem: CurveProblem,
    },
    /// A level or depth is out of range.
    #[error("{entry}: {problem}")]
    Values {
        entry: Entry,
        problem: ValuesProblem,
    },
    /// A control multiplier is out of range.
    #[error(
        "tile {tile}'s {control} {movement} {period} multiplier {value} isn't from {} to {}",
        CONTROL_MULTIPLIER_RANGE.0,
        CONTROL_MULTIPLIER_RANGE.1
    )]
    Multiplier {
        tile: TileId,
        control: Control,
        movement: Movement,
        period: Period,
        value: f64,
    },
    /// Two curves for one region and group.
    #[error("it has two {group} curves for curve region {region}")]
    DuplicateCurve {
        region: CurveRegion,
        group: ClassGroup,
    },
    /// Two entries of values for one region or cell, and class.
    #[error("it has {0} twice")]
    DuplicateValues(Entry),
    /// Two entries of multipliers for one tile, control, and movement.
    #[error("it has tile {tile}'s {control} {movement} multipliers twice")]
    DuplicateControl {
        tile: TileId,
        control: Control,
        movement: Movement,
    },
    /// Values for a class whose group has no curve in their curve region.
    #[error("it has {entry}, but no {group} curve for curve region {region}")]
    MissingCurve {
        entry: Entry,
        region: CurveRegion,
        group: ClassGroup,
    },
    /// A curve without values for one of its group's classes in its region, which a cell
    /// without values of its own would fall back on.
    #[error(
        "it has a {group} curve for curve region {region}, but not the region's {class} values"
    )]
    MissingRegionValues {
        region: CurveRegion,
        group: ClassGroup,
        class: RoadClass,
    },
    /// A district's values without its tile's.
    #[error("it has {cell}'s {class} values, but not its tile's")]
    DistrictWithoutTile { cell: Cell, class: RoadClass },
}

/// The grid section of a version 4 speed profile, checked (see [`GridBuilder::build`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    curves: HashMap<(CurveRegion, ClassGroup), Curve>,
    regions: HashMap<(CurveRegion, RoadClass), Values>,
    cells: HashMap<(Cell, RoadClass), Values>,
    controls: HashMap<(TileId, Control, Movement), ControlMultipliers>,
}

impl Grid {
    /// A builder, for writers of grids.
    #[must_use]
    pub fn builder() -> GridBuilder {
        GridBuilder::default()
    }

    /// The weekly curve of a class group in a curve region, if the grid has one.
    #[inline]
    #[must_use]
    pub fn curve(&self, region: CurveRegion, group: ClassGroup) -> Option<&Curve> {
        self.curves.get(&(region, group))
    }

    /// Whether the grid covers a class group in a curve region: it has the group's curve there
    /// (and so the region's values for every class in the group).
    #[inline]
    #[must_use]
    pub fn covers(&self, region: CurveRegion, group: ClassGroup) -> bool {
        self.curves.contains_key(&(region, group))
    }

    /// A curve region's values for a class, which its cells without values of their own take.
    #[inline]
    #[must_use]
    pub fn region_values(&self, region: CurveRegion, class: RoadClass) -> Option<&Values> {
        self.regions.get(&(region, class))
    }

    /// A cell's own values for a class, if it has them.
    #[inline]
    #[must_use]
    pub fn cell_values(&self, cell: Cell, class: RoadClass) -> Option<&Values> {
        self.cells.get(&(cell, class))
    }

    /// A tile's control-delay multipliers for a control and movement, if it has them.
    #[inline]
    #[must_use]
    pub fn control_multipliers(
        &self,
        tile: TileId,
        control: Control,
        movement: Movement,
    ) -> Option<&ControlMultipliers> {
        self.controls.get(&(tile, control, movement))
    }

    /// Every curve, in key order.
    pub(super) fn sorted_curves(&self) -> Vec<(CurveRegion, ClassGroup, &Curve)> {
        let mut out: Vec<_> = self.curves.iter().map(|(&(r, g), c)| (r, g, c)).collect();
        out.sort_unstable_by_key(|&(r, g, _)| (r, g));
        out
    }

    /// Every curve region's values, in key order.
    pub(super) fn sorted_region_values(&self) -> Vec<(CurveRegion, RoadClass, Values)> {
        let mut out: Vec<_> = self.regions.iter().map(|(&(r, c), &v)| (r, c, v)).collect();
        out.sort_unstable_by_key(|&(r, c, _)| (r, c));
        out
    }

    /// Every cell's values, in key order (so each tile before its districts).
    pub(super) fn sorted_cell_values(&self) -> Vec<(Cell, RoadClass, Values)> {
        let mut out: Vec<_> = self.cells.iter().map(|(&(t, c), &v)| (t, c, v)).collect();
        out.sort_unstable_by_key(|&(t, c, _)| (t, c));
        out
    }

    /// Every tile's control multipliers, in key order.
    pub(super) fn sorted_controls(&self) -> Vec<(TileId, Control, Movement, ControlMultipliers)> {
        let mut out: Vec<_> = self
            .controls
            .iter()
            .map(|(&(t, c, m), &v)| (t, c, m, v))
            .collect();
        out.sort_unstable_by_key(|&(t, c, m, _)| (t, c, m));
        out
    }

    /// The numbers of curves, region values, cell values, and control multipliers.
    #[must_use]
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        (
            self.curves.len(),
            self.regions.len(),
            self.cells.len(),
            self.controls.len(),
        )
    }

    /// Reads a file's grid section.
    pub(super) fn from_raw(raw: RawGrid) -> Result<Self, GridProblem> {
        let mut b = Self::builder();
        for c in raw.curves {
            let curve = Curve::new(&c.hours).map_err(|problem| GridProblem::Curve {
                region: c.region,
                group: c.group,
                problem,
            })?;
            b.insert_curve(c.region, c.group, curve)?;
        }
        for r in raw.regions {
            let entry = Entry::Region(r.region, r.class);
            let values = Values::new(r.level, r.depths)
                .map_err(|problem| GridProblem::Values { entry, problem })?;
            b.insert_region_values(r.region, r.class, values)?;
        }
        for c in raw.cells {
            let cell = Cell::new(c.tile, c.district);
            let entry = Entry::Cell(cell, c.class);
            let values = Values::new(c.level, c.depths)
                .map_err(|problem| GridProblem::Values { entry, problem })?;
            b.insert_cell_values(cell, c.class, values)?;
        }
        for c in raw.controls {
            let multipliers =
                ControlMultipliers::new(c.multipliers).map_err(|(period, value)| {
                    GridProblem::Multiplier {
                        tile: c.tile,
                        control: c.control,
                        movement: c.movement,
                        period,
                        value,
                    }
                })?;
            b.insert_control_multipliers(c.tile, c.control, c.movement, multipliers)?;
        }
        b.build()
    }

    /// The grid as written, every list in key order, so a grid always writes the same JSON.
    pub(super) fn to_raw(&self) -> RawGrid {
        let mut curves: Vec<_> = self
            .curves
            .iter()
            .map(|(&(region, group), c)| RawCurve {
                region,
                group,
                hours: c.values().to_vec(),
            })
            .collect();
        curves.sort_by_key(|c| (c.region, c.group));
        let mut regions: Vec<_> = self
            .regions
            .iter()
            .map(|(&(region, class), v)| RawRegionValues {
                region,
                class,
                level: v.level,
                depths: v.depths,
            })
            .collect();
        regions.sort_by_key(|r| (r.region, r.class));
        let mut cells: Vec<_> = self
            .cells
            .iter()
            .map(|(&(cell, class), v)| (cell, class, v))
            .collect();
        cells.sort_by_key(|&(cell, class, _)| (cell, class));
        let cells = cells
            .into_iter()
            .map(|(cell, class, v)| RawCellValues {
                tile: cell.tile(),
                district: cell.district(),
                class,
                level: v.level,
                depths: v.depths,
            })
            .collect();
        let mut controls: Vec<_> = self
            .controls
            .iter()
            .map(|(&(tile, control, movement), m)| RawControl {
                tile,
                control,
                movement,
                multipliers: m.values(),
            })
            .collect();
        controls.sort_by_key(|c| (c.tile, c.control, c.movement));
        RawGrid {
            curves,
            regions,
            cells,
            controls,
        }
    }
}

/// Builds a [`Grid`], checking it as a file's grid is checked.
#[derive(Clone, Debug, Default)]
pub struct GridBuilder {
    curves: HashMap<(CurveRegion, ClassGroup), Curve>,
    regions: HashMap<(CurveRegion, RoadClass), Values>,
    cells: HashMap<(Cell, RoadClass), Values>,
    controls: HashMap<(TileId, Control, Movement), ControlMultipliers>,
}

impl GridBuilder {
    /// Adds a class group's weekly curve in a curve region.
    ///
    /// # Errors
    ///
    /// Fails, adding nothing, if the region already has a curve for the group.
    pub fn insert_curve(
        &mut self,
        region: CurveRegion,
        group: ClassGroup,
        curve: Curve,
    ) -> Result<&mut Self, GridProblem> {
        if self.curves.contains_key(&(region, group)) {
            return Err(GridProblem::DuplicateCurve { region, group });
        }
        self.curves.insert((region, group), curve);
        Ok(self)
    }

    /// Adds a curve region's values for a class.
    ///
    /// # Errors
    ///
    /// Fails, adding nothing, if the region already has values for the class.
    pub fn insert_region_values(
        &mut self,
        region: CurveRegion,
        class: RoadClass,
        values: Values,
    ) -> Result<&mut Self, GridProblem> {
        if self.regions.contains_key(&(region, class)) {
            return Err(GridProblem::DuplicateValues(Entry::Region(region, class)));
        }
        self.regions.insert((region, class), values);
        Ok(self)
    }

    /// Adds a cell's values for a class.
    ///
    /// # Errors
    ///
    /// Fails, adding nothing, if the cell already has values for the class.
    pub fn insert_cell_values(
        &mut self,
        cell: Cell,
        class: RoadClass,
        values: Values,
    ) -> Result<&mut Self, GridProblem> {
        if self.cells.contains_key(&(cell, class)) {
            return Err(GridProblem::DuplicateValues(Entry::Cell(cell, class)));
        }
        self.cells.insert((cell, class), values);
        Ok(self)
    }

    /// Adds a tile's control-delay multipliers for a control and movement.
    ///
    /// # Errors
    ///
    /// Fails, adding nothing, if the tile already has multipliers for them.
    pub fn insert_control_multipliers(
        &mut self,
        tile: TileId,
        control: Control,
        movement: Movement,
        multipliers: ControlMultipliers,
    ) -> Result<&mut Self, GridProblem> {
        if self.controls.contains_key(&(tile, control, movement)) {
            return Err(GridProblem::DuplicateControl {
                tile,
                control,
                movement,
            });
        }
        self.controls.insert((tile, control, movement), multipliers);
        Ok(self)
    }

    /// The grid, after checking that its parts fit together: it has a curve; every region's
    /// and cell's values have their group's curve in their curve region; every curve has its
    /// region's values for each class of its group; and every district's values have their
    /// tile's.
    ///
    /// # Errors
    ///
    /// Names the first problem found (in key order, so always the same one).
    pub fn build(self) -> Result<Grid, GridProblem> {
        if self.curves.is_empty() {
            return Err(GridProblem::NoCurves);
        }
        let mut curves: Vec<_> = self.curves.keys().copied().collect();
        curves.sort_unstable();
        for (region, group) in curves {
            for &class in group.classes() {
                if !self.regions.contains_key(&(region, class)) {
                    return Err(GridProblem::MissingRegionValues {
                        region,
                        group,
                        class,
                    });
                }
            }
        }
        let mut regions: Vec<_> = self.regions.keys().copied().collect();
        regions.sort_unstable();
        for (region, class) in regions {
            if !self.curves.contains_key(&(region, class.group())) {
                return Err(GridProblem::MissingCurve {
                    entry: Entry::Region(region, class),
                    region,
                    group: class.group(),
                });
            }
        }
        let mut cells: Vec<_> = self.cells.keys().copied().collect();
        cells.sort_unstable();
        for (cell, class) in cells {
            let region = cell.curve_region();
            if !self.curves.contains_key(&(region, class.group())) {
                return Err(GridProblem::MissingCurve {
                    entry: Entry::Cell(cell, class),
                    region,
                    group: class.group(),
                });
            }
            if cell.district().is_some()
                && !self.cells.contains_key(&(Cell::Tile(cell.tile()), class))
            {
                return Err(GridProblem::DistrictWithoutTile { cell, class });
            }
        }
        Ok(Grid {
            curves: self.curves,
            regions: self.regions,
            cells: self.cells,
            controls: self.controls,
        })
    }
}

/// A file's grid section, as written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawGrid {
    #[serde(default)]
    curves: Vec<RawCurve>,
    #[serde(default)]
    regions: Vec<RawRegionValues>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cells: Vec<RawCellValues>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    controls: Vec<RawControl>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCurve {
    region: CurveRegion,
    group: ClassGroup,
    hours: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegionValues {
    region: CurveRegion,
    class: RoadClass,
    level: f64,
    depths: PeriodValues,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCellValues {
    tile: TileId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    district: Option<DistrictIndex>,
    class: RoadClass,
    level: f64,
    depths: PeriodValues,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawControl {
    tile: TileId,
    control: Control,
    movement: Movement,
    multipliers: PeriodValues,
}

#[cfg(test)]
pub(crate) mod tests {
    use valinor_trace_report::{CellSize, Weekday};

    use super::*;

    /// Downtown Seattle's tile, its district 6, and its curve region.
    pub(crate) fn seattle() -> (TileId, Cell, CurveRegion) {
        let district = Cell::containing(-122.33, 47.6, CellSize::District).expect("on the grid");
        (district.tile(), district, district.curve_region())
    }

    pub(crate) const fn periods(weekday_am: f64, weekday_pm: f64, weekend: f64) -> PeriodValues {
        PeriodValues {
            weekday_am,
            weekday_pm,
            weekend,
        }
    }

    /// A curve with weekday peaks at 08:00 and 17:00 (shoulders of 0.5 either side), a weekend
    /// peak at 13:00, and 0 elsewhere.
    pub(crate) fn peaks() -> Vec<f64> {
        HourOfWeek::all()
            .map(|h| {
                let peaks: &[u8] = if h.day().is_weekend() {
                    &[13]
                } else {
                    &[8, 17]
                };
                let d = peaks
                    .iter()
                    .map(|&p| h.hour_of_day().abs_diff(p))
                    .min()
                    .unwrap_or(u8::MAX);
                match d {
                    0 => 1.0,
                    1 => 0.5,
                    _ => 0.0,
                }
            })
            .collect()
    }

    fn values(level: f64, depths: PeriodValues) -> Values {
        Values::new(level, depths).expect("valid")
    }

    /// A small valid grid: Seattle's arterial curve and region values, a tile and a district of
    /// primary values, and a signal's multipliers.
    pub(crate) fn example() -> GridBuilder {
        let (tile, district, region) = seattle();
        let mut b = Grid::builder();
        b.insert_curve(
            region,
            ClassGroup::Arterial,
            Curve::new(&peaks()).expect("curve"),
        )
        .expect("new");
        for (class, level) in [
            (RoadClass::Trunk, 1.15),
            (RoadClass::Primary, 1.1),
            (RoadClass::Secondary, 1.05),
            (RoadClass::Tertiary, 1.0),
        ] {
            b.insert_region_values(region, class, values(level, periods(0.4, 0.6, 0.2)))
                .expect("new");
        }
        b.insert_cell_values(
            Cell::Tile(tile),
            RoadClass::Primary,
            values(1.15, periods(0.5, 0.7, 0.2)),
        )
        .expect("new");
        b.insert_cell_values(
            district,
            RoadClass::Primary,
            values(1.3, periods(0.6, 0.9, 0.3)),
        )
        .expect("new");
        b.insert_control_multipliers(
            tile,
            Control::Signal,
            Movement::Left,
            ControlMultipliers::new(periods(1.2, 1.4, 0.9)).expect("valid"),
        )
        .expect("new");
        b
    }

    #[test]
    fn the_design_s_worked_example() {
        // Level 1.10 and a weekday-afternoon depth of 0.6: 1.10 at 03:00, 1.43 at 15:00
        // (curve 0.5), and 1.76 at 17:00 (curve 1).
        let mut hours = vec![0.0; 168];
        let at = |h| {
            usize::from(
                HourOfWeek::from_day_hour(Weekday::Tuesday, h)
                    .expect("hour")
                    .into_inner(),
            )
        };
        hours[at(15)] = 0.5;
        hours[at(17)] = 1.0;
        let curve = Curve::new(&hours).expect("curve");
        let v = values(1.1, periods(0.0, 0.6, 0.0));
        let factor = |h| {
            v.time_factor(
                &curve,
                HourOfWeek::from_day_hour(Weekday::Tuesday, h).expect("hour"),
            )
        };
        assert!((factor(3) - 1.10).abs() < 1e-12);
        assert!((factor(15) - 1.43).abs() < 1e-12);
        assert!((factor(17) - 1.76).abs() < 1e-12);
    }

    #[test]
    fn curves_have_every_hour_from_0_to_1() {
        assert_eq!(Curve::new(&[0.0; 167]), Err(CurveProblem::Length(167)));
        assert_eq!(Curve::new(&[0.0; 169]), Err(CurveProblem::Length(169)));
        let mut hours = vec![0.0; 168];
        assert!(Curve::new(&hours).is_ok());
        hours[100] = 1.0;
        assert!(Curve::new(&hours).is_ok());
        for bad in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
            hours[100] = bad;
            assert!(
                matches!(
                    Curve::new(&hours),
                    Err(CurveProblem::Value { hour, .. }) if hour.into_inner() == 100
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn values_are_in_range() {
        assert!(Values::new(1.0, periods(0.0, 0.0, 0.0)).is_ok());
        assert!(Values::new(2.0, periods(MAX_DEPTH, 0.0, 0.0)).is_ok());
        assert!(Values::new(10.0, periods(0.0, 0.0, 0.0)).is_ok());
        for bad in [0.99, 10.01, f64::NAN, f64::INFINITY] {
            assert!(
                matches!(
                    Values::new(bad, periods(0.0, 0.0, 0.0)),
                    Err(ValuesProblem::Level(_))
                ),
                "{bad}"
            );
        }
        for bad in [-0.01, MAX_DEPTH + 0.01, f64::NAN] {
            assert!(
                matches!(
                    Values::new(1.0, periods(0.0, bad, 0.0)),
                    Err(ValuesProblem::Depth {
                        period: Period::WeekdayPm,
                        ..
                    })
                ),
                "{bad}"
            );
        }
        // Each in range, but the worst hour too slow.
        assert_eq!(
            Values::new(4.0, periods(0.0, 0.0, 1.6)),
            Err(ValuesProblem::TimeFactor {
                period: Period::Weekend,
                value: 4.0 * 2.6
            })
        );
        assert!(ControlMultipliers::new(periods(0.0, 10.0, 1.0)).is_ok());
        assert_eq!(
            ControlMultipliers::new(periods(1.0, 10.5, 1.0)),
            Err((Period::WeekdayPm, 10.5))
        );
        assert!(ControlMultipliers::new(periods(-0.1, 1.0, 1.0)).is_err());
        assert!(ControlMultipliers::new(periods(1.0, 1.0, f64::NAN)).is_err());
    }

    #[test]
    fn the_example_builds_and_looks_up() {
        let (tile, district, region) = seattle();
        let g = example().build().expect("valid");
        assert!(g.covers(region, ClassGroup::Arterial));
        assert!(!g.covers(region, ClassGroup::Local));
        assert_eq!(g.counts(), (1, 4, 2, 1));
        assert_eq!(
            g.cell_values(district, RoadClass::Primary)
                .map(Values::level),
            Some(1.3)
        );
        assert_eq!(
            g.cell_values(Cell::Tile(tile), RoadClass::Primary)
                .map(Values::level),
            Some(1.15)
        );
        assert!(g.cell_values(district, RoadClass::Secondary).is_none());
        assert_eq!(
            g.region_values(region, RoadClass::Secondary)
                .map(Values::level),
            Some(1.05)
        );
        assert_eq!(
            g.control_multipliers(tile, Control::Signal, Movement::Left)
                .map(|m| m.get(Period::WeekdayPm)),
            Some(1.4)
        );
        assert!(
            g.control_multipliers(tile, Control::Signal, Movement::Right)
                .is_none()
        );
        // Written and read back, the same grid.
        assert_eq!(Grid::from_raw(g.to_raw()), Ok(g));
    }

    #[test]
    fn refuses_duplicates() {
        let (tile, district, region) = seattle();
        let mut b = example();
        let curve = Curve::new(&peaks()).expect("curve");
        assert_eq!(
            b.insert_curve(region, ClassGroup::Arterial, curve).err(),
            Some(GridProblem::DuplicateCurve {
                region,
                group: ClassGroup::Arterial
            })
        );
        let v = values(1.0, periods(0.0, 0.0, 0.0));
        assert_eq!(
            b.insert_region_values(region, RoadClass::Primary, v).err(),
            Some(GridProblem::DuplicateValues(Entry::Region(
                region,
                RoadClass::Primary
            )))
        );
        assert_eq!(
            b.insert_cell_values(district, RoadClass::Primary, v).err(),
            Some(GridProblem::DuplicateValues(Entry::Cell(
                district,
                RoadClass::Primary
            )))
        );
        let m = ControlMultipliers::new(periods(1.0, 1.0, 1.0)).expect("valid");
        assert_eq!(
            b.insert_control_multipliers(tile, Control::Signal, Movement::Left, m)
                .err(),
            Some(GridProblem::DuplicateControl {
                tile,
                control: Control::Signal,
                movement: Movement::Left
            })
        );
        // A refused insert leaves the builder as it was.
        assert_eq!(b.build(), example().build());
    }

    #[test]
    fn refuses_parts_that_do_not_fit() {
        let (tile, district, region) = seattle();
        let v = values(1.0, periods(0.0, 0.0, 0.0));
        assert_eq!(Grid::builder().build(), Err(GridProblem::NoCurves));
        // A class whose group has no curve in its region, in a cell or as region values.
        let mut b = example();
        b.insert_cell_values(Cell::Tile(tile), RoadClass::Residential, v)
            .expect("new");
        assert_eq!(
            b.build(),
            Err(GridProblem::MissingCurve {
                entry: Entry::Cell(Cell::Tile(tile), RoadClass::Residential),
                region,
                group: ClassGroup::Local
            })
        );
        let mut b = example();
        b.insert_region_values(region, RoadClass::Motorway, v)
            .expect("new");
        assert!(matches!(
            b.build(),
            Err(GridProblem::MissingCurve {
                group: ClassGroup::Motorway,
                ..
            })
        ));
        // A cell in another curve region than the curve's.
        let mut b = example();
        let elsewhere = TileId::containing(-93.27, 44.98).expect("Minneapolis");
        b.insert_cell_values(Cell::Tile(elsewhere), RoadClass::Primary, v)
            .expect("new");
        assert!(matches!(
            b.build(),
            Err(GridProblem::MissingCurve { region: r, .. }) if r == elsewhere.curve_region()
        ));
        // A curve without its region's values for every class of its group.
        let mut b = Grid::builder();
        b.insert_curve(
            region,
            ClassGroup::Arterial,
            Curve::new(&peaks()).expect("curve"),
        )
        .expect("new");
        for class in [RoadClass::Trunk, RoadClass::Primary, RoadClass::Tertiary] {
            b.insert_region_values(region, class, v).expect("new");
        }
        assert_eq!(
            b.build(),
            Err(GridProblem::MissingRegionValues {
                region,
                group: ClassGroup::Arterial,
                class: RoadClass::Secondary
            })
        );
        // A district without its tile.
        let mut b = example();
        b.insert_cell_values(district, RoadClass::Secondary, v)
            .expect("new");
        assert_eq!(
            b.build(),
            Err(GridProblem::DistrictWithoutTile {
                cell: district,
                class: RoadClass::Secondary
            })
        );
        assert_eq!(
            GridProblem::DistrictWithoutTile {
                cell: district,
                class: RoadClass::Secondary
            }
            .to_string(),
            "it has district 6 of tile 792230's secondary values, but not its tile's"
        );
        // Controls need no curve: they don't use one.
        let mut b = example();
        b.insert_control_multipliers(
            elsewhere,
            Control::StopSign,
            Movement::Straight,
            ControlMultipliers::new(periods(1.0, 1.0, 1.0)).expect("valid"),
        )
        .expect("new");
        assert!(b.build().is_ok());
    }
}
