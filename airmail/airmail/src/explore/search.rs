//! Shared Explore semantics for the server and downloaded map tiles.
use super::{
    Expr, Filter, HoursFilter, Predicate, Query,
    rank::{self, Preferences, Suggestion},
};
use crate::{
    geometry,
    index::{AirmailIndex, FIELD_CENTER, FIELD_POI_ID, SearchResults},
    poi::ToIndexPoi,
};
use anyhow::{Context as _, Result, ensure};
use chrono::{DateTime, Utc};
use geo::{Distance, Haversine, Point};
use opening_hours::{
    Context, OpeningHours,
    localization::{Coordinates, TzLocation},
};
use std::collections::{HashMap, HashSet};
use tantivy::{
    DocAddress, DocSet, TERMINATED, TantivyDocument, Term,
    query::{BooleanQuery, EnableScoring, Query as TantivyQuery, TermQuery},
    schema::{FAST, Field, IndexRecordOption, STRING, SchemaBuilder},
};

pub fn midpoint([w, s, e, n]: [f64; 4]) -> [f64; 2] {
    let x = (w + e) / 2.;
    [
        if w <= e {
            x
        } else if x > 0. {
            x - 180.
        } else {
            x + 180.
        },
        (s + n) / 2.,
    ]
}

pub fn warm_timezone() {
    if let Some(origin) = Coordinates::new(0., 0.) {
        let _ = TzLocation::from_coords(origin);
    }
}

pub fn hours(filter: HoursFilter, raw: &str, p: Point, now: DateTime<Utc>) -> bool {
    if raw == "24/7" {
        return true;
    }
    let Ok(schedule) = OpeningHours::parse(raw) else {
        return false;
    };
    if matches!(filter, HoursFilter::Open24Hours) {
        return schedule.normalize().to_string() == "24/7";
    }
    let Some(coords) = Coordinates::new(p.y(), p.x()) else {
        return false;
    };
    let locale = TzLocation::from_coords(coords);
    let local = now.with_timezone(locale.get_timezone());
    schedule
        .with_context(Context::default().with_locale(locale))
        .is_open(local)
}

/// Keep unnamed pointers only if an Explore query could select them.
pub fn searchable(tags: &[(String, String)]) -> bool {
    tags.iter()
        .any(|(k, v)| k == "opening_hours" && !v.trim().is_empty())
        || !rank::indexed_concepts(tags).is_empty()
}

pub(crate) const CONCEPT: &str = "explore";
pub(crate) const SCHEDULE: &str = "explore_schedule";
const ALL: &str = "*";
const HOURS: &str = "@hours";
pub(crate) const UNNAMED: &str = "@unnamed";

pub(crate) fn add_fields(schema: &mut SchemaBuilder) {
    schema.add_text_field(CONCEPT, STRING | FAST);
    schema.add_text_field(SCHEDULE, FAST);
}

// Compile the vocabulary against the complete feature once. Each term means
// the entire concept matched, including exclusions and semicolon semantics.
// Names, not dictionary offsets, keep old segments safe across reorderings.
pub(crate) fn index_concepts(
    doc: &mut TantivyDocument,
    field: Field,
    schedule: Field,
    poi: &ToIndexPoi,
) {
    if poi.explore_only() {
        doc.add_text(field, UNNAMED);
    }
    let concepts = rank::indexed_concepts(&poi.tags);
    let hours = poi
        .tag("opening_hours")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if concepts.is_empty() && hours.is_none() {
        return;
    }
    doc.add_text(field, ALL);
    for f in concepts {
        doc.add_text(field, f.name);
    }
    if let Some(raw) = hours {
        doc.add_text(field, HOURS);
        doc.add_text(schedule, raw);
    }
}

fn dynamic(f: &Filter) -> Option<HoursFilter> {
    if let Expr::Term(Predicate::Hours { opening_hours }) = f.osm {
        Some(opening_hours)
    } else {
        None
    }
}

fn posting(field: Field, name: &str) -> Box<dyn TantivyQuery> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, name),
        IndexRecordOption::Basic,
    ))
}

fn compile(q: &Query, field: Field) -> Box<dyn TantivyQuery> {
    match q {
        Expr::Term(f) => posting(field, if dynamic(f).is_some() { HOURS } else { f.name }),
        Expr::All(xs) => Box::new(BooleanQuery::intersection(
            xs.iter().map(|x| compile(x, field)).collect(),
        )),
        Expr::Any(xs) => Box::new(BooleanQuery::union(
            xs.iter().map(|x| compile(x, field)).collect(),
        )),
    }
}

pub struct ExploreSelection<'a> {
    /// Expressions intersected to match places, including grouped alternatives.
    pub predicates: &'a [Query],
    /// Individual selections supply refinement context even inside a group.
    pub chips: &'a [Query],
}

pub struct ExplorePage {
    pub suggestions: Vec<Suggestion>,
    pub results: SearchResults,
}

