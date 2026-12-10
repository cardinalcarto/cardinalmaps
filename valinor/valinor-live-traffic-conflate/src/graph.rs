//! The few facts about the routing graph that conflation needs,
//! read through any [`GraphTileProvider`].

use thiserror::Error;
use valhalla_graphtile::graph_reader::{self, GraphReadError};
use valhalla_graphtile::graph_tile::{DirectedEdge, EdgeInfo, GraphTile, SignType};
use valhalla_graphtile::midgard::PointLL;
use valhalla_graphtile::tile_provider::{GraphTileProvider, GraphTileProviderError};
use valhalla_graphtile::{Access, GraphId, InvalidGraphIdError, RoadClass};
use valinor_live_traffic::Direction;

/// Reading the graph failed. None of these happen with a valid, complete tile set.
#[derive(Debug, Error)]
pub enum GraphError {
    #[error("read the graph: {0}")]
    Read(#[from] GraphReadError),
    #[error("read the graph: {0}")]
    Provider(#[from] GraphTileProviderError),
    #[error("make a graph ID: {0}")]
    GraphId(#[from] InvalidGraphIdError),
}

/// What conflation needs to know about a directed edge.
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about an edge"
)]
pub struct EdgeFacts {
    pub id: GraphId,
    pub length_m: u32,
    /// The edge's default speed (its tagged or classified speed), in km/h.
    pub speed_kph: u8,
    /// The edge's free-flow speed, in km/h, where the tile has one.
    pub free_flow_kph: Option<u8>,
    /// The edge's route numbers (`I 5`).
    pub route_numbers: Vec<String>,
    /// The edge's other names.
    pub names: Vec<String>,
    pub class: RoadClass,
    /// Whether the edge is a ramp or a turn channel.
    pub link: bool,
    pub shortcut: bool,
    pub hov_only: bool,
    /// Whether cars may drive the edge in its direction.
    pub drivable: bool,
    pub end_node: GraphId,
    /// The edge's shape, in its direction of travel.
    pub shape: Vec<PointLL>,
}

impl EdgeFacts {
    /// Whether the edge is part of a general carriageway of a road with one of these route
    /// numbers, for travel in a signed direction (`None`: either):
    /// it carries the number, cars may drive it,
    /// and it is no ramp, shortcut, or HOV-only roadway.
    ///
    /// Tiles built from route relations spell a carriageway's number with its signed
    /// direction (`I 5 North`). Such an edge is on the road for travel in that direction only:
    /// an edge signed for the opposite direction never is,
    /// which checks the chain's order of travel against the map's own signing.
    /// A direction on the other axis (`North` on a road the provider signs east-west)
    /// contradicts nothing, and is accepted.
    pub fn is_carriageway_of(
        &self,
        route_numbers: &[String],
        direction: Option<Direction>,
    ) -> bool {
        self.drivable
            && !self.link
            && !self.shortcut
            && !self.hov_only
            && self.route_numbers.iter().any(|carried| {
                route_numbers
                    .iter()
                    .any(|wanted| route_number_matches(carried, wanted, direction))
            })
    }

    /// A few words on what the edge is, for reports.
    pub fn describe(&self) -> String {
        format!(
            "{:?}{}{}{}{} [{}] [{}]",
            self.class,
            if self.link { " ramp" } else { "" },
            if self.hov_only { " HOV-only" } else { "" },
            if self.shortcut { " shortcut" } else { "" },
            if self.drivable { "" } else { " not drivable" },
            self.route_numbers.join("; "),
            self.names.join("; "),
        )
    }

    /// The compass heading from the edge's start to its end, in degrees from north.
    pub fn heading_deg(&self) -> Option<f64> {
        let (first, last) = (self.shape.first()?, self.shape.last()?);
        (first != last).then(|| first.heading(*last))
    }

    /// The point a share of the way along the edge.
    pub fn point_at(&self, fraction: f64) -> Option<PointLL> {
        let total = shape_length_m(&self.shape);
        let mut remaining = fraction.clamp(0.0, 1.0) * total;
        for pair in self.shape.windows(2) {
            let length = pair[0].distance(pair[1]);
            if remaining <= length && length > 0.0 {
                return Some(pair[0].point_along_segment(pair[1], remaining / length));
            }
            remaining -= length;
        }
        self.shape.last().copied()
    }
}

/// The direction word a tile may append to a route number, for a signed direction.
const fn direction_word(direction: Direction) -> Option<&'static str> {
    match direction {
        Direction::Northbound => Some("North"),
        Direction::Southbound => Some("South"),
        Direction::Eastbound => Some("East"),
        Direction::Westbound => Some("West"),
        Direction::Both | Direction::Unknown => None,
    }
}

