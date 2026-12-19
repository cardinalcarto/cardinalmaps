//! Searching the device's index, with the query tagger and a categorical model when they're
//! downloaded, into results shaped like the geocoder server's (`airmail_service`'s
//! `Result`), so the app reads both the same way.
//!
//! A pointer result (a POI with a stable ID) has its names, center, importance and areas,
//! and says where its feature is (`pointer`: its POI ID and z14 tile); the app reads the
//! rest from the tile. Every other result comes with what it stored.
//!
//! Every result's ID opens it again ([`DeviceIndex::place`]): `poi:`, `wof:`, `osm:` and
//! `postcode:` as on the server, and `local:<n>` for a document with none of those (a
//! street joined from tile pieces, a POI with neither a stable nor an OSM ID), which only
//! this index (or a rebuild of it from the same features) knows.

use std::collections::HashMap;
use std::path::Path;

use airmail::categories::CategoryModel;
use airmail::index::{AirmailIndex, SearchHit, SearchRequest};
use airmail::poi::{Kind, PlaceId, WofPlace, one_per_placetype, osm_display_name, postcode_key};
use anyhow::{Context, Result, ensure};
use cardinal_regional::{Region, merge};
use geo::Geometry;
use serde::Deserialize;
use serde_json::{Value, json};

/// What to search for, as the server's `/v1/search` takes it.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub text: String,
    /// A BCP 47 tag, for names in that language.
    pub lang: Option<String>,
    pub prefix: bool,
    pub typos: bool,
    pub focus: Option<[f64; 2]>,
    pub viewport: Option<[f64; 4]>,
    /// `[west, south, east, north]` results' shapes must intersect (a pointer's shape is its
    /// center), as the server's `bbox`; west above east crosses the antimeridian.
    pub bbox: Option<[f64; 4]>,
    pub limit: usize,
}

/// The index on the device, opened for searching.
pub struct DeviceIndex {
    index: Backend,
    model: Option<CategoryModel>,
}

enum Backend {
    Legacy(AirmailIndex),
    Packs(Vec<Region>, Option<Box<airmail_tagger::Tagger>>),
}

#[derive(Deserialize)]
struct Installed {
    format: u32,
    release: String,
    cells: Vec<Cell>,
}

#[derive(Deserialize)]
struct Cell {
    x: u8,
    y: u8,
    key: String,
    tiles: Vec<u16>,
}

impl Installed {
    fn open(self, dir: &Path) -> Result<Vec<Region>> {
        ensure!(
            self.format == cardinal_regional::catalog::VERSION && !self.cells.is_empty(),
            "unsupported or empty pack set"
        );
        let cache = dir.parent().context("missing search root")?.join("packs");
        self.cells
            .into_iter()
            .map(|cell| {
                ensure!(
                    cell.key.len() == 64 && cell.key.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid pack key"
                );
                ensure!(
                    !cell.tiles.is_empty() && cell.tiles.iter().all(|&n| n < 4096),
                    "invalid coverage"
                );
                let tiles = cell
                    .tiles
                    .into_iter()
                    .map(|n| airmail::poi::TileId {
                        z: 14,
                        x: u32::from(cell.x) * 64 + u32::from(n / 64),
                        y: u32::from(cell.y) * 64 + u32::from(n % 64),
                    })
                    .collect();
                Region::open(
                    &cache.join(cell.key).join("cell.ogp"),
                    &self.release,
                    [cell.x, cell.y],
                    Some(tiles),
                )
            })
            .collect()
    }
}

impl DeviceIndex {
    /// Opens the index in `dir`, with the query tagger and the categorical model if given.
    ///
    /// # Errors
    ///
    /// If there's no index there, or a model can't be read.
    pub fn open(dir: &Path, tagger: Option<&Path>, categories: Option<&Path>) -> Result<Self> {
        let tagger = tagger
            .map(|path| -> Result<_> {
                let file = std::fs::File::open(path)
                    .with_context(|| format!("opening {}", path.display()))?;
                Ok(airmail_tagger::Tagger::read(&mut std::io::BufReader::new(
                    file,
                ))?)
            })
            .transpose()?;
        let model = categories.map(CategoryModel::open).transpose()?;
        let file = dir.join("packs.json");
        let local = dir.join("device");
        let index = if local.is_dir() {
            Backend::Packs(vec![Region::device(&local)?], tagger.map(Box::new))
        } else if file.try_exists()? {
            let installed: Installed = serde_json::from_slice(&std::fs::read(file)?)?;
            Backend::Packs(installed.open(dir)?, tagger.map(Box::new))
        } else {
            let mut index = AirmailIndex::open_read_only(&dir.to_string_lossy())?;
            if let Some(t) = tagger {
                index = index.with_tagger(t);
            }
            index.searcher()?;
            Backend::Legacy(index)
        };
        Ok(Self { index, model })
    }

