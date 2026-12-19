//! The native indexes are separate scoring populations. Compare candidates using
//! name coverage, category probability and Airmail's geographic weighting, never
//! raw BM25 from different packs. Resolve aliases before truncating.
use crate::{catalog, intent::Gazetteer, wof::WofPlaces};
use airmail::{
    geometry,
    index::{SearchHit, SearchRequest, SearchResults, name_key},
    plan::Bias,
    poi::{Kind, Pointer, TileId, iso_country_code},
};
use airmail_tagger::Tagger;
use anyhow::{Context, Result, ensure};
use geo::{Geometry, Point, Rect};
use og::{
    pack,
    search::{Caller, TextSearchOptions, TextSearcher, rank_places, suggest},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::Arc,
};

pub struct Region {
    reader: Arc<pack::Reader>,
    searcher: TextSearcher,
    places: TextSearcher,
    server: bool,
    tags: BTreeMap<String, Vec<u64>>,
    wof: WofPlaces,
    gazetteer: Gazetteer,
    tiles: Option<HashSet<TileId>>,
    coverage: Vec<Rect<f64>>,
}

pub type Matches = Vec<(String, SearchHit)>;
#[derive(Default)]
pub struct Results {
    pub matches: Matches,
    pub info: SearchResults,
}

pub fn merge(regions: impl IntoIterator<Item = Results>, limit: usize) -> SearchResults {
    let mut results = SearchResults::default();
    let mut matches = vec![];
    for r in regions {
        results.admins.extend(r.info.admins);
        if results.categories.is_none() {
            results.categories = r.info.categories;
        }
        matches.extend(r.matches);
    }
    matches.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(a.0.cmp(&b.0)));
    let mut seen = HashSet::new();
    results.hits = matches
        .into_iter()
        .filter_map(|(id, h)| seen.insert(id).then_some(h))
        .take(limit)
        .collect();
    results
}

// A complete word followed by another word is only a partial name.
// A prefix ending inside a word can be the exact completion being typed.
fn literal(name: &str, key: &str, typing: bool) -> bool {
    !key.is_empty()
        && (name == key
            || typing
                && name
                    .strip_prefix(key)
                    .is_some_and(|tail| !tail.starts_with(' ')))
}

// Match Airmail's name coverage rule. For example, "bar" in a long
// restaurant name counts less than a model match for amenity=bar.
// Transliteration, alternate names and corrected spellings may only
// be present in the text index, so give them the same fallback as Airmail.
fn coverage_score(name: &str, query: &str, prefix: bool) -> f32 {
    let mut words = query.split_whitespace().peekable();
    let mut count = 0;
    while let Some(word) = words.next() {
        let partial = prefix && words.peek().is_none();
        if !name
            .split_whitespace()
            .any(|token| token == word || partial && token.starts_with(word))
        {
            return 0.5;
        }
        count += 1;
    }
    (count as f32 / name.split_whitespace().count().max(1) as f32).min(1.)
}

impl Region {
    pub fn open(
        path: &Path,
        release: &str,
        cell: [u8; 2],
        tiles: Option<HashSet<TileId>>,
    ) -> Result<Self> {
        Self::read(path, Some((release, cell)), tiles)
    }

    /// A single generation made from all local tiles, already clipped to coverage.
    pub fn device(dir: &Path) -> Result<Self> {
        Self::read(&pack::resolve_pack_path(dir)?, None, None)
    }

