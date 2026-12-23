//! Keep OG in charge of text retrieval. Hydrate only candidates with
//! identities that the place endpoint can resolve from this same snapshot.
mod autocomplete;
mod caller;

use crate::{catalog::Catalog, explore::midpoint};
use airmail::{
    geometry,
    index::{SearchHit, SearchResults, indexed_tags},
    plan::Bias,
    poi::{Kind, OsmType, PlaceId, postcode_key},
};
use airmail_service::{
    api::{SearchParams, search_response},
    poi_status::PoiStatus,
};
use anyhow::{Result, ensure};
use geo::{Distance, Haversine, Point};
use open_geocode::{
    pack::Reader,
    record::ObjectType,
    search::{
        BoundingBox, DEFAULT_SEARCH_LIMIT, MAX_AUTOCOMPLETE_LIMIT, TextSearchHit,
        TextSearchOptions, TextSearcher,
    },
};
use rusqlite::Connection;
use serde_json::Value;
use std::{collections::HashSet, path::Path, sync::Arc};

pub struct Engine {
    pub catalog: Catalog,
    pub status: Option<PoiStatus>,
    pack: Arc<Reader>,
    callers: caller::Callers,
    searcher: TextSearcher,
    places: TextSearcher,
}

fn generation(dir: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(dir.join("pack/CURRENT"))?
        .trim()
        .to_owned())
}

impl Engine {
    pub fn open(dir: &Path, status: Option<&Path>) -> Result<Self> {
        let id = generation(dir)?;
        let pack = Arc::new(Reader::open(dir.join("pack"))?);
        let catalog = Catalog::load(dir, id)?;
        let searcher = TextSearcher::from_pack(Arc::clone(&pack))?;
        let places = searcher.places();
        ensure!(
            catalog.generation == generation(dir)?,
            "pack changed while opening"
        );
        Ok(Self {
            catalog,
            callers: caller::Callers::new(Arc::clone(&pack))?,
            pack,
            searcher,
            places,
            status: status.map(PoiStatus::open).transpose()?,
        })
    }

    fn hydrate(&self, db: &Connection, hit: &TextSearchHit) -> Result<Option<SearchHit>> {
        let r = &hit.record;
        let layer = r.layer.as_str();
        if layer == "postcode" {
            let country = if let Some((country, _)) =
                r.id.split_once(":postcode:")
                    .and_then(|(_, s)| s.split_once(':'))
            {
                country.to_owned()
            } else if let Some(p) = &r.point {
                let ids = self.catalog.areas.at(db, geo::Point::new(p.lon, p.lat))?;
                let Some(cc) = self.catalog.areas.country(db, &ids)? else {
                    return Ok(None);
                };
                cc
            } else {
                return Ok(None);
            };
            return self
                .catalog
                .lookup(db, &PlaceId::Postcode(postcode_key(&country, &r.name)));
        }
        if matches!(
            layer,
            "locality" | "neighbourhood" | "district" | "country" | "region"
        ) && let Some(p) = &r.point
        {
            let written = self.pack.records().names(hit.record_id)?;
            let names = written
                .iter()
                .map(String::as_str)
                .chain(self.pack.language_names(hit.record_id));
            if let Some(area) = self
                .catalog
                .areas
                .link(db, layer, names, (p.lon, p.lat).into())?
            {
                return Ok(Some(area));
            }
        }
        let (Some(ty), Some(id)) = (r.source.object_type, r.source.object_id) else {
            return Ok(None);
        };
        let ty = match ty {
            ObjectType::Node => OsmType::Node,
            ObjectType::Way => OsmType::Way,
            ObjectType::Relation => OsmType::Relation,
            ObjectType::Row => return Ok(None),
        };
        self.catalog.lookup(db, &PlaceId::Osm(ty, id))
    }

