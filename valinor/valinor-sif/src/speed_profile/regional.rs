//! A grid as one file per curve region, each enough on its own, and the image that holds them
//! (`docs/traffic-priors-from-schedules.md`, "Stage 5: write and check the files").
//!
//! # A region's file
//!
//! A region's file is an ordinary version 4 profile of a grid alone. It holds:
//!
//! - **The region's own part:** its curves, its values for each class, and its tiles' and
//!   districts' values.
//! - **A rim:** what costing reads from the eight regions around it for a road inside it.
//!   Costing blends the four district centres around a point (see `grid_index`), so a point
//!   within half a district of the region's edge takes centres of the next region. The rim is
//!   those districts, [`RIM_DISTRICTS`] wide: each neighbour's curves and region values (which
//!   its districts without values of their own take), the values of its districts that touch
//!   the region's edge or corner, and the values of the tiles those districts are in.
//!
//! So a reader holding one region's file gives every road in that region the speed a reader
//! holding every file gives it. Outside the region the file is not enough: a neighbour's curves
//! and region values are there, but not its tiles and districts away from the edge, nor the
//! rim it needs from its own neighbours.
//!
//! The blend wraps at the antimeridian and stops at the poles, and so do the neighbours.
//!
//! Control multipliers are blended over tile centres, which would need a rim a tile wide. No
//! per-region file holds them yet, so a grid with any is refused ([`RegionalProblem::Controls`]),
//! not written without them.
//!
//! # Putting the files together
//!
//! [`assemble`] takes each file's own part and makes one grid of them. It then checks every
//! file against that grid: a file must be exactly what [`split`] gives its region. So a rim
//! that disagrees with the file of the region it came from, a rim that is missing or too
//! narrow, and a file that holds something neither its own nor its rim are all refused.
//!
//! # The image
//!
//! An image is a directory (packed as a squashfs image for publishing): a manifest,
//! [`MANIFEST_FILE`], and the files it names, one per region ([`region_file_name`]).
//!
//! ```json
//! {
//!   "format": "valinor_speed_profile_image",
//!   "version": 1,
//!   "profile_version": 4,
//!   "published": "2026-12-05",
//!   "rim_districts": 1,
//!   "description": "Traffic priors from static transit schedules",
//!   "source": {},
//!   "regions": [{"region": 3074, "file": "regions/3074.json"}]
//! }
//! ```
//!
//! - `profile_version` is the version of every file; `published` is the date each of them
//!   carries.
//! - `rim_districts` is how wide the rim is. A reader refuses a width other than its own: if
//!   costing's blend changes, the rim changes with it.
//! - `source` is for people, as a profile's is.
//! - `file` is relative to the manifest, of the form a pointer's file takes.
//! - Unknown keys are errors, as in a profile.
//!
//! [`read_image`] reads a directory through every check a profile gets on load, and gives the
//! assembled profile.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use valinor_trace_report::cell::{
    CURVE_REGION_COLUMNS, CURVE_REGION_ROWS, DISTRICT_SPLIT, TILE_COLUMNS,
};
use valinor_trace_report::{CalendarDate, Cell, ClassGroup, CurveRegion, RoadClass};

use super::pointer::file_problem;
use super::{Curve, Entry, Grid, GridProblem, SpeedProfile, SpeedProfileError, VERSION, Values};

/// How wide a file's rim is, in districts: what costing's blend of the four district centres
/// around a point needs.
pub const RIM_DISTRICTS: u32 = 1;

/// The `format` every image's manifest names.
pub const IMAGE_FORMAT: &str = "valinor_speed_profile_image";
/// The image format's version, the only one this build reads.
pub const IMAGE_VERSION: u32 = 1;
/// The manifest's name in an image.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Tiles along a curve region's side.
const TILES_PER_REGION_SIDE: u32 = TILE_COLUMNS / CURVE_REGION_COLUMNS as u32;

/// What stops a grid being split by region, or files being put together.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum RegionalProblem {
    /// The grid has control multipliers, which need a rim of their own.
    #[error("it has control multipliers, which per-region files don't hold yet")]
    Controls,
    /// There are no files.
    #[error("there are no files")]
    NoFiles,
    /// A region's file has no curve for the region.
    #[error("curve region {0}'s file has no curve for the region itself")]
    NoOwnCurve(CurveRegion),
    /// A region's file isn't what the files together give the region.
    #[error("curve region {region}'s file isn't what the files together give it: {difference}")]
    Mismatch {
        region: CurveRegion,
        difference: String,
    },
    /// The parts don't make a grid.
    #[error(transparent)]
    Grid(#[from] GridProblem),
}

