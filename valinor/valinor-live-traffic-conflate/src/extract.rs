//! The live traffic extract: making an empty one for a tile set, and writing to it.
//!
//! An extract is a tar file in the layout of mainline's
//! `valhalla_build_extract --with-traffic`: an `index.bin` first, then one member per graph
//! tile, under the graph tile's own path, holding a 32-byte header and one 64-bit record
//! per directed edge of the graph tile. A record of all zero bits means "unknown".
//!
//! Routers map the file and read it while the conflator writes, so the conflator
//! only ever stores whole records (and the header's update time) in place:
//! it never truncates or replaces the file while it runs.
//! One conflator writes an extract at a time; a lock file beside the extract enforces that.

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use thiserror::Error;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::tile_provider::{
    GraphTileProviderError, InvalidIndexBinError, TileIndexBinEntry, TrafficTileProvider,
    serialize_index_bin,
};
use valhalla_graphtile::traffic_tile::{TRAFFIC_TILE_VERSION, TrafficSpeed};

use crate::progress::Progress;
use crate::tiles::TileInfo;

/// The size of a tar block, a traffic tile header, and a record, in bytes.
const TAR_BLOCK_LEN: usize = 512;
const TAR_BLOCK: u64 = 512;
const HEADER_LEN: usize = 32;
const HEADER_SIZE: u64 = 32;
const RECORD_SIZE: u64 = 8;

/// Making or writing an extract failed.
#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("write the traffic extract {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("make the traffic extract's index: {0}")]
    Index(#[from] InvalidIndexBinError),
    #[error("make the traffic extract: tile {0} is too large for a tar member's index entry")]
    TileTooLarge(GraphId),
    #[error("make the traffic extract: the tile set has no road tiles")]
    NoTiles,
    #[error("make the traffic extract: {0}")]
    Path(#[from] valhalla_graphtile::InvalidGraphIdError),
    #[error("use the traffic extract {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: GraphTileProviderError,
    },
    #[error("use the traffic extract: {0}")]
    Access(#[from] GraphTileProviderError),
    #[error(
        "use the traffic extract {path}: another conflator is writing it (its lock file is held)"
    )]
    Locked { path: PathBuf },
    #[error(
        "use the traffic extract {path}: it doesn't match the graph tiles ({detail}); \
         make a new one for these tiles"
    )]
    Mismatch { path: PathBuf, detail: String },
}

/// The bytes of an empty traffic tile's header.
fn header_bytes(tile: &TileInfo) -> [u8; HEADER_LEN] {
    let mut bytes = [0u8; HEADER_LEN];
    bytes[..8].copy_from_slice(&tile.id.value().to_le_bytes());
    // Bytes 8..16: the last update time, zero until a writer stamps the tile.
    bytes[16..20].copy_from_slice(&tile.directed_edge_count.to_le_bytes());
    bytes[20..24].copy_from_slice(&TRAFFIC_TILE_VERSION.to_le_bytes());
    bytes
}

/// A tar header for a regular file member.
fn tar_header(path: &Path, size: u64) -> std::io::Result<tar::Header> {
    let mut header = tar::Header::new_ustar();
    header.set_path(path)?;
    header.set_size(size);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    Ok(header)
}

/// The size of a member's data and padding in the tar.
const fn padded(size: u64) -> u64 {
    size.div_ceil(TAR_BLOCK) * TAR_BLOCK
}

