//! One tile provider over several tile sets, and the check that they come from one build.
//!
//! A device opens all of its offline regions as one router (see `docs/flutter-api.md`),
//! and each region is a mainline `build_extract` tarball (or a tile directory)
//! cut from the same planet build.
//! Regions overlap where they meet, so a tile may be in more than one set;
//! since the sets come from one build, those copies are the same tile,
//! and the first set that has a tile supplies it.
//!
//! # The build check
//!
//! Every tile header carries the ID of the build it came from
//! (the top 16 bits of its `checksum`, see [`BuildId`]).
//! [`TileSets::open`] reads the headers of a sample of each set's tiles
//! and refuses the sets unless every sampled tile has the same build ID.
//!
//! - Each set's tiles are sorted by ID, and up to [`BUILD_ID_SAMPLE`] of them are read,
//!   evenly spaced from the first to the last.
//!   A region extract has a few hundred to a few thousand tiles, so all of them are read;
//!   a planet extract has a few hundred thousand, and reading every header
//!   would page in one page per tile (seconds from a cold disk), so a sample is enough:
//!   what the check guards against is regions from different builds,
//!   and a `build_extract` tarball holds one build.
//! - Only headers are read (one page per tile), not whole tiles.
//! - Tiles without a checksum (built before Valhalla 3.9) can't be checked, so they are refused.
//!
//! - A tile directory is read the same way, but only up to [`DIRECTORY_BUILD_ID_SAMPLE`]
//!   headers (each is a file to open), because every directory tile is also checked
//!   when it is first used: one from another build, or without a build ID, is an error
//!   ([`GraphTileProviderError::BuildMismatch`], [`GraphTileProviderError::NoBuildId`]).
//!   That covers tiles that arrive after the sets were opened.
//!
//! Corrupt tile data is a different problem, which only hashing every tile detects
//! (`TarballTileProvider::verify_tileset`); run that once after a download, not on every open.
//!
//! # Tile handles
//!
//! Every search asks for tiles over and over, from every thread at once,
//! so the lookup must not take a lock (a shared LRU's mutex serialized all routing threads).
//! A tarball tile is validated the first time it is asked for, and its handle is kept
//! in a [`OnceLock`] of the tile index, which later lookups read without locking.
//! The handle is a view of the memory map (the tile's bytes stay in the map,
//! paged in and out by the operating system), so keeping one per tile used costs
//! [`size_of::<MmapGraphTileHandle>()`] plus a reference count, about 500 bytes:
//! some 100 MB if a long-running server has touched every tile of a planet,
//! and a few megabytes for a device's regions.
//! A directory tile is memory-mapped from its own file (see [`DirectoryGraphTileProvider`])
//! and kept the same way, so it costs the same plus one mapping.
//!
//! # Tiles that arrive later
//!
//! A phone keeps its tiles as a directory, and adds tile files while the router is open
//! (each written to a temporary file and renamed into place).
//! A tile that isn't in the index is looked for in the directories, in order;
//! one that none of them has is remembered as missing (a dead end, as for a tarball)
//! until [`TileSets::refresh`], which the app calls once new files are in place.
//! Those lookups go through a table of every possible tile ID, allocated in chunks
//! as they are touched, so they don't lock either.
//! Tiles that arrive later are not in [`TileSets::tile_ids`].
//!
//! # Live traffic
//!
//! [`TileSets::with_traffic`] attaches a mainline traffic extract (`mjolnir.traffic_extract`):
//! a tarball with one traffic tile per graph tile, each a header and one 64-bit speed record
//! per directed edge, which another process updates in place while the router reads it.
//! A tile handle then answers [`GraphTile::live_speed`] from the traffic tile with its ID.
//!
//! - Each read copies one 64-bit record out of the shared map and decodes the copy,
//!   so a record is never seen half-written; nothing else is promised.
//!   Two reads of one edge may differ, and so may the edges of one route:
//!   a request sees whatever the extract holds each time it reads, as in mainline.
//! - A traffic tile that mainline would not use is not used:
//!   one of another version than 3 has no records.
//!   Where mainline throws (an edge index beyond the traffic tile's count),
//!   the edge has no record here.
//! - With a maximum age (a Valinor extension, off unless set),
//!   a traffic tile whose header's `last_update` is more than that many seconds
//!   before the time of the last request is ignored whole, speeds and closures alike,
//!   as is one a writer never stamped (`last_update` of 0).
//!   Mainline never reads `last_update`.
//!   [`TileSets::traffic_stamps`] reads the stamps by the same rule,
//!   so that a server can say when the writer has stopped (`valinor-server` logs it).
//! - When the extract is attached, each traffic tile's edge count is compared with
//!   its graph tile's (for the tiles whose build ID is sampled);
//!   a mismatch means the extract was made for other tiles, and is refused.
//!   Mainline doesn't check.

use core::fmt;
use core::hash::{BuildHasherDefault, Hasher};
use core::num::NonZeroUsize;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;
use thiserror::Error;
use valhalla_graphtile::Access;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::handles::{GraphTileHandle, MmapGraphTileHandle};
use valhalla_graphtile::graph_tile::{
    AccessRestriction, Admin, BuildId, DirectedEdge, DirectedEdgeExt, DiscretizedBoundingCircle,
    EdgeInfo, GraphTile, GraphTileDecodingError, GraphTileHeader, GraphTileView, LookupError,
    NodeInfo, NodeTransition, OpposingEdgeIndex, TileHash, TileSections,
};
use valhalla_graphtile::tile_hierarchy::STANDARD_LEVELS;
use valhalla_graphtile::tile_provider::{
    DirectoryGraphTileProvider, GraphTileProvider, GraphTileProviderError, TarballTileProvider,
    TrafficTileLocation, TrafficTileProvider, TrafficTileRef,
};
use valhalla_graphtile::traffic_tile::{TRAFFIC_TILE_VERSION, TrafficSpeed};

/// The most tiles of each set whose build ID [`TileSets::open`] reads (see the module docs).
pub const BUILD_ID_SAMPLE: usize = 4096;

/// The most tiles of each directory whose build ID [`TileSets::open`] reads
/// (fewer than for a tarball: each is a file to open, and every directory tile is checked
/// when it is first used anyway).
pub const DIRECTORY_BUILD_ID_SAMPLE: usize = 64;