/// The curve regions around a region, whose district centres a point in it may blend with: up
/// to eight, in order. Columns wrap at the antimeridian, and rows stop at the poles, as the
/// blend does.
#[must_use]
pub fn neighbours(region: CurveRegion) -> Vec<CurveRegion> {
    let (row, column) = (i32::from(region.row()), i32::from(region.column()));
    let (rows, columns) = (
        i32::from(CURVE_REGION_ROWS),
        i32::from(CURVE_REGION_COLUMNS),
    );
    let mut around = BTreeSet::new();
    for r in (row - 1).max(0)..=(row + 1).min(rows - 1) {
        for c in [column - 1, column, column + 1] {
            let id = r * columns + c.rem_euclid(columns);
            if let Some(near) = u16::try_from(id)
                .ok()
                .and_then(|id| CurveRegion::try_new(id).ok())
                && near != region
            {
                around.insert(near);
            }
        }
    }
    around.into_iter().collect()
}

/// How far a row is from a span of `len` rows starting at `start`: 0 inside it. Rows don't
/// wrap.
const fn line_distance(at: u32, start: u32, len: u32) -> u32 {
    if at < start {
        start - at
    } else if at >= start + len {
        at - (start + len - 1)
    } else {
        0
    }
}

/// How far a column is from a span of `len` columns starting at `start`, on a ring of `count`
/// columns: 0 inside it, else the shorter way round.
const fn ring_distance(at: u32, start: u32, len: u32, count: u32) -> u32 {
    let offset = (at + count - start) % count;
    if offset < len {
        0
    } else {
        let east = offset - (len - 1);
        let west = count - offset;
        if east < west { east } else { west }
    }
}

/// Whether a cell outside a region is in the region's rim: a district within
/// [`RIM_DISTRICTS`] of its edge or corner, or a tile holding such a district.
fn in_rim(cell: Cell, region: CurveRegion) -> bool {
    let tile = cell.tile();
    let (split, sub_row, sub_column) = cell.district().map_or((1, 0, 0), |d| {
        (
            u32::from(DISTRICT_SPLIT),
            u32::from(d.sub_row()),
            u32::from(d.sub_column()),
        )
    });
    let side = TILES_PER_REGION_SIDE * split;
    let rows = line_distance(
        tile.row() * split + sub_row,
        u32::from(region.row()) * side,
        side,
    );
    let columns = ring_distance(
        tile.column() * split + sub_column,
        u32::from(region.column()) * side,
        side,
        TILE_COLUMNS * split,
    );
    // A tile's width is `DISTRICT_SPLIT` districts, so a rim narrower than that is within the
    // first tile.
    let width = RIM_DISTRICTS.div_ceil(u32::from(DISTRICT_SPLIT) / split);
    (1..=width).contains(&rows.max(columns))
}

/// One curve region's part of a grid.
#[derive(Default)]
struct Part<'g> {
    curves: Vec<(ClassGroup, &'g Curve)>,
    values: Vec<(RoadClass, Values)>,
    cells: Vec<(Cell, RoadClass, Values)>,
}

impl Part<'_> {
    /// Adds the part to a file's grid: its curves and region values, and the cells `keep`
    /// keeps.
    fn add_to(
        &self,
        builder: &mut super::GridBuilder,
        region: CurveRegion,
        keep: impl Fn(Cell) -> bool,
    ) -> Result<(), GridProblem> {
        for &(group, curve) in &self.curves {
            builder.insert_curve(region, group, curve.clone())?;
        }
        for &(class, values) in &self.values {
            builder.insert_region_values(region, class, values)?;
        }
        for &(cell, class, values) in &self.cells {
            if keep(cell) {
                builder.insert_cell_values(cell, class, values)?;
            }
        }
        Ok(())
    }
}

/// A grid's parts, by the curve region each belongs to.
fn parts(grid: &Grid) -> BTreeMap<CurveRegion, Part<'_>> {
    let mut parts: BTreeMap<CurveRegion, Part<'_>> = BTreeMap::new();
    for (region, group, curve) in grid.sorted_curves() {
        parts.entry(region).or_default().curves.push((group, curve));
    }
    for (region, class, values) in grid.sorted_region_values() {
        parts
            .entry(region)
            .or_default()
            .values
            .push((class, values));
    }
    for (cell, class, values) in grid.sorted_cell_values() {
        parts
            .entry(cell.curve_region())
            .or_default()
            .cells
            .push((cell, class, values));
    }
    parts
}

/// The grid as one file's grid per curve region it has a curve for, each with its rim (see the
/// module documentation).
///
/// # Errors
///
/// [`RegionalProblem::Controls`] if the grid has control multipliers.
pub fn split(grid: &Grid) -> Result<BTreeMap<CurveRegion, Grid>, RegionalProblem> {
    if grid.counts().3 > 0 {
        return Err(RegionalProblem::Controls);
    }
    let parts = parts(grid);
    let mut files = BTreeMap::new();
    // A checked grid has a curve wherever it has values, so every part has a curve.
    for (&region, own) in &parts {
        let mut builder = Grid::builder();
        own.add_to(&mut builder, region, |_| true)?;
        for near in neighbours(region) {
            if let Some(part) = parts.get(&near) {
                part.add_to(&mut builder, near, |cell| in_rim(cell, region))?;
            }
        }
        files.insert(region, builder.build()?);
    }
    Ok(files)
}

