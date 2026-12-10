//! The carriageway lines of a readings feed, kept for placing closures of the same
//! provider's roads ([`crate::closure`]).
//!
//! A feed's stations build a line for each road and signed direction they name
//! ([`crate::carriageway`]), and are calibrated to it by milepost ([`crate::line_placement`]).
//! A closure on such a road, in such a direction, is placed on that line where it covers the
//! event's point: the line's direction is then the closure's by construction, and the
//! stations' anchors say where the event's milepost falls on it.

use std::collections::{BTreeMap, HashMap, HashSet};

use valhalla_graphtile::GraphId;
use valinor_live_traffic::Direction;

use crate::carriageway::{CarriagewayLine, LinePiece};
use crate::graph::opposite;
use crate::line_placement::{NoClaim, no_claim_edges};
use crate::static_match::{PlacedBy, StaticMatch, StationStatus};

/// One road and direction's line, from a feed.
#[derive(Clone, Debug)]
pub struct KnownLine {
    /// The road's route numbers in the map, sorted: what a closure's road is compared by,
    /// since a provider may spell one road differently in its feeds (`I-205` and `I205`).
    pub route_numbers: Vec<String>,
    pub direction: Direction,
    /// The line's name in reports (`005 northbound`).
    pub label: String,
    pub pieces: Vec<LinePiece>,
    /// Per piece, the edges that take no claims (`no_claim_edges` in `line_placement`).
    pub no_claim: Vec<BTreeMap<usize, NoClaim>>,
    /// Per piece, the feed's anchors on it: meters along the piece and milepost,
    /// in order along the piece.
    pub anchors: Vec<Vec<(f64, f64)>>,
}

impl KnownLine {
    /// Where a milepost falls along a piece, in meters, by the anchors either side of it
    /// (linearly between them), if it lies between two. Nothing is extrapolated.
    pub fn along_of_milepost(&self, piece: usize, milepost: f64) -> Option<f64> {
        let anchors = self.anchors.get(piece)?;
        anchors.windows(2).find_map(|pair| {
            let [(along_a, milepost_a), (along_b, milepost_b)] = [pair[0], pair[1]];
            let (low, high) = if milepost_a <= milepost_b {
                (milepost_a, milepost_b)
            } else {
                (milepost_b, milepost_a)
            };
            (milepost_a.to_bits() != milepost_b.to_bits() && (low..=high).contains(&milepost)).then(
                || {
                    along_a
                        + (milepost - milepost_a) / (milepost_b - milepost_a) * (along_b - along_a)
                },
            )
        })
    }
}

/// The lines of one readings feed.
#[derive(Clone, Debug, Default)]
pub struct KnownLines {
    lines: Vec<KnownLine>,
}

