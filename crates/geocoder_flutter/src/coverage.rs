//! Coverage of a published offline index. Empty tiles count too. A packed
//! z14 key plus a legacy bit lets us check a rectangle without reading tiles.
use crate::extract::{ExtractedFeature, SourceLayer, TileKey};
use airmail::explore::rank::TILE_VERSION_KEY;
use std::{fs, io, path::Path};

const FILE: &str = "explore-tiles-v1";
const SIDE: u32 = 1 << 14;

#[derive(Default)]
pub(crate) struct Coverage(Vec<u32>);
impl Coverage {
    pub fn add(&mut self, tile: TileKey, points: &[ExtractedFeature]) {
        if tile.z != 14 {
            return;
        }
        let legacy = points.iter().any(|p| {
            matches!(p.layer, SourceLayer::Poi | SourceLayer::Geocoder)
                && p.id.is_some()
                && p.tag(TILE_VERSION_KEY) != Some("1")
        });
        self.0
            .push(((tile.x * SIDE + tile.y) << 1) | u32::from(legacy));
    }

    pub fn save(mut self, dir: &Path) -> io::Result<()> {
        self.0.sort_unstable();
        fs::write(
            dir.join(FILE),
            self.0
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
    }

    pub fn open(dir: &Path) -> io::Result<Self> {
        let bytes = match fs::read(dir.join(FILE)) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let (keys, rest) = bytes.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(keys.iter().copied().map(u32::from_le_bytes).collect()))
    }

    /// None if no indexed tile intersects the viewport, otherwise whether
    /// any of the intersecting tiles predates Explore.
    pub fn legacy(&self, [w, s, e, n]: [f64; 4]) -> Option<bool> {
        if !(w != e
            && s < n
            && (-180.0..=180.).contains(&w)
            && (-180.0..=180.).contains(&e)
            && s >= -90.
            && n <= 90.)
        {
            return None;
        }
        let at = |p: f64| ((p * f64::from(SIDE)).floor() as u32).min(SIDE - 1);
        let x = |lon: f64| at((lon + 180.) / 360.);
        let y = |lat: f64| at((1. - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.);
        let (top, bottom) = (y(n), y(s));
        let mut covered = false;
        for rect in airmail::geometry::bbox_rects([w, s, e, n]) {
            for column in x(rect.min().x)..=x(rect.max().x) {
                let start = column * SIDE + top;
                let end = column * SIDE + bottom;
                let i = self.0.partition_point(|v| v >> 1 < start);
                // The index can have gaps, even within one column.
                for &tile in &self.0[i..] {
                    if tile >> 1 > end {
                        break;
                    }
                    if tile & 1 != 0 {
                        return Some(true);
                    }
                    covered = true;
                }
            }
        }
        covered.then_some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_coverage_on_either_side_of_the_date_line_counts() {
        let mut c = Coverage::default();
        let b = [179.999, -0.001, -179.999, 0.001];
        assert_eq!(c.legacy(b), None);
        for x in [0, SIDE - 1] {
            let mut single = Coverage::default();
            single.add(TileKey { z: 14, x, y: 8192 }, &[]);
            assert_eq!(single.legacy(b), Some(false));
            c.add(TileKey { z: 14, x, y: 8192 }, &[]);
        }
        assert_eq!(c.legacy(b), Some(false));
        c.0[0] |= 1;
        assert_eq!(c.legacy(b), Some(true));
        assert_eq!(c.legacy([0., -0.001, 0.001, 0.001]), None);
    }
}
