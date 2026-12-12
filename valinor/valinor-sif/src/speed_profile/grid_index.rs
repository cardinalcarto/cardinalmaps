//! A version 4 grid as costing evaluates it: dense tables, built once when a profile is made,
//! so that an edge's values are a few array indexes, with no hashing and no search.
//!
//! See "Version 4: the grid" in the [parent module's documentation](super) for what the values
//! mean and how costing uses them; this module is the evaluation:
//!
//! - **Where.** Curve regions with a curve or a control multiplier have a slot ([`RegionIndex`])
//!   in a table of all 4050, and each of those holds its 256 tiles ([`TileSlot`]): for each road
//!   class, the values a point in the tile takes (the tile's own, else the curve region's, or
//!   none where the region has no curve for the class's group), and, for a tile with districts
//!   of its own, a table of its 16 districts the same way.
//! - **When.** A level and depths give hour `h` the time factor
//!   `level × (1 + depth[period(h)] × curve[h])`. Between hours the factor is time-preserving,
//!   as version 2's rows are: linear between knots at hour centres whose mean over each hour is
//!   the hour's own factor. The knots are linear in the hours' factors, so they are
//!   `level × (1 + Σ depth[p] × K_p)`, where `K_p` is the knots of the curve restricted to
//!   period `p` (0 at the other periods' hours), the same for every cell of a curve region.
//!   So loading solves three systems per curve ([`Knots`]), and a cell's factor at a time is a
//!   few multiplications. The factor is then held from 1 (never faster than the default
//!   speed) to the largest a file may hold: knots overshoot next to a sharp change, and where
//!   that would go below 1 the hour's mean time rises a little above its own.
//! - **Untimed and free flow.** Free flow is the level. Constrained flow (and requests
//!   without a time) is the mean factor of weekday hours from 07:00 to 19:00, worked out per
//!   cell at load ([`Prior::untimed`]).
//! - **Blending.** A point takes the four district centres (on the 1/16° grid) around it,
//!   bilinearly, each with its finest values for the class; a centre in a curve region without
//!   the group's curve takes what applies at the point without the grid (the caller's: a
//!   polygon region's factor, or 1 for the default speed), so the grid fades into that across
//!   the edge of the curve regions it covers. The factors are blended at the requested time,
//!   not the levels and depths, so the blend is a blend of times. Nested interpolation blends
//!   equal values to themselves exactly. Controls do the same over tile centres (1/4°), since
//!   multipliers are per tile, with what applies without the grid for tiles without them.
//!   Both blends wrap at the antimeridian (Fiji, Chukotka, and the Aleutians straddle it),
//!   and stop at the poles.
//! - **Rejection.** Each curve region has a bit per class group saying whether it or one of
//!   its neighbours has the group's curve: no point elsewhere has a centre with the grid's
//!   values, so edges there are passed over by their graph tile alone.

use valhalla_graphtile::GraphId;
use valinor_trace_report::cell::{
    CURVE_REGION_COLUMNS, CURVE_REGION_COUNT, DISTRICT_SPLIT, DISTRICTS_PER_TILE, TILE_COLUMNS,
    TILE_DEGREES, TILE_ROWS,
};
use valinor_trace_report::keys::{HOURS_PER_WEEK, SECONDS_PER_WEEK};
use valinor_trace_report::{
    Cell, ClassGroup, Control, CurveRegion, HourOfWeek, Movement, Period, RoadClass,
};

use super::grid::{Curve, Grid, Values};
use super::{TIME_FACTOR_RANGE, cyclic_knots};

/// Hours in a week, as an index bound.
const HOURS: usize = HOURS_PER_WEEK as usize;
/// Road classes.
const CLASSES: usize = RoadClass::ALL.len();
/// Depth periods.
const PERIODS: usize = Period::ALL.len();
/// No entry.
const NONE: u32 = u32::MAX;
/// Tiles along a side of a curve region.
const TILES_PER_REGION_SIDE: u32 = TILE_COLUMNS / CURVE_REGION_COLUMNS as u32;
/// Tiles in a curve region.
const TILES_PER_REGION: usize = (TILES_PER_REGION_SIDE * TILES_PER_REGION_SIDE) as usize;
/// Columns and rows of the district grid.
const DISTRICT_COLUMNS: u32 = TILE_COLUMNS * DISTRICT_SPLIT as u32;
const DISTRICT_ROWS: u32 = TILE_ROWS * DISTRICT_SPLIT as u32;
/// Tiles and districts per degree.
const TILES_PER_DEGREE: f64 = 1.0 / TILE_DEGREES;
const DISTRICTS_PER_DEGREE: f64 = TILES_PER_DEGREE * DISTRICT_SPLIT as f64;
/// The largest time factor, as costing holds it.
#[expect(clippy::cast_possible_truncation, reason = "10, exactly")]
const MAX_FACTOR: f32 = TIME_FACTOR_RANGE.1 as f32;
/// Mainline's daytime, whose weekday hours give the untimed factor: 07:00 to 19:00.
const DAYTIME_HOURS: core::ops::Range<u8> = 7..19;

const _: () = assert!(TILES_PER_REGION_SIDE == 16);
const _: () = assert!(DISTRICT_COLUMNS == 5760 && DISTRICT_ROWS == 2880);

/// A curve region's knots for a class group: at each hour centre (from Sunday 00:30), the
/// time-preserving knots of the curve restricted to each period, in [`Period::ALL`] order.
pub(super) type Knots = [[f32; PERIODS]; HOURS];

/// A level and depths, as costing evaluates them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Prior {
    level: f32,
    /// In [`Period::ALL`] order.
    depths: [f32; PERIODS],
    /// The mean time factor of weekday hours from 07:00 to 19:00.
    untimed: f32,
}

impl Prior {
    /// The time factor `t` of the way from knot `h0` to the next.
    #[inline]
    fn factor(&self, knots: &Knots, h0: usize, t: f32) -> f32 {
        let (k0, k1) = (&knots[h0], &knots[(h0 + 1) % HOURS]);
        let mut congestion = 0.0;
        for p in 0..PERIODS {
            congestion += self.depths[p] * (k0[p] + (k1[p] - k0[p]) * t);
        }
        (self.level * (1.0 + congestion)).clamp(1.0, MAX_FACTOR)
    }
}

/// A tile's entries: per road class, an index into [`GridIndex::priors`] (or [`NONE`]);
/// the index of its districts' table, if it has districts of its own; and the index of its
/// control multipliers, if it has any.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TileSlot {
    classes: [u32; CLASSES],
    districts: u32,
    controls: u32,
}