/// What a grid holds under a name, for saying how two grids differ.
#[derive(PartialEq)]
enum Held<'g> {
    Curve(&'g Curve),
    Values(Values),
}

/// Everything a grid holds, by what a message calls it.
fn held(grid: &Grid) -> BTreeMap<String, Held<'_>> {
    let mut held = BTreeMap::new();
    for (region, group, curve) in grid.sorted_curves() {
        held.insert(
            format!("curve region {region}'s {group} curve"),
            Held::Curve(curve),
        );
    }
    for (region, class, values) in grid.sorted_region_values() {
        held.insert(
            Entry::Region(region, class).to_string(),
            Held::Values(values),
        );
    }
    for (cell, class, values) in grid.sorted_cell_values() {
        held.insert(Entry::Cell(cell, class).to_string(), Held::Values(values));
    }
    held
}

/// How a file differs from what it should be, by the first thing that does (in name order, so
/// always the same one).
fn difference(expected: &Grid, file: &Grid) -> String {
    let (expected, file) = (held(expected), held(file));
    for (name, value) in &expected {
        match file.get(name) {
            None => return format!("it lacks {name}"),
            Some(other) if other != value => {
                return format!("{name} in it differ from the file they belong to");
            }
            Some(_) => {}
        }
    }
    file.keys()
        .find(|name| !expected.contains_key(*name))
        .map_or_else(
            || "it differs".to_owned(),
            |name| format!("it holds {name}, which are neither its own nor in its rim"),
        )
}

/// One grid from every region's file, checked (see "Putting the files together" in the module
/// documentation).
///
/// # Errors
///
/// If there are no files, one has control multipliers or no curve of its own, or one isn't what
/// [`split`] gives its region from the files' own parts together.
pub fn assemble(files: &BTreeMap<CurveRegion, Grid>) -> Result<Grid, RegionalProblem> {
    if files.is_empty() {
        return Err(RegionalProblem::NoFiles);
    }
    let mut builder = Grid::builder();
    for (&region, file) in files {
        if file.counts().3 > 0 {
            return Err(RegionalProblem::Controls);
        }
        let parts = parts(file);
        match parts.get(&region) {
            Some(own) if !own.curves.is_empty() => own.add_to(&mut builder, region, |_| true)?,
            _ => return Err(RegionalProblem::NoOwnCurve(region)),
        }
    }
    let whole = builder.build()?;
    let expected = split(&whole)?;
    for (&region, file) in files {
        match expected.get(&region) {
            Some(e) if e == file => {}
            Some(e) => {
                return Err(RegionalProblem::Mismatch {
                    region,
                    difference: difference(e, file),
                });
            }
            None => return Err(RegionalProblem::NoOwnCurve(region)),
        }
    }
    Ok(whole)
}

/// A region's file in an image, relative to the manifest.
#[must_use]
pub fn region_file_name(region: CurveRegion) -> String {
    format!("regions/{region}.json")
}

/// A region an image holds, and its file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageRegion {
    pub region: CurveRegion,
    /// Relative to the manifest.
    pub file: String,
}

/// An image's manifest (see "The image" in the module documentation).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageManifest {
    format: String,
    version: u32,
    profile_version: u32,
    published: CalendarDate,
    rim_districts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<serde_json::Value>,
    regions: Vec<ImageRegion>,
}

/// A failure to read an image.
#[derive(Debug, Error)]
pub enum ImageError {
    /// A file couldn't be read.
    #[error("read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The manifest's JSON doesn't parse, or doesn't have the format's shape.
    #[error("parse the image's manifest: {0}")]
    Json(#[from] serde_json::Error),
    /// The manifest names another format.
    #[error("read the image's manifest: its format is {0:?}, not {IMAGE_FORMAT:?}")]
    Format(String),
    /// The manifest is of a version this build doesn't read.
    #[error("read the image's manifest: version {0} isn't supported (only {IMAGE_VERSION})")]
    Version(u32),
    /// The files are of a profile version this build doesn't read from an image.
    #[error("read the image's manifest: its files are profiles of version {0}, not {VERSION}")]
    ProfileVersion(u32),
    /// The rim is of a width this build's blend doesn't take.
    #[error(
        "read the image's manifest: its rim is {0} districts wide, and this build reads \
         {RIM_DISTRICTS}"
    )]
    Rim(u32),
    /// The manifest lists a region twice.
    #[error("read the image's manifest: it lists curve region {0} twice")]
    DuplicateRegion(CurveRegion),
    /// A file's name isn't a relative name of the allowed form.
    #[error("read the image's manifest: curve region {region}'s file {file:?} {problem}")]
    FileName {
        region: CurveRegion,
        file: String,
        problem: &'static str,
    },
    /// A region's file isn't a valid profile.
    #[error("read the image's file {file}: {source}")]
    Profile {
        file: String,
        #[source]
        source: SpeedProfileError,
    },
    /// A region's file is a valid profile, but not one an image may hold.
    #[error("read the image's file {file}: {problem}")]
    File { file: String, problem: String },
    /// The files don't fit together.
    #[error("put the image's files together: {0}")]
    Regional(#[from] RegionalProblem),
}

