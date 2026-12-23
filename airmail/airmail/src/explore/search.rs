//! Shared Explore semantics for the server and downloaded map tiles.
use super::{HoursFilter, OsmQuery};
use chrono::{DateTime, Utc};
use geo::{Distance, Haversine, Point};
use opening_hours::{
    Context, OpeningHours,
    localization::{Coordinates, TzLocation},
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
    let _ = TzLocation::from_coords(Coordinates::new(0., 0.).unwrap());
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

/// A viewport candidate with its original OSM tags and stable POI ID.
pub struct Candidate<'a> {
    pub id: u64,
    pub center: Point,
    pub tags: &'a [(String, String)],
}

/// Return indices into a bounded, deduplicated viewport. Evaluate the full
/// expression before limiting. The nearest-first scan avoids parsing the
/// opening hours of more distant places once a page is full.
pub fn nearest<'a>(
    query: &OsmQuery,
    places: impl Iterator<Item = Candidate<'a>>,
    focus: Point,
    limit: usize,
) -> Vec<usize> {
    let now = Utc::now();
    let mut ordered = places
        .enumerate()
        .map(|(i, p)| (Haversine.distance(focus, p.center), i, p))
        .collect::<Vec<_>>();
    ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.2.id.cmp(&b.2.id)));
    ordered
        .into_iter()
        .filter_map(|(_, i, p)| {
            query
                .matches_with_hours(p.tags, &|filter, raw| hours(filter, raw, p.center, now))
                .then_some(i)
        })
        .take(limit)
        .collect()
}
