//! Adapted from OpenGeocode af53fce, src/http/server.rs (Apache-2.0).
//! See third_party/open-geocode. OG exposes the ranker but keeps the
//! HTTP glue private. Keep those steps here so an upstream update can
//! be checked against the corresponding autocomplete_answer.
use super::Engine;
use anyhow::Result;
use geo::{Distance, Haversine, Point};
use open_geocode::{
    categories::is_access_point,
    search::{TextSearchHit, TextSearchOptions, rank_places, suggest},
};

// Upstream search/reach.rs and http/server.rs respectively.
const FAME_GROUP: u16 = 30;
const ACCESS_POINT_M: f64 = 500.0;

impl Engine {
    pub(super) fn autocomplete(&self, options: &TextSearchOptions) -> Result<Vec<TextSearchHit>> {
        let typed = self
            .searcher
            .typed_places(&options.query, &options.countries)?;
        let mut placed = self.searcher.postcode_reading(options)?;
        let postcode = !placed.is_empty();
        if !postcode {
            placed = self.searcher.place_in_area(options)?;
        }
        let mut named = suggest(&self.searcher, &self.places, options, &typed)?;
        if named.is_empty() {
            named = self.searcher.short_named(options)?;
            named.extend(self.places.short_named(options)?);
        }
        // OG already ordered numbered addresses. Other suggestions use
        // the place ranker and the surroundings of this particular focus.
        if !named
            .first()
            .is_some_and(|h| h.features.number == Some(true))
        {
            let caller = self.callers.at(&self.pack, options.focus)?;
            named = rank_places(&self.searcher, options, named, &caller, !placed.is_empty())?;
        }
        if !placed.is_empty() {
            let mut at = 0;
            if !postcode {
                let fame = |hit: &TextSearchHit| -> Result<u16> {
                    Ok(self
                        .pack
                        .records()
                        .prominence(hit.record_id)?
                        .map_or(0, |p| u16::from(p.importance)))
                };
                let mut best = 0;
                for hit in &placed {
                    best = best.max(fame(hit)?);
                }
                for hit in &named {
                    if fame(hit)? < best + FAME_GROUP {
                        break;
                    }
                    at += 1;
                }
            }
            named.splice(at..at, placed);
        }
        let mut seen = std::collections::HashSet::new();
        named.retain(|hit| seen.insert(hit.record_id));
        typed.place(&mut named)?;
        places_before_access_points(&mut named);
        Ok(named)
    }
}

// OG places a venue before a bus stop, parking lot etc. named for
// that venue. Use its category catalogue and Cardinal's text folding.
fn places_before_access_points(hits: &mut [TextSearchHit]) {
    let access = |h: &TextSearchHit| h.record.category.as_deref().is_some_and(is_access_point);
    let mut at = 0;
    while at < hits.len() {
        let hit = &hits[at];
        at += 1;
        if !access(hit) {
            continue;
        }
        let Some(a) = hit.record.point else { continue };
        let name = airmail::text::fold(&hit.record.name);
        let Some(offset) = hits[at..].iter().position(|other| {
            if access(other) || other.record.layer == "address" {
                return false;
            }
            let Some(b) = other.record.point else {
                return false;
            };
            let venue = airmail::text::fold(&other.record.name);
            !venue.is_empty()
                && name
                    .strip_prefix(&venue)
                    .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(' '))
                && Haversine.distance(Point::new(a.lon, a.lat), Point::new(b.lon, b.lat))
                    <= ACCESS_POINT_M
        }) else {
            continue;
        };
        hits[at - 1..=at + offset].rotate_right(1);
        at += 1;
    }
}