impl ImageManifest {
    /// The manifest of an image of these regions' files, each under its
    /// [`region_file_name`].
    #[must_use]
    pub fn new(
        published: CalendarDate,
        description: Option<String>,
        source: Option<serde_json::Value>,
        regions: impl IntoIterator<Item = CurveRegion>,
    ) -> Self {
        let regions: BTreeSet<CurveRegion> = regions.into_iter().collect();
        Self {
            format: IMAGE_FORMAT.to_owned(),
            version: IMAGE_VERSION,
            profile_version: VERSION,
            published,
            rim_districts: RIM_DISTRICTS,
            description,
            source,
            regions: regions
                .into_iter()
                .map(|region| ImageRegion {
                    region,
                    file: region_file_name(region),
                })
                .collect(),
        }
    }

    /// Reads a manifest from its JSON.
    ///
    /// # Errors
    ///
    /// Fails if the JSON doesn't parse or has unknown keys; names another format, version,
    /// profile version, or rim width; lists a region twice; or names a file of a form that
    /// isn't allowed.
    pub fn from_json(json: &str) -> Result<Self, ImageError> {
        let manifest: Self = serde_json::from_str(json)?;
        if manifest.format != IMAGE_FORMAT {
            return Err(ImageError::Format(manifest.format));
        }
        if manifest.version != IMAGE_VERSION {
            return Err(ImageError::Version(manifest.version));
        }
        if manifest.profile_version != VERSION {
            return Err(ImageError::ProfileVersion(manifest.profile_version));
        }
        if manifest.rim_districts != RIM_DISTRICTS {
            return Err(ImageError::Rim(manifest.rim_districts));
        }
        let mut seen = BTreeSet::new();
        for r in &manifest.regions {
            if !seen.insert(r.region) {
                return Err(ImageError::DuplicateRegion(r.region));
            }
            if let Some(problem) = file_problem(&r.file) {
                return Err(ImageError::FileName {
                    region: r.region,
                    file: r.file.clone(),
                    problem,
                });
            }
        }
        Ok(manifest)
    }

    /// The manifest as JSON, indented for people, which reads back as the same manifest.
    ///
    /// # Errors
    ///
    /// Only if `serde_json` fails to write, which it doesn't for a manifest.
    pub fn to_json_pretty(&self) -> Result<String, ImageError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// The date every file in the image was made.
    #[must_use]
    pub const fn published(&self) -> CalendarDate {
        self.published
    }

    /// The image's description, for people.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The image's source, for people.
    #[must_use]
    pub const fn source(&self) -> Option<&serde_json::Value> {
        self.source.as_ref()
    }

    /// The regions the image holds, with their files, in order.
    #[must_use]
    pub fn regions(&self) -> &[ImageRegion] {
        &self.regions
    }
}

/// An image, read and checked.
#[derive(Clone, Debug)]
pub struct Image {
    pub manifest: ImageManifest,
    /// Each region's file as a profile of its own: what a reader holding only that file has.
    pub files: BTreeMap<CurveRegion, SpeedProfile>,
    /// The files together: what a reader holding the image has.
    pub profile: SpeedProfile,
}

/// Reads an image from a directory (see "The image" in the module documentation).
///
/// # Errors
///
/// As [`read_image_with`]; a file that can't be read is [`ImageError::Io`].
pub fn read_image(dir: &Path) -> Result<Image, ImageError> {
    read_image_with(|file| {
        let path = dir.join(file);
        std::fs::read_to_string(&path).map_err(|source| ImageError::Io { path, source })
    })
}

/// Reads an image whose files `read` gives, each by its name in the image ([`MANIFEST_FILE`],
/// then every file the manifest lists): for an image that isn't a directory, such as one
/// unpacked in memory.
///
/// # Errors
///
/// Fails if `read` does; if the manifest or a file isn't valid (every file gets every check
/// [`SpeedProfile::from_json`] applies); if a file isn't a version 4 grid alone of the
/// manifest's date; or if the files don't fit together ([`assemble`]).
pub fn read_image_with(
    mut read: impl FnMut(&str) -> Result<String, ImageError>,
) -> Result<Image, ImageError> {
    let manifest = ImageManifest::from_json(&read(MANIFEST_FILE)?)?;
    let mut files = BTreeMap::new();
    let mut grids = BTreeMap::new();
    for r in &manifest.regions {
        let unfit = |problem: &str| ImageError::File {
            file: r.file.clone(),
            problem: problem.to_owned(),
        };
        let profile =
            SpeedProfile::from_json(&read(&r.file)?).map_err(|source| ImageError::Profile {
                file: r.file.clone(),
                source,
            })?;
        if profile.version() != VERSION {
            return Err(unfit("it isn't of the manifest's profile version"));
        }
        if profile.region_names().next().is_some() {
            return Err(unfit("it has polygon regions"));
        }
        if profile.published() != Some(manifest.published) {
            return Err(unfit("its date isn't the manifest's"));
        }
        let Some(grid) = profile.grid() else {
            return Err(unfit("it has no grid"));
        };
        grids.insert(r.region, grid.clone());
        files.insert(r.region, profile);
    }
    let whole = assemble(&grids)?;
    let profile = SpeedProfile::from_grid(
        manifest.published,
        manifest.description.clone(),
        manifest.source.clone(),
        whole,
    );
    Ok(Image {
        manifest,
        files,
        profile,
    })
}