    fn candidates(&self, params: &SearchParams, rects: &[geo::Rect]) -> Result<Vec<TextSearchHit>> {
        let near = |focus| -> Result<Vec<TextSearchHit>> {
            if rects.is_empty() {
                return self.near(params, None, focus);
            }
            let mut hits = vec![];
            for b in rects {
                hits.extend(self.near(
                    params,
                    Some(BoundingBox {
                        min_lon: b.min().x,
                        min_lat: b.min().y,
                        max_lon: b.max().x,
                        max_lat: b.max().y,
                    }),
                    focus,
                )?);
            }
            // Recombine the two halves of a dateline-crossing hard
            // filter within each search before comparing their ranks.
            if rects.len() > 1 {
                hits.sort_by(|a, b| b.score.total_cmp(&a.score));
            }
            Ok(hits)
        };
        let center = params.viewport.map(midpoint);
        let Some((focus, center)) = params.focus.zip(center) else {
            return near(params.focus.or(center).or(params.location));
        };
        // Quantizing a small viewport and a fix often gives the same
        // point. Compare at OG coordinate precision, including at ±180°.
        if Haversine.distance(Point::from(focus), Point::from(center)) < 0.01 {
            return near(Some(focus));
        }
        let bias = Bias::for_map(params.viewport, params.focus).expect("both centers given");
        let (map, user) = rayon::join(|| near(Some(center)), || near(Some(focus)));
        Ok(merge(map?, user?, &bias))
    }

    fn near(
        &self,
        params: &SearchParams,
        bbox: Option<BoundingBox>,
        focus: Option<[f64; 2]>,
    ) -> Result<Vec<TextSearchHit>> {
        let filtered =
            !params.tags.is_empty() || params.within.is_some() || !params.kinds.is_empty();
        let options = TextSearchOptions {
            query: params.q.trim_start().into(),
            focus,
            countries: vec![],
            bbox,
            layer: match params.kinds.as_slice() {
                [Kind::Street] => Some("street".into()),
                [Kind::Address] => Some("address".into()),
                [Kind::Postcode] => Some("postcode".into()),
                _ => None,
            },
            limit: if params.prefix {
                if filtered {
                    MAX_AUTOCOMPLETE_LIMIT
                } else {
                    params
                        .limit
                        .clamp(DEFAULT_SEARCH_LIMIT, MAX_AUTOCOMPLETE_LIMIT)
                }
            } else if filtered {
                100
            } else {
                params.limit * 2
            },
        };
        if !params.prefix {
            return Ok(open_geocode::search::mix_suggestions(
                &options.query,
                self.searcher.search(&options)?,
                self.places.search(&options)?,
                options.limit,
            ));
        }
        self.autocomplete(&options)
    }

    pub fn search(&self, params: &SearchParams) -> Result<Value> {
        let rects = params.bbox.map(geometry::bbox_rects).unwrap_or_default();
        let candidates = self.candidates(params, &rects)?;
        let db = self.catalog.connection()?;
        let mut seen = HashSet::new();
        let mut hits = vec![];
        let mut matches = vec![];
        for candidate in candidates {
            if hits.len() == params.limit {
                break;
            }
            if !params.typos && candidate.features.edits > 0 {
                continue;
            }
            if !seen.insert(candidate.record.id.clone()) {
                continue;
            }
            let Some(mut hit) = self.hydrate(&db, &candidate)? else {
                continue;
            };
            if !params.kinds.is_empty() && !params.kinds.contains(&hit.kind) {
                continue;
            }
            if params.within.is_some_and(|id| !hit.admin_ids.contains(&id)) {
                continue;
            }
            if !rects.is_empty() && !geometry::intersects_any(&hit.geometry, &rects) {
                continue;
            }
            if !params.tags.is_empty() {
                let terms = indexed_tags(&hit.tags);
                if !params.tags.iter().all(|t| terms.contains(t)) {
                    continue;
                }
            }
            if let Some(area) = &hit.wof
                && !seen.insert(format!("wof:{}", area.id))
            {
                continue;
            }
            // A building or tenant can have an address record in OG and
            // a POI identity in the catalog. Preserve both for this result.
            let r = &candidate.record;
            if matches!(r.layer.as_str(), "address" | "interpolation")
                && let Some(street) = &r.address.street
            {
                matches.push((
                    hits.len(),
                    serde_json::json!({
                        "street": street,
                        "housenumber": r.address.housenumber,
                        "unit": r.address.unit,
                        "postcode": r.address.postcode,
                    }),
                ));
            }
            hit.score = candidate.score;
            hits.push(hit);
        }
        let admins = self
            .catalog
            .areas
            .summaries(&db, hits.iter().flat_map(|h| h.admin_ids.iter().copied()))?;
        let mut response = search_response(
            params,
            &SearchResults {
                hits,
                admins,
                categories: None,
            },
            None,
        );
        for (i, address) in matches {
            response["results"][i]["matched_address"] = address;
        }
        Ok(response)
    }
}

