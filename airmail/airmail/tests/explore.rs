use airmail::explore::{
    Expr, HoursFilter, OsmQuery, ParseError, Predicate, Tag, filters, parse, resolve,
    vocabulary_text,
};
use std::collections::BTreeSet;

fn matches(chip: &str, tags: &[(&str, &str)]) -> bool {
    parse(chip).unwrap().to_osm().matches(tags)
}

#[test]
fn takeout_infers_untagged_fast_food_and_respects_explicit_takeaway() {
    for alias in ["takeout", "take-out", "take out", "takeaway"] {
        assert!(matches(alias, &[("amenity", "fast_food")]));
        assert!(!matches(
            alias,
            &[("amenity", "fast_food"), ("takeaway", "no")]
        ));
        assert!(matches(
            alias,
            &[("amenity", "fast_food"), ("takeaway", "yes")]
        ));
        assert!(matches(alias, &[("amenity", "cafe"), ("takeaway", "yes")]));
        assert!(matches(alias, &[("takeaway", "only")]));
        assert!(!matches(alias, &[("amenity", "restaurant")]));
        assert!(!matches(alias, &[("takeaway", "no")]));
    }
    assert!(matches(
        "fast_food",
        &[("amenity", "fast_food"), ("takeaway", "no")]
    ));
    assert!(parse("!takeaway").is_err());
    assert!(!matches(
        "vegan_options & takeout",
        &[("amenity", "fast_food")]
    ));
    assert!(matches(
        "vegan_options & takeout",
        &[("amenity", "fast_food"), ("diet:vegan", "yes")]
    ));
}

#[test]
fn dictionary_is_consistent_and_vocabulary_text_has_only_canonical_names() {
    let full = vocabulary_text(|_| true);
    let mut mappings = BTreeSet::new();
    for filter in filters() {
        let name = filter.name;
        assert!(!filter.group.is_empty());
        assert!(mappings.insert(&filter.osm), "duplicate mapping for {name}");
        assert_eq!(
            full.split_whitespace().filter(|&s| s == name).count(),
            1,
            "{name}"
        );
        for spelling in std::iter::once(&name).chain(&filter.aliases) {
            assert!(
                spelling.split('_').all(|s| !s.is_empty()
                    && s.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())),
                "{spelling}"
            );
            let query = parse(spelling).unwrap();
            assert_eq!(query.to_string(), name);
            assert_eq!(query.to_osm(), filter.osm);
            if spelling != &name {
                assert!(
                    !full.split_whitespace().any(|s| s == *spelling),
                    "{spelling}"
                );
            }
        }
        assert!(
            !filter.osm.matches::<&str, &str>(&[]),
            "{name} matched no data"
        );
    }
    assert!(!full.contains('='));
    assert!(!full.contains("chemist"));
    assert!(full.contains("sports_field (field or court)"));
    assert_eq!(vocabulary_text(|_| false), "");
    assert_eq!(
        vocabulary_text(|f| f.name == "hospital"),
        "Health care: hospital"
    );
}

#[test]
fn every_cuisine_descendant_matches_the_same_parents_as_the_index() {
    let raw = include_str!("../dictionaries/cuisine_parents.txt");
    for child in raw
        .lines()
        .filter_map(|l| l.split('#').next()?.split_whitespace().next())
    {
        for parent in airmail::cuisine::with_ancestors(child) {
            if let Some(filter) = resolve(&parent) {
                assert!(
                    filter.osm.matches(&[("cuisine", child)]),
                    "{child} -> {parent}"
                );
            }
        }
    }
    assert!(matches(
        "asian & chinese",
        &[("cuisine", "Pizza; CANTONESE ")]
    ));
    assert!(matches(
        "american & latin_american",
        &[("cuisine", "tex-mex")]
    ));
    assert!(!matches("japanese", &[("cuisine", "sushi")]));
    assert!(!matches("cantonese", &[("cuisine", "chinese")]));
    assert!(!matches("pizza", &[("cuisine", "pizzas")]));
}

