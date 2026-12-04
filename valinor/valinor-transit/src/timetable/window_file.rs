//! A [`BaseWindow`] as one file, written while it is built and memory-mapped to be read.
//!
//! A planet's window is about 12.5 GB, far more than a server's heap, so it lives in a file:
//! [`write_window_file`] writes each array as it grows, holding only bounded buffers,
//! and [`BaseWindow::map_window_file`] maps it. The arena and the stop-to-route index are read
//! straight from the mapping, in the same layout as a window on the heap, so the route scan is
//! the same code over the same bytes. The smaller per-stop and per-route tables, which every
//! snapshot copies anyway, are read onto the heap.
//!
//! # Layout
//!
//! A header of [`HEADER_BYTES`]: magic, key, an endianness mark, the day count and section
//! count, each section's offset and length in bytes, and the days. Then the sections, each
//! aligned to 64 bytes, in native byte order: the arena's times first, written in place as they
//! are produced, then the arena's other columns (spilled to scratch files while building, then
//! appended), and the other tables.
//!
//! Mapping checks the header, the key, the file's length, and every offset that the scan or a
//! lookup slices with, so a damaged file is refused rather than read out of bounds.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use memmap2::Mmap;
use thiserror::Error;

use crate::error::BuildError;
use crate::ids::{Seconds, ServiceDate, ServiceDay, StopId, Time};
use crate::timetable::arena::{Arena, ArenaBuilder, Block, BlockRef, Lane, SpillFiles};
use crate::timetable::builder::{WindowPart, lay_out};
use crate::timetable::column::{Column, Plain, as_bytes};
use crate::timetable::pairs::{FORBIDDEN_WALK, PairRule, TransferPair, TransferPairs};
use crate::timetable::window::{BaseWindow, RouteAttributes, RouteOccurrence, StopRouteIndex};

/// The first bytes of a window file.
pub const WINDOW_FILE_MAGIC: [u8; 8] = *b"VTWIN001";

/// What a window file was built from, so that a stale or foreign one is noticed.
pub type WindowKey = [u8; 32];

/// The bytes reserved for the header; the first section starts here.
const HEADER_BYTES: u64 = 4096;

/// Every section starts at a multiple of this.
const SECTION_ALIGN: u64 = 64;

/// Written in native byte order; it reads back the same only on a machine of the same order.
const ENDIAN_MARK: u32 = 0x0102_0304;

/// The sections, in file order.
#[derive(Debug, Clone, Copy)]
enum Section {
    Times,
    Blocks,
    Lanes,
    Rules,
    Trips,
    Stops,
    Directory,
    Attributes,
    RouteStops,
    MinChange,
    TransferTimes,
    StopAccess,
    PairFrom,
    PairTo,
    PairFloor,
    IndexOffsets,
    IndexEntries,
}

const SECTION_COUNT: usize = Section::IndexEntries as usize + 1;

/// [`SECTION_COUNT`], as the header holds it.
const SECTION_COUNT_U32: u32 = Section::IndexEntries as u32 + 1;