/// Makes an empty traffic extract (every edge unknown) for a tile set.
///
/// The file is written beside `path` and renamed into place, so `path` is never half-written.
/// A router that has an older extract at `path` mapped keeps the old file:
/// it must reopen the extract to see the new one.
///
/// # Performance
///
/// It writes the whole file (some 9.5 GB for a planet), and logs its progress
/// ([`crate::progress`]).
///
/// # Errors
///
/// Fails if there are no tiles, or the file can't be written.
pub fn create_extract(path: &Path, tiles: &[TileInfo]) -> Result<(), ExtractError> {
    if tiles.is_empty() {
        return Err(ExtractError::NoTiles);
    }
    let io = |source| ExtractError::Io {
        path: path.to_owned(),
        source,
    };
    // The layout is fixed by the sizes, so the index can be written first.
    let index_size = (tiles.len() * size_of::<TileIndexBinEntry>()) as u64;
    let mut offset = TAR_BLOCK + padded(index_size);
    let mut entries = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let size = HEADER_SIZE + RECORD_SIZE * u64::from(tile.directed_edge_count);
        let size_u32 = u32::try_from(size).map_err(|_| ExtractError::TileTooLarge(tile.id))?;
        offset += TAR_BLOCK;
        entries.push(TileIndexBinEntry::new(tile.id, offset, size_u32)?);
        offset += padded(size);
    }
    let index = serialize_index_bin(&entries)?;

    let temporary = path.with_extension("tar.tmp");
    let mut out = BufWriter::new(File::create(&temporary).map_err(io)?);
    let zeros = [0u8; TAR_BLOCK_LEN];
    let member =
        |out: &mut BufWriter<File>, name: &Path, head: &[u8], size: u64| -> std::io::Result<()> {
            out.write_all(tar_header(name, size)?.as_bytes())?;
            out.write_all(head)?;
            let mut rest = padded(size) - head.len() as u64;
            while rest > 0 {
                let step = rest.min(TAR_BLOCK);
                let take =
                    usize::try_from(step).map_or(TAR_BLOCK_LEN, |step| step.min(TAR_BLOCK_LEN));
                out.write_all(&zeros[..take])?;
                rest -= step;
            }
            Ok(())
        };
    member(&mut out, Path::new("index.bin"), index, index_size).map_err(io)?;
    let mut progress = Progress::start(
        format!("making the traffic extract {}", path.display()),
        tiles.len() as u64,
        "tiles",
    );
    for (done, tile) in (0u64..).zip(tiles) {
        progress.update(done);
        let size = HEADER_SIZE + RECORD_SIZE * u64::from(tile.directed_edge_count);
        member(
            &mut out,
            &tile.id.file_path("gph")?,
            &header_bytes(tile),
            size,
        )
        .map_err(io)?;
    }
    // A tar ends with two empty blocks.
    out.write_all(&zeros).map_err(io)?;
    out.write_all(&zeros).map_err(io)?;
    let file = out.into_inner().map_err(|error| io(error.into_error()))?;
    file.sync_all().map_err(io)?;
    std::fs::rename(&temporary, path).map_err(io)?;
    progress.finish("");
    Ok(())
}

/// A traffic extract open for writing.
pub struct TrafficExtract {
    path: PathBuf,
    provider: TrafficTileProvider<true>,
    tiles: Vec<TileInfo>,
    /// Held for as long as the extract is open, so that only one conflator writes it.
    _lock: File,
}