#[test]
fn filters_on_one_chip_cannot_escape_a_separate_selection() {
    let selected = Expr::All(vec![
        parse("vegan_only").unwrap(),
        parse("pizza | pasta").unwrap(),
    ]);
    let query = selected.to_osm();
    assert_eq!(
        query,
        parse("vegan_only & (pizza | pasta)").unwrap().to_osm()
    );
    for dish in ["pizza", "pasta"] {
        assert!(query.matches(&[("diet:vegan", "only"), ("cuisine", dish)]));
        assert!(!query.matches(&[("cuisine", dish)]));
        for value in ["yes", "limited", "no", "unknown"] {
            assert!(!query.matches(&[("diet:vegan", value), ("cuisine", dish)]));
        }
    }
    assert!(!query.matches(&[("diet:vegan", "only"), ("cuisine", "salad")]));
}

#[test]
fn diet_options_and_exclusivity_require_positive_ratings() {
    for diet in [
        "vegan",
        "vegetarian",
        "halal",
        "kosher",
        "gluten_free",
        "dairy_free",
    ] {
        let key = format!("diet:{diet}");
        let options = format!("{diet}_options");
        let exclusive = format!("{diet}_only");
        for value in [
            "only",
            "yes",
            "no",
            "limited",
            "unknown",
            "on_demand",
            "only;no",
        ] {
            let tags = [(key.as_str(), value)];
            assert_eq!(
                matches(&options, &tags),
                matches!(value, "only" | "yes"),
                "{diet}={value}"
            );
            assert_eq!(
                matches(&exclusive, &tags),
                value == "only",
                "{diet}={value}"
            );
        }
    }
    assert!(!vocabulary_text(|_| true).contains("lactose"));
    for unsupported in ["lactose_free", "lactose_free_options", "lactose_free_only"] {
        assert!(parse(unsupported).is_err());
    }
    for value in ["yes", "only"] {
        assert!(!matches("dairy_free", &[("diet:lactose_free", value)]));
        assert!(!matches("dairy_free", &[("diet:dairy", value)]));
    }
    assert!(!matches("vegan_options", &[("diet:plant-based", "yes")]));
    assert!(matches(
        "halal & gluten_free & wheelchair_accessible",
        &[
            ("diet:halal", "only"),
            ("diet:gluten_free", "yes"),
            ("wheelchair", "yes")
        ]
    ));
}

#[test]
fn vegan_implies_vegetarian_and_dairy_free_at_the_same_level() {
    for value in ["yes", "only", "limited", "no", "unknown", "yes;no"] {
        let tags = [("diet:vegan", value)];
        for diet in ["vegetarian", "dairy_free"] {
            assert_eq!(
                matches(&format!("{diet}_options"), &tags),
                matches!(value, "yes" | "only")
            );
            assert_eq!(matches(&format!("{diet}_only"), &tags), value == "only");
        }
    }
    for value in ["yes", "only"] {
        assert!(!matches(
            "vegan_options | vegetarian_options",
            &[("diet:dairy_free", value)]
        ));
        assert!(!matches(
            "vegan_options | dairy_free_options",
            &[("diet:vegetarian", value)]
        ));
    }
    assert!(!matches(
        "dairy_free_only",
        &[("diet:vegetarian", "only"), ("diet:vegan", "yes")]
    ));
}