    fn read(
        path: &Path,
        expected: Option<(&str, [u8; 2])>,
        tiles: Option<HashSet<TileId>>,
    ) -> Result<Self> {
        let reader = Arc::new(pack::Reader::open(path)?);
        let region: serde_json::Value = serde_json::from_slice(
            &reader
                .container()
                .section(catalog::REGION, catalog::VERSION)?,
        )?;
        if let Some((release, cell)) = expected {
            ensure!(
                region["release"] == release
                    && region["z"] == 8
                    && region["x"] == cell[0]
                    && region["y"] == cell[1],
                "pack belongs to a different release or cell"
            );
        } else {
            ensure!(region["device"] == true, "expected an on-device index");
        }
        pack::places::Reader::open(
            &pack::places::sidecar_path(path),
            reader.container().fingerprint(),
        )?;
        let tags = catalog::categories(&reader)?;
        let mut wof = WofPlaces::new();
        wof.add_response(&zstd::decode_all(
            reader
                .container()
                .section(catalog::WOF, catalog::VERSION)?
                .as_slice(),
        )?)?;
        let gazetteer = Gazetteer::new(&wof);
        let searcher = TextSearcher::from_pack(reader.clone())?;
        let places = searcher.places();
        Ok(Self {
            reader,
            searcher,
            places,
            server: expected.is_some() && tiles.is_none(),
            tags,
            wof,
            gazetteer,
            coverage: tiles.as_ref().map(coverage).unwrap_or_default(),
            tiles,
        })
    }

    pub fn documents(&self) -> u64 {
        self.reader.records().record_count()
    }

    fn hit(
        &self,
        row: u64,
        score: f32,
        out: &mut SearchResults,
    ) -> Result<Option<(String, SearchHit)>> {
        let (row, d) = catalog::resolve(&self.reader, row)?;
        let h = self.reader.records().header(row)?;
        let center = Point::new(h.lon(), h.lat());
        if let Some(tiles) = &self.tiles
            && d.kind != Kind::Admin
            && d.shape.is_none()
        {
            let tile = d.tile.unwrap_or_else(|| tile_at(h.lon(), h.lat()));
            if !tiles.contains(&tile) {
                return Ok(None);
            }
        }
        let area = |id| {
            let a = self.wof.record(id)?;
            let mut place = airmail::wof::place(
                id,
                &a.placetype,
                &a.names,
                a.population,
                a.country.as_deref().and_then(iso_country_code),
            )?;
            if let Some([w, s, e, n]) = a.boundary.as_ref().and_then(geometry::bbox) {
                place.size = (e - w) * (n - s);
            }
            Some(place)
        };
        for &id in &d.admins {
            if let std::collections::hash_map::Entry::Vacant(entry) = out.admins.entry(id)
                && let Some(p) = area(id)
            {
                entry.insert(p);
            }
        }
        let admin = d.id.strip_prefix("wof:").map(str::parse).transpose()?;
        let geometry = if let Some(g) = d.shape {
            Geometry::try_from(g)?
        } else {
            admin
                .and_then(|id| self.wof.record(id)?.boundary.clone())
                .unwrap_or(Geometry::Point(center))
        };
        if !self.coverage.is_empty()
            && (d.kind == Kind::Admin || !matches!(geometry, Geometry::Point(_)))
            && !geometry::intersects_any(&geometry, &self.coverage)
        {
            return Ok(None);
        }
        let pointer = match d.tile {
            Some(tile) => Some(Pointer {
                tile,
                poi_id: d
                    .id
                    .strip_prefix("poi:")
                    .context("invalid pointer")?
                    .parse()?,
            }),
            None => None,
        };
        let mut hit = SearchHit {
            score,
            kind: d.kind,
            center,
            geometry,
            importance: d.importance,
            admin_ids: d.admins,
            osm: d.osm,
            wof: admin.and_then(area),
            pointer,
            local_id: None,
            poi: None,
            tags: vec![],
        };
        hit.set_tags(d.tags);
        Ok(Some((d.id, hit)))
    }

    pub fn lookup(&self, id: &str) -> Result<SearchResults> {
        let mut out = SearchResults::default();
        if let Some(row) = catalog::lookup(&self.reader, id)?
            && let Some((_, hit)) = self.hit(row, 1., &mut out)?
        {
            out.hits.push(hit);
        }
        Ok(out)
    }

    fn has(&self, row: u64, term: &str) -> bool {
        self.tags
            .get(term)
            .is_some_and(|rows| rows.binary_search(&row).is_ok())
    }