#[cfg(test)]
mod tests {
    use valhalla_graphtile::RoadClass as TileClass;
    use valinor_trace_report::{DistrictIndex, TileId};

    use super::super::PeriodValues;
    use super::*;

    fn region(id: u16) -> CurveRegion {
        CurveRegion::try_new(id).expect("a curve region")
    }

    /// The tile at a row and column within a curve region.
    fn tile(of: CurveRegion, row: u32, column: u32) -> TileId {
        TileId::from_row_column(
            u32::from(of.row()) * TILES_PER_REGION_SIDE + row,
            u32::from(of.column()) * TILES_PER_REGION_SIDE + column,
        )
        .expect("a tile")
    }

    fn district(sub_row: u8, sub_column: u8) -> DistrictIndex {
        DistrictIndex::from_sub_row_column(sub_row, sub_column).expect("a district")
    }

    /// Rounded as a writer rounds, so a value reads back from JSON as itself.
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

    /// A curve that peaks on weekday afternoons, to a height.
    fn curve(height: f64) -> Curve {
        let hours: Vec<f64> = (0..168)
            .map(|t| {
                let (day, hour) = (t / 24, t % 24);
                if (1..=5).contains(&day) && (15..19).contains(&hour) {
                    short(height)
                } else {
                    short(height / 4.0)
                }
            })
            .collect();
        Curve::new(&hours).expect("a curve")
    }

    /// Adds a region's arterial curve and values, at a depth.
    fn cover(builder: &mut super::super::GridBuilder, of: CurveRegion, depth: f64) {
        builder
            .insert_curve(of, ClassGroup::Arterial, curve(1.0 - depth / 4.0))
            .expect("a curve");
        for (i, &class) in ClassGroup::Arterial.classes().iter().enumerate() {
            let step = f64::from(u8::try_from(i).expect("few classes")) * 0.01;
            builder
                .insert_region_values(of, class, values(depth + step))
                .expect("values");
        }
    }

    fn cell(builder: &mut super::super::GridBuilder, cell: Cell, depth: f64) {
        builder
            .insert_cell_values(cell, RoadClass::Primary, values(depth))
            .expect("cell values");
    }

    /// Seattle's region, and the regions east, north, and north-east of it, each with cells at
    /// the edges they share and away from them.
    fn four_regions() -> (Grid, [CurveRegion; 4]) {
        let home = region(34 * 90 + 14);
        let east = region(34 * 90 + 15);
        let north = region(35 * 90 + 14);
        let north_east = region(35 * 90 + 15);
        let mut b = Grid::builder();
        for (of, depth) in [(home, 0.3), (east, 0.5), (north, 0.7), (north_east, 0.9)] {
            cover(&mut b, of, depth);
        }
        // Home: its north-east corner tile and that tile's corner district, and an interior
        // tile.
        cell(&mut b, Cell::Tile(tile(home, 15, 15)), 1.1);
        cell(
            &mut b,
            Cell::District(tile(home, 15, 15), district(3, 3)),
            1.2,
        );
        cell(&mut b, Cell::Tile(tile(home, 7, 7)), 1.3);
        // East: a tile on home's edge, with a district on the edge and one a district away
        // from it; and a tile a tile away from the edge.
        cell(&mut b, Cell::Tile(tile(east, 3, 0)), 1.4);
        cell(
            &mut b,
            Cell::District(tile(east, 3, 0), district(1, 0)),
            1.5,
        );
        cell(
            &mut b,
            Cell::District(tile(east, 3, 0), district(1, 1)),
            1.6,
        );
        cell(&mut b, Cell::Tile(tile(east, 3, 1)), 1.7);
        // North-east: its south-west corner tile, with the corner district and the one north
        // of it.
        cell(&mut b, Cell::Tile(tile(north_east, 0, 0)), 1.8);
        cell(
            &mut b,
            Cell::District(tile(north_east, 0, 0), district(0, 0)),
            1.9,
        );
        cell(
            &mut b,
            Cell::District(tile(north_east, 0, 0), district(1, 0)),
            2.0,
        );
        (b.build().expect("a grid"), [home, east, north, north_east])
    }

