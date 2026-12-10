//! # Live traffic tile provider
//!
//! Reads (and optionally writes) live traffic speeds in a memory-mapped traffic extract,
//! as produced by `valhalla_build_extract --with-traffic`.
//!
//! A traffic extract has the same layout as a graph tile extract
//! (see [`TarballTileProvider`]),
//! but each tile is a [`TrafficTileHeader`] followed by one 64-bit [`TrafficSpeed`]
//! per directed edge of the matching graph tile.

use crate::GraphId;
use crate::graph_tile::{
    LookupError,
    handles::{MmapTilePointer, TileOffset},
};
use crate::tile_provider::{GraphTileProviderError, TarballTileProvider};
use crate::traffic_tile::{TRAFFIC_TILE_VERSION, TrafficSpeed, TrafficTileHeader};
use memmap2::MmapRaw;
use std::path::Path;
use zerocopy::{LE, U64};

/// The size of a traffic tile header in bytes.
const HEADER_SIZE: usize = size_of::<TrafficTileHeader>();
/// The size of one speed record in bytes.
///
/// Speeds are read and written as native `u64` values (not as [`TrafficSpeed`]),
/// since only an aligned 64-bit access is a single load or store
/// ([`TrafficSpeed`] has an alignment of 1).
const SPEED_SIZE: usize = size_of::<u64>();

/// [`HEADER_SIZE`] as a `u32`.
#[expect(clippy::cast_possible_truncation, reason = "the header is 32 bytes")]
const HEADER_SIZE_U32: u32 = HEADER_SIZE as u32;
/// [`SPEED_SIZE`] as a `u32`.
#[expect(clippy::cast_possible_truncation, reason = "a speed record is 8 bytes")]
const SPEED_SIZE_U32: u32 = SPEED_SIZE as u32;

/// Where the last update time lies in a traffic tile header, and its size, in bytes
/// (after the 64-bit tile ID).
const LAST_UPDATE_OFFSET: u32 = 8;
const LAST_UPDATE_SIZE: u32 = 8;

const _: () = {
    assert!(SPEED_SIZE == size_of::<TrafficSpeed>());
    // Tiles start on a 512-byte tar block boundary, and the map starts on a page boundary,
    // so speed records are naturally aligned as long as the header size keeps them so.
    assert!(
        HEADER_SIZE.is_multiple_of(align_of::<u64>()),
        "speed records must be 8-byte aligned"
    );
};

/// The traffic tarball tile provider.
///
/// This provides an interface to querying and (in some cases)
/// writing data.
///
/// Every access is bounds-checked against the tile size recorded in the index,
/// so a corrupt header or a truncated extract results in an error, not an out-of-bounds read.
///
/// # Safety
///
/// This structure is entirely safe in read-only mode when it is the only consumer of the `mmap`,
/// and can guarantee that the file/shared memory are not modified externally.
/// Otherwise, the situation gets a bit more complicated.
///
/// Whether this struct (and the backing memory map) support mutability is determined
/// by the value of the const generic parameter `MUT`.
/// When `MUT` is `false` methods enabling mutation are hidden.
///
/// Given the inherently unsafe nature of working with shared mutable memory this way
/// (a random process can modify your memory _at any time_),
/// we use exclusively volatile memory operations internally.
/// Unfortunately, Rust does not have a great way to ensure everything is as specified as we'd like,
/// and there is not clear consensus on what mix of atomics and volatile are the "correct" way
/// to do shared `mmap`'d files.
///
/// Speed records are always read and written with a single, naturally aligned 64-bit access.
/// The crate only builds for 64-bit targets,
/// and writing additionally requires lock-free 64-bit atomics (checked at compile time),
/// so these accesses cannot tear on any supported platform.
pub struct TrafficTileProvider<const MUT: bool> {
    tarball_tile_provider: TarballTileProvider<MUT, false>,
}

impl<const MUT: bool> TrafficTileProvider<MUT> {
    /// Creates a new traffic tile provider from an existing tarball extract.
    ///
    /// # Errors
    ///
    /// The extract _must_ include an `index.bin` file as the first entry.
    /// If the file is not _valid_ (of the correct length and superficially correct structure),
    /// or lists a tile that lies (partly) outside of the file,
    /// this constructor will fail.
    ///
    /// However, no further checks are performed to ensure the correctness of the file
    /// (its entire _raison d'être_ is that you shouldn't have to scan the whole tarball),
    /// so an incorrect index will invariably lead to tile fetch errors.
    #[inline]
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self, GraphTileProviderError> {
        // SAFETY: CACHE=false, so `init` doesn't create any long-lived references
        // into the memory map.
        let tarball_tile_provider = unsafe { TarballTileProvider::init(path)? };
        Ok(Self {
            tarball_tile_provider,
        })
    }

