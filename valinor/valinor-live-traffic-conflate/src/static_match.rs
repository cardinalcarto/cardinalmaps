//! The static match: which stretches of which edges each station governs.
//!
//! Each road and signed direction's stations are a chain ([`crate::chain`]); each chain gets
//! a line of edges ([`crate::carriageway`]); its stations are calibrated to the line, placed
//! on it, and govern stretches of it ([`crate::line_placement`], [`crate::extent`]).
//!
//! This depends only on the set of stations and on the tiles, not on the readings,
//! so it is computed once, kept on disk under a key made from both, and recomputed only when
//! either changes. What a station says each minute is then a cheap table write
//! ([`crate::speeds`]).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use thiserror::Error;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valinor_live_traffic::{Direction, PointReading};

use crate::carriageway::{CarriagewayLine, TileGraph, build_lines};
use crate::chain::{DropReason, build_chains, direction_name};
use crate::graph::{GraphError, edge_facts, shortcut_base_edges, shortcut_over};
use crate::knowledge::RoadKnowledge;
use crate::line_placement::{self, FeedPlacement, place_feed};
use crate::progress::Progress;
use crate::settings::MatchSettings;
use crate::tiles::hex;

/// The version of the cached layout and of the matching rules.
/// Raise it whenever either changes, so that old caches are never read.
const MATCH_VERSION: u32 = 7;

/// The source of every module the static match depends on, hashed into its key,
/// so that a change to the matching rules (a provider's road knowledge, say) never reads a
/// match made by the old rules, even if nobody remembers to raise [`MATCH_VERSION`].
/// Any edit to these files, comments included, costs one fresh match (seconds on a planet).
const MATCH_SOURCES: [&str; 9] = [
    include_str!("static_match.rs"),
    include_str!("chain.rs"),
    include_str!("carriageway.rs"),
    include_str!("line_placement.rs"),
    include_str!("knowledge.rs"),
    include_str!("graph.rs"),
    include_str!("extent.rs"),
    include_str!("speeds.rs"),
    include_str!("settings.rs"),
];

/// Making or caching a static match failed.
#[derive(Debug, Error)]
pub enum StaticMatchError {
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error("write the static match cache {path}: {source}")]
    WriteCache {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("encode the static match: {0}")]
    Encode(#[source] serde_json::Error),
}

/// How a station was placed on its line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacedBy {
    /// At its coordinates' nearest point on the line: it is an anchor.
    Anchor,
    /// By its milepost, between two anchors (indexes into [`StaticMatch::stations`]).
    Milepost { between: [u32; 2] },
}

/// What became of a station.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StationStatus {
    /// The station governs edges.
    Matched {
        /// The edge the station is on.
        edge: u64,
        /// How far along the edge it is, from 0 to 1.
        along_edge: f64,
        /// Meters from the station's coordinates to its position on the line.
        offset_m: f64,
        placed_by: PlacedBy,
        /// The piece of its chain's line it is on, and how far along it, in meters.
        piece: u32,
        along_m: f64,
    },
    /// The station governs nothing.
    Dropped {
        reason: DropReason,
        /// The reason in full, where there is more to say than [`DropReason::describe`].
        detail: Option<String>,
    },
}

/// A station of the feed, and what became of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StationRecord {
    pub id: String,
    pub road: Option<String>,
    pub direction: Direction,
    pub milepost: Option<f64>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub description: Option<String>,
    /// The station's chain, if it got into one (an index into [`StaticMatch::chains`]).
    pub chain: Option<u32>,
    pub status: StationStatus,
}

/// A stretch of an edge that a station governs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanClaim {
    /// The stretch, in meters from the edge's start.
    pub from_m: f64,
    pub to_m: f64,
    /// The station (an index into [`StaticMatch::stations`]).
    pub station: u32,
    /// The neighbor the station must agree with for the claim to count, if any.
    pub partner: Option<u32>,
}

/// An edge that stations govern, with what writing its speed needs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgePlan {
    pub edge: u64,
    pub length_m: u32,
    /// The edge's default speed, in km/h.
    pub speed_kph: u8,
    /// The edge's free-flow speed, in km/h, where the tile has one.
    pub free_flow_kph: Option<u8>,
    /// The chain whose stations govern the edge (an index into [`StaticMatch::chains`]).
    pub chain: u32,
    pub claims: Vec<PlanClaim>,
}

/// The gap between two consecutive placed stations of a chain.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GapRecord {
    pub chain: u32,
    /// The stations (indexes into [`StaticMatch::stations`]), in order of travel.
    pub from: u32,
    pub to: u32,
    /// The line's length between them, in meters (`None` where they are on different pieces).
    pub line_m: Option<f64>,
    /// The distance their mileposts imply, in meters.
    pub milepost_m: f64,
    pub joined: bool,
}

