//! A bounded inventory of selectable POIs for Explore. Dart supplies a complete
//! window of downloaded z14 tiles. No SQLite or network access in this library.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use airmail::explore::{OsmQuery, Predicate, filters, rank::TILE_VERSION_KEY};
use geo::Geometry;

use super::extract::GeocoderTile;
use crate::extract::{SourceLayer, TileKey, extract_layers};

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

/// Decode on the native worker pool. None means the inventory isn't reliable.
/// Bounds are geographic degrees. West > east crosses the antimeridian.
pub fn explore_inventory(
    tiles: Vec<GeocoderTile>,
    west: f64,
    south: f64,
    east: f64,
    north: f64,
) -> Option<Vec<HashMap<String, String>>> {
    if tiles.is_empty() || south >= north {
        return None;
    }
    let mut seen = HashSet::new();
    let mut places = Vec::new();
    for GeocoderTile { z, x, y, data } in tiles {
        if z != 14 || data.is_empty() {
            return None;
        }
        let tile = extract_layers(TileKey { z, x, y }, &data, |layer| {
            matches!(layer, SourceLayer::Poi | SourceLayer::Geocoder)
        })
        .ok()?;
        for feature in tile.points {
            let Some(id) = feature.id else { continue };
            let versioned = feature.tag(TILE_VERSION_KEY).is_some();
            // The old search-only layer kept just one defining tag. Its
            // omissions cannot be interpreted using even the legacy POI keys.
            if feature.layer == SourceLayer::Geocoder && !versioned {
                continue;
            }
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
            let tags: HashMap<_, _> = feature
                .tags
                .into_iter()
                .filter(|(k, _)| {
                    INPUTS.contains(k.as_str())
                        || k == TILE_VERSION_KEY
                        || (!versioned && k == "subclass")
                })
                .collect();
            // Absence predicates always have a positive anchor. A marker
            // alone cannot match any chip, so it shouldn't use the POI budget.
            if (versioned && tags.len() == 1) || !seen.insert(id) {
                continue;
            }
            if places.len() >= 4096 {
                return None;
            }
            places.push(tags);
        }
    }
    Some(places)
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

    #[test]
    fn planetiler_mlt_preserves_answers_and_absence_in_both_layers() {
        // The fourth node in fixtures/explore-v1.opl has no vocabulary keys.
        let tile = || GeocoderTile {
            z: 14,
            x: 2624,
            y: 5721,
            data: include_bytes!("../../fixtures/explore-v1.mlt.gz").to_vec(),
        };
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
