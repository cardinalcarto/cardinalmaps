//! The sheet retains individual chips. Both place lookups consume the same
//! intersection of expressions, with alternatives inside each expression.
use airmail::explore::{Expr, Filter, Predicate, Query};

#[derive(Clone, Copy, PartialEq)]
enum Group {
    Place,
    Cuisine,
}

fn group(filter: &Filter) -> Option<Group> {
    // A modifier may include a place tag as a fallback (e.g. indoor sports
    // halls). Dishes include dessert, which also matches some shops.
    match filter.group {
        "Features" | "Accessibility" | "Service" => return None,
        "Dishes" | "Cuisines" => return Some(Group::Cuisine),
        _ => {}
    }
    // A top-level kind must be sufficient on its own. This excludes e.g.
    // dispensing=yes at a pharmacy. Keep in sync with place/kinds.dart.
    if filter.osm.evaluate(&|p| {
        matches!(p, Predicate::Exact(tag) if matches!(tag.key,
            "healthcare" | "emergency" | "railway" | "highway" | "public_transport"
            | "aeroway" | "aerialway" | "amenity" | "shop" | "tourism" | "leisure"
            | "historic" | "natural" | "craft" | "office" | "man_made" | "barrier"
        ))
    }) {
        return Some(Group::Place);
    }
    // Breakfast, tea and other cuisine-only entries live in Dining or Drinks.
    filter
        .osm
        .supported_by(&|p| matches!(p, Predicate::Exact(tag) if tag.key == "cuisine"))
        .then_some(Group::Cuisine)
}

pub(crate) fn grouped(chips: &[Query]) -> Vec<Query> {
    let mut groups: Vec<(Option<Group>, Vec<Query>)> = Vec::new();
    for chip in chips {
        // Keep explicit expressions intact, including composite destinations
        // such as climbing & sports_center and personalized combinations.
        let key = match chip {
            Expr::Term(filter) => group(filter),
            _ => None,
        };
        if key.is_some()
            && let Some((_, members)) = groups.iter_mut().find(|(g, _)| *g == key)
        {
            members.push(chip.clone());
        } else {
            groups.push((key, vec![chip.clone()]));
        }
    }
    groups
        .into_iter()
        .map(|(_, mut members)| {
            if members.len() == 1 {
                members.pop().unwrap()
            } else {
                Expr::Any(members)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use airmail::explore::parse;

    fn expressions(chips: &[&str]) -> Vec<String> {
        let chips: Vec<_> = chips.iter().map(|s| parse(s).unwrap()).collect();
        grouped(&chips).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn two_independent_unions_with_interleaved_modifiers() {
        assert_eq!(
            expressions(&[
                "restaurants",
                "thai",
                "open_now",
                "cafe",
                "pizza",
                "museum",
                "vegan_options",
                "breakfast",
                "grocery_store",
                "wheelchair"
            ]),
            [
                "restaurant | coffee | museum | grocery_store",
                "thai | pizza | breakfast",
                "open_now",
                "vegan_options",
                "wheelchair_accessible"
            ]
        );
    }

    #[test]
    fn refinements_and_explicit_composites_stay_required() {
        let chips = [
            "sports_center",
            "climbing",
            "indoor",
            "lit",
            "wifi",
            "free",
            "accessible_restroom",
            "takeout",
            "delivery",
            "diesel",
            "prescription_filling",
            "climbing & sports_center",
            "vegan_only & (pizza | pasta)",
        ];
        assert_eq!(expressions(&chips), chips);
    }

    #[test]
    fn each_group_is_a_valid_api_expression_at_the_sheet_limit() {
        let mut places = explore_names(Group::Place);
        let mut cuisines = explore_names(Group::Cuisine);
        for names in [&mut places, &mut cuisines] {
            names.sort_by_key(|name| std::cmp::Reverse(name.len()));
            let groups = expressions(&names[..16]);
            assert_eq!(groups.len(), 1);
            assert!(parse(&groups[0]).is_ok());
        }
    }

    fn explore_names(key: Group) -> Vec<&'static str> {
        airmail::explore::filters()
            .iter()
            .filter(|f| group(f) == Some(key))
            .map(|f| f.name)
            .collect()
    }
}