const EMPTY_TILE: TileSlot = TileSlot {
    classes: [NONE; CLASSES],
    districts: NONE,
    controls: NONE,
};

/// A curve region's knots by class group (where it has the group's curve) and its tiles.
#[derive(Clone, Debug, PartialEq)]
struct RegionIndex {
    knots: [Option<Box<Knots>>; ClassGroup::ALL.len()],
    tiles: Box<[TileSlot]>,
}

/// A tile's control multipliers by control and movement: for each period, in [`Period::ALL`]
/// order, then for requests without a time (the mean of the two weekday multipliers).
type TileControls = [[Option<[f32; PERIODS + 1]>; Movement::ALL.len()]; Control::ALL.len()];

/// A version 4 grid, ready for costing (see the module documentation).
#[derive(Clone, PartialEq)]
pub(super) struct GridIndex {
    /// By curve region ID: an index into `regions`, or [`NONE`].
    region_slots: Box<[u32]>,
    /// By curve region ID, a bit for each class group (by [`ClassGroup`] discriminant): whether
    /// the region or one of its eight neighbours has the group's curve, so that a point in it
    /// may have a district centre with the grid's values around it.
    near: Box<[u8]>,
    regions: Vec<RegionIndex>,
    priors: Vec<Prior>,
    /// Districts' tables: by district, then road class, an index into `priors` (or [`NONE`]).
    districts: Vec<[[u32; CLASSES]; DISTRICTS_PER_TILE as usize]>,
    controls: Vec<TileControls>,
}

/// Sizes only: the tables are derived from the grid, which a profile's `Debug` shows, and
/// would be megabytes of output.
impl core::fmt::Debug for GridIndex {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GridIndex")
            .field("regions", &self.regions.len())
            .field("priors", &self.priors.len())
            .field("districts", &self.districts.len())
            .field("controls", &self.controls.len())
            .finish_non_exhaustive()
    }
}

/// The four centres around a point on a grid, and where the point is between them.
#[derive(Clone, Copy, Debug)]
struct Around {
    /// West and east columns, south and north rows.
    columns: [u32; 2],
    rows: [u32; 2],
    /// From the west column to the east, and from the south row to the north, from 0 to 1.
    x: f32,
    y: f32,
}

impl Around {
    /// The centres of a grid of `per_degree` cells per degree (of `columns` by `rows`) around
    /// a point. Columns wrap at the antimeridian, so a point within half a cell of it blends
    /// the last column with the first; near the poles both rows are the edge's.
    #[inline]
    fn of(lon: f64, lat: f64, per_degree: f64, columns: u32, rows: u32) -> Self {
        let axis = |degrees: f64, count: u32, cell: fn(f64, u32) -> u32| {
            let at = degrees * per_degree - 0.5;
            let first = at.floor();
            #[expect(clippy::cast_possible_truncation, reason = "a fraction from 0 to 1")]
            let t = (at - first) as f32;
            ([cell(first, count), cell(first + 1.0, count)], t)
        };
        let (columns, x) = axis(lon + 180.0, columns, wrapped);
        let (rows, y) = axis(lat + 90.0, rows, index);
        Self {
            columns,
            rows,
            x,
            y,
        }
    }

    /// The centres as (column, row): south-west, south-east, north-west, north-east.
    #[inline]
    const fn centres(&self) -> [(u32, u32); 4] {
        let ([w, e], [s, n]) = (self.columns, self.rows);
        [(w, s), (e, s), (w, n), (e, n)]
    }

    /// The bilinear blend of values at the centres (in [`Around::centres`] order). Nested
    /// interpolation, so equal values blend to themselves exactly.
    #[inline]
    fn blend(&self, v: [f32; 4]) -> f32 {
        let south = v[0] + (v[1] - v[0]) * self.x;
        let north = v[2] + (v[3] - v[2]) * self.x;
        south + (north - south) * self.y
    }
}

/// A cell's index along an axis of `count` cells, from its position in cells (0 at the grid's
/// edge): whole, and held to the grid (the far edge in the last cell, as `Cell::containing`
/// keeps it).
#[inline]
fn index(cells: f64, count: u32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "saturating: below 0 is 0, and the grid holds the rest"
    )]
    let i = cells.floor() as u32;
    i.min(count - 1)
}

/// A column's index along a wrapping axis of `count` cells (longitude), from its position in
/// cells: whole, and taken around the axis (−1 is the last, `count` the first).
#[inline]
fn wrapped(cells: f64, count: u32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a cell within one of the grid: saturating, and then wrapped"
    )]
    let i = cells.floor() as i64;
    // Below `count`, a `u32`, after the remainder.
    #[expect(clippy::cast_possible_truncation, reason = "0 to count - 1")]
    let i = i.rem_euclid(i64::from(count)) as u32;
    i
}

/// The hour of the week before a time (its centre at or before the time), and how far the time
/// is past that centre, from 0 to 1: as version 2's rows interpolate between knots, but in
/// whole seconds (a floating-point remainder costs more than the rest of a factor).
#[inline]
fn hour_centres(seconds_of_week: u32) -> (usize, f32) {
    // Seconds since the first hour centre, Sunday 00:30, wrapped into the week.
    let since = (seconds_of_week % SECONDS_PER_WEEK + SECONDS_PER_WEEK - 1800) % SECONDS_PER_WEEK;
    let (hour, second) = (since / 3600, since % 3600);
    // Below 3600, so exact in an `f32`.
    #[expect(clippy::cast_precision_loss, reason = "below 3600")]
    let t = second as f32 / 3600.0;
    (hour as usize, t)
}

/// A curve's knots by period, and the shares of the weekday daytime hours' mean congestion that
/// each weekday period's depth multiplies (the curve's sum over those hours in the period,
/// over the number of hours).
fn knots_of(curve: &Curve) -> (Box<Knots>, [f64; PERIODS]) {
    let hours: Vec<HourOfWeek> = HourOfWeek::all().collect();
    let mut knots = Box::new([[0.0; PERIODS]; HOURS]);
    for (p, period) in Period::ALL.into_iter().enumerate() {
        let restricted: [f64; HOURS] = core::array::from_fn(|h| {
            if hours[h].period() == period {
                curve.values()[h]
            } else {
                0.0
            }
        });
        for (out, k) in knots.iter_mut().zip(cyclic_knots(&restricted)) {
            #[expect(clippy::cast_possible_truncation, reason = "a knot near 0 to 1")]
            let k = k as f32;
            out[p] = k;
        }
    }
    let daytime: Vec<&HourOfWeek> = hours
        .iter()
        .filter(|h| !h.day().is_weekend() && DAYTIME_HOURS.contains(&h.hour_of_day()))
        .collect();
    #[expect(clippy::cast_precision_loss, reason = "60 hours")]
    let count = daytime.len() as f64;
    let mut shares = [0.0; PERIODS];
    for h in daytime {
        shares[h.period() as usize] += curve.at(*h) / count;
    }
    (knots, shares)
}

