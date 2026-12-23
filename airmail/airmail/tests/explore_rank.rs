use std::collections::HashSet;

use airmail::explore::{
    filters, parse,
    rank::{Inventory, Preferences, Tags, suggest},
    resolve,
};

fn tags(pairs: &[(&str, &str)]) -> Tags {
    pairs
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn names(selected: &[&str], profile: &Preferences, hour: u8) -> Vec<String> {
    let selection = selected
        .iter()
        .map(|s| parse(s).unwrap())
        .collect::<Vec<_>>();
    suggest(&selection, Inventory::Unknown, profile, hour)
        .into_iter()
        .map(|c| c.query.to_string())
        .collect()
}

#[test]
fn every_prior_has_real_context_and_distinct_canonical_targets() {
    let mut rows = HashSet::new();
    for line in include_str!("../dictionaries/explore_refinements.txt").lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, targets) = line.split_once(" = ").unwrap();
        assert!(rows.insert(key), "{key}");
        if let Some(group) = key.strip_prefix('@') {
            assert!(filters().iter().any(|f| f.group == group), "{key}");
        } else if key != "*" {
            assert_eq!(resolve(key).unwrap().name, key);
        }
        let mut seen = HashSet::new();
        for id in targets.split_whitespace() {
            assert!(seen.insert(id), "{key}: {id}");
            assert_ne!(id, key);
            assert_eq!(resolve(id).unwrap().name, id);
        }
        assert!(!seen.is_empty());
    }
    assert!(rows.contains("*"));
    for f in filters() {
        assert!(rows.contains(format!("@{}", f.group).as_str()));
    }
}

#[test]
fn every_suggestion_round_trips_without_repeating_the_active_chip() {
    for f in filters() {
        let active = parse(f.name).unwrap();
        let selection = [active];
        let choices = suggest(&selection, Inventory::Unknown, &Preferences::default(), 12);
        assert!(choices.len() <= 10);
        let mut seen = HashSet::new();
        for choice in choices {
            let spelling = choice.query.to_string();
            assert_ne!(spelling, f.name);
            assert!(seen.insert(spelling.clone()));
            assert_eq!(parse(&spelling).unwrap(), choice.query);
            assert!(choice.count.is_none());
            assert!(!choice.label.is_empty());
            assert!(choice.label.len() <= 48);
            assert!(!choice.label.contains('_'));
        }
    }
}

#[test]
fn suggestions_exclude_concepts_already_implied_by_the_selection() {
    for (active, implied) in [
        ("vegan_only", "vegan_options"),
        ("vegan_only", "dairy_free_options"),
        ("vegan_options", "vegetarian_options"),
        ("motel", "hotel"),
        ("open_24_hours", "open_now"),
    ] {
        // Offer both branches of a union so the check doesn't depend on
        // whether the refinement dictionary happens to propose the parent.
        let union = format!("{active} | {implied}");
        let choices = names(&[&union], &Preferences::default(), 12);
        assert!(choices.iter().any(|s| s == active), "{union}");
        assert!(!choices.iter().any(|s| s == implied), "{union}");
    }
}

#[test]
fn literal_all_day_hours_filter_the_inventory_and_have_counts_without_a_clock() {
    let rows = [
        tags(&[("amenity", "fuel"), ("opening_hours", " 24/7 ")]),
        tags(&[("amenity", "fuel"), ("opening_hours", "24/7; Su off")]),
        tags(&[("amenity", "fuel")]),
        tags(&[("shop", "convenience"), ("opening_hours", "24/7")]),
    ];
    for inventory in [Inventory::Osm(&rows), Inventory::Basemap(&rows)] {
        let count = |selected, candidate: &str| {
            suggest(
                &[parse(selected).unwrap()],
                inventory,
                &Preferences::default(),
                12,
            )
            .into_iter()
            .find(|s| s.query.to_string() == candidate)
            .unwrap()
            .count
        };
        assert_eq!(count("open_24_hours", "fuel"), Some(1));
        assert_eq!(count("fuel", "open_24_hours"), Some(1));
        assert_eq!(count("open_now", "fuel"), None);
        assert_eq!(count("fuel", "open_now"), None);
    }
}

#[test]
fn restaurant_and_sports_ask_different_questions_for_the_same_attribute() {
    let profile = Preferences::default();
    for hour in 0..24 {
        let dinner = names(&["restaurant"], &profile, hour);
        assert!(!dinner.iter().any(|s| s == "indoor"));
        assert!(dinner.iter().any(|s| s == "vegan_options"));
        assert!(
            names(&["tennis"], &profile, hour)
                .iter()
                .any(|s| s == "indoor")
        );
    }
    let morning = names(&[], &profile, 8);
    let noon = names(&[], &profile, 12);
    assert_ne!(morning, noon);
    assert_eq!(morning[0], "coffee");
    assert!(!morning.iter().any(|s| s == "open_now"));
    assert_eq!(morning, names(&[], &profile, 8));
}