/// Why tile sets couldn't be opened.
#[derive(Debug, Error)]
pub enum OpenError {
    /// No tile sets were given.
    #[error("open tile sets: none were given")]
    NoTileSets,
    /// A tile set path can't be read (it may not exist).
    #[error("open {path}: {source}")]
    Io {
        /// The tile set.
        path: PathBuf,
        /// What failed.
        #[source]
        source: std::io::Error,
    },
    /// A tile set's tarball, index, directory, or tile headers can't be read.
    #[error("open {path}: {source}")]
    Tiles {
        /// The tile set.
        path: PathBuf,
        /// What failed.
        #[source]
        source: GraphTileProviderError,
    },
    /// A tile set has no tiles
    /// (a directory may, when the sets are opened for a known build).
    #[error("open {path}: it has no tiles")]
    Empty {
        /// The tile set.
        path: PathBuf,
    },
    /// A tile has no checksum (it was built before Valhalla 3.9), so its build can't be known.
    #[error("open {path}: tile {tile} has no build ID (it was built before Valhalla 3.9)")]
    NoBuildId {
        /// The tile set.
        path: PathBuf,
        /// The tile.
        tile: GraphId,
    },
    /// A tile is from another build than the one the sets were opened for.
    #[error(
        "open {path}: tile {tile} is from build {found}, but the tiles must be from build {expected}"
    )]
    WrongBuild {
        /// The tile set.
        path: PathBuf,
        /// The tile from another build.
        tile: GraphId,
        /// The build the sets were opened for.
        expected: Build,
        /// The tile's build.
        found: Build,
    },
    /// A traffic tile doesn't have as many directed edges as its graph tile,
    /// so the traffic extract was made for other tiles.
    #[error(
        "open {path}: traffic tile {tile} has {found} directed edges, but the graph tile has \
         {expected}; the traffic extract must be made for these tiles"
    )]
    TrafficMismatch {
        /// The traffic extract.
        path: PathBuf,
        /// The tile.
        tile: GraphId,
        /// The graph tile's directed edge count.
        expected: u32,
        /// The traffic tile's.
        found: u32,
    },
    /// Tiles come from different builds.
    #[error(
        "open {path}: tile {tile} is from build {found}, but tile {first_tile} of {first_path} \
         is from build {expected}; every tile set must come from the same build"
    )]
    MixedBuilds {
        /// The set of the first tile that was read.
        first_path: PathBuf,
        /// The first tile that was read.
        first_tile: GraphId,
        /// Its build.
        expected: Build,
        /// The set of the tile from another build.
        path: PathBuf,
        /// The tile from another build.
        tile: GraphId,
        /// Its build.
        found: Build,
    },
}

/// A tileset build ID, for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Build(pub BuildId);

impl fmt::Display for Build {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.value())
    }
}

/// One tile set: a tarball extract or a tile directory.
enum TileSet {
    Tarball(TarballTileProvider<false, false>),
    Directory(DirectoryGraphTileProvider),
}

impl TileSet {
    fn header(&self, id: GraphId) -> Result<GraphTileHeader, GraphTileProviderError> {
        match self {
            Self::Tarball(tiles) => tiles.tile_header(id),
            Self::Directory(tiles) => tiles.tile_header(id),
        }
    }
}

/// A fast hasher for the tile index, which every tile lookup of every search goes through
/// (std's `SipHash` was a sixth of a route's time).
///
/// The keys are tile IDs from the router's own files, not from requests,
/// so the hash needn't resist collisions crafted by clients.
#[derive(Default)]
struct TileIdHasher(u64);

impl Hasher for TileIdHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        // FxHash's step: mix the word in and multiply by an odd constant, so that every bit of
        // the ID reaches the high bits that hashbrown's buckets read.
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

/// A live traffic extract, and when its tiles are too old to use.
struct LiveTraffic {
    extract: TrafficTileProvider<false>,
    /// The most seconds a traffic tile's `last_update` may lie before `now`.
    max_age: Option<u64>,
    /// The time of the last request, in seconds since the Unix epoch (see [`TileSets::set_now`]).
    now: AtomicU64,
}

/// Where a graph tile's traffic tile lies in the extract.
struct LiveSlot {
    traffic: Arc<LiveTraffic>,
    location: TrafficTileLocation,
    /// The tile's ID.
    base_id: GraphId,
}

impl LiveSlot {
    /// The slot of a tile, if the extract has a traffic tile for it.
    fn of(traffic: Option<&Arc<LiveTraffic>>, base_id: GraphId) -> Option<Self> {
        let traffic = traffic?;
        Some(Self {
            location: traffic.extract.locate(base_id)?,
            traffic: Arc::clone(traffic),
            base_id,
        })
    }

    /// The traffic tile, however old it is.
    #[inline]
    fn any_age(&self) -> Option<TrafficTileRef<'_>> {
        // SAFETY: The extract is a mainline traffic extract, which its writers update in
        // place a whole aligned 64-bit word at a time and never truncate
        // (the contract `TileSets::with_traffic` documents for whoever configures it).
        unsafe { self.traffic.extract.tile_at(self.location) }
    }

    /// The traffic tile, unless it is too old to use.
    #[inline]
    fn tile(&self) -> Option<TrafficTileRef<'_>> {
        let tile = self.any_age()?;
        if let Some(max_age) = self.traffic.max_age
            && too_old(
                tile.last_update(),
                self.traffic.now.load(Ordering::Relaxed),
                max_age,
            )
        {
            return None;
        }
        Some(tile)
    }
}

/// Whether a traffic tile stamped at `stamp` is too old to use at `now`
/// (both in seconds since the Unix epoch), with a maximum age of `max_age` seconds.
///
/// A tile never stamped (0) is too old at any time a clock can read today,
/// and one stamped after `now` (by a clock ahead of this one) is fresh.
#[inline]
const fn too_old(stamp: u64, now: u64, max_age: u64) -> bool {
    now.saturating_sub(stamp) > max_age
}

/// The update stamps of some or all of a live traffic extract's tiles at one moment
/// ([`TileSets::traffic_stamps`]): whether whatever writes the extract is still writing it.
///
/// A writer stamps a tile's header (`last_update`) when it writes the tile.
/// `valinor-live-traffic-conflate` stamps, each cycle, the tiles it writes records in
/// (and those it clears records from), and leaves every other tile's stamp alone:
/// a tile never stamped (0) is one it never wrote, which holds nothing to ignore.
/// So the newest stamp says whether it is alive, and only stamped tiles can be past the
/// maximum age in a way that matters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficStamps {
    /// The time the stamps were measured against, in seconds since the Unix epoch.
    pub now: u64,
    /// The maximum age of a traffic tile, in seconds ([`TileSets::with_traffic`]).
    pub max_age: u64,
    /// How many traffic tiles were read.
    pub tiles: usize,
    /// The tiles read that have a stamp (other than 0), in ID order.
    pub stamped: Vec<GraphId>,
    /// The newest stamp, in seconds since the Unix epoch (`None` if no tile has one).
    pub newest: Option<u64>,
    /// The oldest stamp of the tiles that have one (`None` if none has).
    pub oldest: Option<u64>,
    /// How many of the stamped tiles the router ignores at `now`:
    /// those stamped more than `max_age` seconds before.
    pub past_max_age: usize,
}