/// A level and depths ready to evaluate, given the shares of their curve (see [`knots_of`]).
#[expect(clippy::cast_possible_truncation, reason = "factors near 1")]
fn prior(values: Values, shares: [f64; PERIODS]) -> Prior {
    let depths = Period::ALL.map(|p| values.depths().get(p));
    let congestion: f64 = depths.iter().zip(shares).map(|(d, s)| d * s).sum();
    Prior {
        level: values.level() as f32,
        depths: depths.map(|d| d as f32),
        // Hourly factors are at least the level, and at most the format's largest, so their
        // mean is too: no clamp needed.
        untimed: (values.level() * (1.0 + congestion)) as f32,
    }
}

/// The index of a tile within its curve region.
#[inline]
const fn tile_in_region(column: u32, row: u32) -> usize {
    ((row % TILES_PER_REGION_SIDE) * TILES_PER_REGION_SIDE + column % TILES_PER_REGION_SIDE)
        as usize
}

/// The curve region of a tile by column and row.
#[inline]
const fn region_of_tile(column: u32, row: u32) -> usize {
    ((row / TILES_PER_REGION_SIDE) * CURVE_REGION_COLUMNS as u32 + column / TILES_PER_REGION_SIDE)
        as usize
}

impl GridIndex {
    /// The index of a checked grid.
    pub(super) fn new(grid: &Grid) -> Self {
        let mut index = Self {
            region_slots: vec![NONE; usize::from(CURVE_REGION_COUNT)].into_boxed_slice(),
            near: vec![0; usize::from(CURVE_REGION_COUNT)].into_boxed_slice(),
            regions: Vec::new(),
            priors: Vec::new(),
            districts: Vec::new(),
            controls: Vec::new(),
        };
        // Every list is in key order, so a grid always gives the same index.
        let mut shares = Vec::new();
        for (region, group, curve) in grid.sorted_curves() {
            let (knots, s) = knots_of(curve);
            let slot = index.slot(region);
            index.regions[slot].knots[group as usize] = Some(knots);
            shares.push(((region, group), s));
            index.mark_near(region, group);
        }
        let shares_of = |region: CurveRegion, class: RoadClass| {
            shares
                .iter()
                .find(|(key, _)| *key == (region, class.group()))
                .map_or([0.0; PERIODS], |(_, s)| *s)
        };
        // A curve region's values fill every tile of the region, for their class.
        for (region, class, values) in grid.sorted_region_values() {
            let i = index.push_prior(prior(values, shares_of(region, class)));
            let slot = index.slot(region);
            for tile in &mut index.regions[slot].tiles {
                tile.classes[class as usize] = i;
            }
        }
        // Then tiles' own values (each tile sorts before its districts), and districts', which
        // start from their tile's.
        for (cell, class, values) in grid.sorted_cell_values() {
            let i = index.push_prior(prior(values, shares_of(cell.curve_region(), class)));
            let tile = cell.tile();
            let slot = index.slot(cell.curve_region());
            let at = tile_in_region(tile.column(), tile.row());
            match cell {
                Cell::Tile(_) => index.regions[slot].tiles[at].classes[class as usize] = i,
                Cell::District(_, district) => {
                    let mut table = index.regions[slot].tiles[at].districts;
                    if table == NONE {
                        table = u32::try_from(index.districts.len()).unwrap_or(NONE);
                        let classes = index.regions[slot].tiles[at].classes;
                        index.districts.push([classes; DISTRICTS_PER_TILE as usize]);
                        index.regions[slot].tiles[at].districts = table;
                    }
                    index.districts[table as usize][usize::from(district.into_inner())]
                        [class as usize] = i;
                }
            }
        }
        for (tile, control, movement, multipliers) in grid.sorted_controls() {
            let slot = index.slot(tile.curve_region());
            let at = tile_in_region(tile.column(), tile.row());
            let mut table = index.regions[slot].tiles[at].controls;
            if table == NONE {
                table = u32::try_from(index.controls.len()).unwrap_or(NONE);
                index.controls.push(Default::default());
                index.regions[slot].tiles[at].controls = table;
            }
            let get = |p| multipliers.get(p);
            #[expect(clippy::cast_possible_truncation, reason = "multipliers from 0 to 10")]
            let values = [
                get(Period::WeekdayAm) as f32,
                get(Period::WeekdayPm) as f32,
                get(Period::Weekend) as f32,
                f64::midpoint(get(Period::WeekdayAm), get(Period::WeekdayPm)) as f32,
            ];
            index.controls[table as usize][control as usize][movement as usize] = Some(values);
        }
        index
    }

    /// Marks a curve region with a group's curve, and its eight neighbours, as near it
    /// (across the antimeridian too, as the blend wraps).
    fn mark_near(&mut self, region: CurveRegion, group: ClassGroup) {
        let (row, column) = (i32::from(region.row()), i32::from(region.column()));
        let (rows, columns) = (
            i32::from(CURVE_REGION_COUNT / CURVE_REGION_COLUMNS),
            i32::from(CURVE_REGION_COLUMNS),
        );
        for r in (row - 1).max(0)..=(row + 1).min(rows - 1) {
            for c in [column - 1, column, column + 1].map(|c| c.rem_euclid(columns)) {
                if let Ok(id) = usize::try_from(r * columns + c) {
                    self.near[id] |= 1 << (group as u8);
                }
            }
        }
    }

    /// A curve region's slot, made if it has none.
    fn slot(&mut self, region: CurveRegion) -> usize {
        let id = usize::from(region.into_inner());
        if self.region_slots[id] == NONE {
            self.region_slots[id] = u32::try_from(self.regions.len()).unwrap_or(NONE);
            self.regions.push(RegionIndex {
                knots: Default::default(),
                tiles: vec![EMPTY_TILE; TILES_PER_REGION].into_boxed_slice(),
            });
        }
        self.region_slots[id] as usize
    }

    fn push_prior(&mut self, prior: Prior) -> u32 {
        self.priors.push(prior);
        u32::try_from(self.priors.len() - 1).unwrap_or(NONE)
    }

