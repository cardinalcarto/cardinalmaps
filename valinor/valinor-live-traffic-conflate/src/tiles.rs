//! The graph tile set a conflator works on: which tiles it has, how many directed edges
//! each holds, and a fingerprint that changes whenever the tiles do.

use core::fmt::Write as _;
use sha2::{Digest, Sha256};
use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::GraphTile;
use valhalla_graphtile::tile_provider::GraphTileProvider;

use crate::graph::GraphError;
use crate::progress::Progress;

/// The highest hierarchy level of road tiles. Level 3 holds transit, which has no traffic.
const MAX_ROAD_LEVEL: u8 = 2;

/// A graph tile, as far as a traffic extract is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileInfo {
    pub id: GraphId,
    pub directed_edge_count: u32,
}

/// The road tiles among `ids`, in order of ID, and the tile set's fingerprint:
/// a hash of every tile's ID, edge count, content hash, and build ID.
///
/// # Performance
///
/// This loads every tile once (cheap for memory-mapped tile sets, but most of a minute for a
/// planet's from disk), and logs its progress ([`crate::progress`]).
///
/// # Errors
///
/// Fails if a tile can't be read or is corrupt.
pub fn survey<P: GraphTileProvider>(
    provider: &P,
    ids: impl IntoIterator<Item = GraphId>,
) -> Result<(Vec<TileInfo>, String), GraphError> {
    let mut ids: Vec<GraphId> = ids
        .into_iter()
        .filter(|id| id.level() <= MAX_ROAD_LEVEL)
        .collect();
    ids.sort_unstable_by_key(GraphId::value);
    ids.dedup();
    let mut hasher = Sha256::new();
    let mut tiles = Vec::with_capacity(ids.len());
    let mut progress = Progress::start("surveying the tiles", ids.len() as u64, "tiles");
    for (done, id) in (0u64..).zip(ids) {
        progress.update(done);
        let tile = provider.get_handle_for_tile_containing(id)?;
        let header = tile.header();
        let directed_edge_count = header.directed_edge_count();
        hasher.update(id.value().to_le_bytes());
        hasher.update(directed_edge_count.to_le_bytes());
        hasher.update(format!("{:?}|{:?}", header.tile_hash(), header.build_id()).as_bytes());
        tiles.push(TileInfo {
            id,
            directed_edge_count,
        });
    }
    let fingerprint = hex(&hasher.finalize());
    progress.finish("");
    Ok((tiles, fingerprint))
}

/// Bytes as lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // Writing to a string can't fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}
