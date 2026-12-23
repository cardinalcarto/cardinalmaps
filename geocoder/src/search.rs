//! Keep OG in charge of text retrieval. Hydrate only candidates with
//! identities that the place endpoint can resolve from this same snapshot.
use crate::{catalog::Catalog, explore::midpoint};
use airmail::{
    geometry,
    index::{SearchHit, SearchResults, indexed_tags},
    poi::{Kind, OsmType, PlaceId, postcode_key},
};
use airmail_service::{
    api::{SearchParams, search_response},
    poi_status::PoiStatus,
};
use anyhow::{Result, ensure};
use open_geocode::{
    pack::Reader,
    record::ObjectType,
    search::{BoundingBox, TextSearchHit, TextSearchOptions, TextSearcher, suggest},
};
use rusqlite::Connection;
use serde_json::Value;
use std::{collections::HashSet, path::Path, sync::Arc};

pub struct Engine {
    pub catalog: Catalog,
    pub status: Option<PoiStatus>,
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
        let searcher = TextSearcher::from_pack(pack)?;
        let places = searcher.places();
        ensure!(
            catalog.generation == generation(dir)?,
            "pack changed while opening"
        );
        Ok(Self {
            catalog,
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
            && let Some(area) =
                self.catalog
                    .areas
                    .link(db, layer, &r.name, (p.lon, p.lat).into())?
        {
            return Ok(Some(area));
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

    fn candidates(
        &self,
        params: &SearchParams,
        bbox: Option<BoundingBox>,
    ) -> Result<Vec<TextSearchHit>> {
        let filtered =
            !params.tags.is_empty() || params.within.is_some() || !params.kinds.is_empty();
        let options = TextSearchOptions {
            query: params.q.trim_start().into(),
            focus: params
                .focus
                .or_else(|| params.viewport.map(midpoint))
                .or(params.location),
            countries: vec![],
            bbox,
            layer: match params.kinds.as_slice() {
                [Kind::Street] => Some("street".into()),
                [Kind::Address] => Some("address".into()),
                [Kind::Postcode] => Some("postcode".into()),
                _ => None,
            },
            limit: if filtered { 100 } else { params.limit * 2 },
        };
        if !params.prefix {
            return Ok(open_geocode::search::mix_suggestions(
                &options.query,
                self.searcher.search(&options)?,
                self.places.search(&options)?,
                options.limit,
            ));
        }
        let typed = self
            .searcher
            .typed_places(&options.query, &options.countries)?;
        let mut hits = self.searcher.postcode_reading(&options)?;
        if hits.is_empty() {
            hits = self.searcher.place_in_area(&options)?;
        }
        let mut named = suggest(&self.searcher, &self.places, &options, &typed)?;
        if named.is_empty() {
            named = self.searcher.short_named(&options)?;
            named.extend(self.places.short_named(&options)?);
        }
        hits.extend(named);
        Ok(hits)
    }

    pub fn search(&self, params: &SearchParams) -> Result<Value> {
        let rects = params.bbox.map(geometry::bbox_rects).unwrap_or_default();
        let mut candidates = vec![];
        if rects.is_empty() {
            candidates = self.candidates(params, None)?;
        } else {
            for b in &rects {
                candidates.extend(self.candidates(
                    params,
                    Some(BoundingBox {
                        min_lon: b.min().x,
                        min_lat: b.min().y,
                        max_lon: b.max().x,
                        max_lat: b.max().y,
                    }),
                )?);
            }
            if rects.len() > 1 {
                candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
            }
        }
        let db = self.catalog.connection()?;
        let mut seen = HashSet::new();
        let mut hits = vec![];
        for candidate in candidates {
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
            hit.score = candidate.score;
            hits.push(hit);
            if hits.len() == params.limit {
                break;
            }
        }
        let admins = self
            .catalog
            .areas
            .summaries(&db, hits.iter().flat_map(|h| h.admin_ids.iter().copied()))?;
        Ok(search_response(
            params,
            &SearchResults {
                hits,
                admins,
                categories: None,
            },
            None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