    /// A curve region's slot, if it has one.
    #[inline]
    fn region(&self, id: usize) -> Option<&RegionIndex> {
        let slot = *self.region_slots.get(id)?;
        self.regions.get(slot as usize)
    }

    /// Whether some edge of a graph tile (of any level of the standard hierarchy) may take the
    /// grid's values for a class: the curve region the tile is in, or one next to it, has the
    /// group's curve. Level 0 tiles are curve regions, and the others nest in them.
    ///
    /// # Performance
    ///
    /// Arithmetic and an array index.
    #[inline]
    pub(super) fn may_cover(&self, graph_tile: GraphId, class: RoadClass) -> bool {
        let level = graph_tile.level();
        if level > 2 {
            return false;
        }
        // Tiles along a side of a curve region at the level: 1, 4, and 16 (32-bit arithmetic,
        // and shifts for the powers of two: this runs for every edge).
        let shift = 2 * u32::from(level);
        let columns = u32::from(CURVE_REGION_COLUMNS) << shift;
        let Ok(id) = u32::try_from(graph_tile.tile_id()) else {
            return false;
        };
        let (row, column) = (id / columns, id % columns);
        let region = (row >> shift) * u32::from(CURVE_REGION_COLUMNS) + (column >> shift);
        self.is_near(region as usize, class.group())
    }

    /// Whether a curve region, or one next to it, has a group's curve.
    #[inline]
    fn is_near(&self, region: usize, group: ClassGroup) -> bool {
        self.near
            .get(region)
            .is_some_and(|bits| bits & (1 << (group as u8)) != 0)
    }

    /// The prior for a class at a district of the grid (by column and row), with its curve
    /// region's knots, or `None` where the region has no curve for the class's group.
    #[inline]
    fn district_prior(&self, column: u32, row: u32, class: RoadClass) -> Option<(&Prior, &Knots)> {
        let split = u32::from(DISTRICT_SPLIT);
        let (tile_column, tile_row) = (column / split, row / split);
        let region = self.region(region_of_tile(tile_column, tile_row))?;
        let knots = region.knots[class.group() as usize].as_deref()?;
        let tile = &region.tiles[tile_in_region(tile_column, tile_row)];
        let i = if tile.districts == NONE {
            tile.classes[class as usize]
        } else {
            let district = ((row % split) * split + column % split) as usize;
            self.districts[tile.districts as usize][district][class as usize]
        };
        Some((self.priors.get(i as usize)?, knots))
    }

    /// What the grid gives a class at a point, if any of the four district centres around it
    /// is in a curve region with the class group's curve (see the module documentation).
    ///
    /// # Performance
    ///
    /// No allocation and no hashing: an array index away from the grid's curve regions, and a
    /// few array indexes for each of the four centres near them.
    #[inline]
    pub(super) fn fill(&self, class: RoadClass, lon: f64, lat: f64) -> Option<GridFill<'_>> {
        let around = Around::of(
            lon,
            lat,
            DISTRICTS_PER_DEGREE,
            DISTRICT_COLUMNS,
            DISTRICT_ROWS,
        );
        // The centres are within a district of each other, so if one is in a curve region
        // with the curve, the south-west one is in it or next to it.
        let split = u32::from(DISTRICT_SPLIT);
        let (column, row) = (around.columns[0], around.rows[0]);
        if !self.is_near(region_of_tile(column / split, row / split), class.group()) {
            return None;
        }
        // Most points are far enough inside a tile that all four centres are in it: then the
        // tile is looked up once, and without districts of its own, its priors are the fill.
        let [west, east] = around.columns.map(|c| c / split);
        let [south, north] = around.rows.map(|r| r / split);
        if west == east && south == north {
            let region = self.region(region_of_tile(west, south))?;
            let knots = region.knots[class.group() as usize].as_deref()?;
            let tile = &region.tiles[tile_in_region(west, south)];
            if tile.districts == NONE {
                let prior = (
                    self.priors.get(tile.classes[class as usize] as usize)?,
                    knots,
                );
                return Some(GridFill {
                    centres: [Some(prior); 4],
                    uniform: Some(prior),
                    around,
                });
            }
        }
        let centres = around
            .centres()
            .map(|(c, r)| self.district_prior(c, r, class));
        let [first, rest @ ..] = &centres;
        // Away from the edges of tiles with districts of their own, and of the grid's curve
        // regions, all four centres have the same priors, which blend to themselves.
        let uniform = first.and_then(|(p, k)| {
            rest.iter()
                .all(|c| c.is_some_and(|(q, l)| core::ptr::eq(p, q) && core::ptr::eq(k, l)))
                .then_some((p, k))
        });
        centres.iter().any(Option::is_some).then_some(GridFill {
            centres,
            uniform,
            around,
        })
    }

    /// Whether the grid has any control multipliers.
    #[inline]
    pub(super) fn has_controls(&self) -> bool {
        !self.controls.is_empty()
    }

    /// A tile's multipliers (for each period, then untimed) for a control and movement.
    #[inline]
    fn tile_multipliers(
        &self,
        column: u32,
        row: u32,
        control: Control,
        movement: Movement,
    ) -> Option<&[f32; PERIODS + 1]> {
        let region = self.region(region_of_tile(column, row))?;
        let table = region.tiles[tile_in_region(column, row)].controls;
        self.controls.get(table as usize)?[control as usize][movement as usize].as_ref()
    }

    /// The control delay at a point: the four tile centres around it, each with the tile's
    /// multiplier for the time on `base` (at most `max`), or `fallback` for a tile without
    /// multipliers for the control and movement, blended bilinearly. Exactly `fallback` where
    /// no tile around has multipliers.
    #[expect(clippy::too_many_arguments, reason = "a delay's inputs")]
    #[inline]
    pub(super) fn control_delay(
        &self,
        lon: f64,
        lat: f64,
        control: Control,
        movement: Movement,
        seconds_of_week: Option<u32>,
        base: f32,
        max: f32,
        fallback: f32,
    ) -> f32 {
        let around = Around::of(lon, lat, TILES_PER_DEGREE, TILE_COLUMNS, TILE_ROWS);
        let centres = around
            .centres()
            .map(|(c, r)| self.tile_multipliers(c, r, control, movement));
        if centres.iter().all(Option::is_none) {
            return fallback;
        }
        let slot = seconds_of_week.map_or(PERIODS, |s| {
            HourOfWeek::of_seconds_of_week(s).period() as usize
        });
        around.blend(centres.map(|m| m.map_or(fallback, |m| (base * m[slot]).min(max))))
    }
}