    /// Gets speed information for the edge identified by `graph_id`.
    ///
    /// # Safety
    ///
    /// The extract may be modified while it is mapped only by writers that
    ///
    /// - never change a traffic tile header (other than its last update time,
    ///   with a single aligned 64-bit store, as [`TrafficTileProvider::set_last_update`] does),
    ///   the set of tiles, or their sizes, and
    /// - store each speed record with a single aligned 64-bit store
    ///   (as Valhalla and [`TrafficTileProvider::update_speed_for_edge`] do).
    ///
    /// The extract must never be truncated while it is mapped (this raises `SIGBUS`).
    /// See the [type-level documentation](TrafficTileProvider) for details.
    ///
    /// # Errors
    ///
    /// Fails with [`GraphTileProviderError::TileNotAvailable`] if the extract has no traffic tile
    /// for the edge,
    /// with [`GraphTileProviderError::Lookup`] if the edge index is out of range for the tile,
    /// and with an error if the traffic tile is malformed
    /// (an unsupported version, or too small for its header or its edge count).
    #[inline]
    pub unsafe fn get_speeds_for_edge(
        &self,
        graph_id: GraphId,
    ) -> Result<TrafficSpeed, GraphTileProviderError> {
        // SAFETY: The caller upholds the conditions on concurrent writers (see the method docs).
        let speed_pointer = unsafe { self.get_pointer_for_edge(graph_id)? };

        // SAFETY: The pointer was bounds-checked against the tile, which lies within the map,
        // and it is 8 bytes long and 8-byte aligned (see `get_pointer_for_edge`),
        // so the size and alignment checks in `read_volatile` pass.
        // Writers store whole records with aligned 64-bit stores, so the load cannot tear.
        let raw: u64 = unsafe { speed_pointer.read_volatile()? };
        // The record is stored in little-endian byte order.
        Ok(TrafficSpeed::from_bits(U64::<LE>::new(u64::from_le(raw))))
    }

    /// Gets a pointer structure for the speed record of the given edge.
    ///
    /// The pointer lies within the traffic tile,
    /// is [`SPEED_SIZE`] bytes long, and is aligned for a `u64`.
    ///
    /// # Safety
    ///
    /// The header is read with a volatile read,
    /// so the caller must uphold the conditions on concurrent writers
    /// described in [`TrafficTileProvider::get_speeds_for_edge`].
    unsafe fn get_pointer_for_edge(
        &self,
        graph_id: GraphId,
    ) -> Result<MmapTilePointer, GraphTileProviderError> {
        let base_id = graph_id.tile_base_id();
        let tile_pointer = self
            .tarball_tile_provider
            .get_pointer_for_tile_containing(graph_id)?;
        let tile_size = tile_pointer.offsets.size;
        let check_size = |required: u64| {
            if required > u64::from(tile_size) {
                Err(GraphTileProviderError::TruncatedTrafficTile {
                    graph_id: base_id,
                    size: tile_size,
                    required,
                })
            } else {
                Ok(())
            }
        };

        check_size(u64::from(HEADER_SIZE_U32))?;
        let header_pointer = MmapTilePointer {
            mmap: tile_pointer.mmap.clone(),
            offsets: TileOffset {
                // Same offset
                offset: tile_pointer.offsets.offset,
                size: HEADER_SIZE_U32,
            },
        };

        // SAFETY: The header lies within the tile (checked above),
        // which lies within the memory map (checked when the index was loaded).
        // `TrafficTileHeader` has an alignment of 1, so the alignment check passes.
        // TBH this probably isn't possible to make completely safe
        // given the current architecture of Valhalla and fundamental unsafety of shared memory maps.
        // However, Valhalla (at the time of this writing) has no mechanism for hot swapping
        // the underlying graph, which means we can assume the header will never change
        // for a given tile during the life of the program (the caller guarantees this).
        let header: TrafficTileHeader = unsafe { header_pointer.read_volatile()? };

        let version = header.traffic_tile_version();
        if version != TRAFFIC_TILE_VERSION {
            return Err(GraphTileProviderError::UnsupportedTrafficTileVersion {
                graph_id: base_id,
                version,
                expected: TRAFFIC_TILE_VERSION,
            });
        }

        let edge_index = graph_id.feature_index();
        if edge_index >= u64::from(header.directed_edge_count()) {
            return Err(GraphTileProviderError::Lookup(LookupError::InvalidIndex));
        }

        // Tile structure: header + [TrafficSpeed]
        // The feature index has 21 bits, so none of this can overflow.
        let record_offset = u64::from(HEADER_SIZE_U32) + u64::from(SPEED_SIZE_U32) * edge_index;
        // The header may claim more edges than the tile has room for.
        check_size(record_offset + u64::from(SPEED_SIZE_U32))?;

        Ok(MmapTilePointer {
            mmap: tile_pointer.mmap.clone(),
            offsets: TileOffset {
                offset: tile_pointer.offsets.offset + record_offset,
                size: SPEED_SIZE_U32,
            },
        })
    }

    /// An iterator over all tile IDs contained in the tarball, in arbitrary order.
    #[inline]
    pub fn tile_ids(&self) -> impl Iterator<Item = &GraphId> {
        self.tarball_tile_provider.tile_ids()
    }