    fn profile(grid: Grid) -> SpeedProfile {
        let day = CalendarDate::new(2026, 12, 5).expect("a date");
        SpeedProfile::from_grid(day, None, None, grid)
    }

    #[test]
    fn a_region_has_up_to_eight_neighbours() {
        let ids = |of: u16| -> Vec<u16> {
            neighbours(region(of))
                .into_iter()
                .map(CurveRegion::into_inner)
                .collect()
        };
        let home = 34 * 90 + 14;
        assert_eq!(
            ids(home),
            [
                home - 91,
                home - 90,
                home - 89,
                home - 1,
                home + 1,
                home + 89,
                home + 90,
                home + 91
            ]
        );
        // The first column's western neighbours are the last column's: the blend wraps.
        let west_edge = 20 * 90;
        assert_eq!(
            ids(west_edge),
            [
                19 * 90,
                19 * 90 + 1,
                19 * 90 + 89,
                20 * 90 + 1,
                20 * 90 + 89,
                21 * 90,
                21 * 90 + 1,
                21 * 90 + 89
            ]
        );
        // The rows stop at the poles.
        assert_eq!(ids(0), [1, 89, 90, 91, 179]);
        assert_eq!(ids(44 * 90 + 89).len(), 5);
    }

    #[test]
    fn a_rim_is_the_districts_touching_the_edge_and_their_tiles() {
        let home = region(34 * 90 + 14);
        let east = region(34 * 90 + 15);
        let rim = |c: Cell| in_rim(c, home);
        // Nothing of the region itself is rim.
        assert!(!rim(Cell::Tile(tile(home, 15, 15))));
        assert!(!rim(Cell::District(tile(home, 15, 15), district(3, 3))));
        // East of it: the first column of tiles, and their first column of districts.
        assert!(rim(Cell::Tile(tile(east, 3, 0))));
        assert!(!rim(Cell::Tile(tile(east, 3, 1))));
        assert!(rim(Cell::District(tile(east, 3, 0), district(1, 0))));
        assert!(!rim(Cell::District(tile(east, 3, 0), district(1, 1))));
        // At a corner: the corner tile's corner district alone.
        let north_east = region(35 * 90 + 15);
        assert!(rim(Cell::Tile(tile(north_east, 0, 0))));
        assert!(rim(Cell::District(tile(north_east, 0, 0), district(0, 0))));
        assert!(!rim(Cell::District(tile(north_east, 0, 0), district(1, 0))));
        // Across the antimeridian.
        let (first, last) = (region(20 * 90), region(20 * 90 + 89));
        assert!(in_rim(Cell::Tile(tile(last, 5, 15)), first));
        assert!(in_rim(
            Cell::District(tile(first, 5, 0), district(2, 0)),
            last
        ));
        assert!(!in_rim(Cell::Tile(tile(last, 5, 14)), first));
    }

    #[test]
    fn files_hold_their_own_part_and_their_rim() {
        let (grid, [home, east, north, north_east]) = four_regions();
        let files = split(&grid).expect("files");
        assert_eq!(
            files.keys().copied().collect::<Vec<_>>(),
            [home, east, north, north_east]
        );
        let file = &files[&home];
        // Its own part, and every neighbour's curve and region values.
        for of in [home, east, north, north_east] {
            assert!(file.covers(of, ClassGroup::Arterial));
            assert_eq!(
                file.region_values(of, RoadClass::Primary),
                grid.region_values(of, RoadClass::Primary)
            );
        }
        let has = |c: Cell| file.cell_values(c, RoadClass::Primary).is_some();
        assert!(has(Cell::Tile(tile(home, 7, 7))));
        assert!(has(Cell::District(tile(home, 15, 15), district(3, 3))));
        // East's edge tile and edge district, not what is further in.
        assert!(has(Cell::Tile(tile(east, 3, 0))));
        assert!(has(Cell::District(tile(east, 3, 0), district(1, 0))));
        assert!(!has(Cell::District(tile(east, 3, 0), district(1, 1))));
        assert!(!has(Cell::Tile(tile(east, 3, 1))));
        // The corner.
        assert!(has(Cell::District(tile(north_east, 0, 0), district(0, 0))));
        assert!(!has(Cell::District(tile(north_east, 0, 0), district(1, 0))));
        // East's file holds home's edge, and none of home's interior.
        let east_file = &files[&east];
        assert!(
            east_file
                .cell_values(
                    Cell::District(tile(home, 15, 15), district(3, 3)),
                    RoadClass::Primary
                )
                .is_some()
        );
        assert!(
            east_file
                .cell_values(Cell::Tile(tile(home, 7, 7)), RoadClass::Primary)
                .is_none()
        );
    }

    #[test]
    fn files_together_are_the_grid_they_came_from() {
        let (grid, _) = four_regions();
        let files = split(&grid).expect("files");
        assert_eq!(assemble(&files).expect("a grid"), grid);
    }

