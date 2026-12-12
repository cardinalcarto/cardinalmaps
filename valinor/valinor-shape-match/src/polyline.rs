//! A shape as a densified polyline with distances along it: the one frame of
//! "meters along the shape" that shape matching, stop placement, and ping projection share.
//!
//! Distances along the line are haversine sums between consecutive points.
//! Projection onto a segment works in a local equirectangular frame around the projected point,
//! which is accurate to well under a meter at the tens-of-meters scale it is used for.

use geo::{Distance, Haversine, Line, LineLocatePoint, Point, coord};

/// Meters per degree of latitude on the mean sphere that [`Haversine`] uses.
const METERS_PER_DEGREE: f64 = 6_371_008.8 * core::f64::consts::PI / 180.0;

/// Haversine distance in meters between (longitude, latitude) pairs.
#[inline]
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    Haversine.distance(Point::new(a.0, a.1), Point::new(b.0, b.1))
}

/// A densified polyline and the distance along it of each point.
#[derive(Clone, Debug)]
pub struct Polyline {
    points: Vec<(f64, f64)>,
    along: Vec<f64>,
    /// For each point of the line this was made from, its distance along the densified line
    /// (a dropped near-duplicate gets the distance of the point it was dropped for).
    source_along: Vec<f64>,
}

/// Where a point projects onto a polyline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projection {
    /// Meters along the line.
    pub along_m: f64,
    /// Meters from the point to the line.
    pub offset_m: f64,
}

impl Polyline {
    /// Densifies `points` (longitude, latitude) so that no gap is longer than
    /// `max_spacing_m`, dropping points closer than `min_spacing_m` to the previous kept one.
    /// New points are interpolated linearly in degrees, which is fine at these spacings.
    pub fn densified(points: &[(f64, f64)], max_spacing_m: f64, min_spacing_m: f64) -> Self {
        let mut out = Vec::with_capacity(points.len());
        let mut along = Vec::with_capacity(points.len());
        let mut source_along = Vec::with_capacity(points.len());
        let mut total = 0.0;
        for &p in points {
            let Some(&prev) = out.last() else {
                out.push(p);
                along.push(0.0);
                source_along.push(0.0);
                continue;
            };
            let d = distance_m(prev, p);
            if d < min_spacing_m {
                source_along.push(total);
                continue;
            }
            // Whole steps, so that every gap is at most `max_spacing_m`.
            let steps = (d / max_spacing_m).ceil().max(1.0);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a small positive step count"
            )]
            let n = steps as u32;
            for k in 1..=n {
                let t = f64::from(k) / steps;
                out.push((prev.0 + (p.0 - prev.0) * t, prev.1 + (p.1 - prev.1) * t));
                along.push(total + d * t);
            }
            total += d;
            source_along.push(total);
        }
        Self {
            points: out,
            along,
            source_along,
        }
    }

    /// How many points [`Self::densified`] makes of `points`, counted without making them, so a
    /// line too long to be worth making (a stray point a continent away) can be refused before
    /// it takes the memory.
    pub fn densified_len(points: &[(f64, f64)], max_spacing_m: f64, min_spacing_m: f64) -> usize {
        let Some((&first, rest)) = points.split_first() else {
            return 0;
        };
        // The walk of `densified`, step for step: the last point it made, and the count so far.
        let (mut last, mut len) = (first, 1_usize);
        for &p in rest {
            let d = distance_m(last, p);
            if d < min_spacing_m {
                continue;
            }
            let steps = (d / max_spacing_m).ceil().max(1.0);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a small positive step count, as in `densified`"
            )]
            let n = steps as u32;
            len = len.saturating_add(usize::try_from(n).unwrap_or(usize::MAX));
            // `densified`'s last new point, at t = 1.
            last = (last.0 + (p.0 - last.0), last.1 + (p.1 - last.1));
        }
        len
    }

    /// The densified points.
    #[inline]
    pub fn points(&self) -> &[(f64, f64)] {
        &self.points
    }

    /// Each densified point's distance along the line, in meters.
    #[inline]
    pub fn along(&self) -> &[f64] {
        &self.along
    }

    /// Each source point's distance along the line, in meters, in the source's order.
    #[inline]
    pub fn source_along(&self) -> &[f64] {
        &self.source_along
    }

    /// The line's length in meters.
    #[inline]
    pub fn length_m(&self) -> f64 {
        self.along.last().copied().unwrap_or(0.0)
    }

    /// The point `along_m` meters along the line (clamped to the line).
    pub fn point_at(&self, along_m: f64) -> Option<(f64, f64)> {
        let (&first, &last) = (self.points.first()?, self.points.last()?);
        if along_m <= 0.0 {
            return Some(first);
        }
        let i = self.along.partition_point(|&a| a <= along_m);
        if i >= self.points.len() {
            return Some(last);
        }
        let (a0, a1) = (self.along[i - 1], self.along[i]);
        let t = if a1 > a0 {
            (along_m - a0) / (a1 - a0)
        } else {
            0.0
        };
        let (p0, p1) = (self.points[i - 1], self.points[i]);
        Some((p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t))
    }

    /// The nearest point to `p` on the part of the line between `lo_m` and `hi_m`
    /// meters along it (clamped to the line).
    /// Returns `None` if the window is empty or the line has fewer than two points.
    ///
    /// Restricting the window is what keeps loops and out-and-back shapes from projecting a
    /// point onto the wrong pass. Where passes still overlap inside the window (a turnaround
    /// between two stops), projections within [`NEAR_TIE_M`] of the nearest are near ties,
    /// and the one closest to `prefer_m` meters along wins: a vehicle's previous place, so the
    /// curve stays continuous rather than following float noise.
    ///
    /// # Performance
    ///
    /// Binary search to the window's first segment, then linear in the segments it covers.
    pub fn project(
        &self,
        p: (f64, f64),
        lo_m: f64,
        hi_m: f64,
        prefer_m: f64,
    ) -> Option<Projection> {
        let lo = lo_m.max(0.0);
        let hi = hi_m.min(self.length_m());
        if self.points.len() < 2 || hi < lo {
            return None;
        }
        // The local frame: meters east and north of `p`.
        let kx = METERS_PER_DEGREE * p.1.to_radians().cos();
        let local =
            |q: (f64, f64)| coord! { x: (q.0 - p.0) * kx, y: (q.1 - p.1) * METERS_PER_DEGREE };
        let origin = Point::new(0.0, 0.0);
        let first = self.along.partition_point(|&a| a <= lo).saturating_sub(1);
        let mut candidates: Vec<Projection> = Vec::new();
        for i in first..self.points.len() - 1 {
            let (a0, a1) = (self.along[i], self.along[i + 1]);
            if a0 > hi {
                break;
            }
            let seg_len = a1 - a0;
            // The part of this segment inside the window, as fractions of it.
            let (t_lo, t_hi) = if seg_len > 0.0 {
                (
                    ((lo - a0) / seg_len).clamp(0.0, 1.0),
                    ((hi - a0) / seg_len).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0)
            };
            let (c0, c1) = (local(self.points[i]), local(self.points[i + 1]));
            let line = Line::new(c0, c1);
            let t = line
                .line_locate_point(&origin)
                .unwrap_or(0.0)
                .clamp(t_lo, t_hi);
            let x = c0.x + (c1.x - c0.x) * t;
            let y = c0.y + (c1.y - c0.y) * t;
            candidates.push(Projection {
                along_m: a0 + seg_len * t,
                offset_m: x.hypot(y),
            });
        }
        let nearest = candidates
            .iter()
            .map(|c| c.offset_m)
            .min_by(f64::total_cmp)?;
        candidates
            .into_iter()
            .filter(|c| c.offset_m <= nearest + NEAR_TIE_M)
            .min_by(|a, b| {
                (a.along_m - prefer_m)
                    .abs()
                    .total_cmp(&(b.along_m - prefer_m).abs())
            })
    }
}