    /// How many documents it has.
    ///
    /// # Errors
    ///
    /// If it can't be read.
    pub fn documents(&self) -> Result<u64> {
        match &self.index {
            Backend::Legacy(index) => index.num_docs_blocking(),
            Backend::Packs(regions, _) => Ok(regions.iter().map(Region::documents).sum()),
        }
    }

    /// The categorical model's language, if one is loaded.
    #[must_use]
    pub fn category_language(&self) -> Option<&str> {
        self.model.as_ref().map(CategoryModel::language)
    }

    /// Results for `query`, most relevant first.
    ///
    /// # Errors
    ///
    /// If the search fails.
    pub fn search(&self, query: &Query) -> Result<Vec<Value>> {
        let request = SearchRequest {
            // A space at the end says the last word is finished.
            text: query.text.trim_start(),
            prefix: query.prefix,
            typos: query.typos,
            limit: query.limit.max(1),
            viewport: query.viewport,
            focus: query.focus,
            bbox: query.bbox,
            model: self.model.as_ref(),
            ..SearchRequest::default()
        };
        let results = match &self.index {
            Backend::Legacy(index) => index.search(&request)?,
            Backend::Packs(regions, tagger) => merge(
                regions
                    .iter()
                    .map(|r| r.search(&request, tagger.as_deref()))
                    .collect::<Result<Vec<_>>>()?,
                request.limit,
            ),
        };
        Ok(results
            .hits
            .iter()
            .map(|hit| result_json(hit, &results.admins, query.lang.as_deref()))
            .collect())
    }

    /// The place with the result ID `id`, or `None` if there's none (or `id` isn't one).
    ///
    /// # Errors
    ///
    /// If the lookup fails.
    pub fn place(&self, id: &str, lang: Option<&str>) -> Result<Option<Value>> {
        let index = match &self.index {
            Backend::Legacy(index) => index,
            Backend::Packs(regions, _) => {
                for region in regions {
                    let results = region.lookup(id)?;
                    if let Some(hit) = results.hits.first() {
                        return Ok(Some(result_json(hit, &results.admins, lang)));
                    }
                }
                return Ok(None);
            }
        };
        let results = if let Some(local) = id.strip_prefix(LOCAL_PREFIX) {
            // Only the form results give (no `+1` or `01`).
            match local.parse::<u64>() {
                Ok(n) if n.to_string() == local => index.lookup_local_blocking(n)?,
                _ => return Ok(None),
            }
        } else {
            let Ok(id) = PlaceId::parse(id) else {
                return Ok(None);
            };
            index.lookup_blocking(&id)?
        };
        Ok(results
            .hits
            .first()
            .map(|hit| result_json(hit, &results.admins, lang)))
    }
}

/// How a result ID with a document's [] starts: `local:<id>`, an ID that
/// finds the document again in this index (and in a rebuild of it from the same features),
/// but not in any other geocoder.
pub const LOCAL_PREFIX: &str = "local:";

/// Rounds degrees to 7 decimal places, about a centimeter.
fn round(degrees: f64) -> f64 {
    (degrees * 1e7).round() / 1e7
}

fn position(c: geo::Coord<f64>) -> Value {
    json!([round(c.x), round(c.y)])
}

fn ring(line: &geo::LineString<f64>) -> Value {
    Value::Array(line.0.iter().map(|c| position(*c)).collect())
}

fn polygon(polygon: &geo::Polygon<f64>) -> Value {
    Value::Array(
        std::iter::once(polygon.exterior())
            .chain(polygon.interiors())
            .map(ring)
            .collect(),
    )
}

fn geometry_json(geometry: &Geometry<f64>) -> Value {
    match geometry {
        Geometry::LineString(l) => json!({ "type": "LineString", "coordinates": ring(l) }),
        Geometry::MultiLineString(m) => {
            json!({ "type": "MultiLineString", "coordinates": m.0.iter().map(ring).collect::<Vec<_>>() })
        }
        Geometry::Polygon(p) => json!({ "type": "Polygon", "coordinates": polygon(p) }),
        Geometry::MultiPolygon(m) => {
            json!({ "type": "MultiPolygon", "coordinates": m.0.iter().map(polygon).collect::<Vec<_>>() })
        }
        other => {
            let p = airmail::geometry::representative_point(other)
                .unwrap_or_else(|| geo::Point::new(0.0, 0.0));
            json!({ "type": "Point", "coordinates": position(p.0) })
        }
    }
}