/// The signed direction opposite to a direction.
pub(crate) const fn opposite(direction: Direction) -> Direction {
    match direction {
        Direction::Northbound => Direction::Southbound,
        Direction::Southbound => Direction::Northbound,
        Direction::Eastbound => Direction::Westbound,
        Direction::Westbound => Direction::Eastbound,
        Direction::Both => Direction::Both,
        Direction::Unknown => Direction::Unknown,
    }
}

/// Whether a route number an edge carries (`I 5 North`) is the wanted one (`I 5`),
/// and not signed against the direction of travel (`None`: either direction).
pub fn route_number_matches(carried: &str, wanted: &str, direction: Option<Direction>) -> bool {
    let Some(rest) = carried.strip_prefix(wanted) else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(word) = rest.strip_prefix(' ') else {
        // Another number that starts the same (`I 5` and `I 505`).
        return false;
    };
    if !["North", "South", "East", "West"].contains(&word) {
        // Another road (`US 395 Spur`, `I 5 Express`).
        return false;
    }
    direction.is_none_or(|direction| direction_word(opposite(direction)) != Some(word))
}

/// The length of a polyline, in meters.
pub fn shape_length_m(shape: &[PointLL]) -> f64 {
    shape.windows(2).map(|pair| pair[0].distance(pair[1])).sum()
}

/// The names of an edge: its route numbers, and its other names.
fn names_of(info: &EdgeInfo<'_>) -> (Vec<String>, Vec<String>) {
    let mut route_numbers = Vec::new();
    let mut names = Vec::new();
    // A name outside the text list is skipped: an edge without a readable route number
    // is simply not matched.
    for name in info.names().filter_map(Result::ok) {
        let text = name.text_lossy().into_owned();
        if name.is_route_number() {
            route_numbers.push(text);
        } else {
            names.push(text);
        }
    }
    (route_numbers, names)
}

/// The shape of an edge in its direction of travel.
fn directed_shape(edge: &DirectedEdge, info: &EdgeInfo<'_>) -> Result<Vec<PointLL>, GraphError> {
    let mut shape = graph_reader::shape(info)?;
    if !edge.edge_info_is_forward() {
        shape.reverse();
    }
    Ok(shape)
}

fn facts_in_tile<T: GraphTile>(
    tile: &T,
    id: GraphId,
    edge: &DirectedEdge,
    info: &EdgeInfo<'_>,
) -> Result<EdgeFacts, GraphError> {
    let (route_numbers, names) = names_of(info);
    let _ = tile;
    Ok(EdgeFacts {
        id,
        length_m: edge.length(),
        speed_kph: edge.speed(),
        free_flow_kph: Some(edge.free_flow_speed()).filter(|&speed| speed > 0),
        route_numbers,
        names,
        class: edge.classification(),
        link: edge.is_link(),
        shortcut: edge.is_shortcut(),
        hov_only: edge.is_hov_only(),
        drivable: edge.forward_access().contains(Access::Auto),
        end_node: edge.end_node_id(),
        shape: directed_shape(edge, info)?,
    })
}

/// The facts of one directed edge.
///
/// # Errors
///
/// Fails if the edge's tile can't be read or is corrupt.
pub fn edge_facts<P: GraphTileProvider>(
    provider: &P,
    id: GraphId,
) -> Result<EdgeFacts, GraphError> {
    let tile = provider.get_handle_for_tile_containing(id)?;
    let edge = graph_reader::edge(&tile, id)?;
    let info = tile.get_edge_info(edge).map_err(GraphReadError::from)?;
    facts_in_tile(&tile, id, edge, &info)
}

/// The exit numbers signed on a directed edge, as the tile spells them (`9`, `302B`).
///
/// These are Valhalla's exit number signs, which it puts on the edges leaving an OSM
/// `motorway_junction` node from that node's `ref` (or `junction:ref`):
/// the first edge of each exit ramp.
///
/// # Errors
///
/// Fails if the edge's tile can't be read or is corrupt.
pub fn exit_numbers<P: GraphTileProvider>(
    provider: &P,
    id: GraphId,
) -> Result<Vec<String>, GraphError> {
    let tile = provider.get_handle_for_tile_containing(id)?;
    let edge = graph_reader::edge(&tile, id)?;
    if !edge.has_sign() {
        return Ok(Vec::new());
    }
    // An edge's index in its tile has 21 bits, so it always fits.
    let Ok(index) = u32::try_from(id.feature_index()) else {
        return Ok(Vec::new());
    };
    let signs = tile.get_signs(index, false).map_err(GraphReadError::from)?;
    Ok(signs
        .iter()
        .filter(|sign| matches!(sign.sign_type(), Ok(SignType::ExitNumber)))
        .map(|sign| sign.text_lossy().into_owned())
        .collect())
}