    pub fn search(&self, req: &SearchRequest, tagger: Option<&Tagger>) -> Result<Results> {
        let mut out = Results::default();
        let bias = Bias::for_map(req.viewport, req.focus);
        let focus = bias.map(|b| b.center());
        let intent = self.gazetteer.interpret(&self.wof, req, tagger, focus);
        out.info.categories = intent.categories;
        let limit = req.limit.saturating_add(20);
        let mut scores: HashMap<u64, f32> = HashMap::new();
        let typed_key = name_key(req.text);
        let short = req.prefix
            && typed_key.chars().count() <= 2
            && !req.text.ends_with(char::is_whitespace);
        if short {
            if let Some(rows) = self.tags.get(&format!("prefix:{typed_key}")) {
                scores.extend(rows.iter().map(|&row| (row, 1.)));
            }
        } else if !typed_key.is_empty() {
            let opts = TextSearchOptions {
                query: req.text.to_owned(),
                limit,
                countries: vec![],
                layer: None,
                focus,
                bbox: None,
            };
            let hits = if req.prefix {
                let typed = self.searcher.typed_places(req.text, &[])?;
                let mut hits = suggest(&self.searcher, &self.places, &opts, &typed)?;
                if hits.is_empty() {
                    hits = self.searcher.short_named(&opts)?;
                    hits.extend(self.places.short_named(&opts)?);
                }
                hits
            } else {
                let mut hits = self.searcher.search(&opts)?;
                hits.extend(self.places.search(&opts)?);
                hits
            };
            let key = name_key(&intent.subject);
            let numbered = key.chars().any(char::is_numeric);
            let typing = req.prefix && !req.text.ends_with(char::is_whitespace);
            let phrase = key.contains(' ').then(|| format!(" {key} "));
            // Global fame re-ranking loads a second multilingual category
            // catalogue. Offline we already have the user's coverage, WOF
            // context and the Cardinal category and distance scores below.
            let hits = if self.server {
                rank_places(&self.searcher, &opts, hits, &Caller::default(), !req.prefix)?
            } else {
                hits
            };
            for (rank, h) in hits.into_iter().enumerate() {
                let name = name_key(&h.record.name);
                let matched = literal(&name, &key, typing);
                if !req.typos && !matched && h.signals.inexact_query_words > 0 {
                    continue;
                }
                // A typed prefix is a literal match even when the native
                // engine reports the unfinished token as inexact. Category
                // predictions for unfinished words can be unrelated.
                let weight = if (numbered && h.signals.house_level) || matched {
                    2.
                } else if phrase
                    .as_ref()
                    .is_some_and(|p| format!(" {name} ").contains(p))
                {
                    1.5
                } else {
                    coverage_score(&name, &key, typing)
                        / (1.
                            + f32::from(
                                h.signals
                                    .missing_query_words
                                    .saturating_add(h.signals.inexact_query_words),
                            ))
                };
                scores
                    .entry(h.record_id)
                    .or_insert(weight / (1. + rank as f32 / limit as f32));
            }
        }
        for id in intent.admins {
            if let Some(row) = catalog::lookup(&self.reader, &format!("wof:{id}"))? {
                scores.insert(row, 2.);
            }
        }
        // A code entered by itself is a direct request for the postal area.
        if let Some(rows) = self.tags.get(&format!("post:{typed_key}")) {
            scores.clear();
            scores.extend(rows.iter().map(|&row| (row, 1.)));
        }
        let mut terms = intent.terms;
        if req.text.trim().is_empty()
            && let Some(term) = req.tags.first()
        {
            terms = vec![(term.clone(), 1.)];
        }
        let names = std::mem::take(&mut scores);
        // A diet can be the only concrete request ("halal"). Do not
        // confine those results to a predicted type of shop or restaurant.
        if !intent.diets.is_empty()
            && out
                .info
                .categories
                .as_ref()
                .is_some_and(|c| c.cuisines.is_empty())
        {
            for term in &intent.diets {
                for &row in self.tags.get(term).into_iter().flatten() {
                    let score = scores.entry(row).or_default();
                    *score = score.max(0.7);
                }
            }
        }
        let best = terms.iter().map(|(_, p)| *p).fold(0., f32::max);
        for (term, p) in terms {
            if p <= 0. {
                continue;
            }
            for &row in self.tags.get(&term).into_iter().flatten() {
                let diet = intent.diets.iter().any(|t| self.has(row, t));
                let score = 0.7 * p / best * if diet { 1.2 } else { 1. };
                let s = scores.entry(row).or_default();
                *s = s.max(score);
            }
        }
        // Count the strongest category once. A name match corroborates
        // the tag, particularly for queries like "banh mi".
        for (row, score) in names {
            *scores.entry(row).or_default() += score;
        }
        // Score the compact headers first. Only fetch variable-size records
        // until enough distinct results survive the hard filters.
        let mut ranked = Vec::with_capacity(scores.len());
        for (row, score) in scores {
            if !req.tags.iter().all(|t| self.has(row, t)) {
                continue;
            }
            let records = self.reader.records();
            let h = records.header(row)?;
            // Cheap rejection before decoding the (possibly large) category
            // candidate set for a tiny offline area.
            if matches!(h.layer, og::record::Layer::Poi | og::record::Layer::Address)
                && self
                    .tiles
                    .as_ref()
                    .is_some_and(|tiles| !tiles.contains(&tile_at(h.lon(), h.lat())))
            {
                continue;
            }
            let importance = records
                .prominence(row)?
                .map_or(0., |p| f64::from(p.importance) / 255.);
            let near = bias.map_or(1., |b| b.weight([h.lon(), h.lat()], importance));
            ranked.push((row, score * ((1. + 2. * importance) * near) as f32));
        }
        ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let boxes = req.bbox.map(geometry::bbox_rects);
        let mut seen = HashSet::new();
        for (row, score) in ranked {
            let Some((id, hit)) = self.hit(row, score, &mut out.info)? else {
                continue;
            };
            if (!req.kinds.is_empty() && !req.kinds.contains(&hit.kind))
                || req.within.is_some_and(|id| !hit.admin_ids.contains(&id))
                || boxes
                    .as_ref()
                    .is_some_and(|r| !geometry::intersects_any(&hit.geometry, r))
                || !intent
                    .areas
                    .iter()
                    .all(|ids| hit.admin_ids.iter().any(|i| ids.contains(i)))
                || !seen.insert(id.clone())
            {
                continue;
            }
            out.matches.push((id, hit));
            if out.matches.len() >= req.limit {
                break;
            }
        }
        Ok(out)
    }
}