#[test]
fn wheelchair_access_is_specific_to_the_object_and_facility() {
    for value in ["yes", "designated"] {
        assert!(matches(
            "wheelchair_accessible & accessible_restroom",
            &[("amenity", "toilets"), ("wheelchair", value)]
        ));
        assert!(matches(
            "accessible_restroom",
            &[("toilets:wheelchair", value)]
        ));
        assert!(!matches(
            "accessible_restroom",
            &[("amenity", "restaurant"), ("wheelchair", value)]
        ));
    }
    for value in ["limited", "no", "unknown", "yes;no"] {
        let tags = [("wheelchair", value), ("toilets:wheelchair", value)];
        assert!(!matches(
            "wheelchair_accessible | accessible_restroom",
            &tags
        ));
        assert_eq!(
            matches("limited_wheelchair_access", &tags),
            value == "limited"
        );
    }
    let tags = [
        ("toilets:wheelchair", "yes"),
        ("ramp:wheelchair", "yes"),
        ("parking_space", "disabled"),
    ];
    for filter in [
        "accessible_restroom",
        "wheelchair_ramp",
        "accessible_parking_space",
    ] {
        assert!(matches(filter, &tags));
    }
    assert!(!matches("wheelchair_accessible", &tags));
}

#[test]
fn hotels_include_motels_in_one_direction_only() {
    assert!(matches("hotels & motels", &[("tourism", "motel")]));
    assert!(matches("hotel", &[("tourism", "hotel")]));
    assert!(!matches("motel", &[("tourism", "hotel")]));
    for kind in ["hostel", "guest_house", "apartment", "camp_site"] {
        assert!(!matches("hotel | motel", &[("tourism", kind)]));
    }
    assert!(vocabulary_text(|_| true).contains("hotel (includes motels)"));
}

#[test]
fn affiliations_apply_to_schools_and_other_places_independently_of_worship() {
    for denomination in ["catholic", "roman_catholic", "greek_catholic", "maronite"] {
        let school = [("amenity", "school"), ("denomination", denomination)];
        assert!(matches("school & catholic", &school));
        assert!(matches("school & christian", &school));
        assert!(!matches("place_of_worship & catholic", &school));
    }
    let church = [
        ("amenity", "place_of_worship"),
        ("religion", "christian"),
        ("denomination", "roman_catholic"),
    ];
    assert!(matches("place_of_worship & catholic", &church));
    assert!(!matches("school & catholic", &church));
    assert!(matches(
        "hospital & catholic",
        &[("healthcare", "hospital"), ("denomination", "catholic")]
    ));
    assert!(matches(
        "school & islamic",
        &[("amenity", "school"), ("religion", "muslim")]
    ));
    for (key, value) in [
        ("religion", "christian"),
        ("religion", "none"),
        ("denomination", "old_catholic"),
        ("name", "Catholic School"),
        ("building", "church"),
    ] {
        assert!(!matches(
            "school & catholic",
            &[("amenity", "school"), (key, value)]
        ));
    }
    assert!(parse("catholic_school").is_err());
    assert!(parse("@catholic").is_err());
}

#[test]
fn denominations_can_imply_broader_affiliations_but_orthodox_needs_context() {
    assert!(matches(
        "christian & protestant & baptist",
        &[("denomination", "southern_baptist")]
    ));
    assert!(matches(
        "anglican & methodist",
        &[("denomination", "anglican; methodist")]
    ));
    assert!(matches("sunni & muslim", &[("denomination", "sunni")]));
    assert!(!matches("shia", &[("religion", "muslim")]));
    let orthodox = ("denomination", "orthodox");
    assert!(!matches(
        "orthodox_christian | orthodox_jewish",
        &[orthodox]
    ));
    let jewish = [orthodox, ("religion", "jewish")];
    let christian = [orthodox, ("religion", "christian")];
    assert!(matches("orthodox_jewish", &jewish));
    assert!(!matches("orthodox_christian | christian", &jewish));
    assert!(matches("orthodox_christian", &christian));
    assert!(!matches("orthodox_jewish | jewish", &christian));
}