    #[test]
    fn one_file_gives_its_region_the_speeds_every_file_gives() {
        let (grid, regions) = four_regions();
        let files = split(&grid).expect("files");
        let whole = profile(grid);
        // A lattice finer than districts over each region, edges and corners included, held
        // just inside the region.
        let steps = 4 * 64;
        let mut differing_from_default = 0_u32;
        for of in regions {
            let alone = profile(files[&of].clone());
            let bounds = of.bounds();
            for i in 0..=steps {
                for j in 0..=steps {
                    // Only near the edges and around the cells with values of their own:
                    // elsewhere every centre is the region's.
                    let near_edge = |k: i32| !(12..=steps - 12).contains(&k);
                    if !(near_edge(i) || near_edge(j) || (i + j) % 37 == 0) {
                        continue;
                    }
                    let at = |low: f64, k: i32| {
                        (low + 4.0 * f64::from(k) / f64::from(steps))
                            .clamp(low + 1e-9, low + 4.0 - 1e-9)
                    };
                    let (lon, lat) = (at(bounds.west, i), at(bounds.south, j));
                    for seconds in [3 * 86_400 + 17 * 3600 + 900, 6 * 86_400 + 3 * 3600] {
                        let one = alone.ratio(TileClass::Primary, lon, lat, Some(seconds));
                        let all = whole.ratio(TileClass::Primary, lon, lat, Some(seconds));
                        assert_eq!(
                            one.to_bits(),
                            all.to_bits(),
                            "region {of} at {lon}, {lat}: {one} alone, {all} together"
                        );
                        if (one - 1.0).abs() > 1e-6 {
                            differing_from_default += 1;
                        }
                    }
                }
            }
        }
        assert!(differing_from_default > 1000);
    }

    #[test]
    fn a_file_alone_is_not_enough_without_its_rim() {
        // The check above has teeth: with the rim taken away, the edge differs.
        let (grid, [home, east, ..]) = four_regions();
        let whole = profile(grid.clone());
        let mut b = Grid::builder();
        parts(&grid)[&home]
            .add_to(&mut b, home, |_| true)
            .expect("its own part");
        let bare = profile(b.build().expect("a grid"));
        let bounds = home.bounds();
        let (lon, lat) = (bounds.east - 0.01, bounds.south + 1.0);
        let seconds = Some(3 * 86_400 + 17 * 3600 + 900);
        assert_ne!(
            bare.ratio(TileClass::Primary, lon, lat, seconds).to_bits(),
            whole.ratio(TileClass::Primary, lon, lat, seconds).to_bits()
        );
        let _ = east;
    }

    #[test]
    fn files_that_do_not_fit_are_refused() {
        let (grid, [home, east, ..]) = four_regions();
        let files = split(&grid).expect("files");
        let rebuilt = |of: CurveRegion, change: &dyn Fn(&mut super::super::GridBuilder)| {
            let mut b = Grid::builder();
            for (near, part) in parts(&files[&of]) {
                if near == of {
                    part.add_to(&mut b, near, |_| true).expect("its part");
                }
            }
            change(&mut b);
            b.build().expect("a grid")
        };
        // A file without its rim.
        let mut lacking = files.clone();
        lacking.insert(home, rebuilt(home, &|_| {}));
        let problem = assemble(&lacking).expect_err("no rim");
        assert!(
            matches!(&problem, RegionalProblem::Mismatch { region, difference }
                if *region == home && difference.starts_with("it lacks curve region")),
            "{problem}"
        );
        // A rim that disagrees with the file it came from.
        let mut disagreeing = files.clone();
        let mut b = Grid::builder();
        for (near, part) in parts(&files[&home]) {
            if near == east {
                cover(&mut b, east, 0.6);
            } else {
                part.add_to(&mut b, near, |_| true).expect("its part");
            }
        }
        disagreeing.insert(home, b.build().expect("a grid"));
        let problem = assemble(&disagreeing).expect_err("a rim that disagrees");
        assert!(
            problem
                .to_string()
                .contains("differ from the file they belong to"),
            "{problem}"
        );
        // A file holding something far from it.
        let far = region(10 * 90 + 40);
        let mut stray = files.clone();
        let mut b = Grid::builder();
        for (near, part) in parts(&files[&home]) {
            part.add_to(&mut b, near, |_| true).expect("its part");
        }
        cover(&mut b, far, 0.2);
        stray.insert(home, b.build().expect("a grid"));
        let problem = assemble(&stray).expect_err("a stray region");
        assert!(
            problem
                .to_string()
                .contains("neither its own nor in its rim"),
            "{problem}"
        );
        // A file under a region it has no curve for.
        let mut misnamed = BTreeMap::new();
        misnamed.insert(far, files[&home].clone());
        assert_eq!(assemble(&misnamed), Err(RegionalProblem::NoOwnCurve(far)));
        assert_eq!(assemble(&BTreeMap::new()), Err(RegionalProblem::NoFiles));
    }

