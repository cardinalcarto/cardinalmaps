//! Loading a transit build directory: its timetables and its transfer tiles.
//!
//! A build (see `valinor-transit-build`) is `timetables/` and `transfers/` with a `manifest.json`
//! listing feeds in index order. A client may have any subset of the feeds, and any subset of the
//! tiles: an offline download covers an area, not every stop of a large agency, so a loaded feed
//! may have stops in tiles it never got. Those stops simply have no walks from them.
//!
//! The manifest is checked three ways before anything is used: tiles carry its ID, timetables
//! must match their SHA-256, and street tiles must match its build ID (checked when opening).
//!
//! What a planner maps rather than computes at open is kept under `prepared/`: a flat transfer
//! table per mode (made from the transfer tiles here) and the stop bindings per mode (made with
//! the street tiles, when a planner opens). A writable build makes them at its first open; a
//! read-only one (a server's image) must have them made beforehand by
//! `valinor-transit-build prepare`, and is refused without them.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufWriter, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use valhalla_graphtile::graph_tile::BuildId;
use valinor_gtfs::{LoadError, LoadedTimetable, SetError, TimetableSet};
use valinor_transit::StopId;
use valinor_walk::transfer_tile::{
    DEFAULT_MAX_DECOMPRESSED_BYTES, DecodeLimits, FeedPlacement, LoadRequest, StopPlacement,
    TILE_FORMAT_VERSION, TILE_ZOOM, TileDecodeError, TileLoadError, TransferMode, TransferTile,
    assemble_transfer_table, decode_tile,
};
use valinor_walk::{
    AttachmentsFileError, FLAT_TABLE_MAGIC, FlatTableError, StopAttachments, StopSnaps, TableKey,
    TransferTable, decode_snap_file,
};

/// The default bound on one tile's decompressed size.
pub fn default_decode_limits() -> DecodeLimits {
    DecodeLimits {
        max_decompressed_bytes: DEFAULT_MAX_DECOMPRESSED_BYTES,
    }
}

/// The largest compiled timetable that will be read, in bytes.
///
/// Far beyond any real feed (King County's is 14 MB), and a bound on what a manifest can name.
pub(crate) const MAX_TIMETABLE_BYTES: u64 = 4 << 30;

/// The largest manifest that will be read, in bytes.
///
/// About twice the planet build's (499 MB with zoom 14 tiles, mostly their list); a device's
/// manifest holds only its own feeds and is far smaller.
const MAX_MANIFEST_BYTES: u64 = 1 << 30;

/// The largest compressed transfer tile that will be read, in bytes.
const MAX_TILE_BYTES: u64 = 256 << 20;

/// Why a build directory couldn't be loaded.
#[derive(Debug, Error)]
pub enum BuildLoadError {
    /// A file of the build couldn't be read.
    #[error("read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
    /// A path in the manifest leaves the build directory, or isn't a simple relative path.
    #[error("use the path {0:?} from the manifest, which isn't inside the build")]
    UnsafePath(String),
    /// A file of the build isn't a regular file, or is larger than it can reasonably be.
    #[error("read {path}: it isn't a regular file of at most {limit} bytes")]
    UnsuitableFile {
        /// The file.
        path: PathBuf,
        /// The largest size allowed.
        limit: u64,
    },
    /// The manifest isn't valid.
    #[error("parse the manifest {path}: {source}")]
    Manifest {
        /// The manifest's path.
        path: PathBuf,
        /// What went wrong.
        source: serde_json::Error,
    },
    /// The manifest's ID isn't hexadecimal.
    #[error("read manifest ID {0:?}")]
    ManifestId(String),
    /// The manifest is of a tile format this build can't read.
    #[error("read tile format {found} (this build reads {supported})")]
    TileFormat {
        /// The manifest's.
        found: u16,
        /// This build's.
        supported: u16,
    },
    /// The manifest's tiles are of another zoom.
    #[error("load tiles at zoom {0}")]
    Zoom(u8),
    /// The feeds' explicit indices are inconsistent: given for some feeds but not all, given
    /// without `feed_count`, not below it, or not strictly increasing (so repeated).
    #[error("use the manifest's feed indices: {0}")]
    FeedIndices(String),
    /// A feed that was asked for isn't in the manifest.
    #[error("load unknown feed {0}")]
    UnknownFeed(String),
    /// A feed that was asked for has no timetable, because it didn't compile.
    #[error("load feed {0}, which has no compiled timetable")]
    NotCompiled(String),
    /// A timetable's bytes don't match the manifest.
    #[error(
        "use the timetable of feed {feed}: its SHA-256 is {found}, the manifest says {expected}"
    )]
    TimetableMismatch {
        /// The feed.
        feed: String,
        /// From the manifest.
        expected: String,
        /// Of the file.
        found: String,
    },
    /// The manifest lists no saved stop snaps for a feed and mode.
    #[error("load saved stop snaps of feed {feed} for {mode}: the manifest has none")]
    MissingSnaps {
        /// The feed.
        feed: String,
        /// The travel mode.
        mode: &'static str,
    },
    /// A snap file isn't what the manifest says, or can't be decoded.
    #[error("use the stop snaps of feed {feed}: {reason}")]
    Snaps {
        /// The feed.
        feed: String,
        /// What's wrong with them.
        reason: String,
    },
    /// A timetable holds something other than its feed.
    #[error("use the timetable of feed {feed}: {reason}")]
    TimetableContents {
        /// The feed.
        feed: String,
        /// What's wrong with it.
        reason: &'static str,
    },
    /// A timetable couldn't be loaded.
    #[error("load the timetable {path}: {source}")]
    Timetable {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: LoadError,
    },
    /// The timetables can't be numbered together.
    #[error(transparent)]
    Set(#[from] SetError),
    /// A prepared table couldn't be written.
    #[error("prepare the transfer table {path}: {source}")]
    Prepare {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
    /// A prepared table just written couldn't be opened.
    #[error("open the prepared transfer table {path}: {source}")]
    Flat {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: FlatTableError,
    },
    /// A tile couldn't be decoded.
    #[error("decode the transfer tile {path}: {source}")]
    Tile {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: TileDecodeError,
    },
    /// The tiles couldn't be assembled into a table.
    #[error("assemble {mode} transfers: {source}")]
    Assemble {
        /// The travel mode.
        mode: &'static str,
        /// What went wrong.
        source: TileLoadError,
    },
    /// A build opened without writing has no prepared table or stop bindings for this manifest,
    /// feed set, and tiles.
    #[error(
        "open {what}: {directory} has none for this build, feed set, and tiles; \
         run `valinor-transit-build prepare` on the build"
    )]
    NotPrepared {
        /// What is missing.
        what: String,
        /// Where it was looked for.
        directory: PathBuf,
    },
    /// Stop bindings just written couldn't be opened.
    #[error("open the prepared stop bindings {path}: {source}")]
    Bindings {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: AttachmentsFileError,
    },
    /// The street tiles aren't the ones this build's walks were computed on.
    #[error("use street build {tiles} with transfers built on street build {manifest}")]
    StreetBuildMismatch {
        /// The manifest's build ID.
        manifest: u32,
        /// The opened street tiles' build ID.
        tiles: u32,
    },
}