#[test]
fn picking_an_alternative_preserves_other_constraints_and_stops_offering_siblings() {
    let p = Preferences::default();
    let q = "vegan_only & (pizza | pasta)";
    let choices = names(&[q], &p, 12);
    assert!(choices.iter().any(|s| s == "pizza"));
    assert!(choices.iter().any(|s| s == "pasta"));
    let narrowed = names(&[q, "pizza"], &p, 12);
    assert!(!narrowed.iter().any(|s| matches!(
        s.as_str(),
        "pasta" | "pizza" | "vegan_options" | "vegetarian_options" | "dairy_free_options"
    )));
    assert!(narrowed.iter().any(|s| s == "delivery"));
    assert!(
        !names(&["school", "catholic"], &p, 8)
            .iter()
            .any(|s| s == "catholic")
    );
    let mixed = names(
        &["museum | movie_theater", "wifi | changing_table", "museum"],
        &p,
        12,
    );
    assert!(mixed.iter().any(|s| s == "wifi"));
    assert!(mixed.iter().any(|s| s == "changing_table"));
    assert!(!mixed.iter().any(|s| s == "movie_theater"));
    assert!(
        !names(&["food", "restaurant"], &p, 12)
            .iter()
            .any(|s| s == "fast_food")
    );
}

#[test]
fn takeout_counts_require_the_original_takeaway_column() {
    let rows = [
        tags(&[("amenity", "fast_food")]),
        tags(&[("amenity", "fast_food"), ("takeaway", "no")]),
    ];
    let selected = [parse("fast_food").unwrap()];
    let count = |inventory| {
        suggest(&selected, inventory, &Preferences::default(), 12)
            .into_iter()
            .find(|s| s.query.to_string() == "takeout")
            .unwrap()
            .count
    };
    assert_eq!(count(Inventory::Osm(&rows)), Some(1));
    assert_eq!(count(Inventory::Basemap(&rows)), None);
    let downloaded = rows.clone().map(|mut row| {
        row.insert("cardinal:explore".into(), "1".into());
        row
    });
    let mixed = [downloaded[0].clone(), rows[1].clone()];
    assert_eq!(count(Inventory::Basemap(&mixed)), None);
    assert_eq!(count(Inventory::Basemap(&downloaded)), Some(1));
    assert!(
        suggest(
            &[parse("takeout").unwrap()],
            Inventory::Osm(&rows[1..]),
            &Preferences::default(),
            12
        )
        .is_empty()
    );
}

#[test]
fn missing_columns_are_unknown_while_observed_empty_and_redundant_filters_are_removed() {
    let restaurants = [
        tags(&[
            ("amenity", "restaurant"),
            ("cuisine", "pizza;italian"),
            ("wheelchair", "yes"),
        ]),
        tags(&[
            ("amenity", "restaurant"),
            ("cuisine", "thai"),
            ("wheelchair", "yes"),
        ]),
        tags(&[("amenity", "cafe"), ("cuisine", "mexican")]),
    ];
    let p = Preferences::default();
    let selected = [parse("restaurant").unwrap()];
    for source in [
        Inventory::Basemap(&restaurants),
        Inventory::Osm(&restaurants),
    ] {
        let choices = suggest(&selected, source, &p, 13);
        let mut counted = HashSet::new();
        for item in &choices {
            let id = item.query.to_string();
            assert!(!matches!(
                id.as_str(),
                "mexican" | "wheelchair_accessible" | "vegan_options"
            ));
            if let Some(n) = item.count {
                assert_eq!(n, 1);
                let subset = restaurants[..2]
                    .iter()
                    .map(|poi| item.query.to_osm().matches(&poi.iter().collect::<Vec<_>>()))
                    .collect::<Vec<_>>();
                assert!(counted.insert(subset));
            }
        }
        assert_eq!(counted.len(), 2);
        assert_eq!(
            choices
                .iter()
                .find(|c| c.query.to_string() == "outdoor_seating")
                .map(|c| c.count),
            matches!(source, Inventory::Basemap(_)).then_some(None)
        );
    }
    assert!(suggest(&selected, Inventory::Basemap(&[]), &p, 12).is_empty());
    assert!(!suggest(&selected, Inventory::Unknown, &p, 12).is_empty());
    assert!(
        !suggest(
            &[parse("tennis").unwrap()],
            Inventory::Basemap(&restaurants),
            &p,
            12
        )
        .is_empty()
    );
}

#[test]
fn real_feedback_can_promote_a_composite_without_hiding_hours_or_changing_searches() {
    let search = vec![parse("asian").unwrap(), parse("vegan_options").unwrap()];
    let sessions = [
        search.clone(),
        search,
        vec![parse("open_now & restaurant").unwrap()],
    ];
    let p = Preferences::new(&[], &[], &sessions);
    assert!(
        names(&[], &p, 14)
            .iter()
            .any(|s| s == "asian & vegan_options")
    );
    let top = names(&["restaurant"], &p, 14);
    assert!(top[..2].iter().any(|s| s == "vegan_options"));
    assert!(top[..2].iter().any(|s| s == "asian"));
    assert!(!names(&[], &p, 14).iter().any(|s| s.contains("open_now")));
    let recent = tags(&[("leisure", "pitch"), ("sport", "BASEBALL; Tennis")]);
    let profile = Preferences::new(&vec![recent; 5], &[], &[]);
    assert!(names(&[], &profile, 12).iter().any(|s| s == "tennis"));
}

#[test]
fn a_missing_attribute_never_resurrects_an_impossible_destination() {
    let rows = [tags(&[("amenity", "restaurant"), ("cuisine", "pizza")])];
    let source = Inventory::Basemap(&rows);
    let p = Preferences::default();
    assert!(suggest(&[parse("museum & open_now").unwrap()], source, &p, 12).is_empty());
    let dishes = suggest(&[parse("restaurant & open_now").unwrap()], source, &p, 12);
    assert!(
        dishes
            .iter()
            .all(|s| s.count.is_none() && s.query.to_string() != "mexican")
    );
    assert!(!suggest(&[parse("museum | tennis").unwrap()], source, &p, 12).is_empty());
}
