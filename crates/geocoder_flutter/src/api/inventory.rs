//! A bounded inventory of selectable POIs for Explore. Dart supplies a complete
//! window of downloaded z14 tiles. No SQLite or network access in this library.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use airmail::explore::search::{self, Candidate};
use airmail::explore::{OsmQuery, Predicate, filters, rank::TILE_VERSION_KEY};
use flutter_rust_bridge::frb;
use geo::{Geometry, Point};

use super::extract::GeocoderTile;
use crate::extract::{ExtractedFeature, SourceLayer, TileKey, extract_layers};

/// Retain vocabulary inputs and the tile version. Avoid sending names, addresses,
/// contact information or IDs across the bridge. Subclass supports older tiles
/// whose kind needs recovering via Cardinal's existing kind registry.
static INPUTS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    fn collect(query: &OsmQuery, keys: &mut HashSet<&'static str>) {
        match query {
            OsmQuery::Term(Predicate::Exact(tag)) => {
                keys.insert(tag.key);
            }
            OsmQuery::Term(Predicate::Missing { missing }) => {
                keys.insert(missing);
            }
            OsmQuery::Term(Predicate::Hours { .. }) => {
                keys.insert("opening_hours");
            }
            OsmQuery::All(parts) | OsmQuery::Any(parts) => {
                for part in parts {
                    collect(part, keys);
                }
            }
        }
    }
    let mut keys = HashSet::new();
    for filter in filters() {
        collect(&filter.osm, &mut keys);
    }
    keys
});

struct Place {
    id: u64,
    center: Point,
    tile: TileKey,
    feature: ExtractedFeature,
}

/// One downloaded viewport, decoded once for refinements and result searches.
/// The caller checks that every requested tile was available before opening it.
#[frb(opaque)]
pub struct ExploreWindow {
    places: Vec<Place>,
    center: Point,
    legacy: bool,
}

/// A selected feature, with the same properties a POI tap would read.
pub struct ExploreMatch {
    pub id: u64,
    pub x: u32,
    pub y: u32,
    pub lon: f64,
    pub lat: f64,
    pub layer: String,
    pub properties: HashMap<String, String>,
}

fn valid(x: f64, y: f64) -> bool {
    (-180.0..=180.).contains(&x) && (-90.0..=90.).contains(&y)
}

impl ExploreWindow {
    /// Bounds are geographic degrees. West > east crosses the antimeridian.
    pub fn decode(
        tiles: Vec<GeocoderTile>,
        west: f64,
        south: f64,
        east: f64,
        north: f64,
    ) -> Option<Self> {
        if tiles.is_empty()
            || !valid(west, south)
            || !valid(east, north)
            || south >= north
            || west == east
        {
            return None;
        }
        let mut seen = HashSet::new();
        let mut places = Vec::new();
        let mut legacy = false;
        for GeocoderTile { z, x, y, data } in tiles {
            if z != 14 || x >= (1 << z) || y >= (1 << z) || data.is_empty() {
                return None;
            }
            let key = TileKey { z, x, y };
            let tile = extract_layers(key, &data, |layer| {
                matches!(layer, SourceLayer::Poi | SourceLayer::Geocoder)
            })
            .ok()?;
            for feature in tile.points {
                let Some(id) = feature.id else { continue };
                let Geometry::Point(p) = feature.geometry else {
                    continue;
                };
                let within = if west <= east {
                    (west..=east).contains(&p.x())
                } else {
                    p.x() >= west || p.x() <= east
                };
                if !within || !(south..=north).contains(&p.y()) {
                    continue;
                }
                if feature.tag(TILE_VERSION_KEY) != Some("1") {
                    legacy = true;
                    // Older geocoder features carry only one defining tag.
                    if feature.layer == SourceLayer::Geocoder {
                        continue;
                    }
                } else if !feature
                    .tags
                    .iter()
                    .any(|(k, _)| INPUTS.contains(k.as_str()))
                {
                    // Absence predicates always have a positive anchor.
                    continue;
                }
                if !seen.insert(id) {
                    continue;
                }
                if places.len() >= 4096 {
                    return None;
                }
                places.push(Place {
                    id,
                    center: p,
                    tile: key,
                    feature,
                });
            }
        }
        Some(Self {
            places,
            center: Point::from(search::midpoint([west, south, east, north])),
            legacy,
        })
    }

