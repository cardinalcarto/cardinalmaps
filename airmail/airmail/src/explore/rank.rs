//! Rank possible next actions. The prior describes what someone might want
//! to decide. A POI having a tag is never, on its own, a reason to suggest it.
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use super::{Expr, Filter, HoursFilter, OsmQuery, Predicate, Query, filters, resolve};

pub type Tags = HashMap<String, String>;
type Concept = &'static Filter;

const MATRIX: &str = include_str!("../../dictionaries/explore_refinements.txt");
const LIMIT: usize = 10;

struct Priors {
    initial: Vec<Concept>,
    contexts: HashMap<&'static str, Vec<Concept>>,
    groups: HashMap<&'static str, Vec<Concept>>,
}

static PRIORS: LazyLock<Priors> = LazyLock::new(|| {
    let mut rows = Priors {
        initial: Vec::new(),
        contexts: HashMap::new(),
        groups: HashMap::new(),
    };
    for line in MATRIX.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, values) = line.split_once(" = ").expect(line);
        let row = values
            .split_whitespace()
            .map(|name| resolve(name).expect(name))
            .collect();
        if key == "*" {
            rows.initial = row;
        } else if let Some(group) = key.strip_prefix('@') {
            rows.groups.insert(group, row);
        } else {
            rows.contexts.insert(key, row);
        }
    }
    rows
});

/// Only maps built with the full Explore vocabulary can distinguish a
/// missing tag (e.g. takeaway on fast food) from an omitted column.
pub const TILE_VERSION_KEY: &str = "cardinal:explore";

/// Empty and unavailable have different meanings. Older downloads only
/// have some keys. Even a full inventory lacks the place's time zone.
#[derive(Clone, Copy)]
pub enum Inventory<'a> {
    Unknown,
    Basemap(&'a [Tags]),
    Osm(&'a [Tags]),
}

fn legacy_tile_key(key: &str) -> bool {
    // Original OSM tags retained before the first versioned Explore tiles.
    matches!(
        key,
        "amenity"
            | "shop"
            | "emergency"
            | "craft"
            | "healthcare"
            | "office"
            | "tourism"
            | "natural"
            | "cuisine"
            | "building"
            | "wheelchair"
            | "elevator"
            | "opening_hours"
            | "access"
            | "fee"
            | "reservation"
            | "payment:cash"
            | "railway"
            | "highway"
            | "public_transport"
            | "aeroway"
            | "aerialway"
            | "leisure"
            | "historic"
            | "man_made"
            | "barrier"
    ) || key.starts_with("diet:")
        || key.starts_with("toilets:")
}

fn supports_tag(term: Predicate, legacy: bool) -> bool {
    match term {
        Predicate::Exact(t) => !legacy || legacy_tile_key(t.key),
        Predicate::Missing { missing } => !legacy || legacy_tile_key(missing),
        // Both inventories retain opening_hours. Only OpenNow needs a local clock.
        Predicate::Hours { opening_hours } => opening_hours == HoursFilter::Open24Hours,
    }
}

pub(super) fn supported(q: &OsmQuery, legacy: bool) -> bool {
    q.supported_by(&|term| supports_tag(term, legacy))
}

fn matches(term: Predicate, poi: &Tags) -> bool {
    match term {
        Predicate::Exact(t) => poi.get(t.key).is_some_and(|v| t.matches_value(v)),
        Predicate::Missing { missing } => !poi.contains_key(missing),
        Predicate::Hours { .. } => poi.get("opening_hours").is_some_and(|v| v.trim() == "24/7"),
    }
}

// Expand a sparse POI into candidate filters via its mapped pairs. Check
// each full predicate afterwards (some require multiple tags on one POI).
// This avoids scanning the entire vocabulary per POI on the initial sheet.
type ByValue = HashMap<&'static str, Vec<Concept>>;
type ByKey = HashMap<&'static str, ByValue>;
fn reverse_index(concepts: impl Iterator<Item = Concept>) -> ByKey {
    fn index(q: &OsmQuery, f: Concept, tags: &mut ByKey) {
        match q {
            Expr::Term(Predicate::Exact(t)) => {
                tags.entry(t.key)
                    .or_default()
                    .entry(t.value)
                    .or_default()
                    .push(f);
            }
            Expr::Term(Predicate::Missing { missing }) => {
                // Retain the column for verification. Only positive tags suggest candidates.
                tags.entry(missing).or_default();
            }
            Expr::Term(Predicate::Hours { .. }) => (),
            Expr::Any(xs) | Expr::All(xs) => {
                for x in xs {
                    index(x, f, tags);
                }
            }
        }
    }
    let mut table = HashMap::new();
    for f in concepts {
        index(&f.osm, f, &mut table);
    }
    table
}
static BY_TAG: LazyLock<ByKey> =
    LazyLock::new(|| reverse_index(filters().iter().filter(|f| personal(f))));
#[cfg(feature = "explore-search")]
pub(super) fn indexed_concepts(tags: &[(String, String)]) -> Vec<Concept> {
    static ALL: LazyLock<ByKey> = LazyLock::new(|| reverse_index(filters().iter()));
    let mut candidates = mapped(&ALL, tags.iter().map(|(k, v)| (k, v)));
    candidates.retain(|f| f.osm.matches_with_hours(tags, &|_, _| false));
    candidates
}

/// Only these columns are inputs to passive personalization. Keep stored
/// names, addresses, notes and contact fields out of a ranking request.
pub fn history_keys() -> impl Iterator<Item = &'static str> {
    BY_TAG.keys().copied()
}