    /// Gets a pointer structure for `size` bytes at `offset` in the header of the traffic tile
    /// containing `graph_id`.
    fn header_field_pointer(
        &self,
        graph_id: GraphId,
        offset: u32,
        size: u32,
    ) -> Result<MmapTilePointer, GraphTileProviderError> {
        let tile_pointer = self
            .tarball_tile_provider
            .get_pointer_for_tile_containing(graph_id)?;
        let tile_size = tile_pointer.offsets.size;
        if HEADER_SIZE_U32 > tile_size {
            return Err(GraphTileProviderError::TruncatedTrafficTile {
                graph_id: graph_id.tile_base_id(),
                size: tile_size,
                required: u64::from(HEADER_SIZE_U32),
            });
        }
        Ok(MmapTilePointer {
            mmap: tile_pointer.mmap.clone(),
            offsets: TileOffset {
                offset: tile_pointer.offsets.offset + u64::from(offset),
                size,
            },
        })
    }

    /// Gets a copy of the header of the traffic tile containing `graph_id`.
    ///
    /// The copy is not one atomic read:
    /// if a writer stamps the tile meanwhile ([`TrafficTileProvider::set_last_update`]),
    /// [`TrafficTileHeader::last_update`] of the copy may be torn.
    /// Use [`TrafficTileProvider::last_update`] for that field.
    ///
    /// # Safety
    ///
    /// The same conditions as for [`TrafficTileProvider::get_speeds_for_edge`] apply.
    ///
    /// # Errors
    ///
    /// Fails with [`GraphTileProviderError::TileNotAvailable`] if the extract has no such tile,
    /// and with [`GraphTileProviderError::TruncatedTrafficTile`] if it is too small for a header.
    #[inline]
    pub unsafe fn tile_header(
        &self,
        graph_id: GraphId,
    ) -> Result<TrafficTileHeader, GraphTileProviderError> {
        let pointer = self.header_field_pointer(graph_id, 0, HEADER_SIZE_U32)?;
        // SAFETY: The header lies within the tile (checked in `header_field_pointer`),
        // and `TrafficTileHeader` has an alignment of 1 and no invalid bit patterns.
        // The caller upholds the conditions on concurrent writers.
        Ok(unsafe { pointer.read_volatile()? })
    }

    /// When a writer last stamped the traffic tile containing `graph_id`,
    /// in seconds since the Unix epoch (zero if never).
    ///
    /// This is a single aligned 64-bit load, so it cannot tear against
    /// [`TrafficTileProvider::set_last_update`].
    ///
    /// # Safety
    ///
    /// The same conditions as for [`TrafficTileProvider::get_speeds_for_edge`] apply.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`TrafficTileProvider::tile_header`].
    #[inline]
    pub unsafe fn last_update(&self, graph_id: GraphId) -> Result<u64, GraphTileProviderError> {
        let pointer = self.header_field_pointer(graph_id, LAST_UPDATE_OFFSET, LAST_UPDATE_SIZE)?;
        // SAFETY: The field lies within the header, which lies within the tile (checked above);
        // tiles start on a 512-byte boundary and the field is at offset 8,
        // so the size and alignment checks in `read_volatile` pass.
        // Writers store the field with one aligned 64-bit store, so the load cannot tear.
        let raw: u64 = unsafe { pointer.read_volatile()? };
        Ok(u64::from_le(raw))
    }
}

/// The size and alignment of the words a [`TrafficTileRef`] reads.
const WORD: usize = size_of::<u64>();
/// Where the directed edge count (low half) and the version (high half) lie in a header:
/// one aligned 64-bit word after the tile ID and the last update time.
const COUNT_AND_VERSION_OFFSET: usize = 16;

const _: () = {
    assert!(COUNT_AND_VERSION_OFFSET + WORD <= HEADER_SIZE);
    assert!(LAST_UPDATE_OFFSET as usize + WORD <= HEADER_SIZE);
};

/// Where a traffic tile lies in its extract ([`TrafficTileProvider::locate`]).
///
/// Keeping this beside a graph tile saves looking the traffic tile up again for every read.
/// It is only meaningful to the provider that made it
/// (another provider rejects it or reads its own bytes at that place, but never out of bounds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrafficTileLocation {
    offset: u64,
    size: u32,
}

/// One traffic tile of a mapped extract, borrowed from its [`TrafficTileProvider`]:
/// the read side of live traffic, for routing.
///
/// It is three words, and reading through it takes no lock and touches no shared state,
/// so it can be copied and used freely on every routing thread.
///
/// Every read copies one aligned 64-bit word out of the map, once, with a volatile read,
/// and decodes the copy. Nothing is cached: the header is read again for every record,
/// as mainline's `TrafficTile::trafficspeed` does, so a tile may be (re)initialized or
/// stamped by a writer at any time. Two reads may see different states of the tile.
#[derive(Clone, Copy)]
pub struct TrafficTileRef<'a> {
    /// The map the tile lies in.
    mmap: &'a MmapRaw,
    /// Where the tile starts in the map. The tile lies within the map,
    /// holds at least a header, and starts at an address aligned for a `u64`.
    start: usize,
    /// The size of the tile in bytes.
    size: usize,
}