impl TrafficStamps {
    /// How old the newest stamp is at [`TrafficStamps::now`], in seconds
    /// (0 for a stamp from a clock ahead of this one; `None` if no tile has a stamp).
    #[inline]
    pub fn newest_age(&self) -> Option<u64> {
        self.newest.map(|stamp| self.now.saturating_sub(stamp))
    }

    /// How old the oldest stamp is, as for [`TrafficStamps::newest_age`].
    #[inline]
    pub fn oldest_age(&self) -> Option<u64> {
        self.oldest.map(|stamp| self.now.saturating_sub(stamp))
    }

    /// Whether the newest stamp is past the maximum age, so that the router ignores every tile:
    /// whatever wrote the extract has stopped stamping it.
    /// False if no tile has a stamp yet.
    #[inline]
    pub fn is_stale(&self) -> bool {
        self.newest
            .is_some_and(|stamp| too_old(stamp, self.now, self.max_age))
    }
}

/// Where a tile comes from, and its handle once the tile has been validated.
struct Slot {
    set: usize,
    handle: OnceLock<Arc<MmapGraphTileHandle>>,
    /// The tile's traffic tile, if a traffic extract is attached and has one.
    live: Option<LiveSlot>,
}

/// A chunk of [`LateTiles`], allocated when first touched.
type LateChunk = OnceLock<Box<[LateSlot]>>;

/// How many tile IDs a chunk of [`LateTiles`] covers.
const LATE_CHUNK: usize = 1024;

/// A tile that wasn't in the index when the sets were opened.
#[derive(Default)]
struct LateSlot {
    /// The tile, once a directory has it.
    handle: OnceLock<Arc<MmapGraphTileHandle>>,
    /// Its traffic tile, looked for when the tile is first used.
    live: OnceLock<Option<LiveSlot>>,
    /// One more than the generation in which no directory had the tile (0: not looked for).
    missing: AtomicU64,
}

/// The tiles that may arrive in directories after the sets were opened,
/// in a table of every tile ID of each level, allocated a chunk at a time.
///
/// A chunk covers 1024 consecutive tile IDs (on level 2, most of a row of 0.25 degree tiles)
/// and costs some 24 kilobytes once touched; the table of chunks is about 25 kilobytes.
struct LateTiles {
    levels: Vec<Box<[LateChunk]>>,
    /// Bumped by [`TileSets::refresh`], which makes missing tiles be looked for again.
    generation: AtomicU64,
}

impl LateTiles {
    fn new() -> Self {
        let levels = STANDARD_LEVELS
            .iter()
            .map(|level| {
                (0..(level.tiling_system.tile_count() as usize).div_ceil(LATE_CHUNK))
                    .map(|_| OnceLock::new())
                    .collect()
            })
            .collect();
        Self {
            levels,
            generation: AtomicU64::new(0),
        }
    }

    /// The slot of a base tile ID (`None` for a level or tile that doesn't exist).
    fn slot(&self, base_id: GraphId) -> Option<&LateSlot> {
        let chunks = self.levels.get(usize::from(base_id.level()))?;
        let tile = usize::try_from(base_id.tile_id()).ok()?;
        let chunk = chunks
            .get(tile / LATE_CHUNK)?
            .get_or_init(|| (0..LATE_CHUNK).map(|_| LateSlot::default()).collect());
        chunk.get(tile % LATE_CHUNK)
    }
}

/// Several tile sets as one [`GraphTileProvider`]; see the [module docs](self).
pub struct TileSets {
    sets: Vec<TileSet>,
    /// The set that supplies each tile (by base ID).
    index: HashMap<GraphId, Slot, BuildHasherDefault<TileIdHasher>>,
    /// Tiles not in the index, if there are directories they may arrive in.
    late: Option<LateTiles>,
    build_id: BuildId,
    last_modified: u32,
    /// The live traffic extract, if one is attached.
    traffic: Option<Arc<LiveTraffic>>,
}

impl TileSets {
    /// Opens tile sets (`build_extract` tarballs or tile directories) as one provider,
    /// after checking that they come from one build (see the [module docs](self)).
    ///
    /// # Performance
    ///
    /// A tarball is memory-mapped, and only its index and the sampled headers are read.
    ///
    /// # Errors
    ///
    /// See [`OpenError`].
    pub fn open<P: AsRef<Path>>(paths: &[P]) -> Result<Self, OpenError> {
        Self::open_for_build(paths, None)
    }