impl KnownLines {
    /// A feed's lines, with its static match for their anchors. `matched` must have been made
    /// with `lines` (its chains are the lines, in order).
    pub fn new(lines: &[CarriagewayLine], matched: &StaticMatch) -> Self {
        // The edges of each road and direction, for the edges a line shares with the opposite
        // direction. Gathered from every line of the road: a feed may name one road more than
        // one way (ODOT's `I-5` and `R3 I-5`), and each name builds its own lines, any of
        // which a closure of the road may be placed on.
        let mut edge_sets: HashMap<(Vec<String>, Direction), HashSet<GraphId>> = HashMap::new();
        for line in lines {
            edge_sets
                .entry((sorted(&line.chain.spec.route_numbers), line.chain.direction))
                .or_default()
                .extend(
                    line.pieces
                        .iter()
                        .flat_map(|piece| piece.edges.iter().map(|edge| edge.edge)),
                );
        }
        let mut anchors: Vec<Vec<Vec<(f64, f64)>>> = lines
            .iter()
            .map(|line| vec![Vec::new(); line.pieces.len()])
            .collect();
        for station in &matched.stations {
            let (
                Some(chain),
                Some(milepost),
                StationStatus::Matched {
                    placed_by: PlacedBy::Anchor,
                    piece,
                    along_m,
                    ..
                },
            ) = (station.chain, station.milepost, &station.status)
            else {
                continue;
            };
            if let Some(on_piece) = anchors
                .get_mut(chain as usize)
                .and_then(|pieces| pieces.get_mut(*piece as usize))
            {
                on_piece.push((*along_m, milepost));
            }
        }
        let lines = lines
            .iter()
            .zip(anchors)
            .map(|(line, mut anchors)| {
                for on_piece in &mut anchors {
                    on_piece.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                let route_numbers = sorted(&line.chain.spec.route_numbers);
                let opposite_edges =
                    edge_sets.get(&(route_numbers.clone(), opposite(line.chain.direction)));
                KnownLine {
                    route_numbers,
                    direction: line.chain.direction,
                    label: line.label(),
                    pieces: line.pieces.clone(),
                    no_claim: no_claim_edges(line, opposite_edges),
                    anchors,
                }
            })
            .collect();
        Self { lines }
    }

    pub fn lines(&self) -> &[KnownLine] {
        &self.lines
    }

    /// Lines made by hand, for tests.
    #[cfg(test)]
    pub const fn from_lines(lines: Vec<KnownLine>) -> Self {
        Self { lines }
    }
}

/// Route numbers in a fixed order, for comparing roads.
pub fn sorted(route_numbers: &[String]) -> Vec<String> {
    let mut sorted = route_numbers.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carriageway::{ExtensionStop, LineEdge, PieceEnd, StationOnLine};
    use crate::chain::Chain;
    use crate::knowledge::RoadSpec;

    /// A one-piece line of 100 m edges on route 5.
    fn line(road: &str, direction: Direction, edges: &[u64]) -> CarriagewayLine {
        let on = StationOnLine {
            station: 0,
            along_m: 0.0,
            offset_m: 0.0,
            edge_index: 0,
        };
        let end = PieceEnd {
            wanted_m: 0.0,
            reached_m: 0.0,
            stop: ExtensionStop::Reached,
        };
        CarriagewayLine {
            chain: Chain {
                road: road.to_owned(),
                direction,
                spec: RoadSpec {
                    route_numbers: vec!["I 5".to_owned()],
                },
                stations: Vec::new(),
            },
            pieces: vec![LinePiece {
                edges: edges
                    .iter()
                    .zip(0u32..)
                    .map(|(&n, k)| LineEdge {
                        edge: GraphId::try_from_components(2, 1000, n).unwrap(),
                        start_m: f64::from(k) * 100.0,
                        length_m: 100.0,
                        claimable: true,
                        bridge: None,
                    })
                    .collect(),
                bridges: Vec::new(),
                joined: [on, on],
                stations: 0..=0,
                ends: [end, end],
                on_line: Vec::new(),
                seams: Vec::new(),
                parallels: Vec::new(),
            }],
            start_failures: Vec::new(),
            refused: Vec::new(),
        }
    }

    #[test]
    fn an_edge_shared_with_any_line_of_the_opposite_direction_takes_no_claims() {
        // One road under two names northbound, each sharing an edge with the one line
        // southbound: edge 2 with the first, edge 12 with the second.
        let lines = [
            line("I-5", Direction::Northbound, &[1, 2, 3]),
            line("R3 I-5", Direction::Northbound, &[11, 12, 13]),
            line("I-5", Direction::Southbound, &[21, 2, 22, 12, 23]),
        ];
        let matched = StaticMatch {
            key: String::new(),
            stations: Vec::new(),
            chains: Vec::new(),
            gaps: Vec::new(),
            edges: Vec::new(),
            conflicts: Vec::new(),
            shortcuts: Vec::new(),
            shortcuts_unrecovered: 0,
        };
        let known = KnownLines::new(&lines, &matched);
        let no_claim: Vec<Vec<(usize, NoClaim)>> = known
            .lines()
            .iter()
            .map(|line| line.no_claim[0].iter().map(|(&k, &why)| (k, why)).collect())
            .collect();
        assert_eq!(
            no_claim,
            [
                vec![(1, NoClaim::SharedWithOpposite)],
                vec![(1, NoClaim::SharedWithOpposite)],
                vec![
                    (1, NoClaim::SharedWithOpposite),
                    (3, NoClaim::SharedWithOpposite)
                ],
            ]
        );
    }

    #[test]
    fn a_milepost_falls_between_the_anchors_either_side() {
        let line = KnownLine {
            route_numbers: vec!["SR 99".to_owned()],
            direction: Direction::Southbound,
            label: "099 southbound".to_owned(),
            pieces: Vec::new(),
            no_claim: Vec::new(),
            // Mileposts falling along the piece, as they do southbound.
            anchors: vec![vec![(100.0, 5.0), (1100.0, 4.0), (2100.0, 3.0)]],
        };
        assert_eq!(line.along_of_milepost(0, 4.5), Some(600.0));
        assert_eq!(line.along_of_milepost(0, 3.0), Some(2100.0));
        // Nothing beyond the end anchors, and nothing on a piece without them.
        assert_eq!(line.along_of_milepost(0, 5.5), None);
        assert_eq!(line.along_of_milepost(1, 4.5), None);
    }
}
