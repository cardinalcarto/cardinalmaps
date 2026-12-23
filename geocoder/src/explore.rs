use crate::catalog::Catalog;
use airmail::{
    explore::{HoursFilter, OsmQuery, Predicate, parse},
    geometry::bbox_rects,
    index::SearchHit,
};
use airmail_service::{
    api::{DEFAULT_LIMIT, MAX_LIMIT},
    error::Problem,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use geo::{Distance, Haversine, Point};
use opening_hours::{
    Context, OpeningHours,
    localization::{Coordinates, TzLocation},
};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    chips: Vec<String>,
    bbox: [f64; 4],
    focus: Option<[f64; 2]>,
    limit: Option<usize>,
    pub lang: Option<String>,
}

fn valid([x, y]: [f64; 2]) -> bool {
    (-180.0..=180.).contains(&x) && (-90.0..=90.).contains(&y)
}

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
    let _ = TzLocation::from_coords(Coordinates::new(0., 0.).unwrap());
}

fn hours(filter: HoursFilter, raw: &str, p: Point, now: DateTime<Utc>) -> bool {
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

impl Request {
    pub fn query(&self) -> Result<OsmQuery, Problem> {
        let bad = |key: &str, reason: &str| {
            Problem::invalid_params(vec![(key.to_string(), reason.to_string())])
        };
        let [w, s, e, n] = self.bbox;
        if !valid([w, s]) || !valid([e, n]) || s >= n || w == e {
            return Err(bad("bbox", "expected west,south,east,north"));
        }
        if self.focus.is_some_and(|p| !valid(p)) {
            return Err(bad("focus", "expected longitude,latitude"));
        }
        if self.limit.is_some_and(|l| !(1..=MAX_LIMIT).contains(&l)) {
            return Err(bad("limit", "must be 1 to 50"));
        }
        if !(1..=16).contains(&self.chips.len()) {
            return Err(bad("chips", "expected 1 to 16 chips"));
        }
        self.chips
            .iter()
            .map(|s| {
                parse(s)
                    .map(|q| q.to_osm())
                    .map_err(|e| bad("chips", &e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(OsmQuery::All)
    }

    pub fn run(
        &self,
        catalog: &Catalog,
        db: &rusqlite::Connection,
        query: OsmQuery,
    ) -> Result<Vec<SearchHit>> {
        self.nearest(db, &query, &catalog.counts)?
            .into_iter()
            .map(|id| catalog.by_row(db, id))
            .collect()
    }

    fn nearest(
        &self,
        db: &rusqlite::Connection,
        query: &OsmQuery,
        counts: &HashMap<String, i64>,
    ) -> Result<Vec<i64>> {
        let focus = Point::from(self.focus.unwrap_or_else(|| midpoint(self.bbox)));
        let now = Utc::now();
        let mut nearby = vec![];
        let terms =
            anchors(query, counts).ok_or_else(|| anyhow::anyhow!("chip has no positive anchor"))?;
        // The primary key starts with (term, y). Read both halves of
        // that range in order of increasing latitude difference.
        let range =
            "SELECT id,x,y FROM pins WHERE term=? AND y BETWEEN ? AND ? AND x BETWEEN ? AND ?";
        let mut north = db.prepare(&format!("{range} ORDER BY y ASC"))?;
        let mut south = db.prepare(&format!("{range} ORDER BY y DESC"))?;
        let limit = self.limit.unwrap_or(DEFAULT_LIMIT);
        let mut tags = db.prepare("SELECT tags FROM objects WHERE rowid=?")?;
        // A common chip in a large viewport can have millions of pins.
        // Only keep the nearest verified matches between batches. Any pin
        // discarded here already has at least limit better matches.
        let mut matches: Vec<(f64, i64)> = vec![];
        let mut flush = |nearby: &mut Vec<(f64, i64, Point)>| -> Result<Option<f64>> {
            nearby.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            nearby.dedup_by_key(|p| p.1);
            for (distance, id, point) in nearby.drain(..) {
                let key = (distance, id);
                if matches.len() == limit && key >= matches[limit - 1] {
                    break;
                }
                let Err(slot) =
                    matches.binary_search_by(|&(d, i)| d.total_cmp(&distance).then(i.cmp(&id)))
                else {
                    continue;
                };
                let raw: Vec<u8> = tags.query_row([id], |r| r.get(0))?;
                let values: Vec<(String, String)> = serde_json::from_slice(&raw)?;
                if query.matches_with_hours(&values, &|f, v| hours(f, v, point, now)) {
                    matches.insert(slot, key);
                    matches.truncate(limit);
                }
            }
            Ok(matches.get(limit - 1).map(|m| m.0))
        };
        let mut radius = None;
        for b in bbox_rects(self.bbox) {
            for term in &terms {
                for (scan, lo, hi) in [
                    (&mut north, b.min().y.max(focus.y()), b.max().y),
                    (&mut south, b.min().y, b.max().y.min(focus.y().next_down())),
                ] {
                    if lo > hi {
                        continue;
                    }
                    let mut rows =
                        scan.query(rusqlite::params![term, lo, hi, b.min().x, b.max().x])?;
                    while let Some(row) = rows.next()? {
                        let point = Point::new(row.get(1)?, row.get(2)?);
                        let distance = Haversine.distance(focus, point);
                        if let Some(worst) = radius
                            && distance > worst
                        {
                            // At a given latitude, the closest possible
                            // point shares the focus longitude. Keep ties
                            // for the row ID tiebreaker. The bound holds
                            // across the dateline and outside the viewport.
                            if Haversine.distance(focus, Point::new(focus.x(), point.y())) > worst {
                                break;
                            }
                            continue;
                        }
                        nearby.push((distance, row.get(0)?, point));
                        if nearby.len() == 4096 {
                            radius = flush(&mut nearby)?;
                        }
                    }
                }
            }
        }
        flush(&mut nearby)?;
        Ok(matches.into_iter().map(|(_, id)| id).collect())
    }
}

// Return a superset of the matches without distributing AND over OR.
// Any one conjunct is necessary. Every disjunct must be represented.
// Counts only affect the cost, never membership. A missing key cannot
// enumerate candidates by itself.
fn anchors(q: &OsmQuery, counts: &HashMap<String, i64>) -> Option<BTreeSet<String>> {
    match q {
        OsmQuery::Term(Predicate::Exact(t)) => {
            Some(BTreeSet::from([format!("{}={}", t.key, t.value)]))
        }
        OsmQuery::Term(Predicate::Hours { .. }) => Some(BTreeSet::from(["opening_hours".into()])),
        OsmQuery::Term(Predicate::Missing { .. }) => None,
        OsmQuery::All(xs) => xs
            .iter()
            .filter_map(|x| anchors(x, counts))
            .min_by_key(|set| {
                set.iter()
                    .map(|term| counts.get(term).copied().unwrap_or(0))
                    .sum::<i64>()
            }),
        OsmQuery::Any(xs) => {
            let mut terms = BTreeSet::new();
            for x in xs {
                terms.extend(anchors(x, counts)?)
            }
            Some(terms)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airmail::explore::filters;
    use serde_json::json;

    #[test]
    fn outward_scan_matches_exhaustive_order() -> Result<()> {
        let db = rusqlite::Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE pins(term TEXT, y REAL, x REAL, id INTEGER,
                               PRIMARY KEY(term,y,x,id)) WITHOUT ROWID;
             CREATE TABLE objects(id INTEGER PRIMARY KEY, tags BLOB);",
        )?;
        // More than a batch per hemisphere. Repeated points exercise
        // equal-distance ties. Some candidates fail the other chip.
        let mut points = vec![];
        let mut pin = db.prepare("INSERT INTO pins VALUES('amenity=restaurant',?,?,?)")?;
        let mut object = db.prepare("INSERT INTO objects VALUES(?,?)")?;
        for id in 1..=24000_i64 {
            let i = id / 2;
            let x = if i % 2 == 0 { 179.75 } else { -179.5 };
            let y = ((i * 73) % 181 - 90) as f64;
            let valid = i % 3 != 0;
            let cuisine = if valid { "thai" } else { "italian" };
            let tags = [("amenity", "restaurant"), ("cuisine", cuisine)];
            pin.execute(rusqlite::params![y, x, id])?;
            object.execute(rusqlite::params![id, serde_json::to_vec(&tags)?])?;
            if valid {
                points.push((id, Point::new(x, y)));
            }
        }
        let counts = HashMap::from([("cuisine=thai".to_string(), 50000)]);
        for (bbox, focus) in [
            ([-180., -90., 180., 90.], [179., 0.]),
            ([170., -85., -170., 85.], [-179., -20.]),
            ([170., -50., 180., 50.], [179., 90.]),
            ([-180., 0., -170., 90.], [0., -80.]),
        ] {
            let request: Request = serde_json::from_value(json!({
                "bbox": bbox, "focus": focus, "chips":["restaurant","thai"],"limit":13
            }))?;
            let query = request.query().unwrap();
            let rects = bbox_rects(bbox);
            let mut expected: Vec<_> = points
                .iter()
                .filter(|(_, p)| rects.iter().any(|b| geo::Intersects::intersects(b, p)))
                .map(|&(id, p)| (Haversine.distance(Point::from(focus), p), id))
                .collect();
            expected.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let expected: Vec<_> = expected.iter().take(13).map(|m| m.1).collect();
            assert_eq!(request.nearest(&db, &query, &counts)?, expected);
        }
        Ok(())
    }

    #[test]
    fn every_chip_can_enumerate_candidates() {
        for filter in filters() {
            let terms =
                anchors(&filter.osm, &HashMap::new()).unwrap_or_else(|| panic!("{}", filter.name));
            assert!(!terms.is_empty());
            assert!(
                terms.iter().all(|s| s == &s.to_ascii_lowercase()),
                "{}",
                filter.name
            );
        }
    }

    #[test]
    fn intersection_can_use_rarest_union_but_checks_all_tags() {
        let request: Request = serde_json::from_value(json!({
            "bbox":[170.,-20.,-170.,20.],
            "chips":["restaurant","vietnamese | thai"]
        }))
        .unwrap();
        let query = request.query().unwrap();
        assert_eq!(midpoint(request.bbox), [180., 0.]);
        let counts = HashMap::from([("amenity=restaurant".to_string(), 500)]);
        let terms = anchors(&query, &counts).unwrap();
        assert!(terms.contains("cuisine=vietnamese") && terms.contains("cuisine=thai"));
        assert!(!terms.contains("amenity=restaurant"));
        assert!(!query.matches(&[("cuisine", "thai")]));
        assert!(query.matches(&[("amenity", "restaurant"), ("cuisine", "pizza; Thai")]));
    }

    #[test]
    fn reject_invalid_requests() {
        for body in [
            json!({"bbox":[0,0,1,1],"chips":[]}),
            json!({"bbox":[0,0,1,1],"chips":["no_such_chip"]}),
            json!({"bbox":[-190,0,1,1],"chips":["coffee"]}),
            json!({"bbox":[0,0,1,1],"chips":["coffee"],"limit":51}),
        ] {
            assert!(
                serde_json::from_value::<Request>(body)
                    .unwrap()
                    .query()
                    .is_err()
            );
        }
    }

    #[test]
    fn opening_hours_use_local_clock() {
        let point = Point::new(-122.33, 47.62);
        let now = "2026-07-13T16:30:00Z".parse().unwrap();
        assert!(hours(
            HoursFilter::OpenNow,
            "Mo 09:00-10:00; Tu off",
            point,
            now
        ));
        assert!(!hours(HoursFilter::OpenNow, "Mo 16:00-18:00", point, now));
        assert!(!hours(HoursFilter::OpenNow, "invalid", point, now));
        assert!(hours(HoursFilter::Open24Hours, "24/7", point, now));
        assert!(hours(
            HoursFilter::Open24Hours,
            "Mo-Su 00:00-24:00",
            point,
            now
        ));
        assert!(!hours(
            HoursFilter::Open24Hours,
            "Mo-Fr 00:00-24:00",
            point,
            now
        ));
    }
}