    /// [`TileSets::open`], for tiles of a known build (when `build` is given):
    /// every sampled tile must be from that build ([`OpenError::WrongBuild`]),
    /// and so must every directory tile when it is first used
    /// ([`GraphTileProviderError::BuildMismatch`]).
    ///
    /// A directory may then have no tiles yet: a device that fetches tiles as it needs them
    /// opens its directory before the first one arrives (and calls [`TileSets::refresh`]
    /// as they do). A tarball must still have tiles.
    ///
    /// # Errors
    ///
    /// See [`OpenError`].
    pub fn open_for_build<P: AsRef<Path>>(
        paths: &[P],
        build: Option<BuildId>,
    ) -> Result<Self, OpenError> {
        if paths.is_empty() {
            return Err(OpenError::NoTileSets);
        }
        let mut sets = Vec::with_capacity(paths.len());
        let mut index = HashMap::default();
        let mut first: Option<(&Path, GraphId, BuildId)> = None;
        let mut last_modified = 0;
        for (number, path) in paths.iter().enumerate() {
            let path = path.as_ref();
            let tiles_error = |source| OpenError::Tiles {
                path: path.to_path_buf(),
                source,
            };
            let metadata = std::fs::metadata(path).map_err(|source| OpenError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let (set, mut ids) = if metadata.is_dir() {
                let tiles = DirectoryGraphTileProvider::new(path.to_path_buf(), NonZeroUsize::MIN);
                let ids = tiles.tile_ids().map_err(tiles_error)?;
                (TileSet::Directory(tiles), ids)
            } else {
                let tiles = TarballTileProvider::new_readonly(path).map_err(tiles_error)?;
                let ids: Vec<GraphId> = tiles.tile_ids().copied().collect();
                (TileSet::Tarball(tiles), ids)
            };
            if ids.is_empty() && !(build.is_some() && matches!(set, TileSet::Directory(_))) {
                return Err(OpenError::Empty {
                    path: path.to_path_buf(),
                });
            }
            ids.sort_unstable();

            let limit = match set {
                TileSet::Tarball(_) => BUILD_ID_SAMPLE,
                TileSet::Directory(_) => DIRECTORY_BUILD_ID_SAMPLE,
            };
            for &tile in sample(&ids, limit) {
                let header = set.header(tile).map_err(tiles_error)?;
                let build_id = header.build_id();
                if build_id == BuildId::default() && header.tile_hash() == TileHash::default() {
                    return Err(OpenError::NoBuildId {
                        path: path.to_path_buf(),
                        tile,
                    });
                }
                if let Some(expected) = build
                    && build_id != expected
                {
                    return Err(OpenError::WrongBuild {
                        path: path.to_path_buf(),
                        tile,
                        expected: Build(expected),
                        found: Build(build_id),
                    });
                }
                match &first {
                    None => first = Some((path, tile, build_id)),
                    Some((_, _, expected)) if *expected == build_id => {}
                    Some((first_path, first_tile, expected)) => {
                        return Err(OpenError::MixedBuilds {
                            first_path: first_path.to_path_buf(),
                            first_tile: *first_tile,
                            expected: Build(*expected),
                            path: path.to_path_buf(),
                            tile,
                            found: Build(build_id),
                        });
                    }
                }
            }

            for id in ids {
                if let Entry::Vacant(entry) = index.entry(id) {
                    entry.insert(Slot {
                        set: number,
                        handle: OnceLock::new(),
                        live: None,
                    });
                }
            }
            last_modified = last_modified.max(modified_seconds(&metadata));
            sets.push(set);
        }
        // Without a build to open for, every set has a tile,
        // so the first set's first tile set `first`.
        let build_id = build
            .or(first.map(|(_, _, build_id)| build_id))
            .unwrap_or_default();
        let late = sets
            .iter()
            .any(|set| matches!(set, TileSet::Directory(_)))
            .then(LateTiles::new);
        Ok(Self {
            sets,
            index,
            late,
            build_id,
            last_modified,
            traffic: None,
        })
    }

    /// Attaches a live traffic extract (mainline's `mjolnir.traffic_extract`),
    /// which the tiles then read live speeds and closures from;
    /// see the [module docs](self#live-traffic).
    ///
    /// With `max_age_secs`, a traffic tile last updated more than that long before
    /// the time of the last request ([`TileSets::set_now`]) is ignored
    /// (a Valinor extension; mainline uses a traffic tile however old it is).
    ///
    /// Whatever writes the extract must update it in place, a whole aligned 64-bit word
    /// at a time, and never truncate or replace the file's contents with something else
    /// while the router is open (mainline's writers and `valhalla-graphtile`'s do).
    /// To swap in another extract, open a new router.
    ///
    /// # Performance
    ///
    /// The extract is memory-mapped; its index and the sampled tiles' headers are read.
    ///
    /// # Errors
    ///
    /// Fails if the extract can't be opened ([`OpenError::Tiles`]),
    /// or wasn't made for these tiles ([`OpenError::TrafficMismatch`]).
    pub fn with_traffic(
        mut self,
        path: &Path,
        max_age_secs: Option<u64>,
    ) -> Result<Self, OpenError> {
        let extract =
            TrafficTileProvider::new_readonly(path).map_err(|source| OpenError::Tiles {
                path: path.to_path_buf(),
                source,
            })?;
        let traffic = Arc::new(LiveTraffic {
            extract,
            max_age: max_age_secs,
            now: AtomicU64::new(now_seconds()),
        });
        for (&base_id, slot) in &mut self.index {
            slot.live = LiveSlot::of(Some(&traffic), base_id);
        }

        // The same sample as the build check's, over the tiles that have traffic.
        let mut ids: Vec<GraphId> = self
            .index
            .iter()
            .filter(|(_, slot)| slot.live.is_some())
            .map(|(&id, _)| id)
            .collect();
        ids.sort_unstable();
        for &tile in sample(&ids, BUILD_ID_SAMPLE) {
            let Some(slot) = self.index.get(&tile) else {
                continue;
            };
            let (Some(set), Some(live)) = (self.sets.get(slot.set), &slot.live) else {
                continue;
            };
            // SAFETY: As in `LiveSlot::tile`.
            let Some(traffic_tile) = (unsafe { live.traffic.extract.tile_at(live.location) })
            else {
                continue;
            };
            // A tile of another version has no records (as in mainline), whatever its count.
            if traffic_tile.traffic_tile_version() != TRAFFIC_TILE_VERSION {
                continue;
            }
            let expected = set
                .header(tile)
                .map_err(|source| OpenError::Tiles {
                    path: path.to_path_buf(),
                    source,
                })?
                .directed_edge_count();
            let found = traffic_tile.directed_edge_count();
            if found != expected {
                return Err(OpenError::TrafficMismatch {
                    path: path.to_path_buf(),
                    tile,
                    expected,
                    found,
                });
            }
        }
        self.traffic = Some(traffic);
        Ok(self)
    }

    /// Whether a live traffic extract is attached and has tiles
    /// (mainline's `GraphReader::HasLiveTraffic`).
    #[inline]
    pub fn has_live_traffic(&self) -> bool {
        self.traffic
            .as_ref()
            .is_some_and(|traffic| traffic.extract.tile_ids().next().is_some())
    }

    /// The maximum age of traffic tiles in seconds, if a live traffic extract is attached
    /// with one ([`TileSets::with_traffic`]).
    #[inline]
    pub fn traffic_max_age(&self) -> Option<u64> {
        self.traffic.as_ref()?.max_age
    }

    /// Reads the update stamp of every traffic tile (of the tiles in the sets when they were
    /// opened), for telling whether whatever writes the extract is still writing it;
    /// see [`TrafficStamps`].
    ///
    /// Each stamp is read as a request reads it (one aligned 64-bit load from the shared map),
    /// and judged against `now` (seconds since the Unix epoch) and the maximum age by the same
    /// rule.
    ///
    /// `None` without an extract, or without a maximum age: the stamps then never matter
    /// (mainline never reads them).
    ///
    /// # Performance
    ///
    /// One read per traffic tile, each from a page of its own. On a planet's extract (some
    /// 210,000 tiles) that took 45 to 100 ms once the pages were in memory, and 180 to 385 ms the
    /// first time (`live_traffic_tests::traffic_stamps_cost_on_a_planet`, on one development
    /// machine). To check often, read the stamped tiles alone with
    /// [`TileSets::traffic_stamps_of`], and all of them now and then.
    /// It takes no lock, so it can run beside requests.
    pub fn traffic_stamps(&self, now: u64) -> Option<TrafficStamps> {
        self.read_stamps(now, self.index.values())
    }

    /// [`TileSets::traffic_stamps`], reading only the traffic tiles of `tiles`
    /// (each named by its ID or any ID in it; tiles the sets or the extract don't have are
    /// skipped), such as the [`TrafficStamps::stamped`] of an earlier full read.
    ///
    /// # Performance
    ///
    /// One hash lookup and one read per tile: 5 to 75 microseconds for 525 tiles of a planet's
    /// extract, in the same test.
    pub fn traffic_stamps_of(&self, now: u64, tiles: &[GraphId]) -> Option<TrafficStamps> {
        self.read_stamps(
            now,
            tiles
                .iter()
                .filter_map(|tile| self.index.get(&tile.tile_base_id())),
        )
    }

    /// Reads the stamps of the traffic tiles of `slots`.
    fn read_stamps<'a>(
        &'a self,
        now: u64,
        slots: impl Iterator<Item = &'a Slot>,
    ) -> Option<TrafficStamps> {
        let max_age = self.traffic.as_ref()?.max_age?;
        let mut stamps = TrafficStamps {
            now,
            max_age,
            tiles: 0,
            stamped: Vec::new(),
            newest: None,
            oldest: None,
            past_max_age: 0,
        };
        for live in slots.filter_map(|slot| slot.live.as_ref()) {
            stamps.tiles += 1;
            // A tile that can't be read gives no traffic, as one never stamped doesn't.
            let Some(tile) = live.any_age() else {
                continue;
            };
            let stamp = tile.last_update();
            if stamp == 0 {
                continue;
            }
            stamps.stamped.push(live.base_id);
            stamps.newest = Some(stamps.newest.map_or(stamp, |newest| newest.max(stamp)));
            stamps.oldest = Some(stamps.oldest.map_or(stamp, |oldest| oldest.min(stamp)));
            stamps.past_max_age += usize::from(too_old(stamp, now, max_age));
        }
        stamps.stamped.sort_unstable_by_key(GraphId::value);
        Some(stamps)
    }