/// Why a window file couldn't be written or mapped.
#[derive(Debug, Error)]
pub enum WindowFileError {
    /// Reading or writing the file failed.
    #[error("read or write a window file: {0}")]
    Io(#[from] io::Error),
    /// The window couldn't be laid out.
    #[error("lay out a window file: {0}")]
    Build(#[from] BuildError),
    /// The file isn't a window file of this version, or its contents don't fit its header.
    #[error("read a window file: {0}")]
    Invalid(&'static str),
    /// The file was built from other timetables, feeds, or days.
    #[error("use a window file with a different key")]
    KeyMismatch,
}

/// Lays out the window [`crate::materialize_parts`] would, in `file`, which should be empty.
///
/// Columns are written as they grow: the arena's times straight into `file`, its other columns
/// to unnamed scratch files in `scratch` (on the same disk, ideally), which are then appended.
/// The heap holds bounded buffers, the routes' stop sequences, and the per-stop and per-route
/// tables, never the trips of the window. The caller syncs and publishes the file.
///
/// # Performance
///
/// As [`crate::materialize_parts`], plus writing the window once and copying all of it but the
/// times once more.
///
/// # Errors
///
/// As [`crate::materialize_parts`], or if a file can't be written.
pub fn write_window_file(
    parts: &[WindowPart<'_>],
    days: &[ServiceDay],
    file: &mut File,
    scratch: &Path,
    key: &WindowKey,
) -> Result<(), WindowFileError> {
    file.seek(SeekFrom::Start(HEADER_BYTES))?;
    let mut arena = ArenaBuilder::spilled(SpillFiles {
        times: file.try_clone()?,
        blocks: tempfile::tempfile_in(scratch)?,
        lanes: tempfile::tempfile_in(scratch)?,
        rules: tempfile::tempfile_in(scratch)?,
        trips: tempfile::tempfile_in(scratch)?,
    });
    let tables = lay_out(parts, days, &mut arena)?;
    let stop_count = tables.min_change.len();
    // Checked before anything more is written: mapping indexes them the same way.
    TransferPairs::new(stop_count, &tables.pairs)?;
    let index = StopRouteIndex::build(
        stop_count,
        tables
            .route_stops
            .iter()
            .enumerate()
            .map(|(route, &(start, length))| {
                (
                    route,
                    &arena.stops[start as usize..(start + length) as usize],
                )
            }),
    )?;

    let mut sections = [(0_u64, 0_u64); SECTION_COUNT];
    let (_, times_bytes) = arena.times.finish()?;
    sections[Section::Times as usize] = (HEADER_BYTES, times_bytes);
    let mut out = Appender {
        file,
        at: HEADER_BYTES + times_bytes,
        sections,
    };
    out.file.seek(SeekFrom::Start(out.at))?;
    out.copy(Section::Blocks, arena.blocks.finish()?)?;
    out.copy(Section::Lanes, arena.lanes.finish()?)?;
    out.copy(Section::Rules, arena.rules.finish()?)?;
    out.copy(Section::Trips, arena.trips.finish()?)?;
    out.write(Section::Stops, as_bytes(&arena.stops))?;
    let directory: Vec<u32> = tables.directory.iter().map(|entry| entry.block).collect();
    out.write(Section::Directory, as_bytes(&directory))?;
    let attributes: Vec<u8> = tables.attributes.iter().map(|a| a.0).collect();
    out.write(Section::Attributes, &attributes)?;
    let route_stops: Vec<u32> = tables
        .route_stops
        .iter()
        .flat_map(|&(start, length)| [start, length])
        .collect();
    out.write(Section::RouteStops, as_bytes(&route_stops))?;
    out.write(Section::MinChange, as_bytes(&tables.min_change))?;
    out.write(Section::TransferTimes, as_bytes(&tables.transfer_times))?;
    let access: Vec<u8> = tables.stop_access.iter().map(|&a| u8::from(a)).collect();
    out.write(Section::StopAccess, &access)?;
    let from: Vec<u32> = tables.pairs.iter().map(|p| p.from.into_inner()).collect();
    let to: Vec<u32> = tables.pairs.iter().map(|p| p.to.into_inner()).collect();
    let floor: Vec<i32> = tables
        .pairs
        .iter()
        .map(|p| match p.rule {
            PairRule::Floor(seconds) => seconds.as_i32(),
            PairRule::Forbidden => FORBIDDEN_WALK,
        })
        .collect();
    out.write(Section::PairFrom, as_bytes(&from))?;
    out.write(Section::PairTo, as_bytes(&to))?;
    out.write(Section::PairFloor, as_bytes(&floor))?;
    out.write(Section::IndexOffsets, as_bytes(&index.offsets))?;
    out.write(Section::IndexEntries, as_bytes(&index.entries))?;

    let header = header_bytes(key, days, &out.sections)?;
    out.file.seek(SeekFrom::Start(0))?;
    out.file.write_all(&header)?;
    out.file.flush()?;
    Ok(())
}

/// Appends aligned sections to a window file and records where each went.
struct Appender<'a> {
    file: &'a mut File,
    at: u64,
    sections: [(u64, u64); SECTION_COUNT],
}

impl Appender<'_> {
    fn align(&mut self) -> io::Result<()> {
        let padding = self.at.next_multiple_of(SECTION_ALIGN) - self.at;
        if padding > 0 {
            let zeros = [0_u8; 64];
            self.file.write_all(
                zeros
                    .get(..usize::try_from(padding).unwrap_or(0))
                    .unwrap_or(&zeros),
            )?;
            self.at += padding;
        }
        Ok(())
    }

    fn write(&mut self, section: Section, bytes: &[u8]) -> io::Result<()> {
        self.align()?;
        self.file.write_all(bytes)?;
        let length = bytes.len() as u64;
        self.sections[section as usize] = (self.at, length);
        self.at += length;
        Ok(())
    }

    fn copy(&mut self, section: Section, (mut from, length): (File, u64)) -> io::Result<()> {
        self.align()?;
        let copied = io::copy(&mut from, self.file)?;
        if copied != length {
            return Err(io::Error::other("a scratch file was cut short"));
        }
        self.sections[section as usize] = (self.at, length);
        self.at += length;
        Ok(())
    }
}

fn header_bytes(
    key: &WindowKey,
    days: &[ServiceDay],
    sections: &[(u64, u64); SECTION_COUNT],
) -> Result<Vec<u8>, WindowFileError> {
    let mut header = Vec::with_capacity(usize::try_from(HEADER_BYTES).unwrap_or(4096));
    header.extend_from_slice(&WINDOW_FILE_MAGIC);
    header.extend_from_slice(key);
    header.extend_from_slice(&ENDIAN_MARK.to_ne_bytes());
    let day_count = u32::try_from(days.len()).map_err(|_| BuildError::TooManyDays(days.len()))?;
    header.extend_from_slice(&day_count.to_ne_bytes());
    header.extend_from_slice(&SECTION_COUNT_U32.to_ne_bytes());
    header.extend_from_slice(&0_u32.to_ne_bytes());
    for &(offset, length) in sections {
        header.extend_from_slice(&offset.to_ne_bytes());
        header.extend_from_slice(&length.to_ne_bytes());
    }
    for day in days {
        header.extend_from_slice(&day.date.into_inner().to_ne_bytes());
        header.extend_from_slice(&day.offset.into_inner().to_ne_bytes());
    }
    if header.len() as u64 > HEADER_BYTES {
        return Err(BuildError::TooManyDays(days.len()).into());
    }
    Ok(header)
}

/// Reads native-order integers from the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], WindowFileError> {
        let (head, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(WindowFileError::Invalid("the header is cut short"))?;
        self.0 = rest;
        Ok(*head)
    }

    fn u32(&mut self) -> Result<u32, WindowFileError> {
        Ok(u32::from_ne_bytes(self.take()?))
    }

    fn u64(&mut self) -> Result<u64, WindowFileError> {
        Ok(u64::from_ne_bytes(self.take()?))
    }

    fn days(&mut self, count: usize) -> Result<Vec<ServiceDay>, WindowFileError> {
        if count == 0 || count > usize::from(u8::MAX) {
            return Err(WindowFileError::Invalid("the day count is out of range"));
        }
        let mut days = Vec::with_capacity(count);
        for _ in 0..count {
            let date = ServiceDate::new(self.u32()?);
            let offset = Time::try_new(i32::from_ne_bytes(self.take()?))
                .map_err(|_| WindowFileError::Invalid("a day's offset is out of range"))?;
            days.push(ServiceDay { date, offset });
        }
        Ok(days)
    }
}

/// A mapped window file's sections.
struct Mapped {
    map: Arc<Mmap>,
    sections: [(usize, usize); SECTION_COUNT],
}

impl Mapped {
    fn column<T: Plain>(&self, section: Section) -> Result<Column<T>, WindowFileError> {
        let (start, length) = self.sections[section as usize];
        Column::mapped(&self.map, start, length).ok_or(WindowFileError::Invalid(
            "a section is out of bounds, misaligned, or not whole values",
        ))
    }