#[derive(Debug, Deserialize)]
struct ManifestFile {
    manifest_id: String,
    valhalla_build_id: u32,
    tile_format_version: u16,
    zoom: u8,
    walking_bound_seconds: u32,
    cycling_bound_seconds: u32,
    #[serde(default)]
    wheelchair_bound_seconds: Option<u32>,
    /// How many feeds the build has, when `feeds` lists only some of them (see `index`).
    #[serde(default)]
    feed_count: Option<u32>,
    feeds: Vec<ManifestFeedFile>,
}

#[derive(Debug, Deserialize)]
struct ManifestFeedFile {
    id: String,
    /// The feed's index in the build, which transfer tiles address its stops by.
    ///
    /// Absent, it is the feed's position in `feeds`, as in a build's own manifest. A client
    /// that keeps only some feeds lists just those, each with its index, in increasing order.
    #[serde(default)]
    index: Option<u32>,
    timetable: Option<String>,
    timetable_sha256: Option<String>,
    stop_count: u32,
    #[serde(default)]
    transfer_tiles: std::collections::BTreeMap<String, Vec<[u32; 2]>>,
    #[serde(default)]
    stop_snaps: std::collections::BTreeMap<String, ManifestSnapFile>,
}

#[derive(Debug, Deserialize)]
struct ManifestSnapFile {
    file: String,
    sha256: String,
}

/// What loading a build found, for logging and checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildLoadReport {
    /// Tiles the prepared table covers, per mode (they are only read when it is rebuilt).
    pub tiles_read: [usize; 3],
    /// Tiles the loaded feeds use but aren't on disk, per mode.
    pub tiles_absent: [usize; 3],
    /// Walks assembled, per mode.
    pub walks: [usize; 3],
}

/// How [`TransitBuild::load_with_options`] opens a build.
#[derive(Debug, Clone, Copy)]
pub struct LoadOptions {
    /// Whether opening may write what's missing under `prepared/` (a phone's build, the default).
    ///
    /// Without it (a server's read-only image), a build lacking a prepared transfer table or stop
    /// bindings is refused with [`BuildLoadError::NotPrepared`], and nothing is written.
    pub write_prepared: bool,
    /// Whether each timetable's and stop snap file's SHA-256 is checked against the manifest
    /// (the default).
    ///
    /// A phone assembles its build from separate downloads and checks them. A server trusts its
    /// image, whose own SHA-256 was checked when it was downloaded, and skips hashing every
    /// timetable at start. Either way, the manifest ID, the street build ID, and each
    /// timetable's feed and stop count are checked.
    pub verify_checksums: bool,
    /// The bound on one tile's decompressed size.
    pub limits: DecodeLimits,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            write_prepared: true,
            verify_checksums: true,
            limits: default_decode_limits(),
        }
    }
}

/// Where a build's stop bindings are kept and what they're keyed by, for the planner that
/// binds the build's stops to its street tiles.
#[derive(Debug, Clone)]
pub(crate) struct BindingsSource {
    /// The build's `prepared/` directory.
    prepared: PathBuf,
    manifest_id: u64,
    /// The loaded feeds and their numbering, as for a transfer table.
    placements: Vec<FeedPlacement>,
    local_stop_count: u32,
    /// Whether missing bindings may be written.
    write: bool,
}

/// What stop bindings depend on in the street tiles: their build, and which tiles are present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreetKey {
    build_id: u32,
    tiles: [u8; 32],
}

impl StreetKey {
    /// The key of street tiles of `build_id` with these tiles present, in any order.
    pub(crate) fn new(build_id: u32, tile_ids: &mut [u64]) -> Self {
        tile_ids.sort_unstable();
        let mut tiles = Sha256::new();
        for id in tile_ids.iter() {
            tiles.update(id.to_le_bytes());
        }
        Self {
            build_id,
            tiles: tiles.finalize().into(),
        }
    }
}

