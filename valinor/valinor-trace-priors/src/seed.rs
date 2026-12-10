//! The seed: values for curve regions from an existing speed profile (the bus-based priors),
//! the parent at the top of the hierarchy until users' driving outweighs it.
//!
//! At the start there is no users' driving, so curve regions take the bus-based priors
//! ("Where the first values come from"). A seed is any speed profile file:
//!
//! - **A grid** (version 4): its curves and its curve regions' values, as they are. Its cells
//!   are left out: the seed is a parent of regions, and tiles learn from users' driving.
//! - **Polygon regions** (versions 1 to 2, as `valinor-traffic speed-profile` writes them):
//!   each curve region with tiles inside a polygon (a tile whose centre takes the polygon's
//!   values in full, not in its taper) takes the polygon's hourly time factors, averaged over
//!   those tiles, converted to a curve and values by [`fit_hourly`].
//!
//! Where a file has both, its grid wins, as it does in costing. Of several seed files, the first
//! that covers a curve region and class group wins.
//!
//! # From hourly factors to a curve and values
//!
//! A polygon's row has a time factor for every hour of the week, by class. [`fit_hourly`] fits
//! the model to them as the job fits users' hours, with every hour weighted alike: per class
//! group, the rank-1 shape fit over the group's classes gives the curve (normalised to 0 and 1
//! per period), and each class's level and depths are its least squares fit on that curve, with
//! no parent. A class the file keeps at its default has factors of 1: level 1, depths 0.
//! The model can't hold every hourly table (it has three depths and one curve per group), so
//! the seed is the closest the grid can say, not the table itself.

use std::collections::BTreeMap;

use valhalla_graphtile::RoadClass as TileClass;
use valinor_sif::speed_profile::{MAX_DEPTH, Row, SpeedProfile, TIME_FACTOR_RANGE};
use valinor_trace_report::cell::{CURVE_REGION_COUNT, TILE_COLUMNS};
use valinor_trace_report::{ClassGroup, CurveRegion, RoadClass, TileId};

use crate::model::{HOURS, HourObs, Prior, curve_of, fit_unit, shape_fit};

/// Seed values for curve regions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seed {
    pub curves: BTreeMap<(CurveRegion, ClassGroup), [f64; HOURS]>,
    pub values: BTreeMap<(CurveRegion, RoadClass), Prior>,
}

impl Seed {
    /// The seed of several files, the first covering a region and group winning.
    #[must_use]
    pub fn of_profiles(profiles: &[SpeedProfile]) -> Self {
        let mut seed = Self::default();
        for p in profiles {
            seed.add_missing(&Self::of_profile(p));
        }
        seed
    }

    /// Adds another seed's regions and groups that this one lacks.
    fn add_missing(&mut self, other: &Self) {
        for (&(region, group), curve) in &other.curves {
            if self.curves.contains_key(&(region, group)) {
                continue;
            }
            self.curves.insert((region, group), *curve);
            for &class in group.classes() {
                if let Some(v) = other.values.get(&(region, class)) {
                    self.values.insert((region, class), *v);
                }
            }
        }
    }

    /// The seed of one file: its grid, then its polygons where the grid doesn't cover.
    #[must_use]
    pub fn of_profile(profile: &SpeedProfile) -> Self {
        let mut seed = Self::default();
        if let Some(grid) = profile.grid() {
            for id in 0..CURVE_REGION_COUNT {
                let Ok(region) = CurveRegion::try_new(id) else {
                    continue;
                };
                for group in ClassGroup::ALL {
                    let Some(curve) = grid.curve(region, group) else {
                        continue;
                    };
                    seed.curves.insert((region, group), *curve.values());
                    for &class in group.classes() {
                        if let Some(v) = grid.region_values(region, class) {
                            let d = v.depths();
                            seed.values.insert(
                                (region, class),
                                Prior {
                                    level: v.level(),
                                    depths: [d.weekday_am, d.weekday_pm, d.weekend],
                                },
                            );
                        }
                    }
                }
            }
        }
        if profile.region_names().next().is_some() {
            seed.add_missing(&polygon_seed(profile));
        }
        seed
    }
}

/// The hourly time factor a profile's polygons give a class at a point: the mean over the hour,
/// from the speed ratio at a quarter past and a quarter to (exact for version 2's pace, which is
/// linear between hour centres; close for version 1's).
fn hourly_factor(profile: &SpeedProfile, class: RoadClass, lon: f64, lat: f64, hour: usize) -> f64 {
    let row = Row::from(TileClass::from(class));
    let start = u32::try_from(hour * 3600).unwrap_or(0);
    let at = |s: u32| 1.0 / f64::from(profile.ratio(row, lon, lat, Some(start + s)));
    f64::midpoint(at(900), at(2700))
}