#[test]
fn tourism_distinguishes_destinations_from_their_individual_facilities() {
    for (name, value) in [
        ("museum", "museum"),
        ("public_art", "artwork"),
        ("art_gallery", "gallery"),
        ("attraction", "attraction"),
        ("theme_park", "theme_park"),
        ("zoo", "zoo"),
        ("aquarium", "aquarium"),
        ("viewpoint", "viewpoint"),
        ("picnic_area", "picnic_site"),
        ("campground", "camp_site"),
        ("individual_campsite", "camp_pitch"),
        ("rv_park", "caravan_site"),
        ("vacation_rental", "apartment"),
        ("cabin", "chalet"),
        ("guest_house", "guest_house"),
        ("hotel", "hotel"),
        ("motel", "motel"),
        ("hostel", "hostel"),
        ("mountain_hut", "alpine_hut"),
        ("backcountry_hut", "wilderness_hut"),
        ("horse_camp", "trail_riding_station"),
    ] {
        assert!(matches(name, &[("tourism", value)]), "{name}");
    }
    assert!(!matches(
        "campground | rv_park",
        &[("tourism", "camp_pitch")]
    ));
    assert!(!matches("sports_field", &[("tourism", "camp_pitch")]));
    assert!(!matches("mountain_hut", &[("tourism", "wilderness_hut")]));
    assert!(!matches("art_gallery", &[("shop", "art")]));
    assert!(!matches("visitor_center", &[("tourism", "information")]));
    for (filter, kind) in [
        ("visitor_info_board", "board"),
        ("visitor_map", "map"),
        ("trail_sign", "guidepost"),
        ("visitor_center", "office"),
        ("visitor_center", "visitor_centre"),
    ] {
        let tags = [("tourism", "information"), ("information", kind)];
        assert!(matches(filter, &tags));
        assert_eq!(matches("visitor_center", &tags), filter == "visitor_center");
    }
}

#[test]
fn sports_and_lighting_are_independent_properties() {
    for kind in ["sports_hall", "sports_centre"] {
        let tags = [("sport", "climbing"), ("leisure", kind)];
        assert!(matches("climbing & sports_center", &tags));
        assert_eq!(matches("indoor", &tags), kind == "sports_hall");
        assert!(!matches("gym", &tags));
    }
    assert!(matches(
        "climbing",
        &[("sport", "climbing"), ("climbing", "crag")]
    ));
    assert!(!matches(
        "sports_center & climbing",
        &[("sport", "climbing")]
    ));
    assert!(!matches("climbing", &[("sport", "climbing_adventure")]));
    let chip = "sports_field & (pickleball | tennis) & lit";
    let tags = [("leisure", "pitch"), ("sport", "basketball; tennis")];
    assert!(!matches(chip, &tags));
    for light in ["yes", "24/7", "limited", "automatic", "dusk-dawn"] {
        assert!(matches(chip, &[tags[0], tags[1], ("lit", light)]));
    }
    for light in ["no", "disused", "interval", "unknown"] {
        assert!(!matches(chip, &[tags[0], tags[1], ("lit", light)]));
    }
}

#[test]
fn shopping_list_items_and_specialty_stores_are_distinct() {
    let shopping = vocabulary_text(|f| f.group == "Food shopping");
    assert!(shopping.contains("grocery_store (for shopping-list items like cheese)"));
    for shop in ["supermarket", "grocery"] {
        assert!(matches("grocery_store", &[("shop", shop)]));
        assert!(!matches("cheese_shop", &[("shop", shop)]));
    }
    for (filter, shop) in [
        ("cheese_shop", "cheese"),
        ("produce_market", "greengrocer"),
        ("butcher_shop", "butcher"),
        ("fish_market", "seafood"),
        ("health_food_store", "health_food"),
        ("candy_store", "confectionery"),
        ("chocolate_shop", "chocolate"),
        ("coffee_bean_store", "coffee"),
        ("liquor_store", "alcohol"),
    ] {
        assert!(shopping.split_whitespace().any(|word| word == filter));
        assert!(matches(filter, &[("shop", shop)]));
        assert!(!matches("grocery_store", &[("shop", shop)]));
    }
    assert!(matches("general_store", &[("shop", "general")]));
    assert!(!matches("grocery_store", &[("shop", "general")]));
    assert!(!matches("coffee_bean_store", &[("amenity", "cafe")]));
    assert_eq!(parse("cheese shop").unwrap().to_string(), "cheese_shop");
    for item in [
        "cheese",
        "produce",
        "health_food",
        "candy",
        "chocolate",
        "coffee_beans",
        "liquor",
    ] {
        assert!(parse(item).is_err(), "{item} was treated as a store");
    }
}

