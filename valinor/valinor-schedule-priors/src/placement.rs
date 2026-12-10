//! Placing a trip's stops along its shape.
//!
//! Every distance is in metres along the shape's densified line
//! ([`valinor_shape_match::shape_match::MatchSettings::polyline`]), the frame the match places
//! edges in. The rule, per trip and shape:
//!
//! 1. **By `shape_dist_traveled`**, when the shape's points carry it, every stop of the trip has
//!    it and it never decreases, and every stop it places lands within
//!    [`SHAPE_DIST_MAX_STOP_OFFSET_M`] of where the feed puts the stop. A stop's distance is
//!    interpolated between the shape points' distances, so the column's unit cancels out: the
//!    survey's inferred unit (which turns the column into metres) is not needed to place a stop.
//! 2. **Otherwise, by projection**: each stop with a position is projected onto the shape so
//!    that the stops stay in order and the summed squared distance from stop to shape is
//!    smallest (`valinor_gtfs::project_stops_onto_shape`, the transit build's own rule), which
//!    keeps loops and out-and-backs right. A stop without a position is not placed.
//!
//! One rule for the whole trip, so its stops are never placed half one way and half the other.

use serde::{Deserialize, Serialize};
use valinor_gtfs::{ShapePoint, project_stops_onto_shape};
use valinor_shape_match::polyline::{Polyline, distance_m};

use crate::constants::SHAPE_DIST_MAX_STOP_OFFSET_M;
use crate::distance::LatLon;
use crate::feed::ShapeGeometry;

/// How a trip's stops were placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMethod {
    /// By `shape_dist_traveled`.
    ShapeDist,
    /// By projecting stop positions onto the shape, in order.
    Projected,
}

/// A stop to place: its position and its `shape_dist_traveled` (in the feed's unit), if any.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StopToPlace {
    pub position: Option<LatLon>,
    pub dist: Option<f64>,
}

/// A trip's stops, placed.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedStops {
    pub method: StopMethod,
    /// Metres along the line of each stop; `None` for a stop that couldn't be placed.
    /// Never decreasing over the placed stops.
    pub along: Vec<Option<f64>>,
    /// Metres from each stop's position to its place, for placed stops with a position.
    pub offsets: Vec<Option<f64>>,
}

/// The ties from a shape's `shape_dist_traveled` to metres along its line, kept increasing in
/// both, so a feed's occasional repeated or decreasing value can't fold the mapping.
/// `None` with fewer than two.
fn dist_ties(shape: &ShapeGeometry, line: &Polyline) -> Option<Vec<(f64, f64)>> {
    let mut ties: Vec<(f64, f64)> = Vec::with_capacity(shape.dists.len());
    for (&dist, &along) in shape.dists.iter().zip(line.source_along()) {
        let dist = f64::from(dist);
        if dist.is_finite()
            && ties
                .last()
                .is_none_or(|last| dist > last.0 && along >= last.1)
        {
            ties.push((dist, along));
        }
    }
    (ties.len() >= 2).then_some(ties)
}

/// Linear interpolation through ties sorted by x, clamped to the ends.
fn interpolate_clamped(ties: &[(f64, f64)], x: f64) -> Option<f64> {
    let (&first, &last) = (ties.first()?, ties.last()?);
    if x <= first.0 {
        return Some(first.1);
    }
    if x >= last.0 {
        return Some(last.1);
    }
    let i = ties.partition_point(|t| t.0 <= x);
    let (a, b) = (ties[i - 1], ties[i]);
    Some(if b.0 > a.0 {
        a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0)
    } else {
        a.1
    })
}

/// Metres from a stop's position to a place on the line, if it has a position.
fn offset_at(line: &Polyline, position: Option<LatLon>, along: f64) -> Option<f64> {
    let position = position?;
    let point = line.point_at(along)?;
    Some(distance_m((position.lon, position.lat), point))
}

/// Places stops by `shape_dist_traveled`, if the rule's conditions hold (see the module
/// documentation).
fn by_shape_dist(
    line: &Polyline,
    shape: &ShapeGeometry,
    stops: &[StopToPlace],
) -> Option<PlacedStops> {
    let ties = dist_ties(shape, line)?;
    let mut along = Vec::with_capacity(stops.len());
    let mut offsets = Vec::with_capacity(stops.len());
    let mut previous = f64::NEG_INFINITY;
    for stop in stops {
        let dist = stop.dist?;
        if dist < previous {
            return None;
        }
        previous = dist;
        let place = interpolate_clamped(&ties, dist)?;
        let offset = offset_at(line, stop.position, place);
        if offset.is_some_and(|o| o > SHAPE_DIST_MAX_STOP_OFFSET_M) {
            return None;
        }
        along.push(Some(place));
        offsets.push(offset);
    }
    Some(PlacedStops {
        method: StopMethod::ShapeDist,
        along,
        offsets,
    })
}