/// How much farther than the nearest projection another may be and still count as a tie,
/// in meters: well under GPS noise, well over float noise.
pub const NEAR_TIE_M: f64 = 2.0;

#[cfg(test)]
mod tests {
    use super::*;

    /// About 111 m of latitude per 0.001 degree.
    const STEP: f64 = 0.001;

    #[test]
    fn distance_one_degree_of_latitude() {
        let d = distance_m((-122.3, 47.0), (-122.3, 48.0));
        assert!((d - 111_195.0).abs() < 5.0, "{d}");
    }

    #[test]
    fn densify_bounds_spacing_and_maps_source_points() {
        let line = [(-122.3, 47.6), (-122.3, 47.6), (-122.3, 47.6 + STEP)];
        let pl = Polyline::densified(&line, 20.0, 0.5);
        // 111 m becomes 6 steps of about 18.5 m, plus the start.
        assert_eq!(pl.points().len(), 7);
        assert!(
            pl.points()
                .windows(2)
                .all(|w| distance_m(w[0], w[1]) <= 20.0)
        );
        let total = distance_m(line[0], line[2]);
        assert!((pl.length_m() - total).abs() < 1e-6);
        // The duplicate maps to where the point it duplicates is.
        assert_eq!(pl.source_along().len(), 3);
        assert!(pl.source_along()[1].abs() < 1e-9);
        assert!((pl.source_along()[2] - total).abs() < 1e-6);
    }