    /// Sets the time that traffic tiles' ages are measured from, in seconds since the Unix
    /// epoch. The router calls this with each request's time; it only matters when
    /// a maximum age is set ([`TileSets::with_traffic`]).
    ///
    /// The time is shared by every request in flight, so a request that runs across
    /// another's start measures ages from the later time.
    #[inline]
    pub fn set_now(&self, seconds: u64) {
        if let Some(traffic) = &self.traffic
            && traffic.max_age.is_some()
            && traffic.now.load(Ordering::Relaxed) != seconds
        {
            // Not written unless it changed: every routing thread reads this cache line.
            traffic.now.store(seconds, Ordering::Relaxed);
        }
    }

    /// The build every tile comes from.
    #[inline]
    pub fn build_id(&self) -> BuildId {
        self.build_id
    }

    /// The IDs of every tile in the sets when they were opened, in no particular order
    /// (tiles that arrive in a directory later are not listed).
    #[inline]
    pub fn tile_ids(&self) -> impl Iterator<Item = GraphId> + '_ {
        self.index.keys().copied()
    }

    /// The IDs of every tile in the sets now, sorted: those of [`TileSets::tile_ids`],
    /// and those that have arrived in the directories since.
    ///
    /// # Performance
    ///
    /// This reads every directory of the tile directories (but opens no tiles).
    ///
    /// # Errors
    ///
    /// Fails if a directory can't be read.
    pub fn current_tile_ids(&self) -> Result<Vec<GraphId>, GraphTileProviderError> {
        let mut ids: Vec<GraphId> = self.index.keys().copied().collect();
        for set in &self.sets {
            if let TileSet::Directory(tiles) = set {
                ids.extend(tiles.tile_ids()?);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// When the newest set was last modified, in seconds since the Unix epoch
    /// (mainline's `tileset_last_modified`, which it reads from its one tile extract or directory).
    #[inline]
    pub fn last_modified(&self) -> u32 {
        self.last_modified
    }

    /// Makes tiles that arrived in the directories since the sets were opened
    /// (or since the last refresh) available: tiles that were missing are looked for again.
    ///
    /// Call it once new tile files are in place. It is cheap, and safe while searches run.
    pub fn refresh(&self) {
        if let Some(late) = &self.late {
            late.generation.fetch_add(1, Ordering::AcqRel);
        }
        for set in &self.sets {
            if let TileSet::Directory(tiles) = set {
                tiles.refresh();
            }
        }
    }

    /// How many times the sets have been refreshed ([`TileSets::refresh`]).
    ///
    /// Whoever remembers that a tile was missing (a search's own tile table, say)
    /// forgets that when this changes.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.late
            .as_ref()
            .map_or(0, |late| late.generation.load(Ordering::Acquire))
    }

    /// The tile's handle from its slot (validated on first use).
    #[inline]
    fn handle(&self, graph_id: GraphId) -> Result<TileRef<'_>, GraphTileProviderError> {
        let base_id = graph_id.tile_base_id();
        // Not `ok_or`: building (and dropping) the error on every hit is measurable here.
        let Some(slot) = self.index.get(&base_id) else {
            return match &self.late {
                Some(late) => self.late_handle(late, base_id),
                None => Err(GraphTileProviderError::TileNotAvailable(base_id)),
            };
        };
        let live = slot.live.as_ref();
        if let Some(tile) = slot.handle.get() {
            return Ok(TileRef { tile, live });
        }
        let handle = match self.sets.get(slot.set) {
            Some(TileSet::Tarball(tiles)) => tiles.get_handle_for_tile_containing(base_id)?,
            Some(TileSet::Directory(tiles)) => self.checked(tiles.map_tile(base_id)?)?,
            // `open` only makes slots for the sets it keeps.
            None => return Err(GraphTileProviderError::TileNotAvailable(base_id)),
        };
        // Two threads may validate the same tile at once; the first to finish keeps it.
        let tile = slot.handle.get_or_init(|| handle);
        Ok(TileRef { tile, live })
    }

    /// A tile that wasn't in the index: from the first directory that has it now.
    #[cold]
    fn late_handle<'a>(
        &'a self,
        late: &'a LateTiles,
        base_id: GraphId,
    ) -> Result<TileRef<'a>, GraphTileProviderError> {
        let Some(slot) = late.slot(base_id) else {
            return Err(GraphTileProviderError::TileNotAvailable(base_id));
        };
        let live = || {
            slot.live
                .get_or_init(|| LiveSlot::of(self.traffic.as_ref(), base_id))
                .as_ref()
        };
        if let Some(tile) = slot.handle.get() {
            return Ok(TileRef { tile, live: live() });
        }
        // Read before looking, so that a refresh during the lookup isn't lost.
        let generation = late.generation.load(Ordering::Acquire);
        if slot.missing.load(Ordering::Acquire) == generation + 1 {
            return Err(GraphTileProviderError::TileNotAvailable(base_id));
        }
        for set in &self.sets {
            if let TileSet::Directory(tiles) = set {
                match tiles.map_tile(base_id) {
                    Ok(handle) => {
                        let handle = self.checked(handle)?;
                        let tile = slot.handle.get_or_init(|| handle);
                        return Ok(TileRef { tile, live: live() });
                    }
                    Err(GraphTileProviderError::TileNotAvailable(_)) => {}
                    // A corrupt file isn't remembered: replacing it fixes it.
                    Err(e) => return Err(e),
                }
            }
        }
        slot.missing.store(generation + 1, Ordering::Release);
        Err(GraphTileProviderError::TileNotAvailable(base_id))
    }

    /// A directory tile, if it is from the sets' build (see the [module docs](self)).
    fn checked(
        &self,
        tile: Arc<MmapGraphTileHandle>,
    ) -> Result<Arc<MmapGraphTileHandle>, GraphTileProviderError> {
        let header = tile.header();
        let graph_id = header.graph_id().tile_base_id();
        let found = header.build_id();
        if found == BuildId::default() && header.tile_hash() == TileHash::default() {
            return Err(GraphTileProviderError::NoBuildId(graph_id));
        }
        if found != self.build_id {
            return Err(GraphTileProviderError::BuildMismatch {
                graph_id,
                expected: self.build_id.value(),
                found: found.value(),
            });
        }
        Ok(tile)
    }

    /// Whether a tile that wasn't in the index is in a directory now.
    #[cold]
    fn late_contains(
        &self,
        late: &LateTiles,
        base_id: GraphId,
    ) -> Result<bool, GraphTileProviderError> {
        let Some(slot) = late.slot(base_id) else {
            return Ok(false);
        };
        if slot.handle.get().is_some() {
            return Ok(true);
        }
        let generation = late.generation.load(Ordering::Acquire);
        if slot.missing.load(Ordering::Acquire) == generation + 1 {
            return Ok(false);
        }
        for set in &self.sets {
            if let TileSet::Directory(tiles) = set
                && tiles.contains_tile(base_id)?
            {
                return Ok(true);
            }
        }
        slot.missing.store(generation + 1, Ordering::Release);
        Ok(false)
    }
}