/// A chain, in summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChainRecord {
    pub road: String,
    pub direction: Direction,
    pub route_numbers: Vec<String>,
    /// The chain's stations in order of travel (indexes into [`StaticMatch::stations`]).
    pub stations: Vec<u32>,
    /// The line's length, in meters, and the part of it that may take claims.
    pub line_m: f64,
    pub line_claimable_m: f64,
    /// How many pieces the line has.
    pub pieces: u32,
    /// Why the chain has no line, if it has none.
    pub failure: Option<String>,
}

impl ChainRecord {
    /// The chain's name in reports (`005 northbound`).
    pub fn label(&self) -> String {
        format!("{} {}", self.road, direction_name(self.direction))
    }
}

/// An edge that two chains claimed (or one chain twice). No one gets it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub edge: u64,
    pub chains: Vec<u32>,
}

/// One of the edges a shortcut stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutBase {
    pub edge: u64,
    pub length_m: u32,
    /// The speed taken for the edge where it has no live speed, in km/h:
    /// the basis of the level fractions (its free-flow speed, never above its default speed).
    pub kph: u8,
}

/// A shortcut edge that runs over at least one governed edge, and the edges it stands for.
///
/// A router reads a shortcut's speed from the shortcut's own record only,
/// so a shortcut over congested edges needs a record made from theirs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutPlan {
    pub shortcut: u64,
    pub length_m: u32,
    /// The shortcut's default speed, in km/h.
    pub speed_kph: u8,
    /// The shortcut's speed without live traffic, in km/h, as for its edges
    /// (see [`ShortcutBase::kph`]): what its congestion is measured against.
    pub basis_kph: u8,
    /// The edges the shortcut stands for, in order of travel.
    pub base: Vec<ShortcutBase>,
}

/// The static match of one feed of stations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StaticMatch {
    /// The key this match was made under ([`match_key`]).
    pub key: String,
    pub stations: Vec<StationRecord>,
    pub chains: Vec<ChainRecord>,
    pub gaps: Vec<GapRecord>,
    /// The governed edges, in order of edge ID.
    pub edges: Vec<EdgePlan>,
    pub conflicts: Vec<Conflict>,
    /// The shortcuts over governed edges, in order of edge ID.
    pub shortcuts: Vec<ShortcutPlan>,
    /// Shortcuts over governed edges whose edges couldn't be told with certainty.
    /// They never get a speed.
    pub shortcuts_unrecovered: u32,
}

/// The key of a static match: a hash of everything it depends on,
/// including the source of the code that makes it (`MATCH_SOURCES`).
///
/// `tiles_fingerprint` identifies the tile set (see [`crate::tiles`]).
pub fn match_key(
    provider: &str,
    readings: &[PointReading],
    tiles_fingerprint: &str,
    settings: &MatchSettings,
) -> String {
    let mut hasher = Sha256::new();
    let mut add = |part: &str| {
        // Length-prefixed, so that parts can't run into each other.
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    };
    add(&MATCH_VERSION.to_string());
    for source in MATCH_SOURCES {
        add(source);
    }
    add(provider);
    add(tiles_fingerprint);
    add(&format!("{settings:?}"));
    // The feed's order doesn't matter to the match, so it doesn't matter to the key.
    let mut stations: Vec<String> = readings
        .iter()
        .map(|reading| {
            let location = &reading.location;
            let bits = |value: Option<f64>| value.map(f64::to_bits);
            format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                reading.id,
                reading.name,
                reading.station_class,
                location.road,
                location.direction,
                bits(location.milepost),
                bits(location.lat),
                bits(location.lon)
            )
        })
        .collect();
    stations.sort_unstable();
    for station in &stations {
        add(station);
    }
    hex(&hasher.finalize())
}

/// What a static match was made from, for reports: the lines, and the stations placed on
/// them. Not cached: it is cheap to make again.
pub struct MatchDetail {
    pub lines: Vec<CarriagewayLine>,
    pub placed: FeedPlacement,
}

/// A feed's carriageway lines alone, as [`build_static_match`] builds them: for placing
/// closures by, where the static match itself came from the cache.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn lines_for<P: GraphTileProvider + Sync>(
    provider: &P,
    readings: &[PointReading],
    knowledge: &dyn RoadKnowledge,
    settings: &MatchSettings,
    threads: usize,
) -> Result<Vec<CarriagewayLine>, StaticMatchError> {
    let (chains, _) = build_chains(readings, knowledge, settings.min_direction_cosine);
    Ok(build_lines(
        provider,
        &chains,
        knowledge.milepost_unit_m(),
        &settings.lines,
        threads,
    )?)
}