impl TrafficTileRef<'_> {
    /// Reads the 64-bit little-endian word at `offset` bytes into the tile,
    /// or `None` if it doesn't lie within the tile.
    #[inline]
    fn word(&self, offset: usize) -> Option<u64> {
        if !offset.is_multiple_of(WORD) || offset.checked_add(WORD)? > self.size {
            return None;
        }
        // SAFETY: The tile lies within the map and starts at an address aligned for a `u64`
        // (both checked in `TrafficTileProvider::tile_at`), and the word lies within the tile
        // at a multiple of 8 bytes (checked above), so the read is in bounds and aligned.
        // Every bit pattern is a valid `u64`.
        // Whoever made this reference promised that writers only store aligned 64-bit words
        // (see `TrafficTileProvider::tile_at`), so the load cannot tear.
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "the address is a multiple of 8 (see the safety comment)"
        )]
        let raw = unsafe {
            self.mmap
                .as_ptr()
                .add(self.start + offset)
                .cast::<u64>()
                .read_volatile()
        };
        Some(u64::from_le(raw))
    }

    /// The header's directed edge count and format version, read together.
    #[inline]
    fn count_and_version(&self) -> Option<(u32, u32)> {
        let word = self.word(COUNT_AND_VERSION_OFFSET)?;
        let [c0, c1, c2, c3, v0, v1, v2, v3] = word.to_le_bytes();
        Some((
            u32::from_le_bytes([c0, c1, c2, c3]),
            u32::from_le_bytes([v0, v1, v2, v3]),
        ))
    }

    /// How many directed edges the tile says it has records for.
    #[inline]
    pub fn directed_edge_count(&self) -> u32 {
        self.count_and_version().map_or(0, |(count, _)| count)
    }

    /// The tile's format version (see [`TRAFFIC_TILE_VERSION`]).
    #[inline]
    pub fn traffic_tile_version(&self) -> u32 {
        self.count_and_version().map_or(0, |(_, version)| version)
    }

    /// When a writer last stamped the tile, in seconds since the Unix epoch (0 if never).
    ///
    /// Mainline never reads this; Valinor's routers can ignore tiles that are too old.
    #[inline]
    pub fn last_update(&self) -> u64 {
        // The header lies within the tile (checked when the reference was made).
        self.word(LAST_UPDATE_OFFSET as usize).unwrap_or(0)
    }

    /// The live traffic record of the directed edge at `directed_edge_index`
    /// (mainline's `TrafficTile::trafficspeed`).
    ///
    /// `None` if the tile's version isn't [`TRAFFIC_TILE_VERSION`]
    /// (mainline gives every edge of such a tile a record with no data),
    /// or if the index is beyond the header's edge count or the tile's size
    /// (mainline throws for the first and reads out of bounds for the second).
    ///
    /// # Performance
    ///
    /// Two loads, from the tile's header and from the record.
    #[inline]
    pub fn speed(&self, directed_edge_index: u32) -> Option<TrafficSpeed> {
        let (count, version) = self.count_and_version()?;
        if version != TRAFFIC_TILE_VERSION || directed_edge_index >= count {
            return None;
        }
        let offset = HEADER_SIZE + SPEED_SIZE * usize::try_from(directed_edge_index).ok()?;
        let word = self.word(offset)?;
        Some(TrafficSpeed::from_bits(U64::<LE>::new(word)))
    }
}

impl TrafficTileProvider<false> {
    /// Where the traffic tile containing `graph_id` lies in the extract,
    /// or `None` if the extract has no such tile.
    #[inline]
    pub fn locate(&self, graph_id: GraphId) -> Option<TrafficTileLocation> {
        let offsets = self.tarball_tile_provider.tile_offsets(graph_id);
        offsets.map(|offsets| TrafficTileLocation {
            offset: offsets.offset,
            size: offsets.size,
        })
    }