/// What the grid gives an edge: the priors at the four district centres around its start node
/// (`None` for a centre whose curve region lacks the group's curve), and where it is between
/// them.
///
/// A centre without priors takes what applies at the point without the grid (a polygon
/// region's factor, or 1 for the default speed), which the caller gives as `without`; it is
/// called only if some centre needs it.
#[derive(Clone, Copy, Debug)]
pub(super) struct GridFill<'a> {
    centres: [Option<(&'a Prior, &'a Knots)>; 4],
    /// The centres' priors, when all four have the same.
    uniform: Option<(&'a Prior, &'a Knots)>,
    around: Around,
}

impl GridFill<'_> {
    /// Whether some centre has no priors, so takes what applies without the grid.
    #[inline]
    pub(super) fn is_partial(&self) -> bool {
        self.centres.iter().any(Option::is_none)
    }

    /// The centres' factors (`value` of each centre's priors, or `without`), blended.
    #[inline]
    fn blend(&self, value: impl Fn(&Prior, &Knots) -> f32, without: impl FnOnce() -> f32) -> f32 {
        if let Some((prior, knots)) = self.uniform {
            return value(prior, knots);
        }
        let without = if self.is_partial() { without() } else { 1.0 };
        self.around.blend(
            self.centres
                .map(|c| c.map_or(without, |(prior, knots)| value(prior, knots))),
        )
    }

    /// The blended time factor at a local time of week (in seconds from Sunday 00:00,
    /// wrapping).
    #[inline]
    pub(super) fn factor_at(&self, seconds_of_week: u32, without: impl FnOnce() -> f32) -> f32 {
        let (h0, t) = hour_centres(seconds_of_week);
        self.blend(|prior, knots| prior.factor(knots, h0, t), without)
    }

    /// The blended time factor for constrained flow (and requests without a time).
    #[inline]
    pub(super) fn untimed_factor(&self, without: impl FnOnce() -> f32) -> f32 {
        self.blend(|prior, _| prior.untimed, without)
    }

    /// The blended time factor for free flow: the levels'.
    #[inline]
    pub(super) fn free_flow_factor(&self, without: impl FnOnce() -> f32) -> f32 {
        self.blend(|prior, _| prior.level, without)
    }
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "values at cell centres take one cell's values exactly"
)]
mod tests {
    use proptest::prelude::*;
    use valhalla_graphtile::tile_hierarchy::STANDARD_LEVELS;
    use valinor_trace_report::{CellSize, DistrictIndex, TileId, Weekday};

    use super::*;
    use crate::speed_profile::METERS_PER_DEGREE;
    use crate::speed_profile::grid::tests::{example, peaks, periods, seattle};
    use crate::speed_profile::grid::{ControlMultipliers, GridBuilder};

    fn values(level: f64, am: f64, pm: f64, weekend: f64) -> Values {
        Values::new(level, periods(am, pm, weekend)).expect("valid")
    }

    /// Seconds of the week at a day, hour, and minute.
    fn at(day: Weekday, hour: u32, minute: u32) -> u32 {
        day as u32 * 86_400 + hour * 3_600 + minute * 60
    }

    /// A curve region's arterial curve, with every arterial class at the same values.
    fn arterial(b: &mut GridBuilder, region: CurveRegion, curve: &[f64], v: Values) {
        b.insert_curve(
            region,
            ClassGroup::Arterial,
            Curve::new(curve).expect("curve"),
        )
        .expect("new");
        for &class in ClassGroup::Arterial.classes() {
            b.insert_region_values(region, class, v).expect("new");
        }
    }

    fn build(b: GridBuilder) -> GridIndex {
        GridIndex::new(&b.build().expect("valid"))
    }