    /// Only the vocabulary columns are needed to suggest refinements.
    pub fn inventory(&self) -> Vec<HashMap<String, String>> {
        self.places
            .iter()
            .map(|p| {
                let versioned = p.feature.tag(TILE_VERSION_KEY).is_some();
                p.feature
                    .tags
                    .iter()
                    .filter(|(k, _)| {
                        INPUTS.contains(k.as_str())
                            || k == TILE_VERSION_KEY
                            || (!versioned && k == "subclass")
                    })
                    .cloned()
                    .collect()
            })
            .collect()
    }

    /// None means an unsupported tile version or an invalid request. Empty
    /// means the complete viewport really has no matches.
    pub fn search(
        &self,
        chips: Vec<String>,
        focus: Option<Vec<f64>>,
        limit: usize,
    ) -> Option<Vec<ExploreMatch>> {
        if self.legacy || !(1..=16).contains(&chips.len()) || !(1..=50).contains(&limit) {
            return None;
        }
        let focus = match focus.as_deref() {
            Some(&[lon, lat]) if valid(lon, lat) => Point::new(lon, lat),
            None => self.center,
            _ => return None,
        };
        let query = OsmQuery::All(
            super::explore::parse_chips(&chips)?
                .iter()
                .map(|chip| chip.to_osm())
                .collect(),
        );
        let candidates = self.places.iter().map(|p| Candidate {
            id: p.id,
            center: p.center,
            tags: &p.feature.tags,
        });
        Some(
            search::nearest(&query, candidates, focus, limit)
                .into_iter()
                .map(|i| self.places[i].result())
                .collect(),
        )
    }
}

impl Place {
    fn result(&self) -> ExploreMatch {
        let f = &self.feature;
        let properties = f
            .names
            .iter()
            .chain(&f.address)
            .chain(&f.tags)
            .map(|(k, v)| {
                // The map's placeFromPoi reserves indoor for the style flag.
                let key = if k == "indoor" { "cardinal:indoor" } else { k };
                (key.to_owned(), v.clone())
            })
            .chain(
                f.admins
                    .iter()
                    .map(|(k, id)| (format!("cardinal:admin:{k}"), id.to_string())),
            )
            .collect();
        ExploreMatch {
            id: self.id,
            x: self.tile.x,
            y: self.tile.y,
            lon: self.center.x(),
            lat: self.center.y(),
            layer: f.layer.name().to_owned(),
            properties,
        }
    }
}