    /// The traffic tile at a location from [`TrafficTileProvider::locate`], for reading.
    ///
    /// `None` if the location doesn't describe a tile this extract can serve:
    /// it doesn't lie within the map, is too small for a header,
    /// or doesn't start on an 8-byte boundary (tar entries start on 512-byte ones).
    ///
    /// # Safety
    ///
    /// For as long as the reference (or a copy of it) is used,
    /// the conditions on concurrent writers of [`TrafficTileProvider::get_speeds_for_edge`]
    /// must hold: whatever else has the extract mapped or open only stores whole aligned
    /// 64-bit words (speed records, and the header's fields when it initializes or stamps a
    /// tile), and never truncates the file.
    #[inline]
    pub unsafe fn tile_at(&self, location: TrafficTileLocation) -> Option<TrafficTileRef<'_>> {
        let mmap = self.tarball_tile_provider.mmap();
        let start = usize::try_from(location.offset).ok()?;
        let size = usize::try_from(location.size).ok()?;
        if size < HEADER_SIZE
            || start.checked_add(size)? > mmap.len()
            || !(mmap.as_ptr() as usize)
                .checked_add(start)?
                .is_multiple_of(WORD)
        {
            return None;
        }
        Some(TrafficTileRef { mmap, start, size })
    }

    /// The traffic tile containing `graph_id`, for reading
    /// ([`TrafficTileProvider::locate`], then [`TrafficTileProvider::tile_at`]).
    ///
    /// # Safety
    ///
    /// As for [`TrafficTileProvider::tile_at`].
    #[inline]
    pub unsafe fn tile(&self, graph_id: GraphId) -> Option<TrafficTileRef<'_>> {
        // SAFETY: The caller upholds the conditions on concurrent writers.
        unsafe { self.tile_at(self.locate(graph_id)?) }
    }

    /// Creates a new traffic tile provider from an existing tarball extract.
    ///
    /// # Errors
    ///
    /// The extract _must_ include an `index.bin` file as the first entry.
    /// If the file is not _valid_ (of the correct length and superficially correct structure),
    /// or lists a tile that lies (partly) outside of the file,
    /// this constructor will fail.
    ///
    /// However, no further checks are performed to ensure the correctness of the file
    /// (its entire _raison d'être_ is that you shouldn't have to scan the whole tarball),
    /// so an incorrect index will invariably lead to tile fetch errors.
    #[inline]
    pub fn new_readonly<P: AsRef<Path>>(path: P) -> Result<Self, GraphTileProviderError> {
        Self::new(path)
    }
}

impl TrafficTileProvider<true> {
    /// Creates a new traffic tile provider from an existing tarball extract.
    /// Write support is enabled by this constructor.
    ///
    /// # Errors
    ///
    /// The extract _must_ include an `index.bin` file as the first entry.
    /// If the file is not _valid_ (of the correct length and superficially correct structure),
    /// or lists a tile that lies (partly) outside of the file,
    /// this constructor will fail.
    /// It also fails if the file is not writable.
    ///
    /// However, no further checks are performed to ensure the correctness of the file
    /// (its entire _raison d'être_ is that you shouldn't have to scan the whole tarball),
    /// so an incorrect index will invariably lead to tile fetch errors.
    #[inline]
    pub fn new_mutable<P: AsRef<Path>>(path: P) -> Result<Self, GraphTileProviderError> {
        Self::new(path)
    }

    /// Flushes outstanding memory map modifications to disk.
    ///
    /// If this method returns with an `Ok` result,
    /// the data has been persisted to disk.
    /// Modifications may also be _eventually_ flushed in other situations,
    /// such as when the memory is unmapped again.
    /// But this is the only way to ensure durability.
    ///
    /// # Errors
    ///
    /// Returns a relevant I/O error if the flush fails.
    #[inline]
    pub fn flush(&self) -> std::io::Result<()> {
        self.tarball_tile_provider.flush()
    }

    /// Stamps the traffic tile containing `graph_id` with the time of an update,
    /// in seconds since the Unix epoch.
    ///
    /// This is the one header field a writer may change while the extract is mapped:
    /// readers use it to tell whether whatever writes the extract is still alive.
    ///
    /// # Safety
    ///
    /// The same conditions as for [`TrafficTileProvider::get_speeds_for_edge`] apply.
    /// The store is a single aligned 64-bit store,
    /// so [`TrafficTileProvider::last_update`] never sees a torn value.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`TrafficTileProvider::tile_header`].
    #[inline]
    pub unsafe fn set_last_update(
        &self,
        graph_id: GraphId,
        seconds: u64,
    ) -> Result<(), GraphTileProviderError> {
        let pointer = self.header_field_pointer(graph_id, LAST_UPDATE_OFFSET, LAST_UPDATE_SIZE)?;
        // SAFETY: The field lies within the header, which lies within the tile
        // (checked in `header_field_pointer`), and is 8 bytes long and 8-byte aligned,
        // so the size and alignment checks in `write_volatile` pass.
        // The map is writable, since `MUT` is true.
        // The field is stored in little-endian byte order.
        unsafe { pointer.write_volatile(seconds.to_le())? };
        Ok(())
    }

