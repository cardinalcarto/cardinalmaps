//! Where each stop meets the street network: [`StopAttachments`], and its flat file.
//!
//! A table search reaches stops through this index, which depends only on the snaps and the
//! tiles. It is built once and shared by every worker, and a server maps it from a file made by
//! the build step rather than building it at start.
//!
//! # Layout
//!
//! One layout serves both a file and an index built in memory, which is that file's bytes on
//! the heap. A header, then:
//!
//! - `tiles`: the base graph ID of each tile with attached edges, increasing (`u64`s);
//! - `tile_ends`: `tile_count + 1` offsets into `edges` (`u32`s);
//! - `edges`: each attached directed edge's index in its tile, increasing within a tile (`u32`s);
//! - `edge_ends`: `edge_count + 1` offsets into the entries (`u32`s);
//! - the entries, as three columns: `stops` (`u32`s), `percents` (`f32`s), and `sides` (bytes).
//!
//! Numbers are little-endian with alignment one, so the sections are cast directly over the
//! bytes. Grouping by tile keeps a search's lookups on the pages of the tiles it is in, so a
//! city's searches read a city's part of a planet-sized file.
//!
//! Opening validates the header, the key, the snaps it was made for, and the file's exact length;
//! that each offset array starts at zero, never decreases, and ends at the length of the section
//! it indexes; and that the entries' stops are all below the snaps' stop count, with as many
//! distinct ones as the header's attached stops (a table search waits for that many). That reads
//! the offsets and the stop column, a few bytes per entry. The tiles, edges, percents, and sides
//! aren't read, since that would page in the whole file; every read goes through bounds-checked
//! slices, so a corrupt file can make a stop unreachable or a walk wrong, but it can't cause a
//! panic or a loop.

use core::cmp::Reverse;
use core::ops::Range;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use memmap2::Mmap;
use thiserror::Error;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valinor_sif::Costing;
use valinor_transit::StopId;
use zerocopy::little_endian::{F32, U32, U64};
use zerocopy::{FromBytes as _, IntoBytes as _};
use zerocopy_derive::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::error::WalkError;
use crate::flat_table::TableKey;
use crate::graph::LazyGraph;
use crate::snap::StopSnaps;

/// The first bytes of a stop attachments file.
pub const ATTACHMENTS_MAGIC: [u8; 8] = *b"VTBIND01";

/// The bit of a stop's visit mask for the directed edge it was snapped along.
pub(crate) const SIDE_ALONG: u8 = 1;
/// The bit of a stop's visit mask for the edge's opposing edge.
pub(crate) const SIDE_OPPOSING: u8 = 2;

#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct Header {
    magic: [u8; 8],
    key: TableKey,
    /// The street build the snaps were made on.
    build_id: U32,
    /// How many stops the snaps cover.
    stop_count: U32,
    /// How many stops are attached (snapped, and their edge's tiles present).
    attached_stops: U32,
    tile_count: U32,
    edge_count: U32,
    entry_count: U32,
}

const HEADER_LEN: usize = size_of::<Header>();