/// Every curve region with tiles inside a polygon, and its profiled classes' mean hourly
/// factors there.
///
/// A class a polygon keeps at its default (`keep_default`) says nothing about its traffic, so
/// it isn't seeded: its parent stays the global value, and a class group with no profiled class
/// isn't seeded at all (the file then leaves it to the polygon, as costing would).
fn polygon_seed(profile: &SpeedProfile) -> Seed {
    let mut seed = Seed::default();
    for id in 0..CURVE_REGION_COUNT {
        let Ok(region) = CurveRegion::try_new(id) else {
            continue;
        };
        let mut tables: BTreeMap<RoadClass, [f64; HOURS]> = BTreeMap::new();
        for class in RoadClass::ALL {
            let inside = interior_tiles(profile, region, Row::from(TileClass::from(class)));
            if inside.is_empty() {
                continue;
            }
            #[expect(clippy::cast_precision_loss, reason = "at most 256 tiles")]
            let n = inside.len() as f64;
            let hours: [f64; HOURS] = core::array::from_fn(|h| {
                inside
                    .iter()
                    .map(|&(lon, lat)| hourly_factor(profile, class, lon, lat, h))
                    .sum::<f64>()
                    / n
            });
            tables.insert(class, hours);
        }
        for group in ClassGroup::ALL {
            if !group.classes().iter().any(|c| tables.contains_key(c)) {
                continue;
            }
            let (curve, values) = fit_hourly(group, &tables);
            seed.curves.insert((region, group), curve);
            for (class, v) in values {
                seed.values.insert((region, class), v);
            }
        }
    }
    seed
}

/// The centres of a curve region's tiles where some polygon profiles a row in full (not in its
/// taper).
fn interior_tiles(profile: &SpeedProfile, region: CurveRegion, row: Row) -> Vec<(f64, f64)> {
    const SIDE: u32 = 16;
    let (row0, col0) = (
        u32::from(region.row()) * SIDE,
        u32::from(region.column()) * SIDE,
    );
    let mut inside = Vec::new();
    for tile_row in row0..row0 + SIDE {
        for col in col0..(col0 + SIDE).min(TILE_COLUMNS) {
            let Some(tile) = TileId::from_row_column(tile_row, col) else {
                continue;
            };
            let (lon, lat) = tile.bounds().centre();
            if profile.weight(row, lon, lat) >= 1.0 {
                inside.push((lon, lat));
            }
        }
    }
    inside
}