/// Places stops by projecting their positions onto the shape in order.
fn by_projection(line: &Polyline, shape: &ShapeGeometry, stops: &[StopToPlace]) -> PlacedStops {
    let mut placed = PlacedStops {
        method: StopMethod::Projected,
        along: vec![None; stops.len()],
        offsets: vec![None; stops.len()],
    };
    if line.points().len() < 2 {
        return placed;
    }
    // The shape's own points, each at its distance along the densified line (a dropped
    // near-duplicate shares the distance of the point it duplicates): the same line, with
    // fewer segments to search.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "f32 places a stop to centimetres along any real shape"
    )]
    let points: Vec<ShapePoint> = shape
        .points
        .iter()
        .zip(line.source_along())
        .map(|(&(lon, lat), &along)| ShapePoint {
            lat,
            lon,
            dist: along as f32,
        })
        .collect();
    let positioned: Vec<(usize, LatLon)> = stops
        .iter()
        .enumerate()
        .filter_map(|(index, stop)| stop.position.map(|p| (index, p)))
        .collect();
    let latlon: Vec<(f64, f64)> = positioned.iter().map(|(_, p)| (p.lat, p.lon)).collect();
    let dists = project_stops_onto_shape(&points, &latlon);
    for (&(index, position), &dist) in positioned.iter().zip(&dists) {
        let along = f64::from(dist).clamp(0.0, line.length_m());
        placed.along[index] = Some(along);
        placed.offsets[index] = offset_at(line, Some(position), along);
    }
    placed
}

/// Places a trip's stops along its shape's densified line (see the module documentation).
///
/// `line` must be the densified line of `shape`'s points.
pub fn place_stops(line: &Polyline, shape: &ShapeGeometry, stops: &[StopToPlace]) -> PlacedStops {
    by_shape_dist(line, shape, stops).unwrap_or_else(|| by_projection(line, shape, stops))
}

#[cfg(test)]
mod tests {
    use valinor_shape_match::shape_match::MatchSettings;

    use super::*;

    /// About 111 m of latitude per 0.001 degree.
    const STEP: f64 = 0.001;

    /// A straight shape north from (−122.3, 47.6), 1 km long, with distances in feet.
    fn straight() -> ShapeGeometry {
        let points: Vec<(f64, f64)> = (0..=9)
            .map(|i| (-122.3, 47.6 + f64::from(i) * STEP))
            .collect();
        let line = MatchSettings::default().polyline(&points);
        #[expect(clippy::cast_possible_truncation, reason = "test distances")]
        let dists = line
            .source_along()
            .iter()
            .map(|&m| (m / 0.3048) as f32)
            .collect();
        ShapeGeometry { points, dists }
    }

    fn at(lat_steps: f64, east_m: f64) -> Option<LatLon> {
        let lat = 47.6 + lat_steps * STEP;
        let east = east_m / (111_195.0 * lat.to_radians().cos());
        LatLon::new(lat, -122.3 + east)
    }

    fn feet(metres: f64) -> f64 {
        metres / 0.3048
    }

    #[test]
    fn shape_dist_places_stops_whatever_the_unit() {
        let shape = straight();
        let line = MatchSettings::default().polyline(&shape.points);
        let stops = [
            StopToPlace {
                position: at(0.0, 10.0),
                dist: Some(feet(0.0)),
            },
            StopToPlace {
                position: at(4.0, 10.0),
                dist: Some(feet(4.0 * 111.195)),
            },
            // No position: placed by its distance alone.
            StopToPlace {
                position: None,
                dist: Some(feet(9.0 * 111.195)),
            },
        ];
        let placed = place_stops(&line, &shape, &stops);
        assert_eq!(placed.method, StopMethod::ShapeDist);
        let along: Vec<f64> = placed.along.iter().map(|a| a.expect("placed")).collect();
        assert!(along[0].abs() < 1.0, "{along:?}");
        assert!((along[1] - 444.8).abs() < 1.0, "{along:?}");
        assert!((along[2] - line.length_m()).abs() < 1.0, "{along:?}");
        let offset = placed.offsets[1].expect("has a position");
        assert!((offset - 10.0).abs() < 0.5, "{offset}");
        assert_eq!(placed.offsets[2], None);
    }

