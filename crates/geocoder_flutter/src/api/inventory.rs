//! A bounded inventory of selectable POIs for Explore. Dart supplies a complete
//! window of downloaded z14 tiles. No SQLite or network access in this library.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use airmail::explore::{OsmQuery, Predicate, filters};
use geo::Geometry;

use super::extract::GeocoderTile;
use crate::extract::{SourceLayer, TileKey, extract_layers};

/// Retain only vocabulary inputs. In particular, don't shuttle names, addresses,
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
    let mut keys = HashSet::from(["subclass"]);
    for filter in filters() {
        collect(&filter.osm, &mut keys);
    }
    // The tile style's indoor flag is derived, not the original OSM tag.
    keys.remove("indoor");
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
        let tile = extract_layers(TileKey { z, x, y }, &data, |l| l == SourceLayer::Poi).ok()?;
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
            if !within || !(south..=north).contains(&p.y()) || !seen.insert(id) {
                continue;
            }
            if places.len() >= 4096 {
                return None;
            }
            places.push(
                feature
                    .tags
                    .into_iter()
                    .filter(|(k, _)| INPUTS.contains(k.as_str()))
                    .collect(),
            );
        }
    }
    Some(places)
}

#[cfg(test)]
mod tests {
    use super::*;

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