    /// Updates the speed data stored for an edge.
    ///
    /// NOTE: this will update the memory map immediately,
    /// but it does not guarantee that the data has been durably stored until you call
    /// [`TrafficTileProvider<true>::flush`]!
    ///
    /// # Safety
    ///
    /// The same conditions as for [`TrafficTileProvider::get_speeds_for_edge`] apply.
    /// The store is a single aligned 64-bit store, so concurrent readers never see a torn record.
    /// See the [type-level documentation](TrafficTileProvider) for details.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`TrafficTileProvider::get_speeds_for_edge`].
    #[inline]
    pub unsafe fn update_speed_for_edge(
        &self,
        graph_id: GraphId,
        speed: TrafficSpeed,
    ) -> Result<(), GraphTileProviderError> {
        // SAFETY: The caller upholds the conditions on concurrent writers (see the method docs).
        let speed_pointer = unsafe { self.get_pointer_for_edge(graph_id)? };

        // SAFETY: The pointer was bounds-checked against the tile, which lies within the map,
        // and it is 8 bytes long and 8-byte aligned (see `get_pointer_for_edge`),
        // so the size and alignment checks in `write_volatile` pass.
        // The map is writable, since `MUT` is true.
        // The record is stored in little-endian byte order.
        unsafe { speed_pointer.write_volatile(speed.into_bits().get().to_le())? };
        Ok(())
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::HEADER_SIZE;
    use crate::GraphId;
    use crate::graph_tile::LookupError;
    use crate::tile_provider::tarball::test_support::{TempFile, build_extract};
    use crate::tile_provider::{GraphTileProviderError, TrafficTileProvider};
    use crate::traffic_tile::{SpeedValue, TRAFFIC_TILE_VERSION, TrafficSpeed};
    use std::path::PathBuf;

    #[test]
    fn test_get_speed() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("andorra-traffic.tar");
        let provider =
            TrafficTileProvider::new_readonly(path).expect("Unable to init tile provider");

        // This edge has no speed info
        let graph_id = GraphId::try_from_components(0, 3015, 0).expect("Unable to create graph ID");
        let edge_speed = unsafe {
            provider
                .get_speeds_for_edge(graph_id)
                .expect("Unable to get tile")
        };

        assert!(!edge_speed.has_valid_speed());

        // This edge DOES have speed info
        let graph_id =
            GraphId::try_from_components(0, 3015, 42).expect("Unable to create graph ID");
        let edge_speed = unsafe {
            provider
                .get_speeds_for_edge(graph_id)
                .expect("Unable to get speed")
        };

        assert_eq!(edge_speed.overall_speed(), Some(32));
    }

    #[test]
    fn test_set_speed() {
        const DESIRED_SPEED: u8 = 32;

        let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("andorra-traffic.tar");

        // Work on a copy, so the fixture stays untouched
        let tmp = TempFile::new(&std::fs::read(fixture_path).expect("Failed to read fixture"));
        let provider =
            TrafficTileProvider::new_mutable(tmp.path()).expect("Unable to init tile provider");
        let graph_id =
            GraphId::try_from_components(0, 3015, 42).expect("Unable to create graph ID");
        let edge_speed = unsafe {
            provider
                .get_speeds_for_edge(graph_id)
                .expect("Unable to get speed")
        };

        assert_eq!(
            edge_speed.overall_speed(),
            Some(32),
            "It looks like the traffic tar may have been cached from a previous run"
        );

        unsafe {
            provider
                .update_speed_for_edge(
                    graph_id,
                    TrafficSpeed::single_speed(SpeedValue::try_new(DESIRED_SPEED).unwrap(), None),
                )
                .expect("Failed to set speed for edge");
        }

        let edge_speed = unsafe {
            provider
                .get_speeds_for_edge(graph_id)
                .expect("Unable to get speed")
        };
        assert!(edge_speed.has_valid_speed());
        assert_eq!(edge_speed.overall_speed(), Some(DESIRED_SPEED));
    }