/// The tiles to read build IDs from: all of them, or `limit` spread evenly.
fn sample(ids: &[GraphId], limit: usize) -> impl Iterator<Item = &GraphId> {
    let count = ids.len().min(limit);
    let last = ids.len().saturating_sub(1);
    let steps = count.saturating_sub(1).max(1);
    // From the first tile (i = 0) to the last (i = count - 1), without repeats
    // (the step between samples is at least 1 when there are more tiles than samples).
    (0..count).filter_map(move |i| ids.get(i * last / steps))
}

/// The system clock, in seconds since the Unix epoch (0 if it is before the epoch).
fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A file's modification time in seconds since the epoch (0 if it is unknown).
fn modified_seconds(metadata: &std::fs::Metadata) -> u32 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u32::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// A tile from either kind of set (memory-mapped either way), borrowed from the [`TileSets`].
///
/// It is a plain reference, so that copying it (which the searches do for every
/// edge) touches no shared memory: cloning an `Arc` would make every routing thread write
/// the same reference counts of the same hot tiles, which cost more than the searches.
/// With a live traffic extract it also refers to where the tile's traffic tile lies.
#[derive(Clone, Copy)]
pub struct TileRef<'a> {
    tile: &'a MmapGraphTileHandle,
    live: Option<&'a LiveSlot>,
}

impl TileRef<'_> {
    #[inline]
    fn view(&self) -> &GraphTileView<'_> {
        self.tile.borrow_dependent()
    }
}

impl GraphTileHandle for TileRef<'_> {
    #[inline]
    fn tile_view(&'_ self) -> GraphTileView<'_> {
        self.view().clone()
    }
}

impl GraphTile for TileRef<'_> {
    #[inline]
    fn graph_id(&self) -> GraphId {
        self.view().graph_id()
    }

    #[inline]
    fn may_contain_id(&self, id: GraphId) -> bool {
        self.view().may_contain_id(id)
    }

    #[inline]
    fn header(&self) -> &GraphTileHeader {
        self.view().header()
    }

    #[inline]
    fn get_node(&self, id: GraphId) -> Result<&NodeInfo, LookupError> {
        self.view().get_node(id)
    }

    #[inline]
    fn get_outbound_edges_from_node(&self, node_info: &NodeInfo) -> &[DirectedEdge] {
        self.view().get_outbound_edges_from_node(node_info)
    }

    #[inline]
    fn get_transitions(&self, node: &NodeInfo) -> &[NodeTransition] {
        self.view().get_transitions(node)
    }

    #[inline]
    fn get_directed_edge(&self, id: GraphId) -> Result<&DirectedEdge, LookupError> {
        self.view().get_directed_edge(id)
    }

    #[inline]
    fn get_opp_edge_index(&self, graph_id: GraphId) -> Result<OpposingEdgeIndex, LookupError> {
        self.view().get_opp_edge_index(graph_id)
    }

    #[inline]
    fn get_ext_directed_edge(&self, id: GraphId) -> Result<&DirectedEdgeExt, LookupError> {
        self.view().get_ext_directed_edge(id)
    }

    #[inline]
    fn get_access_restrictions(
        &self,
        directed_edge_index: u32,
        access_modes: enumset::EnumSet<Access>,
    ) -> Vec<&AccessRestriction> {
        self.view()
            .get_access_restrictions(directed_edge_index, access_modes)
    }

    #[inline]
    fn edge_access_restrictions(&self, directed_edge_index: u32) -> &[AccessRestriction] {
        self.view().edge_access_restrictions(directed_edge_index)
    }

    #[inline]
    fn get_predicted_speed(
        &self,
        directed_edge_index: usize,
        seconds_from_start_of_week: u32,
    ) -> Option<f32> {
        self.view()
            .get_predicted_speed(directed_edge_index, seconds_from_start_of_week)
    }

    #[inline]
    fn get_edge_info(
        &self,
        directed_edge: &DirectedEdge,
    ) -> Result<EdgeInfo<'_>, GraphTileDecodingError> {
        self.view().get_edge_info(directed_edge)
    }

    #[inline]
    fn directed_edges(&self) -> &[DirectedEdge] {
        self.view().directed_edges()
    }

    #[inline]
    fn nodes(&self) -> &[NodeInfo] {
        self.view().nodes()
    }

    #[inline]
    fn admins(&self) -> &[Admin] {
        self.view().admins()
    }

    #[inline]
    fn edges_in_bin(&self, bin_index: usize) -> &[GraphId] {
        self.view().edges_in_bin(bin_index)
    }

    #[inline]
    fn bounding_circles_in_bin(&self, bin_index: usize) -> &[DiscretizedBoundingCircle] {
        self.view().bounding_circles_in_bin(bin_index)
    }

    #[inline]
    fn bin_index_xy(&self, x: usize, y: usize) -> Option<usize> {
        self.view().bin_index_xy(x, y)
    }

    #[inline]
    fn sections(&self) -> TileSections<'_> {
        self.view().sections()
    }

    #[inline]
    fn live_speed(&self, directed_edge_index: u32) -> Option<TrafficSpeed> {
        self.live?.tile()?.speed(directed_edge_index)
    }

    #[inline]
    fn has_live_traffic(&self) -> bool {
        self.live.is_some_and(|live| live.tile().is_some())
    }
}