/// Decode on the native worker pool. None means the inventory isn't reliable.
pub fn explore_inventory(
    tiles: Vec<GeocoderTile>,
    west: f64,
    south: f64,
    east: f64,
    north: f64,
) -> Option<Vec<HashMap<String, String>>> {
    Some(ExploreWindow::decode(tiles, west, south, east, north)?.inventory())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planetiler_preserves_every_vocabulary_input() {
        let keys =
            include_str!("../../../../planetiler-openmaptiles/src/main/resources/explore-v1.txt");
        assert_eq!(keys.lines().collect::<HashSet<_>>(), *INPUTS);
    }

    fn tile() -> GeocoderTile {
        GeocoderTile {
            z: 14,
            x: 2624,
            y: 5721,
            data: include_bytes!("../../fixtures/explore-v1.mlt.gz").to_vec(),
        }
    }

    #[test]
    fn search_filters_before_limiting_and_hydrates_both_layers() {
        let window = ExploreWindow::decode(vec![tile(), tile()], -123., 47., -122., 48.).unwrap();
        let focus = Some(vec![-122.326, 47.613]);
        let hits = window
            .search(
                vec!["fast_food | coffee".into(), "takeout".into()],
                focus,
                1,
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, 102); // nearest explicitly says no takeaway
        let hits = window
            .search(vec!["thai".into(), "open_24_hours".into()], None, 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit.id, 101);
        assert_eq!(hit.properties["name"], "One");
        assert_eq!(hit.properties["cardinal:indoor"], "no");
        assert_eq!(hit.properties["contact:phone"], "123");
        assert_eq!(hit.properties["cardinal:version"], "1");
        let hits = window.search(vec!["lit".into()], None, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, 103);
        assert_eq!(hits[0].layer, "geocoder");
        assert_eq!(hits[0].properties["cardinal:version"], "3");
    }

    #[test]
    fn bounds_order_and_invalid_requests() {
        let window = ExploreWindow::decode(vec![tile()], 179., 47., -122., 48.).unwrap();
        let query = vec!["fast_food".into()];
        for (x, y, first) in [(-122.326, 47.613, 101), (-122.325, 47.614, 102)] {
            let hits = window.search(query.clone(), Some(vec![x, y]), 10).unwrap();
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].id, first);
        }
        assert!(
            window
                .search(vec!["museum".into()], None, 1)
                .unwrap()
                .is_empty()
        );
        assert!(window.search(vec![], None, 1).is_none());
        assert!(
            window
                .search(vec!["unknown_chip".into()], None, 1)
                .is_none()
        );
        assert!(
            window
                .search(query.clone(), Some(vec![0., f64::NAN]), 1)
                .is_none()
        );
        assert!(window.search(query.clone(), None, 51).is_none());
        let narrow = ExploreWindow::decode(vec![tile()], -123., 47., -122., 47.6135).unwrap();
        assert_eq!(narrow.search(query.clone(), None, 10).unwrap().len(), 1);
        for tiles in [vec![seattle()], vec![tile(), seattle()]] {
            let legacy = ExploreWindow::decode(tiles, -123., 47., -122., 48.).unwrap();
            assert!(legacy.search(query.clone(), None, 10).is_none());
        }
    }

    #[test]
    fn planetiler_mlt_preserves_answers_and_absence_in_both_layers() {
        // The fourth node in fixtures/explore-v1.opl has no vocabulary keys.
        let rows = explore_inventory(vec![tile(), tile()], -123., 47., -122., 48.).unwrap();
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(row[TILE_VERSION_KEY], "1");
            assert!(!row.contains_key("name") && !row.contains_key("contact:phone"));
            assert!(!row.contains_key("subclass") && !row.contains_key("cardinal:version"));
        }
        let one = rows.iter().find(|p| p.contains_key("cuisine")).unwrap();
        assert_eq!(one["cuisine"], "thai;chinese");
        assert_eq!(one["diet:vegan"], "only");
        assert_eq!(one["indoor"], "no");
        assert_eq!(one["opening_hours"], "24/7");
        assert_eq!(one["takeaway"], "no");
        let two = rows
            .iter()
            .find(|p| p.contains_key("outdoor_seating"))
            .unwrap();
        assert_eq!(two["indoor"], "yes");
        assert!(!two.contains_key("takeaway"));
        let tower = rows.iter().find(|p| p.contains_key("man_made")).unwrap();
        assert_eq!(tower["lit"], "yes");
        assert_eq!(tower["location"], "outdoor");
        assert!(!tower.contains_key("indoor"));
    }

    fn seattle() -> GeocoderTile {
        GeocoderTile {
            z: 14,
            x: 2629,
            y: 5697,
            data: include_bytes!("../../fixtures/14-2629-5697.mlt.gz").to_vec(),
        }
    }

    #[test]
    fn bounds_ids_and_vocabulary_keys() {
        let read = |tiles| explore_inventory(tiles, -123., 47., -122., 48.).unwrap();
        let pois = read(vec![seattle()]);
        assert!(pois.len() > 10);
        assert_eq!(pois, read(vec![seattle(), seattle()]));
        assert!(pois.iter().any(|p| p.contains_key("subclass")));
        assert!(pois.iter().all(|p| {
            !p.contains_key("indoor") && !p.contains_key("name") && !p.contains_key("phone")
        }));
        let outside = explore_inventory(vec![seattle()], -123., 47., -122., 47.1);
        assert_eq!(outside, Some(vec![]));
        let wrapped = explore_inventory(vec![seattle()], 179., 47., -122., 48.);
        assert_eq!(wrapped, Some(pois));
    }

    #[test]
    fn a_bad_tile_invalidates_the_whole_batch() {
        let mut bad = seattle();
        bad.data.truncate(12);
        assert!(explore_inventory(vec![seattle(), bad], -123., 47., -122., 48.).is_none());
    }
}