/// A class group's curve and its classes' values from hourly time factors (see the module
/// documentation), every hour weighted alike.
#[must_use]
pub fn fit_hourly(
    group: ClassGroup,
    tables: &BTreeMap<RoadClass, [f64; HOURS]>,
) -> ([f64; HOURS], Vec<(RoadClass, Prior)>) {
    let obs: Vec<(RoadClass, Vec<HourObs>)> = group
        .classes()
        .iter()
        .filter_map(|c| tables.get(c).map(|t| (*c, t)))
        .map(|(class, table)| {
            let hours = table
                .iter()
                .enumerate()
                .map(|(h, &ratio)| HourObs {
                    hour: u8::try_from(h).unwrap_or(0),
                    ratio,
                    km: 1.0,
                })
                .collect();
            (class, hours)
        })
        .collect();
    let refs: Vec<&[HourObs]> = obs.iter().map(|(_, o)| o.as_slice()).collect();
    let curve = curve_of(&shape_fit(&refs), None, 0.0);
    let values = obs
        .iter()
        .map(|(class, o)| {
            let fitted = fit_unit(o, &curve, &Prior::FREE, 0.0, 0.0);
            (*class, fitted.prior.clamped(TIME_FACTOR_RANGE.1, MAX_DEPTH))
        })
        .collect();
    (curve, values)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::tests::planted_curve;

    #[test]
    fn hourly_tables_of_the_model_are_recovered() {
        let curve = planted_curve();
        let truth = [
            (
                RoadClass::Primary,
                Prior {
                    level: 1.4,
                    depths: [0.3, 0.5, 0.2],
                },
            ),
            (
                RoadClass::Secondary,
                Prior {
                    level: 1.5,
                    depths: [0.2, 0.3, 0.1],
                },
            ),
            (RoadClass::Tertiary, Prior::FREE),
        ];
        let tables: BTreeMap<RoadClass, [f64; HOURS]> = truth
            .iter()
            .map(|(c, p)| (*c, core::array::from_fn(|t| p.ratio(&curve, t))))
            .collect();
        let (got, values) = fit_hourly(ClassGroup::Arterial, &tables);
        for t in 0..HOURS {
            assert!((got[t] - curve[t]).abs() < 0.02, "hour {t}");
        }
        for ((class, want), (c, v)) in truth.iter().zip(&values) {
            assert_eq!(class, c);
            assert!((v.level - want.level).abs() < 0.01, "{c}: {v:?}");
            for p in 0..3 {
                assert!((v.depths[p] - want.depths[p]).abs() < 0.03, "{c}: {v:?}");
            }
        }
    }

    /// A version 2 profile of one polygon around Seattle, its primary class slow at 17:00 on
    /// weekdays, every other class at its default.
    pub(crate) fn v2_seattle() -> SpeedProfile {
        let hourly = |pm: f64| {
            let day: Vec<f64> = (0..24).map(|h| if h == 17 { pm } else { 1.2 }).collect();
            serde_json::json!({
                "kind": "hourly", "weekday": day, "saturday": vec![1.2; 24],
                "sunday": vec![1.2; 24], "untimed": 1.3, "free_flow": 1.2
            })
        };
        let json = serde_json::json!({
            "format": "valinor_speed_profile",
            "version": 2,
            "regions": [{
                "name": "seattle",
                "area": {"type": "Polygon", "coordinates": [[
                    [-122.6, 47.3], [-122.0, 47.3], [-122.0, 47.9], [-122.6, 47.9], [-122.6, 47.3]
                ]]},
                "taper_m": 10000,
                "classes": {"primary": hourly(1.8)},
                "keep_default": ["motorway", "trunk", "secondary", "tertiary", "unclassified",
                                 "residential", "service_other", "motorway_ramp"]
            }]
        });
        SpeedProfile::from_json(&json.to_string()).expect("a valid profile")
    }

    #[test]
    fn a_polygon_seeds_its_curve_region() {
        let seed = Seed::of_profile(&v2_seattle());
        let seattle = TileId::containing(-122.33, 47.6)
            .expect("on the grid")
            .curve_region();
        // Only primary roads are profiled: only arterials are seeded, and of them only primary.
        assert_eq!(
            seed.curves.keys().copied().collect::<Vec<_>>(),
            [(seattle, ClassGroup::Arterial)]
        );
        assert_eq!(
            seed.values.keys().copied().collect::<Vec<_>>(),
            [(seattle, RoadClass::Primary)]
        );
        let primary = seed.values[&(seattle, RoadClass::Primary)];
        assert!((primary.level - 1.2).abs() < 0.01, "{primary:?}");
        // Weekday 17:00 at 1.8 over 1.2: the PM depth is 0.5, the peak at 17:00.
        assert!((primary.depths[1] - 0.5).abs() < 0.01, "{primary:?}");
        assert!(primary.depths[0].abs() < 0.01 && primary.depths[2].abs() < 0.01);
        let curve = seed.curves[&(seattle, ClassGroup::Arterial)];
        assert!((curve[24 + 17] - 1.0).abs() < 1e-9);
        // A grid of the seed (with the free classes a grid must hold), read back as a seed, has
        // the same curve and values, and wins over the polygon after it.
        let mut b = valinor_sif::speed_profile::Grid::builder();
        for (&(region, group), curve) in &seed.curves {
            b.insert_curve(
                region,
                group,
                valinor_sif::speed_profile::Curve::new(curve).expect("a curve"),
            )
            .expect("new");
        }
        for &(region, group) in seed.curves.keys() {
            for &class in group.classes() {
                let v = seed
                    .values
                    .get(&(region, class))
                    .copied()
                    .unwrap_or(Prior::FREE);
                b.insert_region_values(
                    region,
                    class,
                    valinor_sif::speed_profile::Values::new(
                        v.level,
                        valinor_sif::speed_profile::PeriodValues {
                            weekday_am: v.depths[0],
                            weekday_pm: v.depths[1],
                            weekend: v.depths[2],
                        },
                    )
                    .expect("values"),
                )
                .expect("new");
            }
        }
        let grid = SpeedProfile::from_grid(
            "2026-11-29".parse().expect("date"),
            None,
            None,
            b.build().expect("a grid"),
        );
        let back = Seed::of_profiles(&[grid, v2_seattle()]);
        assert_eq!(back.curves, seed.curves);
        assert_eq!(back.values[&(seattle, RoadClass::Primary)], primary);
        assert_eq!(back.values[&(seattle, RoadClass::Tertiary)], Prior::FREE);
    }
}
