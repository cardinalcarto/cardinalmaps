//! Regions: the 4° squares of Valhalla's level-0 grid, which the priors file's curves use.

use serde::{Deserialize, Serialize};

use crate::constants::REGION_DEGREES;
use crate::distance::LatLon;

/// A 4° square, named by its south-west corner in whole degrees.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Region {
    pub south: i16,
    pub west: i16,
}

impl Region {
    /// The square containing a position. Rows count from -90° latitude and columns from -180°
    /// longitude, as Valhalla's tiles do; the north and east edges belong to the last row and
    /// column.
    pub fn of(position: LatLon) -> Self {
        let step = f64::from(REGION_DEGREES);
        let index = |value: f64, origin: f64, count: i16| -> i16 {
            // A valid position puts the index in 0..=count; the clamp folds the far edge in.
            #[expect(clippy::cast_possible_truncation, reason = "a small grid index")]
            let index = ((value - origin) / step).floor() as i16;
            index.clamp(0, count - 1)
        };
        let row = index(position.lat, -90.0, 180 / REGION_DEGREES);
        let column = index(position.lon, -180.0, 360 / REGION_DEGREES);
        Self {
            south: -90 + row * REGION_DEGREES,
            west: -180 + column * REGION_DEGREES,
        }
    }

    /// The square's Valhalla level-0 tile id: row × columns + column.
    pub fn tile_id(self) -> u32 {
        let step = i32::from(REGION_DEGREES);
        let row = (i32::from(self.south) + 90) / step;
        let column = (i32::from(self.west) + 180) / step;
        u32::try_from(row * (360 / step) + column).unwrap_or(u32::MAX)
    }
}

impl core::fmt::Display for Region {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let lat = if self.south < 0 { 'S' } else { 'N' };
        let lon = if self.west < 0 { 'W' } else { 'E' };
        write!(
            f,
            "{}{lat} {}{lon}",
            self.south.unsigned_abs(),
            self.west.unsigned_abs()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(lat: f64, lon: f64) -> Region {
        Region::of(LatLon::new(lat, lon).expect("valid"))
    }

    #[test]
    fn squares_by_south_west_corner() {
        // Seattle.
        let seattle = region(47.6, -122.3);
        assert_eq!(
            seattle,
            Region {
                south: 46,
                west: -124
            }
        );
        assert_eq!(seattle.to_string(), "46N 124W");
        // Row 34 and column 14 of 90: Valhalla's level-0 tile 3074.
        assert_eq!(seattle.tile_id(), 34 * 90 + 14);
        // Edges.
        assert_eq!(
            region(-90.0, -180.0),
            Region {
                south: -90,
                west: -180
            }
        );
        assert_eq!(
            region(90.0, 180.0),
            Region {
                south: 86,
                west: 176
            }
        );
        // Rows start at -90°, so the equator falls inside the square from 2°S to 2°N.
        assert_eq!(region(-0.5, 0.5), Region { south: -2, west: 0 });
        assert_eq!(region(-33.9, 151.2).to_string(), "34S 148E");
    }
}