    #[test]
    fn a_distance_far_from_its_stop_projects_the_whole_trip() {
        let shape = straight();
        let line = MatchSettings::default().polyline(&shape.points);
        let stops = [
            StopToPlace {
                position: at(0.0, 0.0),
                dist: Some(feet(0.0)),
            },
            // Says 200 m, but the stop is at 667 m.
            StopToPlace {
                position: at(6.0, 5.0),
                dist: Some(feet(200.0)),
            },
            StopToPlace {
                position: at(9.0, 0.0),
                dist: Some(feet(9.0 * 111.195)),
            },
        ];
        let placed = place_stops(&line, &shape, &stops);
        assert_eq!(placed.method, StopMethod::Projected);
        let middle = placed.along[1].expect("placed");
        assert!((middle - 667.2).abs() < 1.0, "{middle}");
        assert!((placed.offsets[1].expect("offset") - 5.0).abs() < 0.5);
    }

    #[test]
    fn missing_or_decreasing_distances_project() {
        let shape = straight();
        let line = MatchSettings::default().polyline(&shape.points);
        let missing = [
            StopToPlace {
                position: at(1.0, 0.0),
                dist: Some(feet(111.0)),
            },
            StopToPlace {
                position: at(2.0, 0.0),
                dist: None,
            },
        ];
        assert_eq!(
            place_stops(&line, &shape, &missing).method,
            StopMethod::Projected
        );
        let decreasing = [
            StopToPlace {
                position: at(1.0, 0.0),
                dist: Some(feet(300.0)),
            },
            StopToPlace {
                position: at(2.0, 0.0),
                dist: Some(feet(200.0)),
            },
        ];
        assert_eq!(
            place_stops(&line, &shape, &decreasing).method,
            StopMethod::Projected
        );
        // A shape without distances projects, and a stop without a position isn't placed.
        let bare = ShapeGeometry {
            dists: vec![f32::NAN; shape.points.len()],
            ..shape.clone()
        };
        let placed = place_stops(
            &line,
            &bare,
            &[
                StopToPlace {
                    position: at(3.0, 0.0),
                    dist: Some(feet(333.0)),
                },
                StopToPlace {
                    position: None,
                    dist: None,
                },
            ],
        );
        assert_eq!(placed.method, StopMethod::Projected);
        assert!((placed.along[0].expect("placed") - 333.6).abs() < 1.0);
        assert_eq!(placed.along[1], None);
    }

    #[test]
    fn projection_keeps_an_out_and_back_in_order() {
        // North 1 km and back along the same street; the same stop on both passes.
        let mut points: Vec<(f64, f64)> = (0..=9)
            .map(|i| (-122.3, 47.6 + f64::from(i) * STEP))
            .collect();
        points.extend((0..9).rev().map(|i| (-122.3, 47.6 + f64::from(i) * STEP)));
        let shape = ShapeGeometry {
            dists: vec![f32::NAN; points.len()],
            points,
        };
        let line = MatchSettings::default().polyline(&shape.points);
        let stop = |steps| StopToPlace {
            position: at(steps, 8.0),
            dist: None,
        };
        let placed = place_stops(&line, &shape, &[stop(3.0), stop(8.0), stop(3.0)]);
        let along: Vec<f64> = placed.along.iter().map(|a| a.expect("placed")).collect();
        assert!(along[0] < along[1] && along[1] < along[2], "{along:?}");
        assert!((along[0] - 333.6).abs() < 1.0, "{along:?}");
        // 1,000.8 m out, then 6 steps back.
        assert!(
            (along[2] - (1_000.8 + 6.0 * 111.2)).abs() < 2.0,
            "{along:?}"
        );
    }

    #[test]
    fn interpolation_clamps_at_the_ends() {
        let ties = [(10.0, 100.0), (20.0, 300.0)];
        assert_eq!(interpolate_clamped(&ties, 5.0), Some(100.0));
        assert_eq!(interpolate_clamped(&ties, 15.0), Some(200.0));
        assert_eq!(interpolate_clamped(&ties, 25.0), Some(300.0));
        assert_eq!(interpolate_clamped(&[], 1.0), None);
    }
}