    /// A section copied onto the heap.
    fn copied<T: Plain>(&self, section: Section) -> Result<Vec<T>, WindowFileError> {
        Ok(self.column::<T>(section)?.to_vec())
    }
}

impl BaseWindow {
    /// Maps a window file written by [`write_window_file`] with `key`, and checks it.
    ///
    /// The mapping is of the open file, so it stays valid if the path is renamed over or
    /// removed.
    ///
    /// # Safety
    ///
    /// The file must not be modified while the window, or anything sharing it, exists.
    /// Replace a window file by renaming over it.
    ///
    /// # Performance
    ///
    /// Reads every block, lane, and stop sequence once to check their offsets, but no times.
    ///
    /// # Errors
    ///
    /// If the file can't be read, isn't a window file of this version and byte order,
    /// has another key, or its contents don't fit its header.
    pub unsafe fn map_window_file(file: &File, key: &WindowKey) -> Result<Self, WindowFileError> {
        // SAFETY: the caller promises the file doesn't change underneath this mapping.
        let map = Arc::new(unsafe { Mmap::map(file) }?);
        let mut header = Reader(&map);
        if header.take::<8>()? != WINDOW_FILE_MAGIC {
            return Err(WindowFileError::Invalid("the magic bytes are wrong"));
        }
        if &header.take::<32>()? != key {
            return Err(WindowFileError::KeyMismatch);
        }
        if header.u32()? != ENDIAN_MARK {
            return Err(WindowFileError::Invalid(
                "the file is of another byte order",
            ));
        }
        let day_count = header.u32()? as usize;
        if header.u32()? as usize != SECTION_COUNT {
            return Err(WindowFileError::Invalid("the section count is wrong"));
        }
        header.u32()?;
        let mut sections = [(0_usize, 0_usize); SECTION_COUNT];
        let mut end = 0_usize;
        for section in &mut sections {
            let offset = usize::try_from(header.u64()?);
            let length = usize::try_from(header.u64()?);
            let (Ok(offset), Ok(length)) = (offset, length) else {
                return Err(WindowFileError::Invalid("a section is too large"));
            };
            end = end.max(
                offset
                    .checked_add(length)
                    .ok_or(WindowFileError::Invalid("a section is too large"))?,
            );
            *section = (offset, length);
        }
        if end != map.len() {
            return Err(WindowFileError::Invalid(
                "the file's length doesn't match its header",
            ));
        }
        let days = header.days(day_count)?;

        let mapped = Mapped { map, sections };
        let arena = Arena {
            blocks: mapped.column(Section::Blocks)?,
            lanes: mapped.column(Section::Lanes)?,
            times: mapped.column(Section::Times)?,
            stops: mapped.column(Section::Stops)?,
            rules: mapped.column(Section::Rules)?,
            trips: mapped.column(Section::Trips)?,
        };
        let directory = mapped
            .column::<u32>(Section::Directory)?
            .iter()
            .map(|&block| BlockRef { arena: 0, block })
            .collect();
        let attributes = mapped
            .column::<u8>(Section::Attributes)?
            .iter()
            .map(|&bits| RouteAttributes(bits))
            .collect();
        let route_stops = mapped
            .column::<u32>(Section::RouteStops)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[start, length]| (start, length))
            .collect();
        let min_change: Vec<i32> = mapped.copied(Section::MinChange)?;
        let transfer_times = mapped.copied(Section::TransferTimes)?;
        let stop_access = mapped
            .column::<u8>(Section::StopAccess)?
            .iter()
            .map(|&byte| byte != 0)
            .collect();
        let pairs = pairs_of(
            &mapped.column(Section::PairFrom)?,
            &mapped.column(Section::PairTo)?,
            &mapped.column(Section::PairFloor)?,
        )?;
        let pairs = TransferPairs::new(min_change.len(), &pairs)
            .map_err(|_| WindowFileError::Invalid("a transfer rule is out of range"))?;
        let index = StopRouteIndex {
            offsets: mapped.column(Section::IndexOffsets)?,
            entries: mapped.column(Section::IndexEntries)?,
        };
        let window = Self::new(
            arena,
            directory,
            attributes,
            route_stops,
            min_change,
            transfer_times,
            pairs,
            stop_access,
            index,
            days,
        );
        window.check().map_err(WindowFileError::Invalid)?;
        Ok(window)
    }