fn destinations(poi: &Tags) -> Vec<Concept> {
    let mut candidates = mapped(&BY_TAG, poi.iter());
    candidates.retain(|f| f.osm.evaluate(&|term| matches(term, poi)));
    candidates
}

fn mapped<'a>(index: &ByKey, tags: impl Iterator<Item = (&'a String, &'a String)>) -> Vec<Concept> {
    let mut candidates = Vec::new();
    for (key, raw) in tags {
        let Some(values) = index.get(key.as_str()) else {
            continue;
        };
        for value in raw.split(';').map(str::trim) {
            let lower;
            let lookup = if value.bytes().any(|b| b.is_ascii_uppercase()) {
                lower = value.to_ascii_lowercase();
                lower.as_str()
            } else {
                value
            };
            if let Some(list) = values.get(lookup) {
                candidates.extend_from_slice(list);
            }
        }
    }
    candidates.sort_unstable_by_key(|f| f.name);
    candidates.dedup_by_key(|f| f.name);
    candidates
}

/// A sufficient (conservative) implication test for tag predicates.
/// The dictionary includes diet:vegan=only in both vegan_options and
/// dairy_free_options, so either follows from vegan_only.
fn implies(a: &OsmQuery, b: &OsmQuery) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Expr::Any(xs), _) => xs.iter().all(|x| implies(x, b)),
        (_, Expr::All(xs)) => xs.iter().all(|x| implies(a, x)),
        (Expr::All(xs), _) => xs.iter().any(|x| implies(x, b)),
        (_, Expr::Any(xs)) => xs.iter().any(|x| implies(a, x)),
        (Expr::Term(x), Expr::Term(y)) => {
            x == y
                || matches!(
                    (x, y),
                    (
                        Predicate::Hours {
                            opening_hours: HoursFilter::Open24Hours
                        },
                        Predicate::Hours {
                            opening_hours: HoursFilter::OpenNow
                        }
                    )
                )
        }
    }
}

fn facets(group: &str) -> bool {
    matches!(
        group,
        "Diet"
            | "Hours"
            | "Service"
            | "Accessibility"
            | "Features"
            | "Medical specialties"
            | "Religious affiliation"
    )
}

fn collect<'a>(query: &'a Query, context: &mut Vec<Concept>, alternatives: &mut Vec<&'a [Query]>) {
    match query {
        Expr::Term(filter) => context.push(filter),
        Expr::All(parts) => {
            for part in parts {
                collect(part, context, alternatives);
            }
        }
        Expr::Any(parts) => alternatives.push(parts),
    }
}

/// Only evidence of the *kind of destination* contributes to passive
/// personalization. Avoid inferring health, religion, or access needs from
/// places visited. An explicitly chosen filter is stronger evidence.
#[derive(Default)]
pub struct Preferences {
    weights: HashMap<&'static str, f32>,
    pairs: HashMap<(&'static str, &'static str), usize>,
}

fn personal(f: Concept) -> bool {
    matches!(
        f.group,
        "Dining"
            | "Drinks"
            | "Cuisines"
            | "Dishes"
            | "Food shopping"
            | "Shopping"
            | "Culture"
            | "Entertainment"
            | "Outdoors"
            | "Facilities"
            | "Sports"
            | "Lodging"
            | "Driving"
    ) && !matches!(
        f.name,
        "food" | "place_of_worship" | "monastery" | "cemetery"
    )
}