impl BindingsSource {
    /// A mode's stop bindings for `snaps` over the street tiles of `street`.
    ///
    /// They are mapped from `prepared/` when made for this manifest, feed set, and street tiles.
    /// Otherwise a writable build attaches them with `attach`, publishes them as a prepared table
    /// is published (removing those of the same feeds made over other street tiles, and those
    /// of other manifests), and maps what it wrote; a read-only build is refused.
    ///
    /// # Errors
    ///
    /// [`BuildLoadError::NotPrepared`] for a read-only build without them, what `attach` fails
    /// with, or if they can't be written or mapped.
    pub(crate) fn bindings<E: From<BuildLoadError>>(
        &self,
        mode: TransferMode,
        street: StreetKey,
        snaps: Arc<StopSnaps>,
        attach: impl FnOnce() -> Result<StopAttachments, E>,
    ) -> Result<StopAttachments, E> {
        let mut set = Sha256::new();
        set.update(b"stop-bindings-1\n");
        set.update(mode.as_str().as_bytes());
        set.update(self.manifest_id.to_le_bytes());
        set.update(street.build_id.to_le_bytes());
        hash_feed_set(&mut set, &self.placements, self.local_stop_count);
        let name = PreparedName::new(
            &format!("bindings-{}", mode.as_str()),
            self.manifest_id,
            set.finalize().into(),
            street.tiles,
        );
        let path = self.prepared.join(&name.file_name);
        // SAFETY: prepared files are only ever published by renaming over them, and
        // `TransitBuild::load`'s documentation forbids modifying a build in place while it is open.
        if let Ok(mapped) =
            unsafe { StopAttachments::map_flat(&path, &name.key, Arc::clone(&snaps)) }
        {
            return Ok(mapped);
        }
        if !self.write {
            return Err(BuildLoadError::NotPrepared {
                what: format!("the {} stop bindings", mode.as_str()),
                directory: self.prepared.clone(),
            }
            .into());
        }
        let built = attach()?;
        let file = publish_flat(&name, &self.prepared, true, |writer| {
            built.write_flat(writer, &name.key)
        })?;
        drop(built);
        // SAFETY: as for a published transfer table in `load_mode`.
        unsafe { StopAttachments::map_flat_file(&file, &name.key, snaps) }
            .map_err(|source| BuildLoadError::Bindings { path, source }.into())
    }
}

/// One feed set of a transit build, ready for a planner: timetables and walks.
#[derive(Debug)]
pub struct TransitBuild {
    /// The loaded timetables.
    pub set: TimetableSet,
    /// Walks between stops on foot, for those stops whose tiles are present.
    pub walking: TransferTable,
    /// Walks between stops by bicycle.
    pub cycling: TransferTable,
    /// Walks between stops in a wheelchair; empty if the build has no wheelchair mode.
    pub wheelchair: TransferTable,
    /// Every stop's snap on foot, as the build made them, in the set's stop numbering.
    pub walking_snaps: StopSnaps,
    /// Every stop's snap by bicycle.
    pub cycling_snaps: StopSnaps,
    /// Every stop's snap in a wheelchair; all unsnapped if the build has no wheelchair mode.
    pub wheelchair_snaps: StopSnaps,
    /// Whether this build has wheelchair transfers and stop snaps at all.
    pub has_wheelchair: bool,
    /// The manifest's street build, checked when opening a planner.
    pub valhalla_build_id: u32,
    /// The manifest's ID, which names window files in a planner's cache directory.
    pub manifest_id: u64,
    /// What was found on disk.
    pub report: BuildLoadReport,
    /// Where its stop bindings are kept.
    pub(crate) bindings: BindingsSource,
}

impl TransitBuild {
    /// Assembles a build's flat transfer tables on disk, without keeping anything.
    ///
    /// This is the install step: run it after a download (a deployment or the device's installer)
    /// so that opening a planner has nothing to assemble. Opening does it anyway if it finds no
    /// matching prepared table, and it costs only the first open. Stop bindings need the street
    /// tiles too: [`StreetPlanner::prepare`](crate::StreetPlanner::prepare) makes both.
    ///
    /// # Errors
    ///
    /// As [`Self::load`].
    pub fn prepare(
        directory: &Path,
        feeds: Option<&[String]>,
    ) -> Result<BuildLoadReport, BuildLoadError> {
        Ok(Self::load(directory, feeds)?.report)
    }

    /// Loads a build directory's timetables and a mapped table of walks per travel mode.
    ///
    /// `feeds` chooses feeds by ID; `None` loads every feed that compiled.
    /// A mode's table is the flat file under `prepared/` for this manifest, set of feeds, bound,
    /// and whichever tiles are present; if there is none it is assembled from those tiles and
    /// published atomically, and older tables of the same feeds made from other tiles are removed.
    /// Tables of other feed sets are kept, since another opener may be using them.
    /// Opening the same build from several threads or processes at once is safe.
    /// Files are memory-mapped; to replace one, rename over it; don't modify it in place.
    ///
    /// # Performance
    ///
    /// Hashes each timetable (unless [`LoadOptions::verify_checksums`] is off), validates and
    /// maps it, and stats each tile.
    /// Only when a table has to be assembled does it decode tiles, once.
    ///
    /// # Errors
    ///
    /// If the manifest can't be read, a named feed is unknown or has no timetable, a timetable
    /// doesn't match the manifest, or a tile present on disk can't be decoded or is from another
    /// build. A tile that isn't on disk is not an error.
    pub fn load(directory: &Path, feeds: Option<&[String]>) -> Result<Self, BuildLoadError> {
        Self::load_with_options(directory, feeds, LoadOptions::default())
    }

    /// As [`Self::load`], with a limit on how large a tile may decompress to.
    ///
    /// # Errors
    ///
    /// As [`Self::load`].
    pub fn load_with_limits(
        directory: &Path,
        feeds: Option<&[String]>,
        limits: DecodeLimits,
    ) -> Result<Self, BuildLoadError> {
        Self::load_with_options(
            directory,
            feeds,
            LoadOptions {
                limits,
                ..LoadOptions::default()
            },
        )
    }

