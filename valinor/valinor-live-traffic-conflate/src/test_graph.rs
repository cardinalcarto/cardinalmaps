//! A hand-made graph for unit tests: nodes at points a few meters apart, and directed edges
//! between them, read through [`LineGraph`] as tiles are.

use std::collections::HashMap;
use std::rc::Rc;

use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::GraphTileProviderError;
use valhalla_graphtile::{GraphId, RoadClass};

use crate::carriageway::{LineGraph, project};
use crate::graph::{EdgeFacts, GraphError, shape_length_m};

/// A point `x_m` east and `y_m` north of a fixed origin,
/// on the sphere that [`PointLL::distance`] measures on.
pub fn at(x_m: f64, y_m: f64) -> PointLL {
    let meters_per_degree = 6_378_160.187 * core::f64::consts::PI / 180.0;
    PointLL::new(
        -122.0 + x_m / (meters_per_degree * 47.0_f64.to_radians().cos()),
        47.0 + y_m / meters_per_degree,
    )
}

/// What a hand-made edge is.
#[derive(Clone, Copy)]
pub struct Kind<'a> {
    pub refs: &'a [&'a str],
    pub names: &'a [&'a str],
    pub link: bool,
}

pub const SR_99: Kind<'static> = Kind {
    refs: &["SR 99"],
    names: &[],
    link: false,
};
pub const STREET: Kind<'static> = Kind {
    refs: &[],
    names: &["Gap Street"],
    link: false,
};
pub const RAMP: Kind<'static> = Kind {
    refs: &[],
    names: &[],
    link: true,
};

/// A hand-made graph: nodes at points, and directed edges between them.
#[derive(Default)]
pub struct TestGraph {
    pub nodes: HashMap<u64, PointLL>,
    pub facts: HashMap<GraphId, Rc<EdgeFacts>>,
    pub leaving: HashMap<GraphId, Vec<GraphId>>,
    pub opposing: HashMap<GraphId, GraphId>,
    /// The exit numbers signed on edges.
    pub exits: HashMap<GraphId, Vec<String>>,
    /// Whether reading an edge's exit numbers fails, as a read from failing storage does.
    pub exits_unreadable: bool,
    pub next: u64,
}

pub fn node_id(node: u64) -> GraphId {
    GraphId::try_from_components(2, 0, node).unwrap()
}

impl TestGraph {
    pub fn node(&mut self, node: u64, x_m: f64, y_m: f64) {
        self.nodes.insert(node, at(x_m, y_m));
    }

    /// Nodes `first..first + count` at `x_m`, every `step_m` north from `y0_m`.
    pub fn column(&mut self, first: u64, count: u64, x_m: f64, y0_m: f64, step_m: f64) {
        for k in 0..count {
            #[expect(clippy::cast_precision_loss, reason = "small test counts")]
            self.node(first + k, x_m, y0_m + step_m * k as f64);
        }
    }

    /// A directed edge through the given nodes' points (the first and last are its ends).
    pub fn directed(&mut self, nodes: &[u64], kind: Kind<'_>, drivable: bool) -> GraphId {
        let id = GraphId::try_from_components(0, 0, self.next).unwrap();
        self.next += 1;
        let shape: Vec<PointLL> = nodes.iter().map(|node| self.nodes[node]).collect();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test lengths are small and positive"
        )]
        let length_m = shape_length_m(&shape).round() as u32;
        self.facts.insert(
            id,
            Rc::new(EdgeFacts {
                id,
                length_m,
                speed_kph: 80,
                free_flow_kph: None,
                route_numbers: kind.refs.iter().map(|&r| r.to_owned()).collect(),
                names: kind.names.iter().map(|&n| n.to_owned()).collect(),
                class: RoadClass::Primary,
                link: kind.link,
                shortcut: false,
                hov_only: false,
                drivable,
                end_node: node_id(nodes[nodes.len() - 1]),
                shape,
            }),
        );
        self.leaving.entry(node_id(nodes[0])).or_default().push(id);
        id
    }

    /// A segment with both directed edges, as tiles have them: drivable forward, and
    /// backward if `two_way`. Returns the forward edge and the backward one.
    pub fn segment(&mut self, nodes: &[u64], kind: Kind<'_>, two_way: bool) -> (GraphId, GraphId) {
        let forward = self.directed(nodes, kind, true);
        let reversed: Vec<u64> = nodes.iter().rev().copied().collect();
        let backward = self.directed(&reversed, kind, two_way);
        self.opposing.insert(forward, backward);
        self.opposing.insert(backward, forward);
        (forward, backward)
    }

    /// A one-way segment: its drivable edge.
    pub fn one_way(&mut self, nodes: &[u64], kind: Kind<'_>) -> GraphId {
        self.segment(nodes, kind, false).0
    }

    /// A two-way segment: its forward edge, and the opposing one.
    pub fn two_way(&mut self, nodes: &[u64], kind: Kind<'_>) -> (GraphId, GraphId) {
        self.segment(nodes, kind, true)
    }

    /// One-way edges along a run of nodes, one per pair.
    pub fn run(&mut self, nodes: &[u64], kind: Kind<'_>) -> Vec<GraphId> {
        nodes
            .windows(2)
            .map(|pair| self.one_way(pair, kind))
            .collect()
    }

    /// Two-way segments along a run of nodes: the forward edges, and the backward ones in
    /// the backward order of travel.
    pub fn run_two_way(&mut self, nodes: &[u64], kind: Kind<'_>) -> (Vec<GraphId>, Vec<GraphId>) {
        let (forward, mut backward): (Vec<_>, Vec<_>) = nodes
            .windows(2)
            .map(|pair| self.two_way(pair, kind))
            .unzip();
        backward.reverse();
        (forward, backward)
    }
}

impl LineGraph for TestGraph {
    fn facts(&mut self, edge: GraphId) -> Result<Rc<EdgeFacts>, GraphError> {
        Ok(Rc::clone(&self.facts[&edge]))
    }

    fn leaving(&mut self, node: GraphId) -> Result<Rc<[GraphId]>, GraphError> {
        Ok(self.leaving.get(&node).cloned().unwrap_or_default().into())
    }

    fn opposing(&mut self, edge: GraphId) -> Result<Option<GraphId>, GraphError> {
        Ok(self.opposing.get(&edge).copied())
    }

    fn edges_near(&mut self, point: PointLL, radius_m: f64) -> Result<Vec<GraphId>, GraphError> {
        let mut found: Vec<GraphId> = self
            .facts
            .values()
            .filter(|facts| project(point, &facts.shape).is_some_and(|(d, _)| d <= radius_m))
            .map(|facts| facts.id)
            .collect();
        found.sort_unstable_by_key(GraphId::value);
        Ok(found)
    }

    fn exit_numbers(&mut self, edge: GraphId) -> Result<Vec<String>, GraphError> {
        if self.exits_unreadable {
            let error = std::io::Error::other(format!("tile {} failed", edge.tile_base_id()));
            return Err(GraphTileProviderError::Io(error).into());
        }
        Ok(self.exits.get(&edge).cloned().unwrap_or_default())
    }
}