    /// The fill for primary roads at a cell's centre.
    fn fill_at(index: &GridIndex, cell: Cell) -> Option<GridFill<'_>> {
        let (lon, lat) = cell.centre();
        index.fill(RoadClass::Primary, lon, lat)
    }

    /// The default speed for centres without the grid's values.
    const fn one() -> f32 {
        1.0
    }

    #[test]
    fn knots_keep_every_hour_s_mean_factor() {
        let (_, district, region) = seattle();
        let mut b = Grid::builder();
        // A level high enough that the knots' overshoot next to the curve's steps stays above
        // 1, so that nothing is clamped.
        let v = values(1.3, 0.4, 0.6, 0.2);
        arterial(&mut b, region, &peaks(), v);
        let index = build(b);
        let fill = fill_at(&index, district).expect("covered");
        assert!(!fill.is_partial());
        let curve = Curve::new(&peaks()).expect("curve");
        let steps = 360;
        for hour in HourOfWeek::all() {
            let start = u32::from(hour.into_inner()) * 3600;
            let mean: f64 = (0..steps)
                .map(|i| f64::from(fill.factor_at(start + 5 + 10 * i, one)))
                .sum::<f64>()
                / f64::from(steps);
            let own = v.time_factor(&curve, hour);
            assert!(
                (mean - own).abs() < 2e-4,
                "hour {hour}: {mean} against {own}"
            );
        }
    }

    #[test]
    fn factors_have_no_steps_in_time() {
        let (_, district, region) = seattle();
        let mut b = Grid::builder();
        arterial(&mut b, region, &peaks(), values(1.0, 0.8, 1.5, 0.5));
        let index = build(b);
        let fill = fill_at(&index, district).expect("covered");
        // Steeper than the knots can make it: a depth of 1.5 over half an hour, with overshoot.
        let per_second = 1.5 * 2.5 / 1800.0;
        let mut previous = fill.factor_at(SECONDS_PER_WEEK - 1, one);
        for s in 0..SECONDS_PER_WEEK {
            let f = fill.factor_at(s, one);
            assert!((1.0..=MAX_FACTOR).contains(&f), "{f} at {s}");
            assert!(
                (f - previous).abs() <= per_second,
                "{previous} to {f} at {s} s"
            );
            previous = f;
        }
        // The week wraps.
        assert_eq!(
            fill.factor_at(SECONDS_PER_WEEK, one),
            fill.factor_at(0, one)
        );
    }

    #[test]
    fn factors_are_never_below_the_default_speed() {
        // A level of 1 and a sharp step: the knots overshoot below 1 just before it.
        let (_, district, region) = seattle();
        let mut b = Grid::builder();
        let curve: Vec<f64> = (0..168)
            .map(|h| f64::from(u8::from(h % 24 >= 12)))
            .collect();
        arterial(&mut b, region, &curve, values(1.0, 2.0, 2.0, 2.0));
        let index = build(b);
        let fill = fill_at(&index, district).expect("covered");
        let knots = index.regions[0].knots[ClassGroup::Arterial as usize]
            .as_deref()
            .expect("knots");
        let unclamped = |s: u32| {
            let (h0, t) = hour_centres(s);
            let k = |p: usize| knots[h0][p] + (knots[(h0 + 1) % HOURS][p] - knots[h0][p]) * t;
            1.0 + 2.0 * (k(0) + k(1) + k(2))
        };
        let before = at(Weekday::Monday, 11, 30);
        assert!(unclamped(before) < 1.0, "{}", unclamped(before));
        assert_eq!(fill.factor_at(before, one), 1.0);
        for s in (0..SECONDS_PER_WEEK).step_by(60) {
            assert!(fill.factor_at(s, one) >= 1.0);
        }
    }

    #[test]
    fn free_flow_is_the_level_and_untimed_the_weekday_daytime_mean() {
        let (tile, district, region) = seattle();
        let index = build(example());
        let curve = Curve::new(&peaks()).expect("curve");
        let grid = example().build().expect("valid");
        let sibling = Cell::District(tile, DistrictIndex::try_new(0).expect("district"));
        for (cell, own) in [(district, district), (sibling, Cell::Tile(tile))] {
            let v = *grid.cell_values(own, RoadClass::Primary).expect("values");
            let fill = fill_at(&index, cell).expect("covered");
            #[expect(clippy::cast_possible_truncation, reason = "a level")]
            let level = v.level() as f32;
            assert_eq!(fill.free_flow_factor(one), level);
            let daytime: Vec<f64> = HourOfWeek::all()
                .filter(|h| !h.day().is_weekend() && (7..19).contains(&h.hour_of_day()))
                .map(|h| v.time_factor(&curve, h))
                .collect();
            assert_eq!(daytime.len(), 60);
            #[expect(clippy::cast_precision_loss, reason = "60 hours")]
            let mean = daytime.iter().sum::<f64>() / daytime.len() as f64;
            assert!((f64::from(fill.untimed_factor(one)) - mean).abs() < 1e-6);
        }
        // The curve region's own values, in a tile without any.
        let other = Cell::containing(-122.1, 47.6, CellSize::District).expect("on the grid");
        assert_eq!(other.curve_region(), region);
        assert_ne!(other.tile(), tile);
        let fill = fill_at(&index, other).expect("covered");
        assert_eq!(fill.free_flow_factor(one), 1.1);
    }

    #[test]
    fn cells_take_their_finest_values_at_their_centres() {
        let (tile, district, _) = seattle();
        let index = build(example());
        let level = |cell| {
            fill_at(&index, cell)
                .expect("covered")
                .free_flow_factor(one)
        };
        // The district's own, its tile's in the tile's other districts, and the curve region's
        // in other tiles.
        assert_eq!(level(district), 1.3);
        for d in DistrictIndex::all().filter(|d| Some(*d) != district.district()) {
            assert_eq!(level(Cell::District(tile, d)), 1.15, "{d}");
        }
        let east = TileId::from_row_column(tile.row(), tile.column() + 1).expect("tile");
        let five = DistrictIndex::try_new(5).expect("district");
        assert_eq!(level(Cell::District(east, five)), 1.1);
        // Other classes of the group take the region's values everywhere.
        let (lon, lat) = district.centre();
        let secondary = index.fill(RoadClass::Secondary, lon, lat).expect("covered");
        assert_eq!(secondary.free_flow_factor(one), 1.05);
        // Halfway between two district centres, the blend of their factors at the time.
        let d = district.district().expect("district");
        let next =
            DistrictIndex::from_sub_row_column(d.sub_row(), d.sub_column() + 1).expect("district");
        let between = Cell::District(tile, next);
        let (east_lon, _) = between.centre();
        let mid = index
            .fill(RoadClass::Primary, f64::midpoint(lon, east_lon), lat)
            .expect("covered");
        assert!((mid.free_flow_factor(one) - f32::midpoint(1.3, 1.15)).abs() < 1e-6);
        let s = at(Weekday::Wednesday, 17, 20);
        let (a, b) = (
            fill_at(&index, district)
                .expect("covered")
                .factor_at(s, one),
            fill_at(&index, between).expect("covered").factor_at(s, one),
        );
        assert!((mid.factor_at(s, one) - f32::midpoint(a, b)).abs() < 1e-6);
    }

    #[test]
    fn the_grid_blends_into_what_applies_without_it_at_its_regions_edges() {
        let (_, district, region) = seattle();
        let index = build(example());
        let (lon, lat) = district.centre();
        // Seattle has an arterial curve only.
        for class in [RoadClass::Motorway, RoadClass::Residential] {
            assert!(index.fill(class, lon, lat).is_none(), "{class}");
        }
        // The next curve region east has no curve: half a district into it, nothing.
        let east = region.bounds().east;
        let half = 1.0 / 32.0;
        assert!(
            index
                .fill(RoadClass::Primary, east + half + 1e-9, lat)
                .is_none()
        );
        // Between the last centre inside and the first outside, a blend of the region's level
        // and what applies without the grid, on both sides of the line, so continuous.
        for x in [0.1, 0.4, 0.5, 0.6, 0.9] {
            let lon = east - half + x / 16.0;
            let fill = index.fill(RoadClass::Primary, lon, lat).expect("near");
            assert!(fill.is_partial());
            #[expect(clippy::cast_possible_truncation, reason = "a weight")]
            let x = x as f32;
            for without in [1.0, 1.4] {
                let expected = 1.1 + (without - 1.1) * x;
                let got = fill.free_flow_factor(|| without);
                assert!((got - expected).abs() < 1e-5, "{got} against {expected}");
            }
        }
        // Inside, what applies without the grid is never asked for.
        let inside = index.fill(RoadClass::Primary, lon, lat).expect("covered");
        assert_eq!(
            inside.factor_at(0, || unreachable!("no centre lacks the grid's values")),
            inside.factor_at(0, one)
        );
    }

    #[test]
    fn own_districts_are_the_cells_the_phone_reports() {
        proptest!(|(lon in -180.0f64..=180.0, lat in -90.0f64..=90.0)| {
            let cell = Cell::containing(lon, lat, CellSize::District).expect("on the grid");
            let column = super::index((lon + 180.0) * DISTRICTS_PER_DEGREE, DISTRICT_COLUMNS);
            let row = super::index((lat + 90.0) * DISTRICTS_PER_DEGREE, DISTRICT_ROWS);
            let split = u32::from(DISTRICT_SPLIT);
            let tile = TileId::from_row_column(row / split, column / split).expect("tile");
            prop_assert_eq!(cell.tile(), tile);
            prop_assert_eq!(
                cell.district().map(|d| usize::from(d.into_inner())),
                Some(((row % split) * split + column % split) as usize)
            );
            prop_assert_eq!(
                usize::from(cell.curve_region().into_inner()),
                region_of_tile(column / split, row / split)
            );
        });
    }

    #[test]
    fn graph_tiles_are_placed_in_their_curve_regions() {
        let (_, district, region) = seattle();
        let index = build(example());
        let (lon, lat) = district.centre();
        let b = region.bounds();
        for level in STANDARD_LEVELS.iter() {
            let tiles_at = |lon: f64, lat: f64| level.tiles_intersecting_bbox(lat, lon, lat, lon);
            for tile in tiles_at(lon, lat) {
                assert!(index.may_cover(tile, RoadClass::Primary), "{tile}");
                assert!(!index.may_cover(tile, RoadClass::Residential), "{tile}");
            }
            // The regions next to it may have edges near enough; two away, none.
            for (lon, lat, near) in [
                (b.west - 0.01, lat, true),
                (b.east + 0.01, lat, true),
                (lon, b.south - 0.01, true),
                (lon, b.north + 0.01, true),
                (b.east + 0.01, b.north + 0.01, true),
                (b.west - 4.01, lat, false),
                (b.east + 4.01, lat, false),
                (lon, b.north + 4.01, false),
            ] {
                for tile in tiles_at(lon, lat) {
                    assert_eq!(index.may_cover(tile, RoadClass::Primary), near, "{tile}");
                }
            }
            let inside = level.tiles_intersecting_bbox(
                b.north - 0.01,
                b.east - 0.01,
                b.south + 0.01,
                b.west + 0.01,
            );
            assert_eq!(inside.len(), [1, 16, 256][usize::from(level.level)]);
            assert!(
                inside
                    .iter()
                    .all(|t| index.may_cover(*t, RoadClass::Primary))
            );
        }
        let transit = GraphId::try_from_components(3, 0, 0).expect("id");
        assert!(!index.may_cover(transit, RoadClass::Primary));
    }

    #[test]
    fn controls_multiply_the_table_by_tile_blended_with_what_applies_without() {
        let (tile, _, _) = seattle();
        let index = build(example());
        let (lon, lat) = Cell::Tile(tile).centre();
        let delay = |lon, lat, control, movement, s, base| {
            index.control_delay(lon, lat, control, movement, s, base, 300.0, 7.0)
        };
        let left = |lon, lat, s| delay(lon, lat, Control::Signal, Movement::Left, s, 20.0);
        // The tile's own multiplier at its centre, for the time's period, or without a time the
        // mean of the weekday ones.
        let tuesday = |hour| Some(at(Weekday::Tuesday, hour, 0));
        assert_eq!(left(lon, lat, tuesday(8)), 20.0 * 1.2);
        assert_eq!(left(lon, lat, tuesday(17)), 20.0 * 1.4);
        assert_eq!(left(lon, lat, Some(at(Weekday::Sunday, 17, 0))), 20.0 * 0.9);
        assert_eq!(
            left(lon, lat, Some(at(Weekday::Saturday, 8, 0))),
            20.0 * 0.9
        );
        assert!((left(lon, lat, None) - 20.0 * 1.3).abs() < 1e-5);
        // Movements and controls without multipliers keep what applies without the grid.
        let straight = delay(
            lon,
            lat,
            Control::Signal,
            Movement::Straight,
            tuesday(8),
            20.0,
        );
        assert_eq!(straight, 7.0);
        let stop = delay(
            lon,
            lat,
            Control::StopSign,
            Movement::Left,
            tuesday(8),
            20.0,
        );
        assert_eq!(stop, 7.0);
        // Halfway to the next tile's centre (which has none), half of each; a tile away, the
        // fallback exactly.
        let half = left(lon + 0.125, lat, tuesday(8));
        assert!((half - f32::midpoint(24.0, 7.0)).abs() < 1e-5, "{half}");
        assert_eq!(left(lon + 0.25, lat, tuesday(8)), 7.0);
        assert_eq!(left(lon, lat - 0.25, tuesday(8)), 7.0);
        // At most the cap.
        let long = delay(lon, lat, Control::Signal, Movement::Left, None, 290.0);
        assert_eq!(long, 300.0);
    }

    #[test]
    fn multipliers_need_no_curve() {
        // A tile far from any curve, with multipliers alone.
        let (_, _, region) = seattle();
        let mut b = Grid::builder();
        arterial(&mut b, region, &peaks(), values(1.0, 0.0, 0.0, 0.0));
        let far = TileId::containing(10.1, 50.1).expect("tile");
        b.insert_control_multipliers(
            far,
            Control::StopSign,
            Movement::Right,
            ControlMultipliers::new(periods(2.0, 2.0, 2.0)).expect("valid"),
        )
        .expect("new");
        let index = build(b);
        let (lon, lat) = Cell::Tile(far).centre();
        let d = index.control_delay(
            lon,
            lat,
            Control::StopSign,
            Movement::Right,
            None,
            10.0,
            300.0,
            1.0,
        );
        assert_eq!(d, 20.0);
        assert!(index.fill(RoadClass::Primary, lon, lat).is_none());
    }

    #[test]
    fn the_grid_wraps_at_the_antimeridian() {
        // Fiji's curve region, just west of 180°, and nothing east of it (from −180°).
        let region = CurveRegion::containing(179.0, -17.5).expect("region");
        assert_eq!(region.column(), 89);
        let mut b = Grid::builder();
        arterial(&mut b, region, &peaks(), values(2.0, 0.0, 0.0, 0.0));
        let index = build(b);
        let level = |lon: f64| {
            index
                .fill(RoadClass::Primary, lon, -17.5)
                .map_or(1.0, |f| f.free_flow_factor(one))
        };
        // Half a district either side of the line, the last column and the first blend:
        // continuous across it, from the region's level to the default speed beyond.
        let half = 1.0 / 32.0;
        assert_eq!(level(180.0 - half), 2.0);
        assert!((level(180.0) - 1.5).abs() < 1e-5, "{}", level(180.0));
        assert!((level(-180.0) - 1.5).abs() < 1e-5, "{}", level(-180.0));
        assert!((level(-180.0 + half / 2.0) - 1.25).abs() < 1e-5);
        assert_eq!(level(-180.0 + half + 1e-9), 1.0);
        let mut previous = level(179.9);
        for i in 1..=2000 {
            let lon = 179.9 + 0.2 * f64::from(i) / 2000.0;
            let lon = if lon > 180.0 { lon - 360.0 } else { lon };
            let l = level(lon);
            assert!((l - previous).abs() < 0.01, "{previous} to {l} at {lon}");
            previous = l;
        }
        // Graph tiles just east of the line may take the grid.
        for level_tiles in STANDARD_LEVELS.iter() {
            for tile in level_tiles.tiles_intersecting_bbox(-17.5, -179.99, -17.5, -179.99) {
                assert!(index.may_cover(tile, RoadClass::Primary), "{tile}");
            }
        }
        // Controls too: a tile at the line's west with multipliers, and none to the east.
        let mut b = Grid::builder();
        arterial(&mut b, region, &peaks(), values(1.0, 0.0, 0.0, 0.0));
        let west = TileId::containing(179.9, -17.4).expect("tile");
        b.insert_control_multipliers(
            west,
            Control::Signal,
            Movement::Left,
            ControlMultipliers::new(periods(2.0, 2.0, 2.0)).expect("valid"),
        )
        .expect("new");
        let index = build(b);
        let (_, lat) = Cell::Tile(west).centre();
        let delay = |lon| {
            index.control_delay(
                lon,
                lat,
                Control::Signal,
                Movement::Left,
                None,
                10.0,
                300.0,
                10.0,
            )
        };
        assert_eq!(delay(180.0 - 0.125), 20.0);
        assert!((delay(180.0) - 15.0).abs() < 1e-4, "{}", delay(180.0));
        assert!((delay(-180.0) - 15.0).abs() < 1e-4, "{}", delay(-180.0));
        assert_eq!(delay(-180.0 + 0.125), 10.0);
    }

    /// The corner of four curve regions the property test crosses.
    const CORNER: (f64, f64) = (-120.0, 46.0);

    /// A grid around [`CORNER`]: the arterial curve in some of its four curve regions (at
    /// least one), with random values in random tiles and districts near the corner.
    fn any_corner_grid() -> impl Strategy<Value = Grid> {
        let milli =
            |range: core::ops::RangeInclusive<u32>| range.prop_map(|k| f64::from(k) / 1000.0);
        let v = (
            milli(1000..=3000),
            milli(0..=1500),
            milli(0..=1500),
            milli(0..=1500),
        )
            .prop_map(|(l, a, p, w)| values(l, a, p, w));
        let cells = proptest::collection::vec(
            (
                0u32..8,
                0u32..8,
                proptest::option::of(0u8..16),
                v.clone(),
                v.clone(),
            ),
            0..40,
        );
        let curve = proptest::collection::vec(milli(0..=1000), 168);
        (proptest::array::uniform4(any::<bool>()), curve, v, cells).prop_map(
            |(covered, curve, v, cells)| {
                let corner = TileId::containing(CORNER.0, CORNER.1).expect("tile");
                let mut b = Grid::builder();
                let mut regions = Vec::new();
                for (i, (dr, dc)) in [(0u32, 0u32), (0, 1), (1, 0), (1, 1)]
                    .into_iter()
                    .enumerate()
                {
                    let region = TileId::from_row_column(corner.row() - dr, corner.column() - dc)
                        .expect("tile")
                        .curve_region();
                    if covered[i] || (i == 3 && regions.is_empty()) {
                        arterial(&mut b, region, &curve, v);
                        regions.push(region);
                    }
                }
                for (row, column, district, tv, dv) in cells {
                    let tile = TileId::from_row_column(
                        corner.row() + row - 4,
                        corner.column() + column - 4,
                    )
                    .expect("tile");
                    if !regions.contains(&tile.curve_region()) {
                        continue;
                    }
                    // A tile drawn twice keeps its first values.
                    let _ = b.insert_cell_values(Cell::Tile(tile), RoadClass::Primary, tv);
                    if let Some(d) = district {
                        let d = DistrictIndex::try_new(d).expect("district");
                        let _ =
                            b.insert_cell_values(Cell::District(tile, d), RoadClass::Primary, dv);
                    }
                }
                b.build().expect("valid")
            },
        )
    }

    proptest! {
        /// Along a line across district, tile, and curve region borders (into regions with and
        /// without the grid), the factor changes by no more than the steepest a bilinear blend
        /// of the values can: the largest difference between any two values, over the
        /// distance between centres, along each axis.
        #[test]
        fn factors_are_continuous_across_every_border(
            grid in any_corner_grid(),
            seconds in proptest::option::of(0..SECONDS_PER_WEEK),
            angle in 0.0f64..core::f64::consts::PI,
            without in proptest::sample::select(vec![1.0f32, 1.6]),
        ) {
            let index = GridIndex::new(&grid);
            let factor = |lon: f64, lat: f64| {
                index.fill(RoadClass::Primary, lon, lat).map_or(without, |f| match seconds {
                    Some(s) => f.factor_at(s, || without),
                    None => f.untimed_factor(|| without),
                })
            };
            // The largest factor any centre can have (at an hour centre, where the knots are),
            // so that no two values differ by more than this.
            let largest = index
                .priors
                .iter()
                .flat_map(|p| {
                    index.regions.iter().filter_map(|r| r.knots[1].as_deref()).flat_map(
                        move |k| (0..HOURS).map(move |h| p.factor(k, h, 0.0).max(p.untimed)),
                    )
                })
                .fold(without, f32::max);
            let spread = largest - 1.0;
            let lat_m = METERS_PER_DEGREE / DISTRICTS_PER_DEGREE;
            let lon_m = lat_m * (CORNER.1 + 1.0).to_radians().cos();
            #[expect(clippy::cast_possible_truncation, reason = "a bound")]
            let per_metre = (f64::from(spread) * (1.0 / lon_m + 1.0 / lat_m)) as f32;
            let step_m = 20.0;
            let (dx, dy) = (angle.cos() * step_m, angle.sin() * step_m);
            let (mut lon, mut lat) = (CORNER.0 - 0.5 * angle.cos(), CORNER.1 - 0.5 * angle.sin());
            let mut previous = factor(lon, lat);
            #[expect(clippy::cast_possible_truncation, reason = "a bound")]
            let bound = per_metre * step_m as f32 * 1.001 + 1e-5;
            for _ in 0..5000 {
                lon += dx / (METERS_PER_DEGREE * lat.to_radians().cos());
                lat += dy / METERS_PER_DEGREE;
                let f = factor(lon, lat);
                prop_assert!(
                    (f - previous).abs() <= bound,
                    "{previous} to {f} at {lon}, {lat}"
                );
                previous = f;
            }
        }
    }
}