    /// As [`Self::load`], opened as `options` say: in particular, without writing anything.
    ///
    /// # Errors
    ///
    /// As [`Self::load`], and [`BuildLoadError::NotPrepared`] if `options` forbid writing and a
    /// mode's prepared table is missing.
    #[allow(
        clippy::too_many_lines,
        reason = "one linear walk through the manifest"
    )]
    pub fn load_with_options(
        directory: &Path,
        feeds: Option<&[String]>,
        options: LoadOptions,
    ) -> Result<Self, BuildLoadError> {
        let limits = options.limits;
        let transfers = directory.join("transfers");
        let manifest_path = transfers.join("manifest.json");
        let bytes = read_bounded(&manifest_path, MAX_MANIFEST_BYTES)?;
        let manifest: ManifestFile =
            serde_json::from_slice(&bytes).map_err(|source| BuildLoadError::Manifest {
                path: manifest_path.clone(),
                source,
            })?;
        if manifest.tile_format_version != TILE_FORMAT_VERSION {
            return Err(BuildLoadError::TileFormat {
                found: manifest.tile_format_version,
                supported: TILE_FORMAT_VERSION,
            });
        }
        if manifest.zoom != TILE_ZOOM {
            return Err(BuildLoadError::Zoom(manifest.zoom));
        }
        let manifest_id = u64::from_str_radix(&manifest.manifest_id, 16)
            .map_err(|_| BuildLoadError::ManifestId(manifest.manifest_id.clone()))?;

        let indices = feed_indices(&manifest)?;
        let selected = select_feeds(&manifest, feeds)?;
        let mut files = Vec::with_capacity(selected.len());
        for &index in &selected {
            files.push(load_timetable(
                directory,
                &manifest.feeds[index],
                options.verify_checksums,
            )?);
        }
        let set = TimetableSet::new(files)?;

        let placements: Vec<FeedPlacement> = selected
            .iter()
            .zip(set.parts())
            .map(|(&index, part)| FeedPlacement {
                // `feed_indices` gives one per feed, so every selected position has one.
                feed_index: indices.get(index).copied().unwrap_or(u32::MAX),
                stops: StopPlacement::Contiguous {
                    first: part.first_stop(),
                    count: u32::try_from(part.compiled().stop_count()).unwrap_or(u32::MAX),
                },
            })
            .collect();
        let local_stop_count = u32::try_from(set.stop_count()).unwrap_or(u32::MAX);

        let mut report = BuildLoadReport::default();
        let (walking, walking_tiles, walking_absent) = load_mode(
            directory,
            TransferMode::Walking,
            &manifest,
            &selected,
            &placements,
            manifest_id,
            manifest.walking_bound_seconds,
            local_stop_count,
            limits,
            options.write_prepared,
        )?;
        let (cycling, cycling_tiles, cycling_absent) = load_mode(
            directory,
            TransferMode::Cycling,
            &manifest,
            &selected,
            &placements,
            manifest_id,
            manifest.cycling_bound_seconds,
            local_stop_count,
            limits,
            options.write_prepared,
        )?;
        let (wheelchair, wheelchair_tiles, wheelchair_absent) =
            if manifest.wheelchair_bound_seconds.is_some() {
                load_mode(
                    directory,
                    TransferMode::Wheelchair,
                    &manifest,
                    &selected,
                    &placements,
                    manifest_id,
                    manifest.wheelchair_bound_seconds.unwrap_or_default(),
                    local_stop_count,
                    limits,
                    options.write_prepared,
                )?
            } else {
                (
                    TransferTable::from_sorted_walks(set.stop_count(), 0, &[])
                        .map_err(|_| BuildLoadError::ManifestId(manifest.manifest_id.clone()))?,
                    0,
                    0,
                )
            };
        report.tiles_read = [walking_tiles, cycling_tiles, wheelchair_tiles];
        report.tiles_absent = [walking_absent, cycling_absent, wheelchair_absent];
        report.walks = [
            walking.walk_count(),
            cycling.walk_count(),
            wheelchair.walk_count(),
        ];
        let build_id = BuildId::new(
            u16::try_from(manifest.valhalla_build_id)
                .map_err(|_| BuildLoadError::ManifestId(manifest.manifest_id.clone()))?,
        );
        let walking_snaps = load_snaps(
            directory,
            TransferMode::Walking,
            &manifest,
            &selected,
            &set,
            build_id,
            options.verify_checksums,
        )?;
        let cycling_snaps = load_snaps(
            directory,
            TransferMode::Cycling,
            &manifest,
            &selected,
            &set,
            build_id,
            options.verify_checksums,
        )?;
        let wheelchair_snaps = if manifest.wheelchair_bound_seconds.is_some() {
            load_snaps(
                directory,
                TransferMode::Wheelchair,
                &manifest,
                &selected,
                &set,
                build_id,
                options.verify_checksums,
            )?
        } else {
            StopSnaps::new(build_id, set.stop_count())
        };
        Ok(Self {
            set,
            walking,
            cycling,
            wheelchair,
            walking_snaps,
            cycling_snaps,
            wheelchair_snaps,
            has_wheelchair: manifest.wheelchair_bound_seconds.is_some(),
            valhalla_build_id: manifest.valhalla_build_id,
            manifest_id,
            report,
            bindings: BindingsSource {
                prepared: directory.join(PREPARED_DIR),
                manifest_id,
                placements,
                local_stop_count,
                write: options.write_prepared,
            },
        })
    }
}