    /// Checks every offset the scan and lookups slice with, so a damaged file can't panic.
    fn check(&self) -> Result<(), &'static str> {
        let stop_count = self.min_change.len();
        let route_count = self.attributes.len();
        let day_count = self.days.len();
        if self.transfer_times.len() != stop_count || self.stop_access.len() != stop_count {
            return Err("the per-stop tables differ in length");
        }
        if self.route_stops.len() != route_count || self.directory.len() != route_count * day_count
        {
            return Err("the per-route tables differ in length");
        }
        let arena = &self.arena;
        if arena.lanes.len() >= 1 << 31 {
            return Err("there are too many lanes");
        }
        let within = |start: u32, count: u64, len: usize| u64::from(start) + count <= len as u64;
        if arena
            .blocks
            .first()
            .is_none_or(|block| block.lane_count != 0)
        {
            return Err("the first block isn't the empty block");
        }
        for block in arena.blocks.iter() {
            if !within(
                block.lanes_start,
                block.lane_count.into(),
                arena.lanes.len(),
            ) {
                return Err("a block's lanes are out of bounds");
            }
        }
        for lane in arena.lanes.iter() {
            let stops = u64::from(lane.stop_count);
            // A damaged lane's counts can overflow even a `u64`.
            let Some(times) = (u64::from(lane.trip_count) + 2)
                .checked_mul(stops)
                .and_then(|cells| cells.checked_mul(2))
            else {
                return Err("a lane is out of bounds");
            };
            if lane.route.index() >= route_count
                || lane.day.index() >= day_count
                || !within(lane.stops_start, stops, arena.stops.len())
                || !within(lane.rules_start, stops, arena.rules.len())
                || !within(lane.trips_start, lane.trip_count.into(), arena.trips.len())
                || !within(lane.times_start, times, arena.times.len())
            {
                return Err("a lane is out of bounds");
            }
        }
        if self
            .directory
            .iter()
            .any(|entry| entry.block as usize >= arena.blocks.len())
        {
            return Err("a directory entry names a block out of bounds");
        }
        if self
            .route_stops
            .iter()
            .any(|&(start, length)| !within(start, length.into(), arena.stops.len()))
        {
            return Err("a route's stops are out of bounds");
        }
        if arena.stops.iter().any(|stop| stop.index() >= stop_count) {
            return Err("a route names a stop out of bounds");
        }
        let offsets = &self.index.offsets;
        let entries = &self.index.entries;
        if offsets.len() != stop_count + 1
            || offsets.first() != Some(&0)
            || offsets.last().map(|&last| last as usize) != Some(entries.len())
            || offsets.windows(2).any(|pair| pair[0] > pair[1])
        {
            return Err("the stop index's offsets don't fit");
        }
        if entries.iter().any(|entry| {
            self.route_stops
                .get(entry.route as usize)
                .is_none_or(|&(_, length)| entry.position >= length)
        }) {
            return Err("the stop index names a route position out of bounds");
        }
        Ok(())
    }
}

