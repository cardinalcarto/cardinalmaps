//! Resolve area spans against the same WOF aliases used at indexing time.
use crate::wof::WofPlaces;
use airmail::{categories::QueryCategories, index::SearchRequest, poi::AdminBand};
use airmail_tagger::{
    Tagger,
    features::{AreaMatch, Quality},
    labels::Tag,
    tagger::query,
};
use geo::{Distance, Haversine, Point};
use std::collections::HashMap;

#[derive(Default)]
pub struct Gazetteer(HashMap<String, Vec<u64>>);

pub struct Intent {
    pub subject: String,
    pub admins: Vec<u64>,
    pub areas: Vec<Vec<u64>>,
    pub categories: Option<QueryCategories>,
    pub terms: Vec<(String, f32)>,
    pub diets: Vec<String>,
}

impl Gazetteer {
    pub fn new(places: &WofPlaces) -> Self {
        let mut gaz = Self::default();
        for area in places.records() {
            for n in area.names.iter().filter(|n| n.is_searchable()) {
                let key = query(&n.name, false, None).words.join(" ");
                let ids = gaz.0.entry(key).or_default();
                if ids.last() != Some(&area.id) {
                    ids.push(area.id);
                }
            }
        }
        gaz
    }

    // "Seattle WA" and "WA, Seattle" both identify Seattle. Require the
    // actual WOF ancestor relationship before treating either as an area.
    fn admins(&self, places: &WofPlaces, words: &[String]) -> Vec<u64> {
        if words.len() > 12 {
            return vec![];
        }
        let mut out = self.0.get(&words.join(" ")).cloned().unwrap_or_default();
        for split in 1..words.len() {
            let (Some(a), Some(b)) = (
                self.0.get(&words[..split].join(" ")),
                self.0.get(&words[split..].join(" ")),
            ) else {
                continue;
            };
            for (children, parents) in [(a, b), (b, a)] {
                for &child in children {
                    if places
                        .record(child)
                        .is_some_and(|c| c.ancestors.iter().any(|p| parents.contains(p)))
                    {
                        out.push(child);
                    }
                }
            }
        }
        out
    }

    pub fn interpret(
        &self,
        places: &WofPlaces,
        req: &SearchRequest,
        tagger: Option<&Tagger>,
        focus: Option<[f64; 2]>,
    ) -> Intent {
        let q = query(
            req.text,
            req.prefix && !req.text.ends_with(char::is_whitespace),
            focus,
        );
        let admins = self.admins(places, &q.words);
        let mut spans = Vec::new();
        for start in 0..q.words.len() {
            for end in start + 1..=q.words.len().min(start + 6) {
                let Some(ids) = self.0.get(&q.words[start..end].join(" ")) else {
                    continue;
                };
                for id in ids {
                    let Some(a) = places.record(*id) else {
                        continue;
                    };
                    let Some(band) = AdminBand::of(&a.placetype) else {
                        continue;
                    };
                    spans.push(AreaMatch {
                        start,
                        end,
                        band: band.as_str(),
                        quality: Quality::Exact,
                        importance: a.importance() as f32,
                        distance_km: focus
                            .zip(a.label)
                            .map(|(xy, p)| (Haversine.distance(Point::from(xy), p) / 1000.) as f32),
                        inside: vec![],
                    });
                }
            }
        }
        spans.sort_by_key(|s| (s.start, s.end, s.band));
        let mut areas = vec![];
        let mut subject = req.text.trim().to_owned();
        if let Some(reading) = tagger.and_then(|t| t.interpret(&q, &spans, 1, 1.).pop()) {
            let venue: Vec<_> = q
                .words
                .iter()
                .zip(&reading.tags)
                .filter_map(|(word, t)| (*t == Tag::Venue).then_some(word.as_str()))
                .collect();
            if !venue.is_empty() {
                let mut valid = true;
                let mut i = 0;
                while i < reading.tags.len() {
                    let tag = reading.tags[i];
                    if tag.band().is_none() {
                        i += 1;
                        continue;
                    }
                    let start = i;
                    while reading.tags.get(i) == Some(&tag) {
                        i += 1;
                    }
                    if let Some(ids) = self.0.get(&q.words[start..i].join(" ")) {
                        areas.push(ids.clone());
                    } else {
                        valid = false;
                    }
                }
                if valid {
                    subject = venue.join(" ");
                } else {
                    areas.clear();
                }
            }
        }
        if !admins.is_empty() {
            areas.clear();
        }
        let eligible = admins.is_empty()
            && subject.chars().count() >= 3
            && !subject.chars().any(char::is_numeric);
        let categories = req
            .model
            .filter(|_| eligible)
            .map(|m| m.understand(&subject));
        let mut terms = categories
            .as_ref()
            .map(QueryCategories::terms)
            .unwrap_or_default();
        // With a model, an empty prediction is meaningful. Loading OG's
        // multilingual fallback on every unrecognized prefix also costs
        // about 80 MiB on the first miss.
        if eligible
            && categories.is_none()
            && let Some(tags) = og::categories::of_query(&subject)
        {
            terms.extend(tags.into_iter().map(|tag| (tag.replacen(' ', "=", 1), 1.)));
        }
        let diets = categories
            .iter()
            .flat_map(|c| &c.diets)
            .flat_map(|(diet, _)| {
                airmail::categories::DIET_POSITIVE_VALUES
                    .iter()
                    .map(move |v| format!("diet:{diet}={v}"))
            })
            .collect();
        Intent {
            admins,
            subject,
            areas,
            categories,
            terms,
            diets,
        }
    }
}