/// Each feed's index in the build, by its position in the manifest.
///
/// Either every feed gives its `index` or none does; given, they must be strictly increasing
/// and below `feed_count`, so the numbering is the build's own and no two feeds share one.
fn feed_indices(manifest: &ManifestFile) -> Result<Vec<u32>, BuildLoadError> {
    let explicit = manifest
        .feeds
        .iter()
        .filter(|feed| feed.index.is_some())
        .count();
    if explicit == 0 {
        return manifest
            .feeds
            .iter()
            .enumerate()
            .map(|(position, _)| {
                u32::try_from(position)
                    .map_err(|_| BuildLoadError::FeedIndices("more feeds than indices".to_owned()))
            })
            .collect();
    }
    if explicit != manifest.feeds.len() {
        return Err(BuildLoadError::FeedIndices(format!(
            "{explicit} of {} feeds give an index; all or none must",
            manifest.feeds.len()
        )));
    }
    let count = manifest.feed_count.ok_or_else(|| {
        BuildLoadError::FeedIndices(
            "feeds give indices but the manifest has no feed_count".to_owned(),
        )
    })?;
    let mut indices = Vec::with_capacity(manifest.feeds.len());
    for feed in &manifest.feeds {
        let index = feed.index.unwrap_or(u32::MAX);
        if index >= count {
            return Err(BuildLoadError::FeedIndices(format!(
                "feed {} has index {index}, but the build has {count} feeds",
                feed.id
            )));
        }
        if indices.last().is_some_and(|&last| index <= last) {
            return Err(BuildLoadError::FeedIndices(format!(
                "feed {} has index {index}, not above the previous feed's",
                feed.id
            )));
        }
        indices.push(index);
    }
    Ok(indices)
}

/// The positions of the chosen feeds in the manifest, in manifest order.
fn select_feeds(
    manifest: &ManifestFile,
    feeds: Option<&[String]>,
) -> Result<Vec<usize>, BuildLoadError> {
    let Some(wanted) = feeds else {
        return Ok(manifest
            .feeds
            .iter()
            .enumerate()
            .filter(|(_, feed)| feed.timetable.is_some())
            .map(|(index, _)| index)
            .collect());
    };
    let mut selected = BTreeSet::new();
    for id in wanted {
        let index = manifest
            .feeds
            .iter()
            .position(|feed| &feed.id == id)
            .ok_or_else(|| BuildLoadError::UnknownFeed(id.clone()))?;
        if manifest.feeds[index].timetable.is_none() {
            return Err(BuildLoadError::NotCompiled(id.clone()));
        }
        selected.insert(index);
    }
    Ok(selected.into_iter().collect())
}

/// Maps a feed's timetable, checking its SHA-256 if `verify`, and its feed and stop count.
fn load_timetable(
    directory: &Path,
    feed: &ManifestFeedFile,
    verify: bool,
) -> Result<LoadedTimetable, BuildLoadError> {
    let relative = feed
        .timetable
        .as_deref()
        .ok_or_else(|| BuildLoadError::NotCompiled(feed.id.clone()))?;
    let path = inside_build(directory, relative)?;
    if verify {
        let found = hex(&sha256_of_file(&path, MAX_TIMETABLE_BYTES)?);
        let expected = feed.timetable_sha256.as_deref().unwrap_or_default();
        if found != expected {
            return Err(BuildLoadError::TimetableMismatch {
                feed: feed.id.clone(),
                expected: expected.to_owned(),
                found,
            });
        }
    } else {
        // What hashing would have checked before mapping: a file that can't block a read.
        check_regular(&path, MAX_TIMETABLE_BYTES)?;
    }
    // SAFETY: a timetable under a build directory is published by renaming over it, and
    // `TransitBuild::load`'s documentation forbids modifying it in place while it is open.
    let loaded =
        unsafe { LoadedTimetable::map(&path) }.map_err(|source| BuildLoadError::Timetable {
            path: path.clone(),
            source,
        })?;
    let compiled = loaded.timetable();
    if !compiled.feeds().any(|info| info.id == feed.id) {
        return Err(BuildLoadError::TimetableContents {
            feed: feed.id.clone(),
            reason: "it doesn't hold this feed",
        });
    }
    if u32::try_from(compiled.stop_count()) != Ok(feed.stop_count) {
        return Err(BuildLoadError::TimetableContents {
            feed: feed.id.clone(),
            reason: "its stop count differs from the manifest",
        });
    }
    Ok(loaded)
}

/// A path from the manifest, resolved inside the build directory.
///
/// Only plain relative paths are accepted: no root, `..`, or `.` components.
fn inside_build(directory: &Path, relative: &str) -> Result<PathBuf, BuildLoadError> {
    let path = Path::new(relative);
    let plain = !relative.is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if !plain {
        return Err(BuildLoadError::UnsafePath(relative.to_owned()));
    }
    Ok(directory.join(path))
}