    #[test]
    fn densified_len_counts_what_densifying_makes() {
        let lines: [&[(f64, f64)]; 5] = [
            &[],
            &[(1.0, 2.0)],
            // Near-duplicates (0.2 m and 0.4 m from the first point) are dropped, each measured
            // from the last point kept; the third (0.7 m) is kept.
            &[
                (0.0, 0.0),
                (0.0, 0.000_002),
                (0.0, 0.000_004),
                (0.0, 0.000_006),
                (0.0, STEP),
            ],
            // Out and back, and a repeated end.
            &[(0.0, 0.0), (0.0, STEP), (0.0, 0.0), (0.0, 0.0)],
            // A stray point 1,100 km away, and back.
            &[(-122.3, 47.6), (-122.3, 57.6), (-122.3, 47.6 + STEP)],
        ];
        for line in lines {
            for (max, min) in [(20.0, 0.5), (5.0, 0.5), (1_000.0, 0.0)] {
                assert_eq!(
                    Polyline::densified_len(line, max, min),
                    Polyline::densified(line, max, min).points().len(),
                    "{line:?} at {max} m and {min} m"
                );
            }
        }
    }

    #[test]
    fn densify_empty_and_single() {
        assert_eq!(Polyline::densified(&[], 20.0, 0.5).points().len(), 0);
        let one = Polyline::densified(&[(1.0, 2.0)], 20.0, 0.5);
        assert_eq!(one.points().len(), 1);
        assert_eq!(one.project((1.0, 2.0), 0.0, 10.0, 0.0), None);
    }

    #[test]
    fn point_at_interpolates_and_clamps() {
        let pl = Polyline::densified(&[(0.0, 0.0), (0.0, STEP)], 1000.0, 0.5);
        let mid = pl.point_at(pl.length_m() / 2.0).unwrap();
        assert!((mid.1 - STEP / 2.0).abs() < 1e-12);
        assert_eq!(pl.point_at(-5.0), Some((0.0, 0.0)));
        assert_eq!(pl.point_at(1e9), Some((0.0, STEP)));
    }

    #[test]
    fn project_beside_the_line() {
        // A north-south line; a point 10 m east of its middle.
        let pl = Polyline::densified(&[(-122.3, 47.6), (-122.3, 47.6 + STEP)], 20.0, 0.5);
        let east = 10.0 / (METERS_PER_DEGREE * 47.6005_f64.to_radians().cos());
        let p = (-122.3 + east, 47.6 + STEP / 2.0);
        let proj = pl.project(p, 0.0, pl.length_m(), 0.0).unwrap();
        assert!((proj.offset_m - 10.0).abs() < 0.05, "{proj:?}");
        assert!(
            (proj.along_m - pl.length_m() / 2.0).abs() < 0.05,
            "{proj:?}"
        );
    }

    #[test]
    fn project_respects_the_window_on_an_out_and_back() {
        // North 111 m, then back south along the same street.
        let pl = Polyline::densified(&[(0.0, 0.0), (0.0, STEP), (0.0, 0.0)], 20.0, 0.5);
        let half = pl.length_m() / 2.0;
        let p = (0.0, STEP * 0.25);
        let out = pl.project(p, 0.0, half, 0.0).unwrap();
        let back = pl.project(p, half, pl.length_m(), half).unwrap();
        assert!((out.along_m - half * 0.25).abs() < 0.5, "{out:?}");
        assert!((back.along_m - half * 1.75).abs() < 0.5, "{back:?}");
        assert!(out.offset_m < 0.01 && back.offset_m < 0.01);
    }

    #[test]
    fn project_clamps_to_a_window_inside_a_segment() {
        let pl = Polyline::densified(&[(0.0, 0.0), (0.0, STEP)], 1000.0, 0.5);
        // The point is at the far end, but the window stops at 50 m.
        let proj = pl.project((0.0, STEP), 0.0, 50.0, 0.0).unwrap();
        assert!((proj.along_m - 50.0).abs() < 1e-6, "{proj:?}");
        assert!(
            (proj.offset_m - (pl.length_m() - 50.0)).abs() < 0.1,
            "{proj:?}"
        );
        assert_eq!(pl.project((0.0, 0.0), 80.0, 20.0, 0.0), None);
    }

    #[test]
    fn overlapping_passes_prefer_the_given_place() {
        // North and straight back: both passes are under the point.
        let pl = Polyline::densified(&[(0.0, 0.0), (0.0, STEP), (0.0, 0.0)], 20.0, 0.5);
        let len = pl.length_m();
        let p = (0.0, STEP * 0.9);
        let early = pl.project(p, 0.0, len, 0.0).unwrap();
        let late = pl.project(p, 0.0, len, len).unwrap();
        assert!((early.along_m - len * 0.45).abs() < 0.5, "{early:?}");
        assert!((late.along_m - len * 0.55).abs() < 0.5, "{late:?}");
        // A clearly nearer pass wins regardless of preference.
        let east = 0.0001;
        let skew = Polyline::densified(
            &[(0.0, 0.0), (0.0, STEP), (east, STEP), (east, 0.0)],
            20.0,
            0.5,
        );
        let near = skew.project((0.0, STEP * 0.5), 0.0, skew.length_m(), skew.length_m());
        assert!(near.unwrap().along_m < skew.length_m() / 3.0);
    }
}