/// Why a stop attachments file couldn't be opened.
#[derive(Debug, Error)]
pub enum AttachmentsFileError {
    /// The file couldn't be read.
    #[error("read stop bindings: {0}")]
    Io(#[from] io::Error),
    /// The file isn't stop attachments of this version, or its contents don't fit its header.
    #[error("read stop bindings: {0}")]
    Invalid(&'static str),
    /// The file is for other feeds, tiles, or snaps.
    #[error("use stop bindings with a different key")]
    KeyMismatch,
    /// The file was made for snaps of another street build or stop count.
    #[error("use stop bindings made for other snaps: {0}")]
    OtherSnaps(&'static str),
}

/// One stop attached to a directed edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EdgeStop {
    pub(crate) stop: u32,
    /// The fraction along the edge, in its direction, where the stop is.
    pub(crate) percent: f32,
    /// Which of the stop's two directed edges this is, as one bit of a visit mask.
    pub(crate) side: u8,
}

/// The byte ranges of the sections, from a validated header.
#[derive(Clone, Copy, Debug, Default)]
struct Sections {
    tiles: (usize, usize),
    tile_ends: (usize, usize),
    edges: (usize, usize),
    edge_ends: (usize, usize),
    stops: (usize, usize),
    percents: (usize, usize),
    sides: (usize, usize),
}

impl Sections {
    /// Lays out the sections after the header, returning them and where the file ends.
    fn lay_out(tiles: usize, edges: usize, entries: usize) -> Option<(Self, usize)> {
        let mut at = HEADER_LEN;
        let mut next = |count: usize, width: usize| -> Option<(usize, usize)> {
            let start = at;
            at = count.checked_mul(width)?.checked_add(start)?;
            Some((start, at))
        };
        let sections = Self {
            tiles: next(tiles, 8)?,
            tile_ends: next(tiles.checked_add(1)?, 4)?,
            edges: next(edges, 4)?,
            edge_ends: next(edges.checked_add(1)?, 4)?,
            stops: next(entries, 4)?,
            percents: next(entries, 4)?,
            sides: next(entries, 1)?,
        };
        Some((sections, at))
    }
}

/// The bytes of the index: built in memory, or a mapped file.
#[derive(Debug)]
enum Bytes {
    Owned(Vec<u8>),
    Mapped(Mmap),
}

impl Bytes {
    fn get(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped(map) => map,
        }
    }
}

/// Every bound stop's place on the street network, built once and shared by a build's workers.
///
/// A table search reaches stops through this index, which depends only on the snaps and the tiles.
/// [`StopTables::bind`](crate::StopTables::bind) builds one for its own use; a build that binds
/// many workers to the same stops builds it once with [`StopAttachments::new`], or maps it from
/// a file with [`StopAttachments::map_flat_file`], and gives each
/// [`StopTables::bind_shared`](crate::StopTables::bind_shared), so a planet-sized stop list is
/// held once rather than once per thread. See the [module documentation](self) for its layout.
#[derive(Debug)]
pub struct StopAttachments {
    snaps: Arc<StopSnaps>,
    bytes: Bytes,
    sections: Sections,
    attached_stops: usize,
}

impl StopAttachments {
    /// Attaches every snapped stop in `snaps` to the street network.
    ///
    /// A stop whose edge's tiles aren't in `provider` isn't attached: an offline area holds
    /// only part of the network, and a stop outside it is unreachable, as if it had no snap.
    ///
    /// # Errors
    ///
    /// Refuses snaps from a different tile build, or tiles it can't read.
    pub fn new<P: GraphTileProvider, C: Costing>(
        provider: P,
        costing: C,
        snaps: Arc<StopSnaps>,
    ) -> Result<Self, WalkError> {
        let mut graph = LazyGraph::numbering_only(provider, costing);
        let stops = 0..snaps.stop_count();
        Self::build(&mut graph, snaps, stops)
    }

    /// Attaches only the stops of `snaps` from `first` on: the side table of a GTFS-RT
    /// overlay's new stops, which a table search consults after the base stops' attachments
    /// ([`StopTables::bind_new_stops`](crate::StopTables::bind_new_stops)).
    ///
    /// # Performance
    ///
    /// Proportional to the new stops, not to the stops before `first`.
    ///
    /// # Errors
    ///
    /// As [`Self::new`].
    pub fn for_new_stops<P: GraphTileProvider, C: Costing>(
        provider: P,
        costing: C,
        snaps: Arc<StopSnaps>,
        first: usize,
    ) -> Result<Self, WalkError> {
        let mut graph = LazyGraph::numbering_only(provider, costing);
        let stops = first.min(snaps.stop_count())..snaps.stop_count();
        Self::build(&mut graph, snaps, stops)
    }

    /// Attaches the stops of `stops`, by number, of `snaps` to the street network.
    pub(crate) fn build<P: GraphTileProvider, C: Costing>(
        graph: &mut LazyGraph<P, C>,
        snaps: Arc<StopSnaps>,
        stops: Range<usize>,
    ) -> Result<Self, WalkError> {
        let mut found: Vec<Found> = Vec::new();
        let mut attached_stops = 0_usize;
        for stop in stops {
            // Keys are graph IDs, so dense numbers are only needed for one stop at a time;
            // forgetting them keeps a planet of stops under the dense numbering's limit.
            if stop.is_multiple_of(4096) {
                graph.forget_tiles();
            }
            let stop_u = u32::try_from(stop).map_err(|_| WalkError::TooLarge)?;
            let Some(point) = snaps.point(StopId::new(stop_u)) else {
                continue;
            };
            // A snap's tile can be absent: an offline area holds only part of the network,
            // and a stop outside it is unreachable, exactly as if it had no snap.
            let Some(build) = graph.build_id_of(point.edge)? else {
                continue;
            };
            if build != snaps.build_id() {
                return Err(WalkError::BuildMismatch {
                    snaps: snaps.build_id(),
                    tiles: build,
                });
            }
            let Some(description) = graph.describe_edge(point.edge)? else {
                continue;
            };
            let order = u32::try_from(found.len()).map_err(|_| WalkError::TooLarge)?;
            found.push(Found::new(
                point.edge,
                order,
                stop_u,
                point.percent_along,
                SIDE_ALONG,
            ));
            found.push(Found::new(
                description.opposing_id,
                order + 1,
                stop_u,
                1.0 - point.percent_along,
                SIDE_OPPOSING,
            ));
            attached_stops += 1;
        }
        let bytes = encode(&snaps, attached_stops, found)?;
        Self::from_bytes(Bytes::Owned(bytes), snaps, None).map_err(|_| WalkError::TooLarge)
    }