impl<'a> GraphTileProvider for &'a TileSets {
    type TileHandle = TileRef<'a>;

    #[inline]
    fn with_tile_containing<F, T>(
        &self,
        graph_id: GraphId,
        process: F,
    ) -> Result<T, GraphTileProviderError>
    where
        F: FnOnce(&GraphTileView) -> T,
    {
        Ok(process(self.handle(graph_id)?.view()))
    }

    #[inline]
    fn get_handle_for_tile_containing(
        &self,
        graph_id: GraphId,
    ) -> Result<Self::TileHandle, GraphTileProviderError> {
        // Through the `&'a TileSets`, so the handle borrows the sets for `'a`.
        let sets: &'a TileSets = self;
        sets.handle(graph_id)
    }

    #[inline]
    fn contains_tile(&self, graph_id: GraphId) -> Result<bool, GraphTileProviderError> {
        let base_id = graph_id.tile_base_id();
        if self.index.contains_key(&base_id) {
            return Ok(true);
        }
        match &self.late {
            Some(late) => self.late_contains(late, base_id),
            None => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(count: u64) -> Vec<GraphId> {
        (0..count)
            .map(|tile| GraphId::try_from_components(2, tile, 0).unwrap())
            .collect()
    }

    #[test]
    fn kept_tarball_handles_are_small() {
        // The module docs' estimate of what a validated tarball tile costs.
        let size = size_of::<MmapGraphTileHandle>() + size_of::<Slot>() + size_of::<GraphId>();
        assert!(size <= 600, "{size} bytes");
    }

    #[test]
    fn samples_every_tile_of_small_sets() {
        for count in [1, 2, 3, 100, BUILD_ID_SAMPLE as u64] {
            let ids = ids(count);
            assert_eq!(
                sample(&ids, BUILD_ID_SAMPLE).copied().collect::<Vec<_>>(),
                ids,
                "{count}"
            );
        }
        assert_eq!(sample(&[], BUILD_ID_SAMPLE).count(), 0);
    }

    #[test]
    fn samples_large_sets_evenly_from_first_to_last() {
        for count in [BUILD_ID_SAMPLE as u64 + 1, 10_000, 250_000] {
            let ids = ids(count);
            let sampled: Vec<_> = sample(&ids, BUILD_ID_SAMPLE).copied().collect();
            assert_eq!(sampled.len(), BUILD_ID_SAMPLE, "{count}");
            assert_eq!(sampled.first(), ids.first());
            assert_eq!(sampled.last(), ids.last());
            // Distinct and in order.
            assert!(sampled.windows(2).all(|w| w[0] < w[1]), "{count}");
        }
    }

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures")
    }

    /// The fixture's tiles, by path.
    const TILES: [&str; 7] = [
        "0/003/015.gph",
        "1/047/701.gph",
        "2/000/762/485.gph",
        "2/000/762/486.gph",
        "2/000/763/925.gph",
        "2/000/763/926.gph",
        "2/000/763/927.gph",
    ];

    fn tile_id(path: &str) -> GraphId {
        let id = |level, tile| GraphId::try_from_components(level, tile, 0).unwrap();
        match path {
            "0/003/015.gph" => id(0, 3015),
            "1/047/701.gph" => id(1, 47_701),
            "2/000/762/485.gph" => id(2, 762_485),
            "2/000/762/486.gph" => id(2, 762_486),
            "2/000/763/925.gph" => id(2, 763_925),
            "2/000/763/926.gph" => id(2, 763_926),
            _ => id(2, 763_927),
        }
    }

    /// A temporary directory, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "valinor-tiles-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// Puts a file in place as an app must: written aside, then renamed into place.
        fn install(&self, relative: &str, bytes: &[u8]) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let temp = path.with_extension("part");
            std::fs::write(&temp, bytes).unwrap();
            std::fs::rename(&temp, &path).unwrap();
        }