impl Preferences {
    /// Saved and recent rows are deduplicated by place upstream, newest first.
    #[must_use]
    pub fn new(saved: &[Tags], recent: &[Tags], sessions: &[Vec<Query>]) -> Self {
        let mut profile = Self::default();
        for (places, weight) in [(saved, 1.0), (recent, 0.5)] {
            for (i, place) in places.iter().take(100).enumerate() {
                for f in destinations(place) {
                    *profile.weights.entry(f.name).or_default() += weight / (1.0 + i as f32 / 20.0);
                }
            }
        }
        for selection in sessions.iter().rev().take(20) {
            let mut terms = vec![];
            let mut unions = vec![];
            for q in selection {
                collect(q, &mut terms, &mut unions);
            }
            if !unions.is_empty() {
                continue;
            }
            terms.sort_unstable_by_key(|f| f.name);
            terms.dedup_by_key(|f| f.name);
            for &f in &terms {
                if personal(f) || f.group == "Diet" {
                    *profile.weights.entry(f.name).or_default() += 3.0;
                }
            }
            if let [a, b] = terms.as_slice()
                && ((personal(a) && (personal(b) || b.group == "Diet"))
                    || (personal(b) && a.group == "Diet"))
            {
                *profile.pairs.entry((a.name, b.name)).or_default() += 1;
            }
        }
        profile
    }
}

#[derive(Debug)]
pub struct Suggestion {
    pub query: Query,
    pub label: String,
    /// None if missing columns or incomplete coverage prevent a count.
    pub count: Option<usize>,
}

/// Presentation only. Never used to interpret submitted text.
pub fn label(q: &Query) -> String {
    match q {
        Expr::Term(f) => match f.name {
            "open_now" => "Open now".into(),
            "open_24_hours" => "Open 24 hours".into(),
            "wifi" => "Wi-Fi".into(),
            "atm" => "ATM".into(),
            "free" => "No fee".into(),
            "ev_charging" => "EV charging".into(),
            "rv_park" => "RV park".into(),
            "barbecue" => "BBQ".into(),
            "clothing_store" => "Clothing stores".into(),
            "sports_center" => "Sports centers".into(),
            "sports_field" => "Sports fields".into(),
            "lit" => "With lighting".into(),
            "indoor" => "Indoors".into(),
            "outdoor" => "Outdoors".into(),
            "vegan_only" => "Exclusively vegan".into(),
            "vegetarian_only" => "Exclusively vegetarian".into(),
            _ => {
                let mut name = f.name.replace('_', " ");
                name[..1].make_ascii_uppercase();
                name
            }
        },
        // Human-readable titles for the six multi-tag destination classes.
        Expr::All(parts) => match q.to_string().as_str() {
            "climbing & sports_center" => "Climbing gym".into(),
            "running & track" => "Running track".into(),
            "sports_field & tennis" => "Tennis court".into(),
            "pickleball & sports_field" => "Pickleball court".into(),
            "basketball & sports_field" => "Basketball court".into(),
            "soccer & sports_field" => "Soccer field".into(),
            _ => parts.iter().map(label).collect::<Vec<_>>().join(" + "),
        },
        Expr::Any(parts) => parts.iter().map(label).collect::<Vec<_>>().join(" or "),
    }
}

struct Choice {
    suggestion: Suggestion,
    score: f32,
    group: &'static str,
    hits: Option<Vec<usize>>,
}

fn time_bonus(name: &str, hour: u8) -> f32 {
    match (name, hour) {
        ("coffee" | "breakfast" | "bakery", 5..=10)
        | ("brunch", 9..=12)
        | ("lit" | "open_now" | "open_24_hours", 0..=5 | 19..=23) => 0.14,
        ("breakfast" | "brunch", 15..=23) => -0.25,
        _ => 0.0,
    }
}