#[test]
fn shopping_filters_identify_destinations_instead_of_products() {
    let shopping = vocabulary_text(|f| f.group == "Shopping");
    for (filter, shop) in [
        ("clothing_store", "clothes"),
        ("shoe_store", "shoes"),
        ("gift_shop", "gift"),
        ("florist", "florist"),
        ("hardware_store", "doityourself"),
        ("paint_store", "paint"),
        ("phone_store", "mobile_phone"),
        ("outdoor_gear_store", "outdoor"),
        ("cosmetics_store", "cosmetics"),
    ] {
        assert!(shopping.split_whitespace().any(|word| word == filter));
        assert!(matches(filter, &[("shop", shop)]));
    }
    for item in [
        "clothing",
        "apparel",
        "shoes",
        "gifts",
        "flowers",
        "paint",
        "phones",
        "electronics",
        "books",
        "toys",
        "camping_gear",
        "makeup",
        "vitamins",
    ] {
        assert!(parse(item).is_err(), "{item} was treated as a store");
    }
    assert!(matches(
        "thrift_store & clothing_store",
        &[("shop", "clothes"), ("second_hand", "yes")]
    ));
}

#[test]
fn similar_shopping_requests_retain_distinct_store_types() {
    for (left, right, a, b) in [
        ("fine_art_store", "craft_store", "art", "craft"),
        (
            "board_game_store",
            "video_game_store",
            "games",
            "video_games",
        ),
        (
            "record_store",
            "musical_instrument_store",
            "music",
            "musical_instrument",
        ),
        (
            "kitchen_showroom",
            "home_goods_store",
            "kitchen",
            "houseware",
        ),
        (
            "electronics_store",
            "electrical_supply_store",
            "electronics",
            "electrical",
        ),
    ] {
        for (name, yes, no) in [(left, a, b), (right, b, a)] {
            assert!(matches(name, &[("shop", yes)]));
            assert!(!matches(name, &[("shop", no)]));
        }
    }
    assert_eq!(
        parse("art supply store").unwrap().to_string(),
        "craft_store"
    );
}

#[test]
fn retail_equivalences_and_distinct_place_kinds() {
    for name in [
        "thrift_store",
        "secondhand store",
        "SECOND-HAND STORE",
        "thrift shop",
    ] {
        assert_eq!(parse(name).unwrap().to_string(), "thrift_store");
        assert!(matches(name, &[("shop", "charity")]));
        assert!(matches(name, &[("shop", "second_hand")]));
    }
    for value in ["only", "yes"] {
        assert!(matches(
            "thrift_store & bookstore",
            &[("shop", "books"), ("second_hand", value)]
        ));
    }
    assert!(!matches(
        "thrift_store",
        &[("shop", "books"), ("second_hand", "no")]
    ));
    assert!(matches("biergarten", &[("amenity", "biergarten")]));
    assert!(!matches(
        "bar | pub | brewery",
        &[("amenity", "biergarten")]
    ));
    assert!(!matches(
        "biergarten",
        &[("amenity", "pub"), ("outdoor_seating", "yes")]
    ));
    assert!(matches(
        "fuel & diesel",
        &[("amenity", "fuel"), ("fuel:diesel", "yes")]
    ));
    assert!(!matches("diesel", &[("amenity", "fuel")]));
    assert!(!matches("fuel", &[("shop", "gas")]));
    assert!(!matches("coffee", &[("shop", "coffee")]));
}

