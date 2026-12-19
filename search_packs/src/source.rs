//! A z8 cell owns exactly 64 × 64 XYZ tiles at the zoom used by the offline geocoder.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use geocoder_flutter::{
    extract::TileKey,
    region::{FeatureSink, RegionExtractor},
};
use offline_map::{
    plan::{MapPlanner, PlannedTile},
    pmtiles::{Compression, FIRST_FETCH},
};
use wof_service::places::{Bbox, Database, Limits};

pub const ZOOM: u8 = 8;
const INPUT: u8 = 14;
const EDGE: u32 = 1 << (INPUT - ZOOM);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cell(pub u8, pub u8);

impl FromStr for Cell {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        let (x, y) = text.split_once('/').context("expected X/Y at zoom 8")?;
        Ok(Self(x.parse()?, y.parse()?))
    }
}

impl Cell {
    pub fn bbox(self) -> Bbox {
        let (x, y) = (f64::from(self.0), f64::from(self.1));
        let n = f64::from(1u32 << ZOOM);
        let lon = |i| i * 360. / n - 180.;
        let lat = |j: f64| {
            (std::f64::consts::PI * (1. - 2. * j / n))
                .sinh()
                .atan()
                .to_degrees()
        };
        Bbox {
            west: lon(x),
            south: lat(y + 1.),
            east: lon(x + 1.),
            north: lat(y),
        }
    }

    fn children(self) -> Vec<(u8, u32, u32)> {
        let col = u32::from(self.0) * EDGE;
        let row = u32::from(self.1) * EDGE;
        (col..col + EDGE)
            .flat_map(|x| (row..row + EDGE).map(move |y| (INPUT, x, y)))
            .collect()
    }

    pub fn admins(self, db: &Database) -> Result<Vec<u8>> {
        let places = db.places(
            self.bbox(),
            Default::default(),
            Limits {
                max_places: 100_000,
                deadline: Instant::now() + Duration::from_secs(300),
            },
        )?;
        #[derive(serde::Serialize)]
        struct Response {
            places: Vec<wof_service::places::Place>,
        }
        Ok(serde_json::to_vec(&Response { places })?)
    }
}

pub struct Map {
    file: File,
    first: Vec<u8>,
}

impl Map {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let mut first = Vec::new();
        (&mut file).take(FIRST_FETCH).read_to_end(&mut first)?;
        let plan = MapPlanner::for_tiles(&first, &[])?;
        let h = plan.header();
        ensure!(
            h.tile_type == 6
                && matches!(h.tile_compression, Compression::Gzip | Compression::None)
                && (h.min_zoom..=h.max_zoom).contains(&INPUT),
            "expected Cardinal MLT PMTiles with z14 data"
        );
        let length = file.metadata()?.len();
        ensure!(
            h.data_offset
                .checked_add(h.data_length)
                .is_some_and(|end| end <= length),
            "truncated PMTiles archive"
        );
        Ok(Self { file, first })
    }

    fn read(&mut self, offset: u64, length: u32, bytes: &mut Vec<u8>) -> Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        bytes.resize(length as usize, 0);
        self.file.read_exact(bytes)?;
        Ok(())
    }

    pub fn plan(&mut self, cell: Cell) -> Result<Vec<PlannedTile>> {
        // Limit the lifetime of cached leaf directories to one region even on a planet build.
        let mut planner = MapPlanner::for_tiles(&self.first, &cell.children())?;
        let mut buf = vec![];
        for (offset, length) in planner.needed_leaves() {
            self.read(offset, length, &mut buf)?;
            planner.add_leaf(offset, &buf)?;
        }
        let mut tiles = planner.tiles()?;
        tiles.sort_unstable_by_key(|t| (t.x, t.y));
        Ok(tiles)
    }

    pub fn extract(&mut self, tiles: &[PlannedTile], sink: &mut impl FeatureSink) -> Result<()> {
        let mut extractor = RegionExtractor::new();
        let mut buf = vec![];
        for tile in tiles {
            self.read(tile.offset, tile.length, &mut buf)?;
            let key = TileKey {
                z: tile.z,
                x: tile.x,
                y: tile.y,
            };
            extractor
                .add_tile(key, &buf, sink)
                .with_context(|| format!("z14 tile {}/{}", tile.x, tile.y))?;
        }
        extractor.finish(sink);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn half_open_grid() {
        assert!("256/0".parse::<Cell>().is_err());
        assert!("9/0/0".parse::<Cell>().is_err());
        let cell = Cell(41, 89);
        let d = cell.children();
        assert_eq!(d.len(), 4096);
        assert_eq!(d[0], (14, 2624, 5696));
        assert_eq!(d[4095], (14, 2687, 5759));
        assert_eq!(cell.bbox().south, Cell(41, 90).bbox().north);
        assert_eq!(cell.bbox().east, Cell(42, 89).bbox().west);
        assert_eq!(Cell(255, 255).children().last(), Some(&(14, 16383, 16383)));
        assert_eq!(Cell(255, 255).bbox().east, 180.);
    }
}
