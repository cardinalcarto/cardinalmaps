//! One read-only release. Pack paths are derived from validated coordinates,
//! never joined to user-provided paths. Only hot cells have an open searcher.
use crate::{api::AppState, error::Problem};
use airmail::{
    index::{AirmailIndex, SearchRequest, SearchResults},
    plan::Bias,
    poi::PlaceId,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cardinal_regional::{Region, catalog::VERSION};
use lru::LruCache;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};
use tower_http::services::ServeFile;

#[derive(Deserialize, Serialize)]
struct Asset {
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Pair {
    pack: Asset,
    places: Asset,
}

#[derive(Deserialize)]
struct Manifest {
    format: u32,
    zoom: u8,
    release: String,
    cells: HashMap<String, Pair>,
}

type Cell = [u8; 2];
type Slot = Arc<OnceLock<Result<Region, String>>>;

pub struct Regions {
    root: PathBuf,
    manifest: Manifest,
    cache: Mutex<LruCache<Cell, Slot>>,
}

impl Regions {
    /// Open the catalogue at startup and check that all advertised files exist.
    ///
    /// # Errors
    /// An unsupported, incomplete or malformed release.
    pub fn open(root: &std::path::Path) -> Result<Self> {
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(root.join("manifest.json"))?)?;
        ensure!(
            manifest.format == VERSION
                && manifest.zoom == 8
                && !manifest.release.is_empty()
                && !manifest.cells.is_empty(),
            "incompatible search manifest"
        );
        for (cell, pair) in &manifest.cells {
            let Some((x, y)) = cell.strip_prefix("8/").and_then(|s| s.split_once('/')) else {
                anyhow::bail!("invalid cell {cell}")
            };
            ensure!(
                cell == &format!("8/{}/{}", x.parse::<u8>()?, y.parse::<u8>()?),
                "invalid cell"
            );
            for (suffix, asset) in [("ogp", &pair.pack), ("ogp.places", &pair.places)] {
                ensure!(
                    asset.bytes > 0
                        && asset.sha256.len() == 64
                        && asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                        && root.join(format!("{cell}.{suffix}")).metadata()?.len() == asset.bytes,
                    "invalid {cell}.{suffix}"
                );
            }
        }
        Ok(Self {
            root: root.to_owned(),
            manifest,
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(16).context("cache size")?)),
        })
    }

    fn slot(&self, cell: Cell) -> Result<Slot> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| anyhow::anyhow!("pack cache poisoned"))?;
        Ok(cache.get_or_insert(cell, Slot::default).clone())
    }

    /// Keep the global search for distant names and queries with explicit
    /// filters. Regional candidates augment local search, always re-read from
    /// the full index by public ID so no pointer or local ID leaves the server.
    pub(crate) fn augment(
        &self,
        index: &AirmailIndex,
        req: &SearchRequest,
        global: &mut SearchResults,
    ) -> Result<()> {
        if req.bbox.is_some()
            || req.within.is_some()
            || !req.kinds.is_empty()
            || !req.tags.is_empty()
            || req.location.is_some()
        {
            return Ok(());
        }
        let Some(bias) = Bias::for_map(req.viewport, req.focus) else {
            return Ok(());
        };
        let mut cells = nearby(bias.center());
        if let Some(focus) = req.focus {
            for cell in nearby(focus) {
                if !cells.contains(&cell) {
                    cells.push(cell);
                }
            }
        }
        let mut candidates = vec![];
        for cell in cells {
            let [x, y] = cell;
            let key = format!("8/{x}/{y}");
            if !self.manifest.cells.contains_key(&key) {
                continue;
            }
            let slot = self.slot(cell)?;
            let region = slot
                .get_or_init(|| {
                    Region::open(
                        &self.root.join(format!("{key}.ogp")),
                        &self.manifest.release,
                        cell,
                        None,
                    )
                    .map_err(|e| format!("{e:#}"))
                })
                .as_ref()
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let matches = region.search(req, index.tagger())?;
            candidates.extend(matches.matches.into_iter().map(|(id, hit)| (id, hit.score)));
        }
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut order = HashMap::new();
        let mut extra = SearchResults::default();
        let known: HashSet<_> = global.hits.iter().filter_map(id_of).collect();
        for (key, _) in candidates {
            if order.contains_key(&key) {
                continue;
            }
            let Ok(id) = PlaceId::parse(&key) else {
                continue;
            };
            if !known.contains(&key) {
                let mut result = index.lookup_blocking(&id)?;
                let Some(hit) = result.hits.pop() else {
                    continue;
                };
                if hit.pointer.is_some() || id_of(&hit).as_ref() != Some(&key) {
                    continue;
                }
                extra.admins.extend(result.admins);
                extra.hits.push(hit);
            }
            order.insert(key, order.len());
            if order.len() == req.limit {
                break;
            }
        }
        if order.is_empty() {
            return Ok(());
        }
        // Reciprocal rank fusion. Ordering of the two engines' numeric scores
        // isn't comparable. Stable ties favor the existing global results.
        let reciprocal =
            |rank: usize| 1.0 / (60. + f32::from(u16::try_from(rank).unwrap_or(u16::MAX)));
        for (rank, h) in global.hits.iter_mut().enumerate() {
            h.score = reciprocal(rank)
                + id_of(h)
                    .and_then(|k| order.get(&k))
                    .map_or(0., |&i| reciprocal(i));
        }
        for mut h in extra.hits {
            if let Some(rank) = id_of(&h).and_then(|k| order.get(&k)) {
                h.score = reciprocal(*rank);
                global.hits.push(h);
            }
        }
        global.admins.extend(extra.admins);
        global.hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        global.hits.truncate(req.limit);
        Ok(())
    }
}