#[test]
fn medical_providers_and_specialties_are_separate() {
    for tags in [
        [
            ("amenity", "doctors"),
            ("healthcare:speciality", "general;paediatrics"),
        ],
        [
            ("healthcare", "doctor"),
            ("healthcare:speciality", "pediatrics"),
        ],
    ] {
        assert!(matches("doctor & pediatrics", &tags));
        assert!(!matches("hospital | urgent_care | clinic", &tags));
    }
    for kind in ["clinic", "hospital", "dentist", "pharmacy"] {
        assert!(matches(kind, &[("amenity", kind)]));
        assert!(matches(kind, &[("healthcare", kind)]));
    }
    assert!(matches(
        "physical_therapy",
        &[("healthcare", "physiotherapist")]
    ));
    assert!(!matches("optometrist", &[("shop", "optician")]));
    assert!(matches(
        "urgent_care",
        &[("healthcare:speciality", "urgent")]
    ));
    assert!(!matches("urgent_care", &[("amenity", "clinic")]));
}

#[test]
fn drugstore_includes_chemists_but_dispensing_requires_evidence() {
    assert_eq!(parse("chemist").unwrap().to_string(), "drugstore");
    assert!(matches("drugstore", &[("shop", "chemist")]));
    assert!(!matches(
        "pharmacy | prescription_filling",
        &[("shop", "chemist")]
    ));
    for key in ["amenity", "healthcare"] {
        assert!(matches("drugstore & pharmacy", &[(key, "pharmacy")]));
        assert!(!matches("prescription_filling", &[(key, "pharmacy")]));
        assert!(!matches(
            "prescription_filling",
            &[(key, "pharmacy"), ("dispensing", "no")]
        ));
        assert!(matches(
            "prescription_filling",
            &[(key, "pharmacy"), ("dispensing", "yes")]
        ));
    }
}

#[test]
fn emergency_vehicle_access_is_not_an_emergency_room() {
    assert!(!matches(
        "er",
        &[("highway", "service"), ("emergency", "yes")]
    ));
    assert!(!matches("er", &[("amenity", "hospital")]));
    assert!(!matches("er", &[("emergency", "ambulance_station")]));
    assert!(matches(
        "er",
        &[("healthcare", "hospital"), ("emergency", "yes")]
    ));
    assert!(matches(
        "er",
        &[
            ("amenity", "hospital"),
            ("healthcare:speciality", "emergency")
        ]
    ));
    assert!(matches("er", &[("emergency", "emergency_ward_entrance")]));
}

#[test]
fn hours_remain_computed_predicates_in_their_original_boolean_branches() {
    let raw = "Mo-Su 06:00-21:00; We off";
    let query = parse("(fuel & open_now) | museum").unwrap().to_osm();
    let json = serde_json::to_value(&query).unwrap();
    assert_eq!(
        json["any"][0]["all"][1],
        serde_json::json!({"term":{"opening_hours":"open_now"}})
    );
    assert!(query.matches(&[("tourism", "museum")]));
    assert!(!query.matches(&[("amenity", "fuel"), ("open_now", "yes")]));
    let tags = [("amenity", "fuel"), ("opening_hours", raw)];
    assert!(!query.matches(&tags));
    assert!(query.matches_with_hours(&tags, &|filter, schedule| {
        assert_eq!(filter, HoursFilter::OpenNow);
        assert_eq!(schedule, raw);
        true
    }));
    let always = parse("open_24_hours").unwrap().to_osm();
    assert_eq!(
        serde_json::to_value(&always).unwrap(),
        serde_json::json!({"term":{"opening_hours":"open_24_hours"}})
    );
    assert!(!always.matches_with_hours(&tags, &|filter, _| filter == HoursFilter::OpenNow));
    for filter in ["open_now", "open_24_hours"] {
        assert!(matches(filter, &[("opening_hours", "24/7")]));
        assert!(!matches(filter, &[("opening_hours", "24/7; Su off")]));
        assert!(!matches(filter, &[("opening_hours", "unknown")]));
    }
    assert!(parse("$open_now").is_err());
}

