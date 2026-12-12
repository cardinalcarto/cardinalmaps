//! Distances along trips: great-circle between stops, and the unit of `shape_dist_traveled`.
//!
//! GTFS leaves the unit of `shape_dist_traveled` to the feed. The survey infers it by comparing
//! how far the column says each trip runs with the great-circle distance summed over its stops:
//! road distance is a little longer than that, by a factor near [`TYPICAL_DETOUR`].

use geo::{Distance, Haversine, Point};
use serde::{Deserialize, Serialize};

use crate::constants::{DETOUR_RANGE, DISTANCE_UNITS, TYPICAL_DETOUR};

/// A stop's position, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

impl LatLon {
    /// A position, if the numbers are one: finite, in range, and not exactly (0, 0),
    /// which feeds write for a stop whose position they don't know.
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        let valid = lat.is_finite()
            && lon.is_finite()
            && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon)
            && !(lat == 0.0 && lon == 0.0);
        valid.then_some(Self { lat, lon })
    }

    /// The great-circle distance to another position, in metres.
    #[inline]
    pub fn metres_to(self, other: Self) -> f64 {
        Haversine.distance(
            Point::new(self.lon, self.lat),
            Point::new(other.lon, other.lat),
        )
    }
}

/// A unit `shape_dist_traveled` may be in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistanceUnit {
    Metres,
    Kilometres,
    Miles,
    Feet,
}

impl DistanceUnit {
    /// Metres in one of this unit.
    pub fn metres(self) -> f64 {
        DISTANCE_UNITS
            .iter()
            .find(|(unit, _)| *unit == self)
            .map_or(1.0, |&(_, metres)| metres)
    }
}

/// The unit whose road-over-great-circle ratio is nearest [`TYPICAL_DETOUR`], given the
/// feed's typical ratio of `shape_dist_traveled` to great-circle metres.
///
/// `None` when no unit gives a ratio inside [`DETOUR_RANGE`]: the column is then not a distance
/// the survey can use.
pub fn infer_unit(column_per_metre: f64) -> Option<DistanceUnit> {
    if !column_per_metre.is_finite() || column_per_metre <= 0.0 {
        return None;
    }
    DISTANCE_UNITS
        .iter()
        .map(|&(unit, metres)| (unit, column_per_metre * metres))
        .filter(|&(_, detour)| (DETOUR_RANGE.0..=DETOUR_RANGE.1).contains(&detour))
        .min_by(|a, b| {
            let off = |detour: f64| (detour / TYPICAL_DETOUR).ln().abs();
            off(a.1).total_cmp(&off(b.1))
        })
        .map(|(unit, _)| unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_positions() {
        assert!(LatLon::new(0.0, 0.0).is_none());
        assert!(LatLon::new(91.0, 0.0).is_none());
        assert!(LatLon::new(f64::NAN, 1.0).is_none());
        assert!(LatLon::new(47.6, -122.3).is_some());
    }

    #[test]
    fn great_circle_metres() {
        let a = LatLon::new(47.0, -122.0).expect("valid");
        let b = LatLon::new(47.01, -122.0).expect("valid");
        assert!((a.metres_to(b) - 1_112.0).abs() < 5.0);
    }

    #[test]
    fn infers_units() {
        // 1.25 units of column per great-circle metre: metres, with a 25% detour.
        assert_eq!(infer_unit(1.25), Some(DistanceUnit::Metres));
        assert_eq!(infer_unit(1.25 / 1_000.0), Some(DistanceUnit::Kilometres));
        assert_eq!(infer_unit(1.25 / 1_609.344), Some(DistanceUnit::Miles));
        assert_eq!(infer_unit(1.25 / 0.3048), Some(DistanceUnit::Feet));
        // Shape point indices, or nonsense.
        assert_eq!(infer_unit(0.05), None);
        assert_eq!(infer_unit(0.0), None);
        assert_eq!(infer_unit(f64::NAN), None);
    }
}