    /// Checks a file's or a buffer's header against `snaps` (and `key`, for a file),
    /// and lays out its sections.
    fn from_bytes(
        bytes: Bytes,
        snaps: Arc<StopSnaps>,
        key: Option<&TableKey>,
    ) -> Result<Self, AttachmentsFileError> {
        let data = bytes.get();
        let (header, _) = Header::ref_from_prefix(data)
            .map_err(|_| AttachmentsFileError::Invalid("the file is shorter than its header"))?;
        if header.magic != ATTACHMENTS_MAGIC {
            return Err(AttachmentsFileError::Invalid("the magic bytes are wrong"));
        }
        if key.is_some_and(|key| &header.key != key) {
            return Err(AttachmentsFileError::KeyMismatch);
        }
        if header.build_id.get() != u32::from(snaps.build_id().value()) {
            return Err(AttachmentsFileError::OtherSnaps(
                "they are of another street build",
            ));
        }
        if header.stop_count.get() as usize != snaps.stop_count() {
            return Err(AttachmentsFileError::OtherSnaps(
                "they cover another number of stops",
            ));
        }
        let entries = header.entry_count.get() as usize;
        let edges = header.edge_count.get() as usize;
        let (sections, end) = Sections::lay_out(header.tile_count.get() as usize, edges, entries)
            .ok_or(AttachmentsFileError::Invalid("a section's size overflows"))?;
        if end != data.len() {
            return Err(AttachmentsFileError::Invalid(
                "the file's length doesn't match its header",
            ));
        }
        let attached_stops = header.attached_stops.get() as usize;
        let attachments = Self {
            snaps,
            bytes,
            sections,
            attached_stops,
        };
        if !ends_index(attachments.tile_ends(), edges)
            || !ends_index(attachments.edge_ends(), entries)
        {
            return Err(AttachmentsFileError::Invalid(
                "an offset array doesn't run from zero up to its section's length",
            ));
        }
        if attachments.distinct_stops()? != attached_stops {
            return Err(AttachmentsFileError::Invalid(
                "the attached stops differ from the stops of the entries",
            ));
        }
        Ok(attachments)
    }

    /// How many distinct stops the entries name.
    ///
    /// # Errors
    ///
    /// If an entry names a stop past the snaps' stop count.
    fn distinct_stops(&self) -> Result<usize, AttachmentsFileError> {
        let stop_count = self.snaps.stop_count();
        let mut seen = vec![0_u64; stop_count.div_ceil(64)];
        let mut distinct = 0;
        for stop in self.stops() {
            let stop = stop.get() as usize;
            if stop >= stop_count {
                return Err(AttachmentsFileError::Invalid(
                    "an entry names a stop past the snaps' stops",
                ));
            }
            let (word, bit) = (&mut seen[stop / 64], 1 << (stop % 64));
            if *word & bit == 0 {
                *word |= bit;
                distinct += 1;
            }
        }
        Ok(distinct)
    }

    /// The snaps these attachments were built from.
    pub fn snaps(&self) -> &Arc<StopSnaps> {
        &self.snaps
    }

    /// How many stops are attached: snapped, with their edge's tiles present.
    pub fn attached_stops(&self) -> usize {
        self.attached_stops
    }

    /// Heap bytes held: none for a mapped file, whose pages are the page cache's.
    pub fn bytes(&self) -> usize {
        match &self.bytes {
            Bytes::Owned(bytes) => bytes.capacity(),
            Bytes::Mapped(_) => 0,
        }
    }

    /// Writes these attachments as a file that [`Self::map_flat_file`] maps, under `key`.
    ///
    /// # Errors
    ///
    /// If the writer fails.
    pub fn write_flat(&self, writer: &mut impl Write, key: &TableKey) -> io::Result<()> {
        let data = self.bytes.get();
        let (header, body) = Header::read_from_prefix(data)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let header = Header {
            key: *key,
            ..header
        };
        writer.write_all(header.as_bytes())?;
        writer.write_all(body)
    }

