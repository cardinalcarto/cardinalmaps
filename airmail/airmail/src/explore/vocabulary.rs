use std::collections::HashMap;
use std::sync::LazyLock;

use super::{HoursFilter, OsmQuery, Predicate, Tag};
use crate::cuisine;

const DICTIONARY: &str = include_str!("../../dictionaries/explore.txt");

/// One concept in the Explore vocabulary. The OSM expression is a union of alternative mappings.
/// The grouped list shows canonical names and omits parser aliases.
#[derive(Debug, Eq, PartialEq)]
pub struct Filter {
    pub group: &'static str,
    pub name: &'static str,
    pub aliases: Vec<&'static str>,
    pub hint: Option<&'static str>,
    pub osm: OsmQuery,
}

struct Vocabulary {
    filters: Vec<Filter>,
    by_name: HashMap<&'static str, usize>,
}

// One line contains alternatives separated by spaces. Each alternative
// may require several tags on a single object. No distribution over OR.
fn mapping(
    rule: &'static str,
    cuisines: &HashMap<String, Vec<&'static str>>,
    previous: &[Filter],
) -> OsmQuery {
    let mut choices = Vec::new();
    for alternative in rule.split_whitespace() {
        if let Some(name) = alternative.strip_prefix('$') {
            let opening_hours = match name {
                "open_now" => HoursFilter::OpenNow,
                "open_24_hours" => HoursFilter::Open24Hours,
                _ => panic!("unknown hours predicate {name}"),
            };
            choices.push(OsmQuery::Term(Predicate::Hours { opening_hours }));
            continue;
        }
        // Only earlier canonical entries can be included, so cycles are impossible.
        if let Some(name) = alternative.strip_prefix('@') {
            let filter = previous.iter().find(|f| f.name == name).expect(alternative);
            choices.push(filter.osm.clone());
            continue;
        }
        let mut terms = Vec::new();
        for pair in alternative.split('&') {
            if let Some(missing) = pair.strip_prefix('!') {
                // Always anchor absence to a positive match on the same POI.
                assert!(
                    !terms.is_empty() && !missing.is_empty() && !missing.contains('='),
                    "{pair}"
                );
                terms.push(OsmQuery::Term(Predicate::Missing { missing }));
                continue;
            }
            let (key, value) = pair.split_once('=').expect(pair);
            assert!(
                !key.is_empty() && !value.is_empty() && !value.contains('='),
                "{pair}"
            );
            let exact = |value| OsmQuery::Term(Predicate::Exact(Tag { key, value }));
            let term = exact(value);
            if key == "cuisine"
                && let Some(children) = cuisines.get(value)
            {
                let mut expanded = vec![term];
                expanded.extend(children.iter().copied().map(exact));
                expanded.sort_unstable();
                terms.push(OsmQuery::Any(expanded));
            } else {
                terms.push(term);
            }
        }
        choices.push(if terms.len() == 1 {
            terms.remove(0)
        } else {
            OsmQuery::All(terms)
        });
    }
    assert!(!choices.is_empty(), "{rule}");
    if choices.len() == 1 {
        choices.remove(0)
    } else {
        OsmQuery::Any(choices)
    }
}

// Only the bundled, test-validated dictionary goes through this loader.
// The chip expression language has no syntax for raw tags or references to other
// dictionary entries.
static VOCABULARY: LazyLock<Vocabulary> = LazyLock::new(|| {
    let mut filters = Vec::new();
    let mut by_name = HashMap::new();
    let mut group = "";
    let cuisines = cuisine::descendants();
    for line in DICTIONARY.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(title) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            group = title;
            continue;
        }
        let (rule, hint) = match line.split_once('#') {
            Some((rule, hint)) => (rule, Some(hint.trim())),
            None => (line, None),
        };
        let (names, values) = rule.split_once(" = ").expect(line);
        let mut names = names.split_whitespace();
        let name = names.next().expect(line);
        let aliases = names.collect::<Vec<_>>();
        for id in std::iter::once(name).chain(aliases.iter().copied()) {
            assert!(
                by_name.insert(id, filters.len()).is_none(),
                "duplicate Explore name {id}"
            );
        }
        filters.push(Filter {
            group,
            name,
            aliases,
            hint,
            osm: mapping(values, &cuisines, &filters),
        });
    }
    Vocabulary { filters, by_name }
});

/// The full inventory in dictionary order, independent of a map release.
#[must_use]
pub fn filters() -> &'static [Filter] {
    &VOCABULARY.filters
}

/// Accept case, spacing and hyphen variations of registered names only.
/// No fuzzy correction, substring matches or unrestricted tag lookup.
#[must_use]
pub fn resolve(name: &str) -> Option<&'static Filter> {
    let id = name
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .replace('-', "_")
        .to_ascii_lowercase();
    VOCABULARY.by_name.get(id.as_str()).map(|&i| &filters()[i])
}

/// Render a grouped list of filters with short descriptions. Pass `|_| true`
/// for the complete dictionary. A tile or index consumer can restrict it
/// to the concepts supported by its data source.
pub fn vocabulary_text(include: impl Fn(&Filter) -> bool) -> String {
    let mut out = String::new();
    let mut group = "";
    for filter in filters().iter().filter(|f| include(f)) {
        if filter.group != group {
            if !out.is_empty() {
                out.push('\n');
            }
            group = filter.group;
            out.push_str(group);
            out.push(':');
        }
        out.push(' ');
        out.push_str(filter.name);
        if let Some(hint) = filter.hint {
            out.push_str(" (");
            out.push_str(hint);
            out.push(')');
        }
    }
    out
}