/// Checks that `path` is a regular file of at most `limit` bytes, before anything reads it.
///
/// Reading a device or a pipe can never end. Symbolic links are followed, since a build may be
/// assembled from links to a shared directory; what they lead to is what is checked.
fn check_regular(path: &Path, limit: u64) -> Result<(), BuildLoadError> {
    let metadata = std::fs::metadata(path).map_err(|source| BuildLoadError::Read {
        path: path.to_owned(),
        source,
    })?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(BuildLoadError::UnsuitableFile {
            path: path.to_owned(),
            limit,
        });
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, BuildLoadError> {
    check_regular(path, limit)?;
    std::fs::read(path).map_err(|source| BuildLoadError::Read {
        path: path.to_owned(),
        source,
    })
}

/// The SHA-256 of a file, streamed, so it costs no memory proportional to the file.
fn sha256_of_file(path: &Path, limit: u64) -> Result<Vec<u8>, BuildLoadError> {
    check_regular(path, limit)?;
    let read_error = |source| BuildLoadError::Read {
        path: path.to_owned(),
        source,
    };
    let mut file = std::fs::File::open(path).map_err(read_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 16];
    loop {
        let count = file.read(&mut buffer).map_err(read_error)?;
        if count == 0 {
            return Ok(hasher.finalize().to_vec());
        }
        hasher.update(&buffer[..count]);
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
    }
    out
}

/// The largest saved stop snap file that will be read, in bytes.
const MAX_SNAP_FILE_BYTES: u64 = 1 << 30;

/// Reads each loaded feed's saved snaps for a mode into one table in the set's numbering,
/// checking each file's SHA-256 if `verify`.
fn load_snaps(
    directory: &Path,
    mode: TransferMode,
    manifest: &ManifestFile,
    selected: &[usize],
    set: &TimetableSet,
    build_id: BuildId,
    verify: bool,
) -> Result<StopSnaps, BuildLoadError> {
    let mut snaps = StopSnaps::new(build_id, set.stop_count());
    for (&index, part) in selected.iter().zip(set.parts()) {
        let feed = &manifest.feeds[index];
        let Some(entry) = feed.stop_snaps.get(mode.as_str()) else {
            // The build saves no snaps for a feed with no stops (one whose every stop was
            // dropped, say): there is nothing to snap.
            if part.compiled().stop_count() == 0 {
                continue;
            }
            return Err(BuildLoadError::MissingSnaps {
                feed: feed.id.clone(),
                mode: mode.as_str(),
            });
        };
        let path = inside_build(directory, &entry.file)?;
        let bytes = read_bounded(&path, MAX_SNAP_FILE_BYTES)?;
        if verify {
            let found = hex(&Sha256::digest(&bytes));
            if found != entry.sha256 {
                return Err(BuildLoadError::Snaps {
                    feed: feed.id.clone(),
                    reason: format!("its SHA-256 is {found}, the manifest says {}", entry.sha256),
                });
            }
        }
        let count = u32::try_from(part.compiled().stop_count()).unwrap_or(u32::MAX);
        let decoded =
            decode_snap_file(&bytes, build_id, count).map_err(|error| BuildLoadError::Snaps {
                feed: feed.id.clone(),
                reason: error.to_string(),
            })?;
        for (local, snapped) in decoded.into_iter().enumerate() {
            let local = StopId::new(u32::try_from(local).unwrap_or(u32::MAX));
            snaps
                .insert(part.global_stop(local), snapped)
                .map_err(|error| BuildLoadError::Snaps {
                    feed: feed.id.clone(),
                    reason: error.to_string(),
                })?;
        }
    }
    Ok(snaps)
}

/// Where prepared flat tables live, under a build directory.
const PREPARED_DIR: &str = "prepared";

/// How a mode's prepared table is named and keyed; see [`prepared_table`].
struct PreparedName {
    /// `<mode>-`: every table of this mode.
    mode_prefix: String,
    /// `<mode>-<manifest>-`: every table of this mode that the current manifest can use.
    manifest_prefix: String,
    /// `<mode>-<manifest>-<set>-`, where the set depends on the manifest, feeds, bound,
    /// and numbering, not on which tiles are present.
    set_prefix: String,
    /// The whole key: the set, and the tiles present.
    key: TableKey,
    /// `<mode>-<manifest>-<set>-<tiles>.bin`.
    file_name: String,
}

fn prepared_name(
    mode: TransferMode,
    manifest_id: u64,
    max_seconds: u32,
    placements: &[FeedPlacement],
    local_stop_count: u32,
    present: &[[u32; 2]],
) -> PreparedName {
    // The manifest ID covers every tile's contents and every snap file, so a rebuild that would
    // plan differently gets new tables, while an identical one keeps them.
    let mut set = Sha256::new();
    set.update(b"transfer-table-set-1\n");
    set.update(mode.as_str().as_bytes());
    set.update(manifest_id.to_le_bytes());
    set.update(max_seconds.to_le_bytes());
    hash_feed_set(&mut set, placements, local_stop_count);
    let set: [u8; 32] = set.finalize().into();
    let mut tiles = Sha256::new();
    for [x, y] in present {
        tiles.update(x.to_le_bytes());
        tiles.update(y.to_le_bytes());
    }
    let tiles: [u8; 32] = tiles.finalize().into();
    PreparedName::new(mode.as_str(), manifest_id, set, tiles)
}

/// Adds the loaded feeds and their numbering to a prepared file's key.
fn hash_feed_set(hasher: &mut Sha256, placements: &[FeedPlacement], local_stop_count: u32) {
    hasher.update(local_stop_count.to_le_bytes());
    for placement in placements {
        hasher.update(placement.feed_index.to_le_bytes());
        if let StopPlacement::Contiguous { first, count } = placement.stops {
            hasher.update(first.to_le_bytes());
            hasher.update(count.to_le_bytes());
        }
    }
}

impl PreparedName {
    /// The name and key of a prepared file of the kind `kind` (its name's first part), for
    /// the manifest, of a set (what it depends on but the tiles) and of the tiles present.
    fn new(kind: &str, manifest_id: u64, set: [u8; 32], tiles: [u8; 32]) -> Self {
        let mut key = Sha256::new();
        key.update(set);
        key.update(tiles);
        let key: TableKey = key.finalize().into();
        Self::named(kind, manifest_id, &set, &tiles, key)
    }

    fn named(
        kind: &str,
        manifest_id: u64,
        set: &[u8; 32],
        tiles: &[u8; 32],
        key: TableKey,
    ) -> Self {
        // The manifest ID is in the name, not only in the key, so that files no manifest
        // on disk can use are told apart without reading them.
        let mode_prefix = format!("{kind}-");
        let manifest_prefix = format!("{mode_prefix}{manifest_id:016x}-");
        let set_prefix = format!("{manifest_prefix}{}-", hex(&set[..8]));
        let file_name = format!("{set_prefix}{}.bin", hex(&tiles[..8]));
        Self {
            mode_prefix,
            manifest_prefix,
            set_prefix,
            key,
            file_name,
        }
    }
}

/// Which of the tiles this mode needs are on disk, as a regular file.
fn present_tiles(
    transfers: &Path,
    mode: TransferMode,
    manifest: &ManifestFile,
    selected: &[usize],
) -> Result<(Vec<[u32; 2]>, usize), BuildLoadError> {
    let needed: BTreeSet<[u32; 2]> = selected
        .iter()
        .filter_map(|&index| manifest.feeds[index].transfer_tiles.get(mode.as_str()))
        .flatten()
        .copied()
        .collect();
    let mut present = Vec::with_capacity(needed.len());
    let mut absent = 0;
    for [x, y] in needed {
        let path = tile_path(transfers, mode, x, y);
        match check_regular(&path, MAX_TILE_BYTES) {
            Ok(()) => present.push([x, y]),
            // An area download holds only some of a feed's tiles; the rest simply have no walks.
            Err(BuildLoadError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                absent += 1;
            }
            Err(error) => return Err(error),
        }
    }
    Ok((present, absent))
}

fn tile_path(transfers: &Path, mode: TransferMode, x: u32, y: u32) -> PathBuf {
    transfers
        .join(mode.as_str())
        .join(TILE_ZOOM.to_string())
        .join(x.to_string())
        .join(format!("{y}.bin.zst"))
}

/// An existing prepared table for this exact key, or `None` if it has to be built.
///
/// When no tile of the mode is on disk, a client has discarded its tiles after installing them,
/// so a table prepared for this feed set is used whatever tiles it was made from:
/// the most recently written one, if there are several.
fn prepared_table(
    prepared: &Path,
    name: &PreparedName,
    any_tile_present: bool,
) -> Option<TransferTable> {
    if any_tile_present {
        // SAFETY: a prepared table is only ever published by renaming over it, and this module's
        // documentation forbids modifying a build in place while it is open.
        return unsafe { TransferTable::map_flat(&prepared.join(&name.file_name), &name.key) }.ok();
    }
    // Another opener removes a table of this feed set only once a newer one is in place
    // (see `publish_flat`), so if one vanishes while this looks, looking again finds the newer.
    // Openers would have to keep replacing tables to make this give up.
    for _ in 0..MAX_PREPARED_SCANS {
        let (table, vanished) = newest_of_set(prepared, name);
        if table.is_some() || !vanished {
            return table;
        }
    }
    None
}

/// How many times to look for a table of a feed set while other openers keep removing them.
const MAX_PREPARED_SCANS: usize = 4;

/// The newest prepared table of a feed set that maps, and whether any vanished while looking.
fn newest_of_set(prepared: &Path, name: &PreparedName) -> (Option<TransferTable>, bool) {
    let Ok(entries) = std::fs::read_dir(prepared) else {
        return (None, false);
    };
    let mut vanished = false;
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let matches = entry
            .file_name()
            .to_str()
            .is_some_and(|file| file.starts_with(&name.set_prefix) && is_table_file(file));
        if !matches {
            continue;
        }
        let path = entry.path();
        // Followed like the build's other files; anything but a regular file could block a read.
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                candidates.push((metadata.modified().unwrap_or(UNIX_EPOCH), path));
            }
            Ok(_) => {}
            Err(error) => vanished |= error.kind() == ErrorKind::NotFound,
        }
    }
    candidates.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path) in candidates {
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) => {
                vanished |= error.kind() == ErrorKind::NotFound;
                continue;
            }
        };
        let Some(key) = read_key(&file) else {
            continue;
        };
        // SAFETY: as above. Mapping the open file keeps it valid if another opener removes it.
        if let Ok(table) = unsafe { TransferTable::map_flat_file(&file, &key) } {
            return (Some(table), vanished);
        }
    }
    (None, vanished)
}