        fn with_fixture_tiles(self, tiles: &[&str]) -> Self {
            for tile in tiles {
                self.install(tile, &fixture_tile(tile));
            }
            self
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_tile(path: &str) -> Vec<u8> {
        std::fs::read(fixtures().join("andorra-tiles").join(path)).unwrap()
    }

    fn open(dir: &TempDir) -> TileSets {
        TileSets::open(&[&dir.0]).unwrap()
    }

    fn get(sets: &TileSets, path: &str) -> Result<GraphId, GraphTileProviderError> {
        sets.get_handle_for_tile_containing(tile_id(path))
            .map(|tile| tile.header().graph_id())
    }

    #[test]
    fn tiles_that_arrive_after_open_are_found() {
        let dir = TempDir::new("arrive").with_fixture_tiles(&TILES[..2]);
        let sets = open(&dir);
        let late = TILES[2];
        assert!(matches!(
            get(&sets, late),
            Err(GraphTileProviderError::TileNotAvailable(_))
        ));
        assert!(!(&sets).contains_tile(tile_id(late)).unwrap());

        dir.install(late, &fixture_tile(late));
        // Remembered as missing until a refresh.
        assert!(get(&sets, late).is_err());
        assert!(!(&sets).contains_tile(tile_id(late)).unwrap());
        sets.refresh();
        assert!((&sets).contains_tile(tile_id(late)).unwrap());
        assert_eq!(get(&sets, late).unwrap(), tile_id(late));

        // A tile nobody asked for yet is found without a refresh.
        dir.install(TILES[3], &fixture_tile(TILES[3]));
        assert_eq!(get(&sets, TILES[3]).unwrap(), tile_id(TILES[3]));
        // The tiles listed are those of the open.
        assert_eq!(sets.tile_ids().count(), 2);
    }

    #[test]
    fn late_tiles_from_another_build_are_refused() {
        let dir = TempDir::new("late-build").with_fixture_tiles(&TILES[1..]);
        let sets = open(&dir);
        // The same tile from another build.
        let newer =
            std::fs::read(fixtures().join("andorra-tiles-with-traffic/0/003/015.gph")).unwrap();
        dir.install(TILES[0], &newer);
        assert!(matches!(
            get(&sets, TILES[0]),
            Err(GraphTileProviderError::BuildMismatch { graph_id, expected, found })
                if graph_id == tile_id(TILES[0])
                    && expected == sets.build_id().value()
                    && found != expected
        ));
        // Errors aren't remembered: the right file is used once it is in place.
        dir.install(TILES[0], &fixture_tile(TILES[0]));
        assert_eq!(get(&sets, TILES[0]).unwrap(), tile_id(TILES[0]));
    }

    #[test]
    fn late_tiles_without_a_build_id_are_refused() {
        let dir = TempDir::new("late-old").with_fixture_tiles(&TILES[1..]);
        let sets = open(&dir);
        let mut bytes = fixture_tile(TILES[0]);
        let level0 =
            DirectoryGraphTileProvider::new(fixtures().join("andorra-tiles"), NonZeroUsize::MIN)
                .tile_header(tile_id(TILES[0]))
                .unwrap();
        let checksum = (u64::from(level0.build_id().value()) << 48) | level0.tile_hash().value();
        let position = bytes
            .windows(8)
            .position(|w| w == checksum.to_le_bytes())
            .unwrap();
        bytes[position..position + 8].fill(0);
        dir.install(TILES[0], &bytes);
        assert!(matches!(
            get(&sets, TILES[0]),
            Err(GraphTileProviderError::NoBuildId(id)) if id == tile_id(TILES[0])
        ));
    }

    #[test]
    fn corrupt_tiles_are_errors() {
        let dir = TempDir::new("corrupt").with_fixture_tiles(&TILES[1..]);
        let sets = open(&dir);
        let tile = fixture_tile(TILES[0]);
        for length in [0, 10, 300, tile.len() / 2, tile.len() - 1] {
            dir.install(TILES[0], &tile[..length]);
            assert!(
                matches!(
                    get(&sets, TILES[0]),
                    Err(GraphTileProviderError::InvalidTile { .. })
                ),
                "{length} bytes"
            );
        }
        // A tile listed at open that is truncated later (by rename) is an error too.
        dir.install(TILES[1], &fixture_tile(TILES[1])[..1000]);
        assert!(get(&sets, TILES[1]).is_err());
    }

    #[test]
    fn mapped_tiles_outlive_their_files() {
        let dir = TempDir::new("outlive").with_fixture_tiles(&TILES);
        let sets = open(&dir);
        let tile = (&sets)
            .get_handle_for_tile_containing(tile_id(TILES[4]))
            .unwrap();
        let edges = tile.directed_edges().len();
        // Replaced by another tile's bytes, then deleted: the mapping is of the old file.
        dir.install(TILES[4], &fixture_tile(TILES[5]));
        std::fs::remove_file(dir.0.join(TILES[4])).unwrap();
        sets.refresh();
        let again = (&sets)
            .get_handle_for_tile_containing(tile_id(TILES[4]))
            .unwrap();
        assert_eq!(again.directed_edges().len(), edges);
        for edge in tile.directed_edges() {
            tile.get_edge_info(edge).unwrap();
        }
    }

    #[test]
    fn threads_read_while_tiles_arrive() {
        let dir = TempDir::new("threads").with_fixture_tiles(&TILES[..1]);
        let sets = open(&dir);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..500 {
                        for path in TILES {
                            match get(&sets, path) {
                                Ok(id) => assert_eq!(id, tile_id(path)),
                                Err(GraphTileProviderError::TileNotAvailable(_)) => {}
                                Err(e) => panic!("{e}"),
                            }
                        }
                    }
                });
            }
            for path in &TILES[1..] {
                dir.install(path, &fixture_tile(path));
                sets.refresh();
            }
        });
        sets.refresh();
        for path in TILES {
            assert_eq!(get(&sets, path).unwrap(), tile_id(path));
        }
    }

    #[test]
    fn tarballs_have_no_late_tiles() {
        let sets = TileSets::open(&[fixtures().join("andorra-tiles.tar")]).unwrap();
        assert!(sets.late.is_none());
        let elsewhere = GraphId::try_from_components(2, 1, 0).unwrap();
        assert!(matches!(
            (&sets).get_handle_for_tile_containing(elsewhere),
            Err(GraphTileProviderError::TileNotAvailable(_))
        ));
        assert!(!(&sets).contains_tile(elsewhere).unwrap());
    }

    #[test]
    fn empty_directories_open_for_a_known_build() {
        let fixture_build =
            DirectoryGraphTileProvider::new(fixtures().join("andorra-tiles"), NonZeroUsize::MIN)
                .tile_header(tile_id(TILES[0]))
                .unwrap()
                .build_id();
        let dir = TempDir::new("empty-build");
        assert!(matches!(
            TileSets::open(&[&dir.0]),
            Err(OpenError::Empty { .. })
        ));
        let sets = TileSets::open_for_build(&[&dir.0], Some(fixture_build)).unwrap();
        assert_eq!(sets.build_id(), fixture_build);
        assert_eq!(sets.tile_ids().count(), 0);
        assert!(matches!(
            get(&sets, TILES[0]),
            Err(GraphTileProviderError::TileNotAvailable(_))
        ));

        // A tile from another build is refused; the build's own is used.
        let newer =
            std::fs::read(fixtures().join("andorra-tiles-with-traffic/0/003/015.gph")).unwrap();
        dir.install(TILES[0], &newer);
        sets.refresh();
        assert!(matches!(
            get(&sets, TILES[0]),
            Err(GraphTileProviderError::BuildMismatch { expected, .. })
                if expected == fixture_build.value()
        ));
        dir.install(TILES[0], &fixture_tile(TILES[0]));
        assert_eq!(get(&sets, TILES[0]).unwrap(), tile_id(TILES[0]));

        // Tiles there at open must be from the build too, in a directory or a tarball.
        let other = BuildId::new(fixture_build.value().wrapping_add(1));
        assert!(matches!(
            TileSets::open_for_build(&[&dir.0], Some(other)),
            Err(OpenError::WrongBuild { tile, expected, found, .. })
                if tile == tile_id(TILES[0]) && expected.0 == other && found.0 == fixture_build
        ));
        let tarball = fixtures().join("andorra-tiles.tar");
        assert!(matches!(
            TileSets::open_for_build(&[&tarball], Some(other)),
            Err(OpenError::WrongBuild { .. })
        ));
        assert!(TileSets::open_for_build(&[&tarball], Some(fixture_build)).is_ok());
    }
}