// OG takes one focus. Preserve each list's native order, using the
// better rank from either list and Airmail's stronger proximity boost
// for ties. Search deduplicates before applying the requested limit.
fn merge(map: Vec<TextSearchHit>, user: Vec<TextSearchHit>, bias: &Bias) -> Vec<TextSearchHit> {
    let priority = |(rank, hit): (usize, TextSearchHit)| {
        let near = hit
            .record
            .point
            .as_ref()
            .map_or(0., |p| bias.proximity([p.lon, p.lat], 0.));
        ((std::cmp::Reverse(rank), near), hit)
    };
    let mut merged = Vec::with_capacity(map.len() + user.len());
    let mut map = map.into_iter().enumerate().map(priority).peekable();
    let mut user = user.into_iter().enumerate().map(priority).peekable();
    while let (Some(a), Some(b)) = (map.peek(), user.peek()) {
        let next = if a.0 >= b.0 { map.next() } else { user.next() };
        merged.push(next.unwrap().1);
    }
    merged.extend(map.chain(user).map(|(_, hit)| hit));
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stronger_proximity_wins_even_across_the_dateline() {
        let view = Some([179.5, -17., -179.5, -16.]);
        let fix = Some([-122.325, 47.625]);
        let both = Bias::for_map(view, fix).unwrap();
        let map = Bias::for_map(view, None).unwrap();
        let user = Bias::for_map(None, fix).unwrap();
        for p in [
            [-179.99, -16.5],
            [179.99, -16.5],
            [-122.34, 47.62],
            [0., 0.],
        ] {
            assert_eq!(
                both.proximity(p, 0.),
                map.proximity(p, 0.).max(user.proximity(p, 0.))
            );
        }
        assert!(both.proximity([180., -16.5], 0.) > both.proximity([0., -16.5], 0.));
    }

    #[test]
    #[ignore = "requires the patched Washington snapshot in CARDINAL_WA_DIR"]
    fn map_tap_without_a_search_record() -> Result<()> {
        let dir = std::env::var_os("CARDINAL_WA_DIR").expect("set CARDINAL_WA_DIR");
        let dir = Path::new(&dir);
        let engine = Engine::open(dir, None)?;
        let db = engine.catalog.connection()?;
        // Unnamed Seattle bike parking. A map feature already has its ID.
        let hit = engine.catalog.lookup(&db, &PlaceId::Poi(4450368))?.unwrap();
        assert_eq!(hit.tag("amenity"), Some("bicycle_parking"));
        assert_eq!(hit.poi, Some((4450368, 1)));
        let node = hit.osm.unwrap();
        assert_eq!((node.osm_type, node.id), (OsmType::Node, 1297518171));
        let pack = Reader::open(dir.join("pack"))?;
        for i in 0..pack.records().record_count() {
            let source = pack.record_summary(i)?.source;
            assert_ne!(
                (source.object_type, source.object_id),
                (Some(ObjectType::Node), Some(node.id))
            );
        }
        Ok(())
    }
}