fn is_table_file(file: &str) -> bool {
    Path::new(file).extension().is_some_and(|ext| ext == "bin")
}

/// The key stored in a prepared table's header; the rest of the file is not read.
fn read_key(mut file: &File) -> Option<TableKey> {
    let mut header = [0_u8; FLAT_TABLE_MAGIC.len() + size_of::<TableKey>()];
    file.read_exact(&mut header).ok()?;
    header[FLAT_TABLE_MAGIC.len()..].try_into().ok()
}

/// Reads the mode's table from the prepared file, assembling it from tiles first if needed.
#[allow(clippy::too_many_arguments, reason = "one internal call site per mode")]
fn load_mode(
    directory: &Path,
    mode: TransferMode,
    manifest: &ManifestFile,
    selected: &[usize],
    placements: &[FeedPlacement],
    manifest_id: u64,
    max_seconds: u32,
    local_stop_count: u32,
    limits: DecodeLimits,
    write: bool,
) -> Result<(TransferTable, usize, usize), BuildLoadError> {
    let transfers = directory.join("transfers");
    let (present, absent) = present_tiles(&transfers, mode, manifest, selected)?;
    let name = prepared_name(
        mode,
        manifest_id,
        max_seconds,
        placements,
        local_stop_count,
        &present,
    );
    let prepared = directory.join(PREPARED_DIR);
    if let Some(table) = prepared_table(&prepared, &name, !present.is_empty()) {
        return Ok((table, present.len(), absent));
    }
    if !write {
        return Err(BuildLoadError::NotPrepared {
            what: format!("the {} transfer table", mode.as_str()),
            directory: prepared,
        });
    }

    let mut tiles: Vec<TransferTile> = Vec::with_capacity(present.len());
    for &[x, y] in &present {
        let path = tile_path(&transfers, mode, x, y);
        let compressed = read_bounded(&path, MAX_TILE_BYTES)?;
        let tile = decode_tile(&compressed, limits)
            .map_err(|source| BuildLoadError::Tile { path, source })?;
        tiles.push(tile);
    }
    let request = LoadRequest {
        mode,
        manifest_id,
        max_seconds,
        local_stop_count,
        feeds: placements,
    };
    let (table, _) =
        assemble_transfer_table(&request, &tiles).map_err(|source| BuildLoadError::Assemble {
            mode: mode.as_str(),
            source,
        })?;
    drop(tiles);
    // A table assembled from no tiles at all supersedes nothing: the tables it would remove
    // may be the only copy of walks whose tiles are gone.
    let path = prepared.join(&name.file_name);
    let file = publish_flat(&name, &prepared, !present.is_empty(), |writer| {
        table.write_flat(writer, &name.key)
    })?;
    // SAFETY: nothing writes to a table once it is renamed into place: its temporary name was
    // this opener's alone, and every other publisher renames a new file over the path.
    let table = unsafe { TransferTable::map_flat_file(&file, &name.key) }
        .map_err(|source| BuildLoadError::Flat { path, source })?;
    Ok((table, present.len(), absent))
}