#[derive(Default)]
struct Candidates {
    priors: BTreeMap<String, (Query, f32, &'static str)>,
    local: HashMap<&'static str, Vec<usize>>,
}

enum Row<'a> {
    Tags(&'a Tags),
    #[cfg(feature = "explore-search")]
    Concepts(&'a [Concept]),
}

impl Row<'_> {
    fn destinations(&self) -> Vec<Concept> {
        match self {
            Self::Tags(tags) => destinations(tags),
            #[cfg(feature = "explore-search")]
            Self::Concepts(items) => items.iter().copied().filter(|f| personal(f)).collect(),
        }
    }
    fn matches(&self, _q: &Query, osm: &OsmQuery) -> bool {
        match self {
            Self::Tags(tags) => osm.evaluate(&|term| matches(term, tags)),
            #[cfg(feature = "explore-search")]
            Self::Concepts(items) => _q.evaluate(&|f| items.iter().any(|i| i.name == f.name)),
        }
    }
}

// Keep local matches so scoring the initial sheet does not repeat the index work.
fn candidates(selected: &[Query], profile: &Preferences, remaining: Option<&[Row]>) -> Candidates {
    let mut terms = vec![];
    let mut alternatives = vec![];
    for q in selected {
        collect(q, &mut terms, &mut alternatives);
    }
    // After narrowing a union, don't keep asking the user to pick from it.
    let constraints = Expr::All(terms.iter().map(|f| f.osm.clone()).collect());
    alternatives.retain(|parts| !parts.iter().any(|q| implies(&constraints, &q.to_osm())));
    let mut candidates = Candidates::default();
    let mut offer = |q: Query, score: f32, group| {
        let entry = candidates
            .priors
            .entry(q.to_string())
            .or_insert((q, score, group));
        entry.1 = entry.1.max(score);
    };
    for part in alternatives.iter().flat_map(|parts| parts.iter()) {
        offer(part.clone(), 1.4, "Alternatives");
    }
    let mut row = |entries: &[Concept], base: f32| {
        for (index, f) in entries.iter().enumerate() {
            offer(Expr::Term(f), base / (1.0 + index as f32 * 0.06), f.group);
        }
    };
    if selected.is_empty() {
        row(&PRIORS.initial, 1.0);
    } else {
        let has_destination = !alternatives.is_empty() || terms.iter().any(|f| !facets(f.group));
        let specific = terms.iter().any(|f| {
            matches!(
                f.group,
                "Diet" | "Medical specialties" | "Service" | "Religious affiliation"
            )
        });
        for f in &terms {
            // A selected specialization carries the context. Expanding the
            // ancestor again, e.g. food after restaurant, offers competing
            // destinations. Don't discard siblings merely for sharing a group.
            if terms.iter().any(|other| {
                f.name != other.name && implies(&other.osm, &f.osm) && !implies(&f.osm, &other.osm)
            }) {
                continue;
            }
            if specific && matches!(f.group, "Hours" | "Accessibility" | "Features") {
                continue;
            }
            if has_destination && facets(f.group) {
                // An explicit diet can always be narrowed to an exclusive one.
                if f.group == "Diet"
                    && let Some(root) = f.name.strip_suffix("_options")
                    && let Some(stricter) = resolve(&format!("{root}_only"))
                {
                    row(&[stricter], 0.96);
                }
                continue;
            }
            if let Some(entries) = PRIORS.contexts.get(f.name) {
                row(entries, 1.0);
            }
            if let Some(entries) = PRIORS.groups.get(f.group) {
                row(entries, 0.62);
            }
        }
        if !alternatives.is_empty() {
            for name in ["open_now", "wheelchair_accessible"] {
                if let Some(f) = resolve(name) {
                    row(&[f], 0.75);
                }
            }
        }
    }

    if terms
        .iter()
        .any(|f| matches!(f.group, "Dining" | "Drinks" | "Cuisines" | "Dishes"))
    {
        for (&name, &weight) in &profile.weights {
            let Some(f) = resolve(name) else {
                continue;
            };
            if weight > 0.0 && f.group == "Diet" {
                offer(Expr::Term(f), 0.78, f.group);
            }
        }
    }
    if selected.is_empty() {
        // Surface a familiar place type even if it isn't in the initial row.
        for (&name, &weight) in &profile.weights {
            let Some(f) = resolve(name) else {
                continue;
            };
            if weight >= 1.5 && personal(f) {
                offer(Expr::Term(f), 0.64, f.group);
            }
        }
        for (&(a, b), &count) in &profile.pairs {
            if count >= 2
                && let (Some(a), Some(b)) = (resolve(a), resolve(b))
            {
                offer(
                    Expr::All(vec![Expr::Term(a), Expr::Term(b)]),
                    1.1,
                    "Favorites",
                );
            }
        }
        // A useful local fallback when none of the usual starting points exist.
        if let Some(rows) = remaining {
            for (i, poi) in rows.iter().enumerate() {
                for f in poi.destinations() {
                    let hits = candidates.local.entry(f.name).or_default();
                    if hits.is_empty() {
                        offer(Expr::Term(f), 0.2, f.group);
                    }
                    hits.push(i);
                }
            }
        }
    }

    candidates
}

/// Rank compatible refinements in a stable order. No suggestions are ever
/// applied automatically. The local hour only affects the ranking.
#[must_use]
pub fn suggest(
    selected: &[Query],
    inventory: Inventory<'_>,
    profile: &Preferences,
    hour: u8,
) -> Vec<Suggestion> {
    let active = Expr::All(selected.iter().map(Query::to_osm).collect());
    let (places, legacy) = match inventory {
        Inventory::Unknown => (None, false),
        Inventory::Osm(rows) => (Some(rows), false),
        // A viewport can straddle old and new downloads. Use the common
        // subset until every row carries the full set of columns.
        Inventory::Basemap(rows) => (
            Some(rows),
            rows.iter()
                .any(|row| row.get(TILE_VERSION_KEY).map(String::as_str) != Some("1")),
        ),
    };
    let supports = |term| supports_tag(term, legacy);
    let complete = active.supported_by(&supports);
    // Keep a superset if a required column is missing. An uncheckable
    // alternative can still succeed, but e.g. open_now cannot make a cafe
    // into a museum. This relaxation only bounds the ranking candidates.
    let remaining = places.map(|rows| {
        rows.iter()
            .filter(|poi| active.evaluate(&|term| !supports(term) || matches(term, poi)))
            .map(Row::Tags)
            .collect::<Vec<_>>()
    });
    score(selected, profile, hour, remaining, legacy, complete)
}

// The index has already intersected the active chips and evaluated schedules.
#[cfg(feature = "explore-search")]
pub(super) fn suggest_indexed(
    selected: &[Query],
    rows: &[Vec<Concept>],
    profile: &Preferences,
    hour: u8,
    legacy: bool,
) -> Vec<Suggestion> {
    let remaining = rows.iter().map(|row| Row::Concepts(row)).collect();
    score(selected, profile, hour, Some(remaining), legacy, true)
}

fn score(
    selected: &[Query],
    profile: &Preferences,
    hour: u8,
    remaining: Option<Vec<Row>>,
    legacy: bool,
    complete: bool,
) -> Vec<Suggestion> {
    let active = Expr::All(selected.iter().map(Query::to_osm).collect());
    if remaining.as_ref().is_some_and(Vec::is_empty) {
        return vec![];
    }

    let mut candidates = candidates(selected, profile, remaining.as_deref());
    let mut choices = Vec::new();
    for (q, mut score, group) in candidates.priors.into_values() {
        let osm = q.to_osm();
        if implies(&active, &osm) {
            continue;
        }
        if let Expr::Term(f) = &q {
            score += time_bonus(f.name, hour);
            if let Some(weight) = profile.weights.get(f.name) {
                score += 0.55 * weight / (weight + 2.0);
            }
        }
        let hits = remaining
            .as_ref()
            .filter(|_| supported(&osm, legacy))
            .map(|rows| {
                if let Expr::Term(f) = &q
                    && selected.is_empty()
                    && personal(f)
                {
                    return candidates.local.remove(f.name).unwrap_or_default();
                }
                rows.iter()
                    .enumerate()
                    .filter_map(|(i, p)| p.matches(&q, &osm).then_some(i))
                    .collect::<Vec<_>>()
            });
        if let (Some(rows), Some(ids)) = (&remaining, &hits) {
            if ids.is_empty() || (!selected.is_empty() && rows.len() == ids.len()) {
                continue;
            }
            let p = ids.len() as f32 / rows.len() as f32;
            // A modest benefit for separating results, never a rare-filter veto.
            score += 0.35 * p * (1.0 - p);
        } else if remaining.is_some() {
            score -= 0.22;
        }
        let title = label(&q);
        if title.len() > 48 {
            continue;
        }
        let suggestion = Suggestion {
            label: title,
            query: q,
            count: hits.as_ref().filter(|_| complete).map(Vec::len),
        };
        choices.push(Choice {
            suggestion,
            score,
            group,
            hits,
        });
    }
    diversify(choices)
}

fn diversify(mut choices: Vec<Choice>) -> Vec<Suggestion> {
    let mut results = Vec::new();
    let mut used = HashMap::<_, u8>::new();
    // Penalize repeated kinds on this sheet, while retaining alternatives
    // to a disjunction. Don't offer two chips selecting the same subset.
    while results.len() < LIMIT && !choices.is_empty() {
        let score = |c: &Choice| c.score - 0.16 * f32::from(*used.get(c.group).unwrap_or(&0));
        let index = (0..choices.len())
            .max_by(|&a, &b| {
                score(&choices[a])
                    .total_cmp(&score(&choices[b]))
                    .then(b.cmp(&a))
            })
            .unwrap();
        let best = choices.remove(index);
        if best.group != "Alternatives" {
            *used.entry(best.group).or_default() += 1;
        }
        if let Some(ids) = best.hits {
            choices.retain(|c| c.hits.as_ref() != Some(&ids));
        }
        results.push(best.suggestion);
    }
    results
}