    /// Maps attachments written by [`Self::write_flat`] for `snaps`.
    ///
    /// `key` must match what the file was written with; it should cover everything the
    /// attachments depend on (the snaps and the street tiles present), which this can't check.
    ///
    /// # Safety
    ///
    /// The file must not be modified while it is mapped; replace it by renaming over it.
    ///
    /// # Errors
    ///
    /// If the file can't be read, isn't attachments of this version, has another key,
    /// was made for snaps of another street build or stop count, or doesn't fit its header.
    pub unsafe fn map_flat(
        path: &Path,
        key: &TableKey,
        snaps: Arc<StopSnaps>,
    ) -> Result<Self, AttachmentsFileError> {
        let file = File::open(path)?;
        // SAFETY: passed on to the caller's promise.
        unsafe { Self::map_flat_file(&file, key, snaps) }
    }

    /// As [`Self::map_flat`], for a file already open for reading.
    ///
    /// The mapping is of the open file, not of whatever its path names later,
    /// so it is unaffected by the path being renamed over or unlinked.
    ///
    /// # Safety
    ///
    /// As [`Self::map_flat`].
    ///
    /// # Errors
    ///
    /// As [`Self::map_flat`].
    pub unsafe fn map_flat_file(
        file: &File,
        key: &TableKey,
        snaps: Arc<StopSnaps>,
    ) -> Result<Self, AttachmentsFileError> {
        // SAFETY: the caller promises the file doesn't change underneath this mapping.
        let map = unsafe { Mmap::map(file) }?;
        Self::from_bytes(Bytes::Mapped(map), snaps, Some(key))
    }

    fn section(&self, (start, end): (usize, usize)) -> &[u8] {
        self.bytes.get().get(start..end).unwrap_or(&[])
    }

    // The sections come from a validated header, so the casts succeed; a failure reads as empty.
    fn tiles(&self) -> &[U64] {
        <[U64]>::ref_from_bytes(self.section(self.sections.tiles)).unwrap_or(&[])
    }

    fn tile_ends(&self) -> &[U32] {
        <[U32]>::ref_from_bytes(self.section(self.sections.tile_ends)).unwrap_or(&[])
    }

    fn edges(&self) -> &[U32] {
        <[U32]>::ref_from_bytes(self.section(self.sections.edges)).unwrap_or(&[])
    }

    fn edge_ends(&self) -> &[U32] {
        <[U32]>::ref_from_bytes(self.section(self.sections.edge_ends)).unwrap_or(&[])
    }

    fn stops(&self) -> &[U32] {
        <[U32]>::ref_from_bytes(self.section(self.sections.stops)).unwrap_or(&[])
    }

    /// The entries of the stops attached to `edge`, as a range for [`Self::entry`].
    ///
    /// # Performance
    ///
    /// Two binary searches: over the tiles with attached edges, and within the edge's tile.
    pub(crate) fn entries_of(&self, edge: GraphId) -> Range<usize> {
        let tile = edge.tile_base_id().value();
        let Ok(at) = self.tiles().binary_search_by_key(&tile, |t| t.get()) else {
            return 0..0;
        };
        let Some(edges) = ends_range(self.tile_ends(), at) else {
            return 0..0;
        };
        let Some(in_tile) = self.edges().get(edges.clone()) else {
            return 0..0;
        };
        let Ok(feature) = u32::try_from(edge.feature_index()) else {
            return 0..0;
        };
        let Ok(found) = in_tile.binary_search_by_key(&feature, |e| e.get()) else {
            return 0..0;
        };
        ends_range(self.edge_ends(), edges.start + found).unwrap_or(0..0)
    }

    /// One entry, by its place in a range from [`Self::entries_of`].
    pub(crate) fn entry(&self, index: usize) -> Option<EdgeStop> {
        let stops = self.stops();
        let percents = <[F32]>::ref_from_bytes(self.section(self.sections.percents)).ok()?;
        let sides = self.section(self.sections.sides);
        Some(EdgeStop {
            stop: stops.get(index)?.get(),
            percent: percents.get(index)?.get(),
            side: *sides.get(index)?,
        })
    }