/// Publishes a file `write` writes at its path under `prepared/`, returning the file it wrote
/// to map.
///
/// Openers in this process and in others may publish at once, the same table or others.
/// Each writes its own exclusively created temporary file and renames it into place,
/// so a table's path only ever names a complete table; each maps the file it wrote,
/// not whatever the path names by then.
///
/// With `prune`, the tables this one supersedes are removed, if they were there before this one
/// was renamed into place and haven't been replaced since: those of the same feed set made from
/// other tiles, and those of this mode that the current manifest can't use (of an earlier build,
/// or named as before manifests were in names).
/// Tables of other feed sets of this manifest are never removed: another opener with other feeds
/// may be about to map one, or its tiles may be gone, leaving it the only copy of those walks.
/// Removal is safe for an opener that already has a table mapped, since a mapping of an
/// unlinked file stays valid on Linux and Android, and an opener still looking for a table of
/// this feed set finds the one just published. Removal is best effort: a table left behind
/// costs disk, never correctness.
fn publish_flat(
    name: &PreparedName,
    prepared: &Path,
    prune: bool,
    write: impl FnOnce(&mut BufWriter<&File>) -> std::io::Result<()>,
) -> Result<File, BuildLoadError> {
    let path = prepared.join(&name.file_name);
    let prepare = |source| BuildLoadError::Prepare {
        path: path.clone(),
        source,
    };
    std::fs::create_dir_all(prepared).map_err(prepare)?;
    // Listed before the rename, so that nothing published after this one is removed.
    let superseded = if prune {
        superseded_tables(prepared, name)
    } else {
        Vec::new()
    };
    let temp_prefix = format!(".{}.", name.file_name);
    let mut builder = tempfile::Builder::new();
    builder.prefix(&temp_prefix).suffix(".tmp");
    // As `File::create` would: readable by whoever the umask allows, not only this user,
    // since a deployment may prepare a build as one user and serve it as another.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    // Removed when dropped, so a failure anywhere before the rename leaves nothing behind.
    let temp = builder.tempfile_in(prepared).map_err(prepare)?;
    let mut writer = BufWriter::new(temp.as_file());
    write(&mut writer).map_err(prepare)?;
    writer
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)
        .map_err(prepare)?
        .sync_all()
        .map_err(prepare)?;
    let file = temp.persist(&path).map_err(|error| prepare(error.error))?;
    File::open(prepared)
        .and_then(|directory| directory.sync_all())
        .map_err(prepare)?;
    for (other, identity) in superseded {
        remove_if_unchanged(&other, identity);
    }
    Ok(file)
}

/// Whether `name`'s table supersedes the table named `file`.
fn is_superseded(file: &str, name: &PreparedName) -> bool {
    if !file.starts_with(&name.mode_prefix) || !is_table_file(file) || file == name.file_name {
        return false;
    }
    file.starts_with(&name.set_prefix) || !file.starts_with(&name.manifest_prefix)
}

/// Which file a path names, to tell whether it was replaced since it was listed.
type FileIdentity = (u64, u64);

#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "other platforms have no identity to give"
)]
fn file_identity(metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    Some((metadata.dev(), metadata.ino()))
}

/// Without a file identity, nothing can be told apart, so nothing is removed.
#[cfg(not(unix))]
fn file_identity(_metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    None
}

/// The prepared tables that `name`'s table supersedes (see [`publish_flat`]),
/// and which files they are.
fn superseded_tables(prepared: &Path, name: &PreparedName) -> Vec<(PathBuf, FileIdentity)> {
    let Ok(entries) = std::fs::read_dir(prepared) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|file| is_superseded(file, name))
        })
        .filter_map(|entry| {
            let path = entry.path();
            let identity = file_identity(&std::fs::symlink_metadata(&path).ok()?)?;
            Some((path, identity))
        })
        .collect()
}

/// Removes `path` if it still names the file it did when listed.
///
/// Another opener can rename a new table over the path between the check and the removal;
/// that opener has its table mapped, so this costs a later opener a rebuild, nothing more.
fn remove_if_unchanged(path: &Path, identity: FileIdentity) {
    let unchanged = std::fs::symlink_metadata(path)
        .ok()
        .and_then(|metadata| file_identity(&metadata))
        == Some(identity);
    if unchanged {
        // Best effort, as above.
        let _ = std::fs::remove_file(path);
    }
}
