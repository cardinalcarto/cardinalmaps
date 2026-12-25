//! Explore uses the same vocabulary on and off the device. These functions
//! need neither a local index nor a network request.
use airmail::explore::{self, Expr};
use flutter_rust_bridge::frb;
use std::collections::HashMap;

pub fn explore_vocabulary() -> String {
    explore::vocabulary_text(|_| true)
}

pub fn explore_history_keys() -> Vec<String> {
    let mut keys: Vec<_> = explore::rank::history_keys().map(str::to_owned).collect();
    keys.sort_unstable();
    keys
}

pub struct ExploreQuery {
    pub canonical: String,
    pub raw: String,
}

/// Translate the same grouped selection used by both place lookups.
#[frb(sync)]
pub fn explore_query(chips: Vec<String>) -> Option<ExploreQuery> {
    let mut queries = crate::selection::grouped(&parse_chips(&chips)?);
    let query = match queries.len() {
        0 => return None,
        1 => queries.pop()?,
        _ => Expr::All(queries),
    };
    Some(ExploreQuery {
        canonical: query.to_string(),
        raw: serde_json::to_string(&query.to_osm()).ok()?,
    })
}

/// No place IDs or free-text history cross the bridge. Each remembered
/// selection consists of complete, canonical Explore expressions.
pub struct ExploreContext {
    pub hour: u8,
    pub saved: Vec<HashMap<String, String>>,
    pub recent: Vec<HashMap<String, String>>,
    pub selections: Vec<Vec<String>>,
}

pub struct ExploreChoice {
    pub expression: String,
    pub label: String,
}

pub struct ExplorePlan {
    /// Expressions sent to the online places API, in first selection order.
    pub request_chips: Vec<String>,
    pub selection: Option<ExploreChoice>,
    pub choices: Vec<ExploreChoice>,
}

pub(super) fn parse_chips(inputs: &[String]) -> Option<Vec<explore::Query>> {
    inputs
        .iter()
        .map(|chip| explore::parse(chip).ok())
        .collect()
}

/// Interpret only the submitted text. Rank using the individual chips.
/// With submitted text, a plan without a selection contains possible
/// destinations to choose from. The submitted text stays editable in this case.
pub fn explore_plan(
    chips: Vec<String>,
    search: Option<String>,
    context: ExploreContext,
) -> Option<ExplorePlan> {
    let (mut plan, active) = prepare(&chips, search)?;
    if let Some(active) = active {
        plan.choices = choices(explore::rank::suggest(
            &active,
            explore::rank::Inventory::Unknown,
            &preferences(&context),
            context.hour,
        ));
    }
    Some(plan)
}

pub(super) fn prepare(
    chips: &[String],
    search: Option<String>,
) -> Option<(ExplorePlan, Option<Vec<explore::Query>>)> {
    let active = parse_chips(chips)?;
    let (active, selection) = match search {
        None => (active, None),
        #[cfg(not(any(target_os = "ios", target_os = "android", test)))]
        Some(_) => return None,
        #[cfg(any(target_os = "ios", target_os = "android", test))]
        Some(text) => {
            use crate::classifier::{Prediction, classify};
            let destination = |query: &explore::Query| ExploreChoice {
                expression: query.to_string(),
                label: explore::rank::label(query),
            };
            match classify(&text)? {
                Prediction::Select(query) => {
                    let selected = destination(&query);
                    let mut active = active;
                    active.push(query);
                    (active, Some(selected))
                }
                Prediction::Choices(options) => {
                    return Some((
                        ExplorePlan {
                            request_chips: vec![],
                            selection: None,
                            choices: options
                                .iter()
                                .filter(|q| !active.contains(q))
                                .map(destination)
                                .collect(),
                        },
                        None,
                    ));
                }
            }
        }
    };
    Some((
        ExplorePlan {
            request_chips: crate::selection::grouped(&active)
                .iter()
                .map(ToString::to_string)
                .collect(),
            selection,
            choices: vec![],
        },
        Some(active),
    ))
}

pub(super) fn preferences(context: &ExploreContext) -> explore::rank::Preferences {
    let sessions = context
        .selections
        .iter()
        .filter_map(|session| parse_chips(session))
        .collect::<Vec<_>>();
    explore::rank::Preferences::new(&context.saved, &context.recent, &sessions)
}