    #[test]
    fn a_grid_with_control_multipliers_is_not_split() {
        use valinor_trace_report::{Control, Movement};

        use super::super::ControlMultipliers;

        let home = region(34 * 90 + 14);
        let mut b = Grid::builder();
        cover(&mut b, home, 0.3);
        let multipliers = ControlMultipliers::new(PeriodValues {
            weekday_am: 1.2,
            weekday_pm: 1.3,
            weekend: 1.0,
        })
        .expect("multipliers");
        b.insert_control_multipliers(
            tile(home, 3, 3),
            Control::Signal,
            Movement::Left,
            multipliers,
        )
        .expect("added");
        let grid = b.build().expect("a grid");
        assert_eq!(split(&grid), Err(RegionalProblem::Controls));
        assert_eq!(
            assemble(&BTreeMap::from([(home, grid)])),
            Err(RegionalProblem::Controls)
        );
    }

    /// Writes an image of a grid's files into a directory.
    fn write_image(dir: &Path, grid: &Grid) -> ImageManifest {
        let day = CalendarDate::new(2026, 12, 5).expect("a date");
        let files = split(grid).expect("files");
        let manifest = ImageManifest::new(
            day,
            Some("A test".to_owned()),
            Some(serde_json::json!({"tiles": "t"})),
            files.keys().copied(),
        );
        std::fs::create_dir_all(dir.join("regions")).expect("a directory");
        for (of, file) in files {
            let json = SpeedProfile::from_grid(day, None, None, file)
                .to_json()
                .expect("encodes");
            std::fs::write(dir.join(region_file_name(of)), json).expect("written");
        }
        std::fs::write(
            dir.join(MANIFEST_FILE),
            manifest.to_json_pretty().expect("encodes"),
        )
        .expect("written");
        manifest
    }

    #[test]
    fn an_image_reads_back_as_the_grid_and_each_file() {
        let (grid, regions) = four_regions();
        let dir = tempfile::tempdir().expect("a directory");
        let manifest = write_image(dir.path(), &grid);
        let image = read_image(dir.path()).expect("an image");
        assert_eq!(image.manifest, manifest);
        assert_eq!(image.profile.grid(), Some(&grid));
        assert_eq!(image.profile.description(), Some("A test"));
        assert_eq!(
            image.files.keys().copied().collect::<Vec<_>>(),
            regions.to_vec()
        );
        assert_eq!(
            image.manifest.regions()[0],
            ImageRegion {
                region: regions[0],
                file: "regions/3074.json".to_owned()
            }
        );
    }

    #[test]
    fn an_image_that_is_not_whole_is_refused() {
        let (grid, [home, east, ..]) = four_regions();
        let dir = tempfile::tempdir().expect("a directory");
        let manifest = write_image(dir.path(), &grid);
        let rewrite = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut value = serde_json::to_value(&manifest).expect("a value");
            change(&mut value);
            std::fs::write(dir.path().join(MANIFEST_FILE), value.to_string()).expect("written");
            read_image(dir.path())
        };
        assert!(matches!(
            rewrite(&|v| v["rim_districts"] = 2.into()),
            Err(ImageError::Rim(2))
        ));
        assert!(matches!(
            rewrite(&|v| v["version"] = 2.into()),
            Err(ImageError::Version(2))
        ));
        assert!(matches!(
            rewrite(&|v| v["profile_version"] = 2.into()),
            Err(ImageError::ProfileVersion(2))
        ));
        assert!(matches!(
            rewrite(&|v| v["format"] = "x".into()),
            Err(ImageError::Format(_))
        ));
        assert!(matches!(
            rewrite(&|v| v["extra"] = 1.into()),
            Err(ImageError::Json(_))
        ));
        assert!(matches!(
            rewrite(&|v| v["regions"][0]["file"] = "../x.json".into()),
            Err(ImageError::FileName { .. })
        ));
        assert!(matches!(
            rewrite(&|v| v["regions"][1]["region"] = home.into_inner().into()),
            Err(ImageError::DuplicateRegion(r)) if r == home
        ));
        assert!(matches!(
            rewrite(&|v| v["published"] = "2026-12-06".into()),
            Err(ImageError::File { .. })
        ));
        // A region left out of the manifest: its neighbours' files hold a rim nothing accounts
        // for.
        let without_east = rewrite(&|v| {
            v["regions"]
                .as_array_mut()
                .expect("regions")
                .retain(|r| r["region"] != east.into_inner());
        });
        assert!(
            matches!(
                &without_east,
                Err(ImageError::Regional(RegionalProblem::Mismatch { .. }))
            ),
            "{without_east:?}"
        );
        // A file that is missing.
        std::fs::remove_file(dir.path().join(region_file_name(east))).expect("removed");
        assert!(matches!(rewrite(&|_| {}), Err(ImageError::Io { .. })));
    }
}