/// The directed edge running the other way along the same road segment,
/// or `None` if its tile isn't in the tile set.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn opposing_edge<P: GraphTileProvider>(
    provider: &P,
    id: GraphId,
) -> Result<Option<GraphId>, GraphError> {
    let tile = provider.get_handle_for_tile_containing(id)?;
    match provider.get_opposing_edge_id(id, &tile) {
        Ok(opposing) => Ok(Some(opposing)),
        Err(GraphTileProviderError::TileNotAvailable(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The edges leaving a node, on every hierarchy level the node exists on.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
/// A node whose tile isn't in the tile set has no edges.
pub fn edges_leaving<P: GraphTileProvider>(
    provider: &P,
    node: GraphId,
) -> Result<Vec<GraphId>, GraphError> {
    let mut edges = Vec::new();
    // A node has at most one twin per hierarchy level, linked by transitions.
    let mut nodes = vec![node];
    let mut next = 0;
    while let Some(&node_id) = nodes.get(next) {
        next += 1;
        let tile = match provider.get_handle_for_tile_containing(node_id) {
            Ok(tile) => tile,
            Err(GraphTileProviderError::TileNotAvailable(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let node = graph_reader::node(&tile, node_id)?;
        let first = u64::from(node.edge_index());
        for offset in 0..u64::from(node.edge_count()) {
            edges.push(node_id.tile_base_id().with_feature_index(first + offset)?);
        }
        for transition in tile.get_transitions(node) {
            let twin = transition.corresponding_end_node_id();
            if !nodes.contains(&twin) {
                nodes.push(twin);
            }
        }
    }
    Ok(edges)
}

/// The shortcut edge that runs over an edge, if exactly one does and its tile is in the set.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn shortcut_over<P: GraphTileProvider>(
    provider: &P,
    edge: GraphId,
) -> Result<Option<GraphId>, GraphError> {
    match provider.get_shortcut(edge) {
        Ok(Some(shortcut)) if shortcut != edge => Ok(Some(shortcut)),
        Ok(_) | Err(GraphTileProviderError::TileNotAvailable(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The most edges a shortcut is taken to stand for.
const MAX_SHORTCUT_EDGES: usize = 4096;

/// The edges a shortcut stands for, in order of travel, or `None` if they can't be told
/// with certainty.
///
/// This doesn't decide for itself which edge continues a shortcut: from the shortcut's
/// start node on, it takes at each node the one outbound edge that the tile provider's own
/// [`GraphTileProvider::get_shortcut`] (mainline's `GetShortcut`) assigns to this shortcut.
/// No such edge, or more than one, or a total length that isn't the shortcut's
/// (within mainline's allowance for rounding), gives `None`.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn shortcut_base_edges<P: GraphTileProvider>(
    provider: &P,
    shortcut_id: GraphId,
) -> Result<Option<Vec<GraphId>>, GraphError> {
    let tile = provider.get_handle_for_tile_containing(shortcut_id)?;
    let shortcut = graph_reader::edge(&tile, shortcut_id)?;
    if !shortcut.is_shortcut() {
        return Ok(None);
    }
    let (shortcut_length, shortcut_end) = (shortcut.length(), shortcut.end_node_id());
    // The shortcut starts where its opposing edge ends.
    let Some(back) = opposing_edge(provider, shortcut_id)? else {
        return Ok(None);
    };
    let back_tile = provider.get_handle_for_tile_containing(back)?;
    let mut node = graph_reader::edge(&back_tile, back)?.end_node_id();
    let mut came_from = None;
    let mut base = Vec::new();
    let mut length: u32 = 0;
    loop {
        let tile = match provider.get_handle_for_tile_containing(node) {
            Ok(tile) => tile,
            Err(GraphTileProviderError::TileNotAvailable(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let info = graph_reader::node(&tile, node)?;
        let first = u64::from(info.edge_index());
        let mut next = None;
        for (offset, edge) in (0u64..).zip(tile.get_outbound_edges_from_node(info)) {
            if edge.is_shortcut() || Some(edge.end_node_id()) == came_from {
                continue;
            }
            let id = node.tile_base_id().with_feature_index(first + offset)?;
            if shortcut_over(provider, id)? == Some(shortcut_id) {
                if next.is_some() {
                    return Ok(None);
                }
                next = Some((id, edge.length(), edge.end_node_id()));
            }
        }
        let Some((id, edge_length, end)) = next else {
            return Ok(None);
        };
        base.push(id);
        length = length.saturating_add(edge_length);
        if base.len() > MAX_SHORTCUT_EDGES {
            return Ok(None);
        }
        came_from = Some(node);
        node = end;
        if node == shortcut_end {
            break;
        }
    }
    // Mainline's allowance: half a meter of rounding per edge, and one more.
    let allowance = u32::try_from(base.len().div_ceil(2) + 1).unwrap_or(u32::MAX);
    Ok((length.abs_diff(shortcut_length) <= allowance).then_some(base))
}

/// An edge near a point.
#[derive(Clone, Debug)]
pub struct NearEdge {
    pub facts: EdgeFacts,
    /// Meters from the point to the edge.
    pub distance_m: f64,
    /// How far along the edge (in its direction) the closest point is, from 0 to 1.
    pub along: f64,
}

/// The directed edges within `radius_m` of a point that pass `keep`, nearest first.
///
/// `keep` sees an edge's facts without its distance, so that it can reject by name.
///
/// # Performance
///
/// This reads every edge of the tiles around the point: it is meant for the handful of
/// events in a document, not for a hot path.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn edges_near<P: GraphTileProvider>(
    provider: &P,
    point: PointLL,
    radius_m: f64,
    keep: impl Fn(&DirectedEdge) -> bool,
    keep_named: impl Fn(&[String]) -> bool,
) -> Result<Vec<NearEdge>, GraphError> {
    let center = valhalla_graphtile::midgard::PointLL::new(point.lng, point.lat);
    let mut found = Vec::new();
    let tiles = provider.tiles_within_radius::<f64>((center.lng, center.lat).into(), radius_m)?;
    for tile_id in tiles {
        let tile = provider.get_handle_for_tile_containing(tile_id)?;
        for (index, edge) in (0u64..).zip(tile.directed_edges()) {
            if !keep(edge) {
                continue;
            }
            let info = tile.get_edge_info(edge).map_err(GraphReadError::from)?;
            let (route_numbers, _) = names_of(&info);
            if !keep_named(&route_numbers) {
                continue;
            }
            let id = tile_id.tile_base_id().with_feature_index(index)?;
            let facts = facts_in_tile(&tile, id, edge, &info)?;
            let Some((closest, distance_m, segment)) = point.closest_point(&facts.shape) else {
                continue;
            };
            if distance_m > radius_m {
                continue;
            }
            let before =
                shape_length_m(&facts.shape[..=segment]) + facts.shape[segment].distance(closest);
            let total = shape_length_m(&facts.shape);
            let along = if total > 0.0 {
                (before / total).clamp(0.0, 1.0)
            } else {
                0.0
            };
            found.push(NearEdge {
                facts,
                distance_m,
                along,
            });
        }
    }
    found.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m));
    Ok(found)
}

/// The smallest angle between two compass headings, in degrees (0 to 180).
pub fn heading_difference_deg(a: f64, b: f64) -> f64 {
    let difference = (a - b).rem_euclid(360.0);
    difference.min(360.0 - difference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_numbers_match_with_or_without_a_direction() {
        let north = Some(Direction::Northbound);
        assert!(route_number_matches("I 5", "I 5", north));
        assert!(route_number_matches("I 5 North", "I 5", north));
        // Signed against the direction of travel.
        assert!(!route_number_matches("I 5 South", "I 5", north));
        assert!(route_number_matches(
            "I 5 South",
            "I 5",
            Some(Direction::Southbound)
        ));
        // The other axis contradicts nothing.
        assert!(route_number_matches(
            "SR 522 North",
            "SR 522",
            Some(Direction::Eastbound)
        ));
        // No direction of travel: either carriageway.
        assert!(route_number_matches("I 5 South", "I 5", None));
        assert!(route_number_matches(
            "I 5 South",
            "I 5",
            Some(Direction::Both)
        ));
        // Other roads.
        assert!(!route_number_matches("I 505", "I 5", north));
        assert!(!route_number_matches("I 5 Express", "I 5", north));
        assert!(!route_number_matches("I 5 Northern", "I 5", north));
        assert!(!route_number_matches("US 5", "I 5", north));
        assert!(route_number_matches("US 395 Spur", "US 395 Spur", north));
    }

    #[test]
    fn heading_differences_wrap() {
        assert!((heading_difference_deg(350.0, 10.0) - 20.0).abs() < 1e-9);
        assert!((heading_difference_deg(10.0, 350.0) - 20.0).abs() < 1e-9);
        assert!((heading_difference_deg(0.0, 180.0) - 180.0).abs() < 1e-9);
        assert!((heading_difference_deg(90.0, 90.0)).abs() < 1e-9);
    }
}