pub(super) fn choices(suggestions: Vec<explore::rank::Suggestion>) -> Vec<ExploreChoice> {
    suggestions
        .into_iter()
        .map(|s| ExploreChoice {
            expression: s.query.to_string(),
            label: s.label,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit(text: &str) -> ExplorePlan {
        explore_plan(
            vec![],
            Some(text.to_owned()),
            ExploreContext {
                hour: 12,
                saved: vec![],
                recent: vec![],
                selections: vec![],
            },
        )
        .unwrap()
    }

    #[test]
    fn online_trailheads_offer_refinements_without_a_local_inventory() {
        let plan = submit("trailheads");
        assert_eq!(plan.selection.unwrap().expression, "trailhead");
        let ids: Vec<_> = plan.choices.iter().map(|c| c.expression.as_str()).collect();
        assert!(ids.contains(&"free"));
        assert!(ids.contains(&"dogs_allowed"));
        assert!(ids.contains(&"drinking_water"));
    }

    #[test]
    fn takeout_preview_uses_the_same_translation_as_the_chip() {
        let selected = submit("take-out").selection.unwrap();
        assert_eq!(selected.expression, "takeout");
        let preview = explore_query(vec![selected.expression]).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&preview.raw).unwrap();
        assert_eq!(
            raw,
            serde_json::json!({"any": [
                {"term": {"key": "takeaway", "value": "yes"}},
                {"term": {"key": "takeaway", "value": "only"}},
                {"all": [
                    {"term": {"key": "amenity", "value": "fast_food"}},
                    {"term": {"missing": "takeaway"}}
                ]}
            ]})
        );
    }

    #[test]
    fn submitted_search_uses_the_classifier_and_retains_the_predicate() {
        let plan = submit("bouldering gym");
        assert!(plan.selection.is_none());
        assert_eq!(
            plan.choices
                .iter()
                .map(|c| c.label.as_str())
                .collect::<Vec<_>>(),
            ["Climbing gym", "Climbing", "Gym"]
        );
        let expression = &plan.choices[0].expression;
        let chips = vec!["open_now".into(), expression.clone()];
        let query = explore_query(chips).unwrap();
        assert_eq!(query.canonical, "open_now & (climbing & sports_center)");
        let plan = submit("bouldering");
        let selected = plan.selection.unwrap();
        assert_eq!(selected.expression, "climbing");
        assert_eq!(selected.label, "Climbing");
        assert!(!plan.choices.is_empty());
    }

    #[test]
    #[ignore = "run in release mode to check the bundled model against the full holdout"]
    fn evaluate_bundled_destinations() {
        let mut selected = 0;
        let mut correct = 0;
        let mut offered = 0;
        let cases = include_str!("../../../../airmail/categorical/explore/test.tsv");
        for row in cases.lines() {
            let (text, gold) = row.split_once('\t').unwrap();
            // Match the order-independent class IDs produced by classifier.py.
            let mut terms: Vec<_> = gold.split(" & ").collect();
            terms.sort_unstable();
            let gold = terms.join(" & ");
            let plan = submit(text);
            if let Some(choice) = plan.selection {
                selected += 1;
                correct += usize::from(choice.expression == gold);
            } else {
                assert_eq!(plan.choices.len(), 3);
                offered += usize::from(plan.choices.iter().any(|c| c.expression == gold));
            }
        }
        eprintln!(
            "{correct}/{selected} automatic, {offered}/{} among alternatives",
            cases.lines().count() - selected
        );
        // Check Python/Rust parity for this version of the bundled weights.
        assert_eq!((correct, selected, offered), (92, 93, 37));
    }

    #[test]
    fn selection_is_an_intersection_of_complete_chips() {
        let query = explore_query(vec!["museums | cinema".into(), "wheelchair".into()]).unwrap();
        assert_eq!(
            query.canonical,
            "(museum | movie_theater) & wheelchair_accessible"
        );
        let json: serde_json::Value = serde_json::from_str(&query.raw).unwrap();
        assert_eq!(json["all"][0]["any"][0]["term"]["value"], "museum");
        assert_eq!(json["all"][1]["any"][0]["term"]["key"], "wheelchair");
        assert!(explore_query(vec!["museum".into(), "invalid".into()]).is_none());
        assert!(explore_query(vec![]).is_none());
        assert!(explore_vocabulary().contains("wheelchair_accessible"));
    }
}
