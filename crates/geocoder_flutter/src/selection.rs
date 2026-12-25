//! The sheet retains individual chips. Both place lookups consume the same
//! intersection of expressions, with alternatives inside each expression.
use airmail::explore::{Expr, Filter, Predicate, Query};

#[derive(Clone, Copy, PartialEq)]
enum Group {
    Place,
    Cuisine,
    Sport,
}

fn group(filter: &Filter) -> Option<Group> {
    // A modifier may include a place tag as a fallback (e.g. indoor sports
    // halls). Dishes include dessert, which also matches some shops.
    match filter.group {
        "Features" | "Accessibility" | "Service" => return None,
        "Dishes" | "Cuisines" => return Some(Group::Cuisine),
        _ => {}
    }
    // A sport can also match a facility (e.g. swimming pools). Keep it
    // separate from the selected venues whenever sport alone suffices.
    if filter
        .osm
        .evaluate(&|p| matches!(p, Predicate::Exact(tag) if tag.key == "sport"))
    {
        return Some(Group::Sport);
    }
    // A top-level kind must be sufficient on its own. This excludes e.g.
    // dispensing=yes at a pharmacy. Include specialized place keys from
    // the Explore dictionary alongside the kinds in place/kinds.dart.
    if filter.osm.evaluate(&|p| {
        matches!(p, Predicate::Exact(tag) if matches!(tag.key,
            "healthcare" | "emergency" | "railway" | "highway" | "public_transport"
            | "aeroway" | "aerialway" | "amenity" | "shop" | "tourism" | "leisure"
            | "historic" | "natural" | "craft" | "office" | "man_made" | "barrier"
            | "water" | "waterway" | "station" | "information" | "social_facility"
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
    fn place_alternatives_include_specialized_osm_keys() {
        for name in [
            "lake",
            "waterfall",
            "subway_station",
            "visitor_info_board",
            "visitor_center",
            "assisted_living",
            "food_bank",
            "soup_kitchen",
        ] {
            assert_eq!(
                expressions(&[name, "park", "wheelchair"]),
                [format!("{name} | park"), "wheelchair_accessible".into()]
            );
        }
    }

    #[test]
    fn courts_can_offer_either_sport_but_must_still_be_lit() {
        let chips = ["pickleball", "court", "lit", "tennis"].map(|s| parse(s).unwrap());
        let query = Expr::All(grouped(&chips)).to_osm();
        let matches = |leisure, sport, lit| {
            query.matches(&[("leisure", leisure), ("sport", sport), ("lit", lit)])
        };
        for sport in ["tennis", "pickleball", "tennis;pickleball"] {
            assert!(matches("pitch", sport, "yes"), "{sport}");
        }
        assert!(!matches("pitch", "basketball", "yes"));
        assert!(!matches("pitch", "tennis", "no"));
        assert!(!matches("sports_centre", "pickleball", "yes"));
    }

    #[test]
    fn sports_with_facility_alternatives_stay_in_the_sport_group() {
        assert_eq!(
            expressions(&[
                "sports_center",
                "swimming",
                "court",
                "tennis",
                "multi_sport"
            ]),
            [
                "sports_center | sports_field",
                "swimming | tennis | multi_sport"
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
        for group in [Group::Place, Group::Cuisine, Group::Sport] {
            let mut names = explore_names(group);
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