fn id_of(h: &airmail::index::SearchHit) -> Option<String> {
    if let Some((id, _)) = h.poi {
        Some(PlaceId::Poi(id).to_string())
    } else if let Some(wof) = &h.wof {
        Some(PlaceId::Wof(wof.id).to_string())
    } else {
        h.osm.map(|o| PlaceId::Osm(o.osm_type, o.id).to_string())
    }
}

// Include adjacent cells when the focus is near a seam, including ±180°.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn nearby([lon, lat]: [f64; 2]) -> Vec<Cell> {
    let x = (lon + 180.) / 360. * 256.;
    let y = (1. - lat.to_radians().tan().asinh() / std::f64::consts::PI) * 128.;
    let mut cells = vec![];
    for i in (x - 0.1).floor() as i32..=(x + 0.1).floor() as i32 {
        for j in (y - 0.1).clamp(0., 255.) as u8..=(y + 0.1).clamp(0., 255.) as u8 {
            cells.push([i.rem_euclid(256) as u8, j]);
        }
    }
    cells
}

pub async fn asset(
    State(state): State<Arc<AppState>>,
    Path((release, x, file)): Path<(String, u8, String)>,
    request: Request,
) -> Response {
    let missing =
        || Problem::new(StatusCode::NOT_FOUND, "Unknown search pack", None).into_response();
    let Some(regions) = &state.regions else {
        return missing();
    };
    if regions.manifest.release != release {
        return missing();
    }
    let Some((y, ext)) = file.split_once('.') else {
        return missing();
    };
    let Ok(y) = y.parse::<u8>() else {
        return missing();
    };
    let key = format!("8/{x}/{y}");
    let Some(entry) = regions.manifest.cells.get(&key) else {
        return missing();
    };
    match ext {
        "json"=>Json(json!({"cell":key,"release":release,"format":VERSION,"pack":entry.pack,"places":entry.places})).into_response(),
        "ogp"|"ogp.places"=>match ServeFile::new(regions.root.join(format!("{key}.{ext}"))).try_call(request).await{
            Ok(r)=>r.into_response(),
            Err(e)=>Problem::internal(&e.into()).into_response(),
        },
        _=>missing(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seams() {
        assert_eq!(
            nearby([180., 0.]),
            vec![[255, 127], [255, 128], [0, 127], [0, 128]]
        );
        assert_eq!(nearby([-180., 0.]), nearby([180., 0.]));
        assert!(nearby([-122.33, 47.6]).contains(&[41, 89]));
    }
}
