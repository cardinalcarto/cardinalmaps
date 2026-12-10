//! A report on stations placed on lines ([`crate::line_placement`]), for checking by hand:
//! per line, its calibration (stretches, breaks, outliers), the stretches that take no
//! claims, and what became of each station.

use core::fmt::Write as _;
use std::collections::BTreeMap;

use crate::carriageway::CarriagewayLine;
use crate::line_placement::{FeedPlacement, LineDrop, PlacedBy};

/// The per-line report on a feed's placement.
#[expect(clippy::too_many_lines, reason = "one report, section by section")]
pub fn placement_report(lines: &[CarriagewayLine], placed: &FeedPlacement) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Stations on their lines");
    for (line, placement) in lines.iter().zip(&placed.lines) {
        let chain = &line.chain;
        let placed_here = placement
            .stations
            .iter()
            .filter(|station| station.dropped.is_none())
            .count();
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "## {}: {} of {} stations placed, {} pieces",
            line.label(),
            placed_here,
            chain.stations.len(),
            line.pieces.len()
        );
        for (k, ((calibration, candidates), no_claim)) in placement
            .calibrations
            .iter()
            .zip(&placement.candidates)
            .zip(&placement.no_claim)
            .enumerate()
        {
            let id = |i: usize| chain.stations[candidates[i].station].id.as_str();
            let stretches: Vec<String> = calibration
                .stretches
                .iter()
                .map(|stretch| {
                    let (first, last) = (stretch[0], stretch[stretch.len() - 1]);
                    format!("{}..{} ({} anchors)", id(first), id(last), stretch.len())
                })
                .collect();
            let _ = writeln!(
                out,
                "piece {}: {} anchor candidates; stretches: {}",
                k + 1,
                candidates.len(),
                stretches.join(", ")
            );
            for step in &calibration.breaks {
                let [a, b] = step.between.stations;
                let _ = writeln!(
                    out,
                    "  break ({:?}) between {} and {}: {}",
                    step.kind,
                    chain.stations[a].id,
                    chain.stations[b].id,
                    step.between.describe()
                );
            }
            for (i, against) in &calibration.outliers {
                let said: Vec<String> = against
                    .iter()
                    .map(|disagreement| {
                        let [a, b] = disagreement.stations;
                        format!(
                            "{}..{} {}",
                            chain.stations[a].id,
                            chain.stations[b].id,
                            disagreement.describe()
                        )
                    })
                    .collect();
                let _ = writeln!(out, "  outlier {}: {}", id(*i), said.join("; "));
            }
            let mut by_kind: BTreeMap<_, f64> = BTreeMap::new();
            for (&index, &why) in no_claim {
                *by_kind.entry(why).or_default() += line.pieces[k].edges[index].length_m;
            }
            for (why, meters) in by_kind {
                let _ = writeln!(
                    out,
                    "  no claims: {:.2} km {}",
                    meters / 1000.0,
                    why.describe()
                );
            }
        }
        if let Some(failure) = line.failure() {
            let _ = writeln!(out, "no line: {failure}");
        }
        for station in &placement.stations {
            let record = &chain.stations[station.station];
            let nearest = station.nearest.map_or_else(String::new, |(k, on)| {
                format!(
                    " nearest: piece {} at {:.0} m, {:.0} m off;",
                    k + 1,
                    on.along_m,
                    on.offset_m
                )
            });
            let placed_text = station.position.map_or_else(String::new, |position| {
                format!(
                    " placed {} at {:.0} m ({:.0} m from its coordinates);",
                    match position.by {
                        PlacedBy::Anchor => "as an anchor".to_owned(),
                        PlacedBy::Milepost { between: [a, b] } => format!(
                            "by milepost between {} and {}",
                            chain.stations[a].id, chain.stations[b].id
                        ),
                    },
                    position.along_m,
                    position.offset_m
                )
            });
            let outlier = if station.outlier.is_some() {
                " outlier;"
            } else {
                ""
            };
            let result = station.dropped.as_ref().map_or_else(
                || "governs".to_owned(),
                |dropped: &LineDrop| format!("dropped: {}", dropped.describe(chain)),
            );
            let _ = writeln!(
                out,
                "  {} mp {:.2}:{nearest}{outlier}{placed_text} {result}",
                record.id, record.milepost
            );
        }
    }
    out
}