/// Name keys to show when a POI has no `name`, most preferred first (as the server).
const FALLBACK_NAME_KEYS: [&str; 4] = ["official_name", "alt_name", "short_name", "loc_name"];

/// A hit as the server's API gives it (`airmail_service/src/api.rs`, `result_json`, with
/// shapes), plus `pointer` for a pointer document. A document from the tiles has no POI
/// version or OSM version.
fn result_json(hit: &SearchHit, admins: &HashMap<u64, WofPlace>, lang: Option<&str>) -> Value {
    let name = match hit.kind {
        Kind::Admin => hit.wof.as_ref().map(|w| w.display_name(lang).to_string()),
        Kind::Postcode => hit.tag("postal_code").map(str::to_string),
        Kind::Poi | Kind::Street => osm_display_name(&hit.tags, lang)
            .or_else(|| FALLBACK_NAME_KEYS.iter().find_map(|key| hit.tag(key)))
            .or_else(|| {
                hit.tags
                    .iter()
                    .find(|(k, _)| k.contains("name"))
                    .map(|(_, v)| v.as_str())
            })
            .map(str::to_string),
        Kind::Address => None,
    };
    let address_parts = [
        ("housenumber", "addr:housenumber"),
        ("street", "addr:street"),
        ("unit", "addr:unit"),
        ("postcode", "addr:postcode"),
    ];
    let address = if address_parts.iter().any(|(_, key)| hit.tag(key).is_some()) {
        Value::Object(
            address_parts
                .iter()
                .map(|(field, key)| (field.to_string(), json!(hit.tag(key))))
                .collect(),
        )
    } else {
        Value::Null
    };
    let containing = one_per_placetype(
        hit.admin_ids
            .iter()
            .filter_map(|id| admins.get(id))
            .collect(),
    );
    let country_code = hit
        .wof
        .as_ref()
        .and_then(|wof| wof.country.clone())
        .or_else(|| containing.iter().find_map(|place| place.country.clone()));
    let center = position(hit.center.0);
    let id = if let Some(pointer) = &hit.pointer {
        format!("poi:{}", pointer.poi_id)
    } else if let Some((poi, _)) = hit.poi {
        format!("poi:{poi}")
    } else if let Some(wof) = &hit.wof {
        format!("wof:{}", wof.id)
    } else if let Some(osm) = &hit.osm {
        format!("osm:{}/{}", osm.osm_type.as_str(), osm.id)
    } else if let Some(local) = hit.local_id {
        format!("{LOCAL_PREFIX}{local}")
    } else if let (Kind::Postcode, Some(country), Some(code)) =
        (hit.kind, &country_code, hit.tag("postal_code"))
    {
        PlaceId::Postcode(postcode_key(country, code)).to_string()
    } else {
        // Not from this crate's builds, which give every document an ID that finds it.
        format!("point:{},{}", round(hit.center.x()), round(hit.center.y()))
    };
    let admins: Vec<Value> = containing
        .into_iter()
        .map(|place| {
            json!({
                "id": format!("wof:{}", place.id),
                "placetype": place.placetype,
                "name": place.display_name(lang),
                "abbreviation": place.abbreviation,
            })
        })
        .collect();
    let bbox = airmail::geometry::bbox(&hit.geometry)
        .map(|b| b.map(round))
        .unwrap_or([0.0; 4]);
    let tags: serde_json::Map<String, Value> = hit
        .tags
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    json!({
        "id": id,
        "kind": hit.kind,
        "name": name,
        "center": center,
        "address": address,
        "admins": admins,
        "country_code": country_code,
        "importance": hit.importance.clamp(0.0, 1.0),
        "score": hit.score.max(0.0),
        "poi": hit.poi.map(|(id, version)| json!({ "id": id, "version": version })),
        "osm": json!({
            "type": hit.osm.map(|o| o.osm_type.as_str()),
            "id": hit.osm.map(|o| o.id),
            "version": hit.osm.and_then(|o| o.version),
            "tags": tags,
        }),
        "wof": hit.wof.as_ref().map(|wof| json!({
            "id": wof.id,
            "placetype": wof.placetype,
            "population": wof.population,
            "abbreviation": wof.abbreviation,
        })),
        "pointer": hit.pointer.map(|p| json!({ "poi_id": p.poi_id, "tile": [p.tile.z, p.tile.x, p.tile.y] })),
        "feature": {
            "type": "Feature",
            "bbox": bbox,
            "geometry": geometry_json(&hit.geometry),
            "properties": null,
        },
    })
}