#[test]
fn source_capability_cannot_silently_remove_a_requested_concept() {
    let has_key = |predicate| {
        matches!(
            predicate,
            Predicate::Exact(Tag {
                key: "amenity" | "leisure",
                ..
            })
        )
    };
    let supported = |f: &airmail::explore::Filter| f.osm.supported_by(&has_key);
    let vocabulary = vocabulary_text(supported);
    assert!(vocabulary.contains("sports_center"));
    assert!(!vocabulary.contains("climbing"));
    assert!(!vocabulary.contains("hospital"));
    assert!(
        parse("sports_center | fuel")
            .unwrap()
            .supported_by(&supported)
    );
    for text in [
        "hospital",
        "fuel | hospital",
        "sports_center & climbing",
        "museum | climbing",
        "prescription_filling",
        "lit",
        "fuel & open_now",
        "open_24_hours",
        "emergency_room",
    ] {
        assert!(!parse(text).unwrap().supported_by(&supported), "{text}");
    }
}

#[test]
fn preserves_boolean_grouping_and_translates_to_exact_pairs() {
    let chip = parse(" (Sports-centre | pitch) & \t Climbing ").unwrap();
    assert_eq!(
        chip.to_string(),
        "(sports_center | sports_field) & climbing"
    );
    assert_eq!(parse(&chip.to_string()).unwrap(), chip);
    let tag = |key, value| OsmQuery::Term(Predicate::Exact(Tag { key, value }));
    assert_eq!(
        chip.to_osm(),
        Expr::All(vec![
            Expr::Any(vec![
                Expr::Any(vec![
                    tag("leisure", "sports_centre"),
                    tag("leisure", "sports_hall")
                ]),
                tag("leisure", "pitch"),
            ]),
            tag("sport", "climbing")
        ])
    );
    assert_eq!(
        parse("aEd|tennis&lit").unwrap(),
        parse("defibrillator | (tennis & lit)").unwrap()
    );
    assert!(matches(
        "museum | movie_theater | (climbing & sports_center)",
        &[("tourism", "museum")]
    ));
}

#[test]
fn canonical_expressions_roundtrip_without_adding_nesting() {
    for text in [
        "tennis | lit & (tennis | lit & (tennis | lit & (tennis | lit & (tennis | lit & tennis))))",
        "tennis & (lit & fuel)",
        "(tennis | lit) | fuel",
    ] {
        let chip = parse(text).unwrap();
        let canonical = chip.to_string();
        assert_eq!(parse(&canonical).unwrap(), chip);
        assert_eq!(canonical, text);
    }
}

#[test]
fn invalid_expressions_fail_whole_and_complexity_is_bounded() {
    for bad in [
        "",
        " ",
        "()",
        "pizza |",
        "| pizza",
        "pizza && pasta",
        "((pizza)",
        "pizza)",
        "pizza()",
        "pizza ! sushi",
        "pizza sushi",
        "pizza & vegan_typo",
        "pizza | (sushi & invalid)",
        "amenity=fuel",
        "sport=climbing",
        "pizza\npasta",
        "power",
        "office",
        "climbing_gym",
        "⚽",
        "lit\0",
        "tennis;football",
        "coffee OR tea",
    ] {
        assert!(parse(bad).is_err(), "accepted {bad:?}");
    }
    assert_eq!(parse("pizza & nope"), Err(ParseError::UnknownFilter(8)));
    assert_eq!(parse(&"(".repeat(500)), Err(ParseError::Limit));
    assert_eq!(parse(&"x".repeat(513)), Err(ParseError::Limit));
    assert!(parse(&["lit"; 16].join("|")).is_ok());
    assert_eq!(parse(&["lit"; 17].join("|")), Err(ParseError::Limit));
}