fn tile_at(lon: f64, lat: f64) -> TileId {
    let x = ((lon + 180.) / 360. * 16384.).floor();
    let y = ((1. - lat.to_radians().tan().asinh() / std::f64::consts::PI) * 8192.).floor();
    TileId {
        z: 14,
        x: x.clamp(0., 16383.) as u32,
        y: y.clamp(0., 16383.) as u32,
    }
}

/// Merge adjacent downloaded tiles into column runs for intersection with
/// streets and WOF boundaries. A whole cell already has cell-scoped WOF.
fn coverage(tiles: &HashSet<TileId>) -> Vec<Rect<f64>> {
    if tiles.len() == 4096 {
        return vec![];
    }
    let lon = |x| f64::from(x) * 360. / 16384. - 180.;
    let lat = |y| {
        ((1. - f64::from(y) / 8192.) * std::f64::consts::PI)
            .sinh()
            .atan()
            .to_degrees()
    };
    let mut out = vec![];
    for &t in tiles {
        if t.y > 0 && tiles.contains(&TileId { y: t.y - 1, ..t }) {
            continue;
        }
        let mut y = t.y + 1;
        while tiles.contains(&TileId { y, ..t }) {
            y += 1;
        }
        out.push(Rect::new((lon(t.x), lat(y)), (lon(t.x + 1), lat(t.y))));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_completions_and_partial_names() {
        assert!(literal("space needle", "space nee", true));
        assert!(!literal("space needle", "space nee", false));
        assert!(literal("fremont", "fremont", false));
        assert!(!literal("fremont bridge", "fremont", true));
        assert!(!literal("foo", "", true));
        assert!(coverage_score("restaurant and bar", "bar", true) < 0.7);
    }
}