impl AirmailIndex {
    /// Search point pointers and compute the refinement subsets in the same
    /// pass. Only the winning documents and their areas touch the store.
    pub fn explore(
        &self,
        selection: ExploreSelection<'_>,
        bbox: [f64; 4],
        profile: &Preferences,
        hour: u8,
        limit: usize,
        legacy: bool,
    ) -> Result<ExplorePage> {
        let ExploreSelection { predicates, chips } = selection;
        let [w, s, e, n] = bbox;
        ensure!(
            (-180.0..=180.).contains(&w)
                && (-180.0..=180.).contains(&e)
                && s >= -90.
                && n <= 90.
                && s < n
                && w != e,
            "invalid Explore bounds"
        );
        ensure!(
            chips.len() <= 16 && predicates.len() <= 16 && (1..=50).contains(&limit),
            "invalid Explore request"
        );
        if legacy
            && predicates
                .iter()
                .any(|q| !rank::supported(&q.to_osm(), true))
        {
            // Old tiles cannot prove an active predicate on an omitted column.
            return Ok(ExplorePage {
                suggestions: rank::suggest(chips, rank::Inventory::Unknown, profile, hour),
                results: SearchResults::default(),
            });
        }
        let searcher = self.searcher()?;
        let field = searcher.schema().get_field(CONCEPT)?;
        let rects = geometry::bbox_rects(bbox);
        let mut clauses = vec![self.covering_query(&geometry::query_cells(&rects))];
        if predicates.is_empty() {
            clauses.push(posting(field, ALL));
        }
        clauses.extend(predicates.iter().map(|q| compile(q, field)));
        let query = BooleanQuery::intersection(clauses);
        let weight = query.weight(EnableScoring::disabled_from_searcher(&searcher))?;
        let timed = predicates
            .iter()
            .any(|q| !q.supported_by(&|f| dynamic(f).is_none()));
        let all_day = super::resolve("open_24_hours").context("missing 24-hour filter")?;
        let now = Utc::now();
        let focus = Point::from(midpoint(bbox));
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut matches = Vec::new();
        for (ord, segment) in searcher.segment_readers().iter().enumerate() {
            let mut scorer = weight.scorer(segment, 1.)?;
            if scorer.doc() == TERMINATED {
                continue;
            }
            let fast = segment.fast_fields();
            let centers = fast.u64(FIELD_CENTER)?;
            let ids = fast.u64(FIELD_POI_ID)?;
            let concepts = fast.str(CONCEPT)?.context("missing Explore column")?;
            // Match the raw inventory's literal 24/7 refinement without
            // decoding a schedule per place or requiring a new index.
            let schedules = if predicates.is_empty() {
                None
            } else {
                fast.str(SCHEDULE)?
            };
            let all_day_ord = match &schedules {
                Some(col) => col.dictionary().term_ord("24/7")?,
                None => None,
            };
            let mut names = HashMap::new();
            let mut text = String::new();
            let mut doc = scorer.doc();
            while doc != TERMINATED {
                let id = doc;
                doc = scorer.advance();
                if segment.is_deleted(id) {
                    continue;
                }
                let cell = centers.first(id).context("missing POI center")?;
                let ll = s2::latlng::LatLng::from(s2::cellid::CellID(cell));
                let center = Point::new(ll.lng.deg(), ll.lat.deg());
                if !geometry::intersects_any(&geo::Geometry::Point(center), &rects) {
                    continue;
                }
                let poi = ids.first(id).context("missing Explore pointer")?;
                if seen.contains(&poi) {
                    continue;
                }
                let mut items = Vec::new();
                for k in concepts.term_ords(id) {
                    if let std::collections::hash_map::Entry::Vacant(slot) = names.entry(k) {
                        text.clear();
                        concepts.ord_to_str(k, &mut text)?;
                        slot.insert(super::resolve(&text));
                    }
                    if let Some(f) = names[&k] {
                        items.push(f);
                    }
                }
                let schedule_ord = schedules.as_ref().and_then(|col| col.term_ords(id).next());
                if all_day_ord.is_some() && schedule_ord == all_day_ord {
                    items.push(all_day);
                }
                // The schedule posting only establishes presence. Preserve
                // nested ORs when checking the real local clock.
                if timed {
                    text.clear();
                    if let (Some(col), Some(k)) = (&schedules, schedule_ord) {
                        col.ord_to_str(k, &mut text)?;
                    }
                    if !predicates.iter().all(|q| {
                        q.evaluate(&|f| match dynamic(f) {
                            Some(which) => !text.is_empty() && hours(which, &text, center, now),
                            None => items.iter().any(|i| i.name == f.name),
                        })
                    }) {
                        continue;
                    }
                }
                seen.insert(poi);
                rows.push(items);
                if !predicates.is_empty() && !legacy {
                    matches.push((
                        Haversine.distance(focus, center),
                        poi,
                        DocAddress::new(ord as u32, id),
                    ));
                }
            }
        }
        let suggestions = rank::suggest_indexed(chips, &rows, profile, hour, legacy);
        let compare = |a: &(f64, u64, DocAddress), b: &(f64, u64, DocAddress)| {
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))
        };
        if matches.len() > limit {
            matches.select_nth_unstable_by(limit, compare);
            matches.truncate(limit);
        }
        matches.sort_unstable_by(compare);
        let hits = matches
            .into_iter()
            .map(|(_, _, addr)| self.hit(&searcher, addr, 0.))
            .collect::<Result<Vec<_>>>()?;
        let admins = self.admins(
            &searcher,
            &hits
                .iter()
                .flat_map(|h| h.admin_ids.iter().copied())
                .collect(),
        )?;
        Ok(ExplorePage {
            suggestions,
            results: SearchResults {
                hits,
                admins,
                categories: None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_clock_predicates_use_the_schedule_posting() {
        for f in crate::explore::filters() {
            fn has_hours(q: &crate::explore::OsmQuery) -> bool {
                match q {
                    Expr::Term(p) => matches!(p, Predicate::Hours { .. }),
                    Expr::All(xs) | Expr::Any(xs) => xs.iter().any(has_hours),
                }
            }
            assert_eq!(has_hours(&f.osm), dynamic(f).is_some(), "{}", f.name);
        }
    }

    #[test]
    fn planetiler_preserves_every_vocabulary_input() {
        use crate::explore::{OsmQuery, filters};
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

        let manifest =
            include_str!("../../../../planetiler-openmaptiles/src/main/resources/explore-v1.txt");
        assert_eq!(manifest.lines().collect::<HashSet<_>>(), keys);
    }
}