fn pairs_of(from: &[u32], to: &[u32], floor: &[i32]) -> Result<Vec<TransferPair>, WindowFileError> {
    if from.len() != to.len() || from.len() != floor.len() {
        return Err(WindowFileError::Invalid(
            "the transfer rules' columns differ in length",
        ));
    }
    from.iter()
        .zip(to)
        .zip(floor)
        .map(|((&from, &to), &floor)| {
            let rule = if floor == FORBIDDEN_WALK {
                PairRule::Forbidden
            } else {
                let seconds = u32::try_from(floor)
                    .ok()
                    .and_then(|floor| Seconds::try_new(floor).ok())
                    .ok_or(WindowFileError::Invalid("a transfer rule is out of range"))?;
                PairRule::Floor(seconds)
            };
            Ok(TransferPair {
                from: StopId::new(from),
                to: StopId::new(to),
                rule,
            })
        })
        .collect()
}

// The layouts a window file holds as they are in memory; a change here changes the format.
const _: () = {
    assert!(size_of::<Lane>() == 32);
    assert!(size_of::<Block>() == 16);
    assert!(size_of::<RouteOccurrence>() == 8);
    assert!(size_of::<StopId>() == 4);
};

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;
    use crate::ids::{RouteId, Seconds, TripId};
    use crate::timetable::builder::{StopTime, Timetable, TimetableBuilder};
    use crate::timetable::lanes::StopRules;
    use crate::timetable::materialize_parts;

    fn t(seconds: i32) -> Time {
        Time::try_new(seconds).expect("in range")
    }

    fn secs(seconds: u32) -> Seconds {
        Seconds::try_new(seconds).expect("in range")
    }

    fn at(time: i32) -> StopTime {
        StopTime {
            arrival: t(time),
            departure: t(time + 30),
            rules: StopRules::REGULAR,
        }
    }

    /// A timetable with something in every table: several routes, overtaking trips, a
    /// transfer rule of each kind, a stop without changes, and one a wheelchair can't use.
    fn timetable(first_departure: i32) -> Timetable {
        let mut builder = TimetableBuilder::new();
        let stops: Vec<_> = (0..5)
            .map(|i| builder.add_stop(secs(60 + i)).expect("stop"))
            .collect();
        builder.forbid_change_at(stops[1]).expect("rule");
        builder.mark_stop_inaccessible(stops[2]).expect("rule");
        builder
            .add_transfer_pair(stops[0], stops[3], PairRule::Floor(secs(300)))
            .expect("pair");
        builder
            .add_transfer_pair(stops[3], stops[4], PairRule::Forbidden)
            .expect("pair");
        let daily = builder
            .add_service([
                ServiceDate::new(10),
                ServiceDate::new(11),
                ServiceDate::new(12),
            ])
            .expect("service");
        let weekend = builder
            .add_service([ServiceDate::new(11)])
            .expect("service");
        let line = builder
            .add_pattern(&stops[..4], RouteAttributes::BIKES_ALLOWED)
            .expect("pattern");
        let branch = builder
            .add_pattern(&[stops[4], stops[2], stops[0]], RouteAttributes::NONE)
            .expect("pattern");
        for (n, start) in [0, 900, 1800].into_iter().enumerate() {
            let s = first_departure + start;
            builder
                .add_trip(
                    line,
                    TripId::new(u32::try_from(n).expect("small")),
                    daily,
                    vec![at(s), at(s + 300), at(s + 600), at(s + 900)],
                )
                .expect("trip");
        }
        // Overtakes the first trip, so the route has two lanes.
        builder
            .add_trip(
                line,
                TripId::new(7),
                weekend,
                vec![
                    at(first_departure + 60),
                    at(first_departure + 200),
                    at(first_departure + 400),
                    at(first_departure + 500),
                ],
            )
            .expect("trip");
        builder
            .add_trip(
                branch,
                TripId::new(8),
                daily,
                vec![
                    at(first_departure),
                    at(first_departure + 400),
                    at(first_departure + 800),
                ],
            )
            .expect("trip");
        builder.build().expect("build")
    }

    fn days() -> Vec<ServiceDay> {
        (0..3)
            .map(|i| ServiceDay {
                date: ServiceDate::new(10 + i),
                offset: t(86_400 * i32::try_from(i).expect("small")),
            })
            .collect()
    }

    /// Two parts on different clocks, the second missing a day, as feeds in two time zones.
    fn with_parts<R>(f: impl FnOnce(&[WindowPart<'_>], &[ServiceDay]) -> R) -> R {
        let first = timetable(8 * 3600);
        let second = timetable(6 * 3600);
        let first_offsets = [Some(t(0)), Some(t(86_400)), Some(t(172_800))];
        let second_offsets = [Some(t(9 * 3600)), Some(t(86_400 + 9 * 3600)), None];
        let parts = [
            WindowPart {
                timetable: &first,
                first_trip: 0,
                day_offsets: &first_offsets,
            },
            WindowPart {
                timetable: &second,
                first_trip: 100,
                day_offsets: &second_offsets,
            },
        ];
        f(&parts, &days())
    }

    fn write(key: &WindowKey) -> (tempfile::TempDir, File) {
        let dir = tempfile::tempdir().expect("directory");
        let mut file = tempfile::tempfile_in(dir.path()).expect("file");
        with_parts(|parts, days| write_window_file(parts, days, &mut file, dir.path(), key))
            .expect("written");
        (dir, file)
    }

    fn assert_same(heap: &BaseWindow, mapped: &BaseWindow) {
        let (a, b) = (&heap.arena, &mapped.arena);
        assert_eq!(as_bytes(&a.blocks), as_bytes(&b.blocks));
        assert_eq!(as_bytes(&a.lanes), as_bytes(&b.lanes));
        assert_eq!(&*a.times, &*b.times);
        assert_eq!(&*a.stops, &*b.stops);
        assert_eq!(&*a.rules, &*b.rules);
        assert_eq!(&*a.trips, &*b.trips);
        assert_eq!(heap.directory, mapped.directory);
        assert_eq!(heap.attributes, mapped.attributes);
        assert_eq!(heap.route_stops, mapped.route_stops);
        assert_eq!(heap.min_change, mapped.min_change);
        assert_eq!(heap.transfer_times, mapped.transfer_times);
        assert_eq!(heap.stop_access, mapped.stop_access);
        assert_eq!(&*heap.index.offsets, &*mapped.index.offsets);
        assert_eq!(&*heap.index.entries, &*mapped.index.entries);
        assert_eq!(heap.days, mapped.days);
        for stop in 0..heap.stop_count() {
            for direction in [crate::Direction::Forward, crate::Direction::Backward] {
                let seed = StopId::new(u32::try_from(stop).expect("small"));
                assert_eq!(
                    heap.pairs.of_seed(seed, direction),
                    mapped.pairs.of_seed(seed, direction)
                );
            }
        }
    }

    #[test]
    fn a_mapped_window_is_the_window_on_the_heap() {
        let key = [7; 32];
        let (_dir, file) = write(&key);
        // SAFETY: the file is this test's own and nothing else writes it.
        let mapped = unsafe { BaseWindow::map_window_file(&file, &key) }.expect("maps");
        let heap = with_parts(materialize_parts).expect("materializes");
        assert!(heap.pairs.has_rows());
        assert!(heap.arena.blocks.iter().any(|block| block.lane_count >= 2));
        assert_same(&heap, &mapped);
        assert_eq!(
            mapped.lane_trips_for_test(RouteId::new(2), crate::DaySlot::new(0)),
            heap.lane_trips_for_test(RouteId::new(2), crate::DaySlot::new(0))
        );
        assert_eq!(mapped.arena.usage(), heap.arena.usage());
    }

    #[test]
    fn another_key_is_refused() {
        let (_dir, file) = write(&[7; 32]);
        // SAFETY: as above.
        let error = unsafe { BaseWindow::map_window_file(&file, &[8; 32]) }.expect_err("refused");
        assert!(matches!(error, WindowFileError::KeyMismatch), "{error}");
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let key = [7; 32];
        let (dir, mut file) = write(&key);
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(0)).expect("rewind");
        file.read_to_end(&mut bytes).expect("read");
        let damaged = |bytes: &[u8]| {
            let mut copy = tempfile::tempfile_in(dir.path()).expect("file");
            copy.write_all(bytes).expect("write");
            // SAFETY: as above.
            unsafe { BaseWindow::map_window_file(&copy, &key) }
        };
        // Cut short.
        let error = damaged(&bytes[..bytes.len() - 4]).expect_err("refused");
        assert!(matches!(error, WindowFileError::Invalid(_)), "{error}");
        let section = |s: Section| {
            let at = 8 + 32 + 16 + 16 * s as usize;
            let offset = u64::from_ne_bytes(bytes[at..at + 8].try_into().expect("eight"));
            usize::try_from(offset).expect("fits")
        };
        // A lane pointing past the times: its first field is where its grid starts.
        let mut bad = bytes.clone();
        let lane = section(Section::Lanes);
        bad[lane..lane + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
        let error = damaged(&bad).expect_err("refused");
        assert!(
            matches!(error, WindowFileError::Invalid("a lane is out of bounds")),
            "{error}"
        );
        // A lane whose time grid is too large to count: its stop and trip counts follow its
        // four starts.
        let mut bad = bytes.clone();
        bad[lane + 16..lane + 20].copy_from_slice(&u32::MAX.to_ne_bytes());
        bad[lane + 20..lane + 24].copy_from_slice(&u32::MAX.to_ne_bytes());
        let error = damaged(&bad).expect_err("refused");
        assert!(
            matches!(error, WindowFileError::Invalid("a lane is out of bounds")),
            "{error}"
        );
        // A route naming a stop past the window's.
        let mut bad = bytes.clone();
        let stops = section(Section::Stops);
        bad[stops..stops + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
        let error = damaged(&bad).expect_err("refused");
        assert!(matches!(error, WindowFileError::Invalid(_)), "{error}");
        // The untouched bytes still map.
        assert!(damaged(&bytes).is_ok());
    }
}