/// Matches a feed's stations to the graph: chains, lines, placement, governed stretches,
/// and the shortcuts over governed edges. `label` names the feed in logs (`wsdot/flow`).
///
/// # Performance
///
/// Lines are built on `threads` threads, a few tenths of a second for a state's stations
/// on a planet; placement and the shortcuts take less.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn build_static_match<P: GraphTileProvider + Sync>(
    label: &str,
    provider: &P,
    key: String,
    readings: &[PointReading],
    knowledge: &dyn RoadKnowledge,
    settings: &MatchSettings,
    threads: usize,
) -> Result<(StaticMatch, MatchDetail), StaticMatchError> {
    let (chains, dropped_early) = build_chains(readings, knowledge, settings.min_direction_cosine);
    let unit_m = knowledge.milepost_unit_m();
    let lines = build_lines(provider, &chains, unit_m, &settings.lines, threads)?;
    // Stations get their index in the match in the feed's order.
    let index_of: HashMap<&str, u32> = readings
        .iter()
        .zip(0u32..)
        .map(|(reading, i)| (reading.id.as_str(), i))
        .collect();
    let mut graph = TileGraph::new(provider);
    let placed = place_feed(
        &mut graph,
        &lines,
        &|id| index_of.get(id).copied(),
        unit_m,
        &settings.placement,
        settings,
    )?;

    let mut stations: Vec<StationRecord> = readings
        .iter()
        .map(|reading| StationRecord {
            id: reading.id.clone(),
            road: reading.location.road.clone(),
            direction: reading.location.direction,
            milepost: reading.location.milepost,
            lat: reading.location.lat,
            lon: reading.location.lon,
            description: reading.location.description.clone(),
            chain: None,
            status: StationStatus::Dropped {
                reason: dropped_early
                    .iter()
                    .find(|dropped| dropped.id == reading.id)
                    .map_or(DropReason::Incomplete, |dropped| dropped.reason),
                detail: None,
            },
        })
        .collect();
    let mut chain_records = Vec::with_capacity(lines.len());
    let mut gaps = Vec::new();
    for ((line, placement), chain_index) in lines.iter().zip(&placed.lines).zip(0u32..) {
        let chain = &line.chain;
        let global = |local: usize| {
            chain
                .stations
                .get(local)
                .and_then(|station| index_of.get(station.id.as_str()))
                .copied()
                .unwrap_or(u32::MAX)
        };
        for outcome in &placement.stations {
            let Some(record) = stations.get_mut(global(outcome.station) as usize) else {
                continue;
            };
            record.chain = Some(chain_index);
            record.status = station_status(line, outcome, &global);
        }
        gaps.extend(placement.extents.gaps.iter().map(|gap| GapRecord {
            chain: chain_index,
            from: global(gap.from as usize),
            to: global(gap.to as usize),
            line_m: gap.path_m,
            milepost_m: milepost_gap_m(chain, gap, knowledge.milepost_unit_m()),
            joined: gap.joined,
        }));
        chain_records.push(ChainRecord {
            road: chain.road.clone(),
            direction: chain.direction,
            route_numbers: chain.spec.route_numbers.clone(),
            stations: (0..chain.stations.len()).map(global).collect(),
            line_m: line
                .pieces
                .iter()
                .map(crate::carriageway::LinePiece::length_m)
                .sum(),
            line_claimable_m: placement
                .path
                .iter()
                .filter(|edge| edge.claimable)
                .map(|edge| edge.length_m)
                .sum(),
            pieces: u32::try_from(line.pieces.len()).unwrap_or(u32::MAX),
            failure: line.failure(),
        });
    }
    let (shortcuts, shortcuts_unrecovered) = shortcut_plans(label, provider, &placed.edges)?;
    Ok((
        StaticMatch {
            key,
            stations,
            chains: chain_records,
            gaps,
            edges: placed.edges.clone(),
            conflicts: placed.conflicts.clone(),
            shortcuts,
            shortcuts_unrecovered,
        },
        MatchDetail { lines, placed },
    ))
}

/// What became of a station of a line, as the static match records it.
/// `global` gives a station's index in the feed from its index in the chain.
fn station_status(
    line: &CarriagewayLine,
    outcome: &line_placement::StationOutcome,
    global: &dyn Fn(usize) -> u32,
) -> StationStatus {
    match (&outcome.dropped, outcome.position) {
        (None, Some(position)) => {
            let edge = &line.pieces[position.piece].edges[position.edge_index];
            StationStatus::Matched {
                edge: edge.edge.value(),
                along_edge: if edge.length_m > 0.0 {
                    ((position.along_m - edge.start_m) / edge.length_m).clamp(0.0, 1.0)
                } else {
                    0.0
                },
                offset_m: position.offset_m,
                placed_by: match position.by {
                    line_placement::PlacedBy::Anchor => PlacedBy::Anchor,
                    line_placement::PlacedBy::Milepost { between: [a, b] } => PlacedBy::Milepost {
                        between: [global(a), global(b)],
                    },
                },
                piece: u32::try_from(position.piece).unwrap_or(u32::MAX),
                along_m: position.along_m,
            }
        }
        (dropped, _) => {
            let dropped = dropped.unwrap_or(line_placement::LineDrop::NotCovered);
            StationStatus::Dropped {
                reason: dropped.reason(),
                detail: Some(dropped.describe(&line.chain)),
            }
        }
    }
}