    /// Builds a traffic tile with the given header fields and room for `records` speeds.
    fn traffic_tile(graph_id: GraphId, edge_count: u32, version: u32, records: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&graph_id.value().to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes()); // last update
        bytes.extend_from_slice(&edge_count.to_le_bytes());
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]); // spare
        assert_eq!(bytes.len(), HEADER_SIZE);
        for i in 0..records {
            // A recognizable value per record
            bytes.extend_from_slice(&(i as u64 + 1).to_le_bytes());
        }
        bytes
    }

    fn tile_id() -> GraphId {
        GraphId::try_from_components(2, 763_927, 0).expect("valid tile ID")
    }

    fn open(tile: Vec<u8>) -> (TempFile, TrafficTileProvider<false>) {
        let file = TempFile::new(&build_extract(&[(tile_id(), tile)]));
        let provider = TrafficTileProvider::new_readonly(file.path()).expect("valid extract");
        (file, provider)
    }

    #[test]
    fn last_update_round_trips_and_leaves_the_rest_of_the_header() {
        let file = TempFile::new(&build_extract(&[(
            tile_id(),
            traffic_tile(tile_id(), 2, TRAFFIC_TILE_VERSION, 2),
        )]));
        let provider = TrafficTileProvider::new_mutable(file.path()).expect("valid extract");
        // SAFETY: Only this provider writes to the test file.
        assert_eq!(
            unsafe { provider.last_update(tile_id()) }.expect("header"),
            0
        );
        // SAFETY: Only this provider writes to the test file.
        unsafe { provider.set_last_update(tile_id(), 1_796_776_776) }.expect("header");
        // SAFETY: Only this provider writes to the test file.
        assert_eq!(
            unsafe { provider.last_update(tile_id()) }.expect("header"),
            1_796_776_776
        );
        // SAFETY: Only this provider writes to the test file.
        let header = unsafe { provider.tile_header(tile_id()) }.expect("header");
        assert_eq!(header.last_update(), 1_796_776_776);
        assert_eq!(header.tile_id(), tile_id().value());
        assert_eq!(header.directed_edge_count(), 2);
        assert_eq!(header.traffic_tile_version(), TRAFFIC_TILE_VERSION);
        // The records are untouched
        let edge = tile_id().with_feature_index(1).expect("valid ID");
        // SAFETY: Only this provider writes to the test file.
        let speed = unsafe { provider.get_speeds_for_edge(edge) }.expect("record");
        assert_eq!(speed.into_bits().get(), 2);

        // A tile too small for a header
        let file = TempFile::new(&build_extract(&[(tile_id(), vec![0u8; 16])]));
        let provider = TrafficTileProvider::new_mutable(file.path()).expect("valid extract");
        // SAFETY: Only this provider writes to the test file.
        assert!(unsafe { provider.set_last_update(tile_id(), 1) }.is_err());
        // SAFETY: Only this provider writes to the test file.
        assert!(unsafe { provider.last_update(tile_id()) }.is_err());
    }

    #[test]
    fn tile_refs_read_what_the_provider_reads() {
        let file = TempFile::new(&build_extract(&[(
            tile_id(),
            traffic_tile(tile_id(), 3, TRAFFIC_TILE_VERSION, 3),
        )]));
        let writer = TrafficTileProvider::new_mutable(file.path()).expect("valid extract");
        let provider = TrafficTileProvider::new_readonly(file.path()).expect("valid extract");
        // SAFETY: Only `writer` writes to the test file, with aligned 64-bit stores.
        let tile = unsafe { provider.tile(tile_id()) }.expect("tile");
        assert_eq!(tile.directed_edge_count(), 3);
        assert_eq!(tile.traffic_tile_version(), TRAFFIC_TILE_VERSION);
        assert_eq!(tile.last_update(), 0);
        for i in 0..3u32 {
            let edge = tile_id()
                .with_feature_index(u64::from(i))
                .expect("valid ID");
            // SAFETY: As above.
            let expected = unsafe { provider.get_speeds_for_edge(edge) }.expect("record");
            assert_eq!(tile.speed(i), Some(expected));
            assert_eq!(expected.into_bits().get(), u64::from(i) + 1);
        }
        // Beyond the header's count (mainline throws).
        assert_eq!(tile.speed(3), None);
        assert_eq!(tile.speed(u32::MAX), None);

        // Updates by another mapping of the file are seen at once, with no new reference.
        let speed = TrafficSpeed::single_speed(SpeedValue::try_new(42).unwrap(), None);
        let edge = tile_id().with_feature_index(1).expect("valid ID");
        // SAFETY: As above.
        unsafe { writer.update_speed_for_edge(edge, speed) }.expect("record");
        // SAFETY: As above.
        unsafe { writer.set_last_update(tile_id(), 1_796_776_776) }.expect("header");
        assert_eq!(tile.speed(1), Some(speed));
        assert_eq!(tile.last_update(), 1_796_776_776);

        // A tile the extract doesn't have.
        let other = GraphId::try_from_components(2, 1, 0).expect("valid tile ID");
        assert!(provider.locate(other).is_none());
        // SAFETY: As above.
        assert!(unsafe { provider.tile(other) }.is_none());
    }

    #[test]
    fn tile_refs_ignore_tiles_mainline_ignores_and_never_read_out_of_bounds() {
        // Another format version: mainline gives every edge a record with no data.
        let (_file, provider) = open(traffic_tile(tile_id(), 3, TRAFFIC_TILE_VERSION + 1, 3));
        // SAFETY: Nothing writes to the test file.
        let tile = unsafe { provider.tile(tile_id()) }.expect("tile");
        assert_eq!(tile.speed(0), None);

        // The header claims more edges than the tile has room for.
        let (_file, provider) = open(traffic_tile(tile_id(), 1_000_000, TRAFFIC_TILE_VERSION, 3));
        // SAFETY: Nothing writes to the test file.
        let tile = unsafe { provider.tile(tile_id()) }.expect("tile");
        assert!(tile.speed(2).is_some());
        assert_eq!(tile.speed(3), None);
        assert_eq!(tile.speed(999_999), None);

        // Too small for a header: not a tile at all.
        let (_file, provider) = open(vec![0u8; 16]);
        assert!(provider.locate(tile_id()).is_some());
        // SAFETY: Nothing writes to the test file.
        assert!(unsafe { provider.tile(tile_id()) }.is_none());

        // A location from elsewhere is checked against this map.
        let (_file, small) = open(traffic_tile(tile_id(), 1, TRAFFIC_TILE_VERSION, 1));
        let (_big_file, big) = open(traffic_tile(tile_id(), 4000, TRAFFIC_TILE_VERSION, 4000));
        let location = big.locate(tile_id()).expect("tile");
        // SAFETY: Nothing writes to the test files.
        assert!(unsafe { small.tile_at(location) }.is_none());
    }

    #[test]
    fn tile_refs_read_the_fixture() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join("andorra-traffic.tar");
        let provider = TrafficTileProvider::new_readonly(path).expect("valid extract");
        let id = GraphId::try_from_components(0, 3015, 0).expect("valid ID");
        // SAFETY: Nothing writes to the fixture.
        let tile = unsafe { provider.tile(id) }.expect("tile");
        assert!(tile.speed(0).is_some_and(|speed| !speed.has_valid_speed()));
        assert_eq!(tile.speed(42).and_then(|s| s.overall_speed()), Some(32));
    }

    #[test]
    fn reads_records_by_index() {
        let (_file, provider) = open(traffic_tile(tile_id(), 3, TRAFFIC_TILE_VERSION, 3));
        for i in 0..3u64 {
            let edge = tile_id().with_feature_index(i).expect("valid ID");
            // SAFETY: Nothing writes to the test file.
            let speed = unsafe { provider.get_speeds_for_edge(edge) }.expect("record");
            assert_eq!(speed.into_bits().get(), i + 1);
        }
    }

    #[test]
    fn out_of_range_edge_is_a_lookup_error() {
        let (_file, provider) = open(traffic_tile(tile_id(), 3, TRAFFIC_TILE_VERSION, 3));
        let edge = tile_id().with_feature_index(3).expect("valid ID");
        // SAFETY: Nothing writes to the test file.
        assert!(matches!(
            unsafe { provider.get_speeds_for_edge(edge) },
            Err(GraphTileProviderError::Lookup(LookupError::InvalidIndex))
        ));
    }

    #[test]
    fn missing_tile_is_not_available() {
        let (_file, provider) = open(traffic_tile(tile_id(), 3, TRAFFIC_TILE_VERSION, 3));
        let other = GraphId::try_from_components(2, 1, 0).expect("valid tile ID");
        // SAFETY: Nothing writes to the test file.
        assert!(matches!(
            unsafe { provider.get_speeds_for_edge(other) },
            Err(GraphTileProviderError::TileNotAvailable(id)) if id == other
        ));
    }

    #[test]
    fn unsupported_version_is_an_error() {
        let (_file, provider) = open(traffic_tile(tile_id(), 3, TRAFFIC_TILE_VERSION + 1, 3));
        // SAFETY: Nothing writes to the test file.
        assert!(matches!(
            unsafe { provider.get_speeds_for_edge(tile_id()) },
            Err(GraphTileProviderError::UnsupportedTrafficTileVersion { version, .. })
                if version == TRAFFIC_TILE_VERSION + 1
        ));
    }

    #[test]
    fn truncated_tiles_are_errors() {
        // The header claims more edges than the tile has records for
        let (_file, provider) = open(traffic_tile(tile_id(), 1_000_000, TRAFFIC_TILE_VERSION, 3));
        let ok = tile_id().with_feature_index(2).expect("valid ID");
        // SAFETY: Nothing writes to the test file.
        unsafe { provider.get_speeds_for_edge(ok) }.expect("record within the tile");
        let beyond = tile_id().with_feature_index(3).expect("valid ID");
        // SAFETY: Nothing writes to the test file.
        assert!(matches!(
            unsafe { provider.get_speeds_for_edge(beyond) },
            Err(GraphTileProviderError::TruncatedTrafficTile {
                size: 56,
                required: 64,
                ..
            })
        ));

        // Too small for a header
        let (_file, provider) = open(vec![0u8; 16]);
        // SAFETY: Nothing writes to the test file.
        assert!(matches!(
            unsafe { provider.get_speeds_for_edge(tile_id()) },
            Err(GraphTileProviderError::TruncatedTrafficTile {
                size: 16,
                required: 32,
                ..
            })
        ));
    }

    #[test]
    fn writes_are_bounds_checked() {
        let file = TempFile::new(&build_extract(&[(
            tile_id(),
            traffic_tile(tile_id(), 2, TRAFFIC_TILE_VERSION, 2),
        )]));
        let provider = TrafficTileProvider::new_mutable(file.path()).expect("valid extract");
        let speed = TrafficSpeed::single_speed(SpeedValue::try_new(42).unwrap(), None);
        let beyond = tile_id().with_feature_index(2).expect("valid ID");
        // SAFETY: Only this provider writes to the test file.
        assert!(unsafe { provider.update_speed_for_edge(beyond, speed) }.is_err());

        let edge = tile_id().with_feature_index(1).expect("valid ID");
        // SAFETY: Only this provider writes to the test file.
        unsafe { provider.update_speed_for_edge(edge, speed) }.expect("record");
        // SAFETY: Only this provider writes to the test file.
        let read = unsafe { provider.get_speeds_for_edge(edge) }.expect("record");
        assert_eq!(read.overall_speed(), Some(42));
        // The neighboring record is untouched
        let first = tile_id().with_feature_index(0).expect("valid ID");
        // SAFETY: Only this provider writes to the test file.
        let untouched = unsafe { provider.get_speeds_for_edge(first) }.expect("record");
        assert_eq!(untouched.into_bits().get(), 1);
    }
}