    /// Every attached edge with its stops, in the file's order, for tests.
    #[cfg(test)]
    pub(crate) fn all_entries(&self) -> Vec<(GraphId, Vec<EdgeStop>)> {
        let mut all = Vec::new();
        for (at, tile) in self.tiles().iter().enumerate() {
            let edges = ends_range(self.tile_ends(), at).expect("tile ends");
            for edge in edges {
                let feature = u64::from(self.edges()[edge].get());
                let id = GraphId::try_from_id(tile.get() | (feature << 25)).expect("an edge ID");
                let entries = ends_range(self.edge_ends(), edge).expect("edge ends");
                all.push((id, entries.filter_map(|i| self.entry(i)).collect()));
            }
        }
        all
    }
}

/// Whether `ends` offsets a section of `len` items: from zero, never decreasing, ending at `len`.
fn ends_index(ends: &[U32], len: usize) -> bool {
    ends.first().is_some_and(|end| end.get() == 0)
        && ends.last().is_some_and(|end| end.get() as usize == len)
        && ends.windows(2).all(|pair| pair[0].get() <= pair[1].get())
}

/// `ends[at]..ends[at + 1]`, if both are there.
fn ends_range(ends: &[U32], at: usize) -> Option<Range<usize>> {
    let start = ends.get(at)?.get() as usize;
    let end = ends.get(at.checked_add(1)?)?.get() as usize;
    Some(start..end.max(start))
}

/// One attachment found while building, with what orders it.
#[derive(Clone, Copy, Debug)]
struct Found {
    tile: u64,
    feature: u32,
    /// The order it was found in: a newer one of an edge comes first, as before files.
    order: u32,
    stop: u32,
    percent: f32,
    side: u8,
}

impl Found {
    fn new(edge: GraphId, order: u32, stop: u32, percent: f32, side: u8) -> Self {
        Self {
            tile: edge.tile_base_id().value(),
            // A feature index is 21 bits.
            feature: u32::try_from(edge.feature_index()).unwrap_or(u32::MAX),
            order,
            stop,
            percent,
            side,
        }
    }
}

/// Lays out attachments in the [module documentation](self)'s format, with a zero key.
fn encode(
    snaps: &StopSnaps,
    attached_stops: usize,
    mut found: Vec<Found>,
) -> Result<Vec<u8>, WalkError> {
    found.sort_unstable_by_key(|f| (f.tile, f.feature, Reverse(f.order)));
    let too_large = |_| WalkError::TooLarge;
    let mut tiles: Vec<U64> = Vec::new();
    let mut tile_ends: Vec<U32> = vec![U32::new(0)];
    let mut edges: Vec<U32> = Vec::new();
    let mut edge_ends: Vec<U32> = vec![U32::new(0)];
    for (index, f) in found.iter().enumerate() {
        let new_tile = tiles.last().is_none_or(|t| t.get() != f.tile);
        if new_tile {
            if !tiles.is_empty() {
                tile_ends.push(U32::new(u32::try_from(edges.len()).map_err(too_large)?));
            }
            tiles.push(U64::new(f.tile));
        }
        if new_tile || edges.last().is_none_or(|e| e.get() != f.feature) {
            if !edges.is_empty() {
                edge_ends.push(U32::new(u32::try_from(index).map_err(too_large)?));
            }
            edges.push(U32::new(f.feature));
        }
    }
    if !tiles.is_empty() {
        tile_ends.push(U32::new(u32::try_from(edges.len()).map_err(too_large)?));
        edge_ends.push(U32::new(u32::try_from(found.len()).map_err(too_large)?));
    }
    let count = |n: usize| u32::try_from(n).map(U32::new).map_err(too_large);
    let header = Header {
        magic: ATTACHMENTS_MAGIC,
        key: [0; 32],
        build_id: U32::new(u32::from(snaps.build_id().value())),
        stop_count: count(snaps.stop_count())?,
        attached_stops: count(attached_stops)?,
        tile_count: count(tiles.len())?,
        edge_count: count(edges.len())?,
        entry_count: count(found.len())?,
    };
    let (_, length) =
        Sections::lay_out(tiles.len(), edges.len(), found.len()).ok_or(WalkError::TooLarge)?;
    let mut bytes = Vec::with_capacity(length);
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(tiles.as_bytes());
    bytes.extend_from_slice(tile_ends.as_bytes());
    bytes.extend_from_slice(edges.as_bytes());
    bytes.extend_from_slice(edge_ends.as_bytes());
    for f in &found {
        bytes.extend_from_slice(U32::new(f.stop).as_bytes());
    }
    for f in &found {
        bytes.extend_from_slice(F32::new(f.percent).as_bytes());
    }
    bytes.extend(found.iter().map(|f| f.side));
    Ok(bytes)
}
