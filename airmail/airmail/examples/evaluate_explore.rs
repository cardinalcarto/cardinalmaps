//! Diagnostic evaluation, intentionally separate from regression tests.
//! Run with cargo run -p airmail --example evaluate_explore [-- --verbose].
use airmail::explore::{
    filters, parse,
    rank::{Inventory, Preferences, suggest},
};

fn main() {
    let verbose = std::env::args().any(|arg| arg == "--verbose");
    evaluate(
        "Original",
        include_str!("../tests/fixtures/explore_ranking.tsv"),
        verbose,
    );
    evaluate(
        "Independent",
        include_str!("../tests/fixtures/explore_refinement_review.tsv"),
        verbose,
    );

    // Coverage of actual chips after ranking, rather than candidate rows.
    let mut offered = std::collections::BTreeSet::new();
    let mut sparse = 0;
    let prefs = Preferences::default();
    for f in filters() {
        let active = [parse(f.name).unwrap()];
        for hour in 0..24 {
            let choices = suggest(&active, Inventory::Unknown, &prefs, hour);
            sparse += usize::from(hour == 12 && choices.len() <= 3);
            offered.extend(choices.into_iter().map(|s| s.query.to_string()));
        }
    }
    println!(
        "{} single filters, {} distinct suggestions across 24 hours, {sparse} with at most three suggestions at noon.",
        filters().len(),
        offered.len()
    );
}

fn evaluate(name: &str, cases: &str, verbose: bool) {
    let mut total = 0;
    let mut hits = 0;
    let mut rejected = 0;
    let mut passed = 0;
    for line in cases.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let [input, hour, positive, negative, _] = fields.as_slice() else {
            panic!("{line}")
        };
        let selected = if *input == "*" {
            vec![]
        } else {
            vec![parse(input).unwrap()]
        };
        let results = suggest(
            &selected,
            Inventory::Unknown,
            &Preferences::default(),
            hour.parse().unwrap(),
        );
        let ids = results
            .iter()
            .map(|c| c.query.to_string())
            .collect::<Vec<_>>();
        let hit = ids
            .iter()
            .take(5)
            .any(|id| positive.split_whitespace().any(|s| s == id));
        let bad = ids
            .iter()
            .filter(|id| negative.split_whitespace().any(|s| s == *id))
            .collect::<Vec<_>>();
        if verbose || !hit || !bad.is_empty() {
            println!(
                "{input} ({hour}) {} bad={bad:?} -> {}",
                if hit { "ok" } else { positive },
                ids.join(", ")
            );
        }
        hits += usize::from(hit);
        rejected += usize::from(!bad.is_empty());
        passed += usize::from(hit && bad.is_empty());
        total += 1;
    }
    println!(
        "{name}: {passed}/{total} passed both checks, {hits} with useful top 5, {rejected} with an unwanted suggestion."
    );
}