/// The shortcuts over the governed edges, with the edges each stands for,
/// and how many shortcuts couldn't be expanded. `label` names the feed in progress lines.
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn shortcut_plans<P: GraphTileProvider>(
    label: &str,
    provider: &P,
    edges: &[EdgePlan],
) -> Result<(Vec<ShortcutPlan>, u32), GraphError> {
    let mut ids = BTreeSet::new();
    let mut progress = Progress::start(
        format!("static match of {label}: finding the shortcuts over governed edges"),
        edges.len() as u64,
        "edges",
    );
    for (done, plan) in (0u64..).zip(edges) {
        progress.update(done);
        let Ok(edge) = GraphId::try_from_id(plan.edge) else {
            continue;
        };
        if let Some(shortcut) = shortcut_over(provider, edge)? {
            ids.insert(shortcut.value());
        }
    }
    progress.finish(&format!(", {} shortcuts", ids.len()));
    let mut plans = Vec::with_capacity(ids.len());
    let mut unrecovered = 0;
    let mut progress = Progress::start(
        format!("static match of {label}: expanding shortcuts into their edges"),
        ids.len() as u64,
        "shortcuts",
    );
    for (done, id) in (0u64..).zip(ids) {
        progress.update(done);
        let Ok(shortcut) = GraphId::try_from_id(id) else {
            continue;
        };
        let Some(base) = shortcut_base_edges(provider, shortcut)? else {
            unrecovered += 1;
            continue;
        };
        let facts = edge_facts(provider, shortcut)?;
        let mut plan = ShortcutPlan {
            shortcut: id,
            length_m: facts.length_m,
            speed_kph: facts.speed_kph,
            basis_kph: facts
                .free_flow_kph
                .map_or(facts.speed_kph, |kph| kph.min(facts.speed_kph)),
            base: Vec::with_capacity(base.len()),
        };
        for edge in base {
            let facts = edge_facts(provider, edge)?;
            plan.base.push(ShortcutBase {
                edge: edge.value(),
                length_m: facts.length_m,
                kph: facts
                    .free_flow_kph
                    .map_or(facts.speed_kph, |kph| kph.min(facts.speed_kph)),
            });
        }
        if plan.speed_kph == 0 || plan.base.iter().any(|base| base.kph == 0) {
            unrecovered += 1;
        } else {
            plans.push(plan);
        }
    }
    progress.finish(&format!(", {unrecovered} not expanded"));
    Ok((plans, unrecovered))
}

/// Where a match with this key is cached.
pub fn cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("static-match-{key}.json"))
}

/// Reads a cached match, if there is a readable one with this key.
///
/// A cache that can't be read or isn't this key's is treated as absent:
/// the match is then made again and the cache rewritten.
pub fn read_cache(cache_dir: &Path, key: &str) -> Option<StaticMatch> {
    let bytes = std::fs::read(cache_path(cache_dir, key)).ok()?;
    let cached: StaticMatch = serde_json::from_slice(&bytes).ok()?;
    (cached.key == key).then_some(cached)
}

/// The distance two stations' own mileposts imply, in meters.
/// (The extents were computed with positions on the line as mileposts:
/// see [`crate::line_placement`].)
fn milepost_gap_m(chain: &crate::chain::Chain, gap: &crate::extent::Gap, unit_m: f64) -> f64 {
    match (
        chain.stations.get(gap.from as usize),
        chain.stations.get(gap.to as usize),
    ) {
        (Some(from), Some(to)) => (to.milepost - from.milepost).abs() * unit_m,
        _ => gap.milepost_m,
    }
}

/// Caches a match, replacing any with the same key atomically.
///
/// # Errors
///
/// Fails if the cache can't be written.
pub fn write_cache(cache_dir: &Path, cached: &StaticMatch) -> Result<(), StaticMatchError> {
    let path = cache_path(cache_dir, &cached.key);
    let io = |source| StaticMatchError::WriteCache {
        path: path.clone(),
        source,
    };
    std::fs::create_dir_all(cache_dir).map_err(io)?;
    let bytes = serde_json::to_vec(cached).map_err(StaticMatchError::Encode)?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, bytes).map_err(io)?;
    std::fs::rename(&temporary, &path).map_err(io)
}