impl TrafficExtract {
    /// Opens an extract for writing, and checks that it has exactly the given graph tiles,
    /// each with as many records as the graph tile has directed edges.
    ///
    /// # Errors
    ///
    /// Fails if the extract can't be opened, another conflator has it open,
    /// or it doesn't match the tiles.
    pub fn open(path: &Path, tiles: &[TileInfo]) -> Result<Self, ExtractError> {
        let lock_path = path.with_extension("tar.lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|source| ExtractError::Io {
                path: lock_path.clone(),
                source,
            })?;
        if lock.try_lock().is_err() {
            return Err(ExtractError::Locked {
                path: path.to_owned(),
            });
        }
        let provider =
            TrafficTileProvider::new_mutable(path).map_err(|source| ExtractError::Open {
                path: path.to_owned(),
                source,
            })?;
        let mismatch = |detail: String| ExtractError::Mismatch {
            path: path.to_owned(),
            detail,
        };
        let in_extract = provider.tile_ids().count();
        if in_extract != tiles.len() {
            return Err(mismatch(format!(
                "it has {in_extract} tiles, the graph has {}",
                tiles.len()
            )));
        }
        let mut progress = Progress::start(
            format!(
                "checking the traffic extract {} against the tiles",
                path.display()
            ),
            tiles.len() as u64,
            "tiles",
        );
        for (done, tile) in (0u64..).zip(tiles) {
            progress.update(done);
            // SAFETY: This process holds the extract's lock, so nothing else writes it,
            // and nothing in this crate truncates or resizes it.
            let header = match unsafe { provider.tile_header(tile.id) } {
                Ok(header) => header,
                Err(GraphTileProviderError::TileNotAvailable(_)) => {
                    return Err(mismatch(format!("it has no tile {}", tile.id)));
                }
                Err(error) => return Err(error.into()),
            };
            if header.directed_edge_count() != tile.directed_edge_count
                || header.traffic_tile_version() != TRAFFIC_TILE_VERSION
                || header.tile_id() != tile.id.value()
            {
                return Err(mismatch(format!(
                    "tile {} has {} records of version {}, the graph tile has {} edges",
                    tile.id,
                    header.directed_edge_count(),
                    header.traffic_tile_version(),
                    tile.directed_edge_count
                )));
            }
        }
        progress.finish("");
        Ok(Self {
            path: path.to_owned(),
            provider,
            tiles: tiles.to_vec(),
            _lock: lock,
        })
    }

    /// The extract's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The extract's tiles.
    pub fn tiles(&self) -> &[TileInfo] {
        &self.tiles
    }

    /// Writes an edge's record.
    ///
    /// # Errors
    ///
    /// Fails if the extract has no such edge.
    pub fn write(&self, edge: GraphId, speed: TrafficSpeed) -> Result<(), ExtractError> {
        // SAFETY: This process holds the extract's lock, so it is the only writer;
        // the store is one aligned 64-bit store, and nothing truncates or resizes the file.
        unsafe { self.provider.update_speed_for_edge(edge, speed) }?;
        Ok(())
    }

    /// Reads an edge's record.
    ///
    /// # Errors
    ///
    /// Fails if the extract has no such edge.
    pub fn read(&self, edge: GraphId) -> Result<TrafficSpeed, ExtractError> {
        // SAFETY: As for `write`.
        Ok(unsafe { self.provider.get_speeds_for_edge(edge) }?)
    }

    /// Sets every record of the extract to unknown, and every tile's stamp to zero (never).
    ///
    /// Zeroing the stamps keeps them honest: a tile whose records were all just reset holds
    /// nothing live, so a router watching the stamps reports "no stamps" until the next cycle
    /// writes records, rather than "fresh" from the stamps of the run before.
    ///
    /// # Performance
    ///
    /// It writes every record (1.16 billion for a planet, most of a minute),
    /// and logs its progress ([`crate::progress`]).
    ///
    /// # Errors
    ///
    /// Fails if a record can't be written (the extract was checked when it was opened,
    /// so this means the file changed underneath).
    pub fn reset(&self) -> Result<(), ExtractError> {
        let mut progress = Progress::start(
            format!(
                "resetting the traffic extract {} to unknown",
                self.path.display()
            ),
            self.tiles.len() as u64,
            "tiles",
        );
        let mut records: u64 = 0;
        for (done, tile) in (0u64..).zip(&self.tiles) {
            progress.update_with(done, || format!(", {records} records"));
            for index in 0..u64::from(tile.directed_edge_count) {
                let edge = tile
                    .id
                    .with_feature_index(index)
                    .map_err(GraphTileProviderError::from)?;
                self.write(edge, TrafficSpeed::default())?;
            }
            // SAFETY: As for `write`.
            unsafe { self.provider.set_last_update(tile.id, 0) }?;
            records += u64::from(tile.directed_edge_count);
        }
        progress.finish(&format!(", {records} records"));
        Ok(())
    }

    /// Stamps tiles (each named by its ID or any ID in it) with the time of an update
    /// (Unix seconds), so that readers can tell that the conflator is alive.
    ///
    /// # Errors
    ///
    /// Fails if the extract has no such tile.
    pub fn stamp(
        &self,
        tiles: impl IntoIterator<Item = GraphId>,
        now: u64,
    ) -> Result<(), ExtractError> {
        for tile in tiles {
            // SAFETY: As for `write`.
            unsafe { self.provider.set_last_update(tile, now) }?;
        }
        Ok(())
    }

    /// When a tile was last stamped (Unix seconds; zero if never).
    ///
    /// # Errors
    ///
    /// Fails if the extract has no such tile.
    pub fn last_update(&self, tile: GraphId) -> Result<u64, ExtractError> {
        // SAFETY: As for `write`.
        Ok(unsafe { self.provider.last_update(tile) }?)
    }

    /// Flushes what was written to disk.
    ///
    /// # Errors
    ///
    /// Fails if the flush does.
    pub fn flush(&self) -> Result<(), ExtractError> {
        self.provider.flush().map_err(|source| ExtractError::Io {
            path: self.path.clone(),
            source,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use valhalla_graphtile::traffic_tile::SpeedValue;

    pub(crate) fn tiles() -> Vec<TileInfo> {
        [(0, 3015, 5), (1, 47_701, 100), (2, 762_485, 1)]
            .into_iter()
            .map(|(level, tile, directed_edge_count)| TileInfo {
                id: GraphId::try_from_components(level, tile, 0).unwrap(),
                directed_edge_count,
            })
            .collect()
    }

    #[test]
    fn a_new_extract_is_all_unknown_and_reads_back_as_a_tar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("traffic.tar");
        create_extract(&path, &tiles()).unwrap();

        // It is a valid tar with the graph tiles' own paths.
        let mut archive = tar::Archive::new(File::open(&path).unwrap());
        let names: Vec<(String, u64)> = archive
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.path().unwrap().to_string_lossy().into_owned(),
                    entry.size(),
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("index.bin".to_owned(), 48),
                ("0/003/015.gph".to_owned(), 32 + 5 * 8),
                ("1/047/701.gph".to_owned(), 32 + 100 * 8),
                ("2/000/762/485.gph".to_owned(), 32 + 8),
            ]
        );

        let extract = TrafficExtract::open(&path, &tiles()).unwrap();
        for tile in tiles() {
            assert_eq!(extract.last_update(tile.id).unwrap(), 0);
            for index in 0..u64::from(tile.directed_edge_count) {
                let edge = tile.id.with_feature_index(index).unwrap();
                assert!(!extract.read(edge).unwrap().has_valid_speed());
            }
            // One past the end is not in the extract.
            let beyond = tile
                .id
                .with_feature_index(u64::from(tile.directed_edge_count))
                .unwrap();
            assert!(extract.read(beyond).is_err());
        }
    }

    #[test]
    fn writes_read_back_and_reset_clears_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("traffic.tar");
        create_extract(&path, &tiles()).unwrap();
        let extract = TrafficExtract::open(&path, &tiles()).unwrap();
        let edge = tiles()[1].id.with_feature_index(99).unwrap();
        let speed = TrafficSpeed::single_speed(SpeedValue::try_new(64).unwrap(), None);
        extract.write(edge, speed).unwrap();
        let closed = tiles()[0].id.with_feature_index(0).unwrap();
        extract.write(closed, TrafficSpeed::closed()).unwrap();
        // Only the tiles named are stamped.
        extract.stamp([edge, closed], 1_796_776_776).unwrap();
        assert_eq!(extract.last_update(tiles()[2].id).unwrap(), 0);
        extract.flush().unwrap();
        drop(extract);

        // A plain reader sees the same.
        let reader = TrafficTileProvider::new_readonly(&path).unwrap();
        // SAFETY: Nothing writes the file now.
        assert_eq!(unsafe { reader.get_speeds_for_edge(edge) }.unwrap(), speed);
        // SAFETY: Nothing writes the file now.
        assert!(
            unsafe { reader.get_speeds_for_edge(closed) }
                .unwrap()
                .is_completely_closed()
        );
        // SAFETY: Nothing writes the file now.
        assert_eq!(unsafe { reader.last_update(edge) }.unwrap(), 1_796_776_776);

        let extract = TrafficExtract::open(&path, &tiles()).unwrap();
        extract.reset().unwrap();
        assert!(!extract.read(edge).unwrap().has_valid_speed());
        assert!(!extract.read(closed).unwrap().has_valid_speed());
        // Resetting zeroes the stamps too, so nothing reads as fresh from the run before.
        for tile in tiles() {
            assert_eq!(extract.last_update(tile.id).unwrap(), 0);
        }
    }

    #[test]
    fn an_extract_for_other_tiles_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("traffic.tar");
        create_extract(&path, &tiles()).unwrap();
        let mut fewer = tiles();
        fewer.pop();
        assert!(matches!(
            TrafficExtract::open(&path, &fewer),
            Err(ExtractError::Mismatch { .. })
        ));
        let mut longer = tiles();
        longer[0].directed_edge_count += 1;
        assert!(matches!(
            TrafficExtract::open(&path, &longer),
            Err(ExtractError::Mismatch { .. })
        ));
        let mut other = tiles();
        other[2].id = GraphId::try_from_components(2, 762_486, 0).unwrap();
        assert!(matches!(
            TrafficExtract::open(&path, &other),
            Err(ExtractError::Mismatch { .. })
        ));
        assert!(matches!(
            create_extract(&path, &[]),
            Err(ExtractError::NoTiles)
        ));
    }

    #[test]
    fn only_one_writer_may_open_an_extract() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("traffic.tar");
        create_extract(&path, &tiles()).unwrap();
        let first = TrafficExtract::open(&path, &tiles()).unwrap();
        assert!(matches!(
            TrafficExtract::open(&path, &tiles()),
            Err(ExtractError::Locked { .. })
        ));
        drop(first);
        TrafficExtract::open(&path, &tiles()).unwrap();
    }
}
