//! The block layout read by the route scan.
//!
//! Base and overlay service use this one layout and are scanned by the same code.
//!
//! A lane's times are one contiguous, trip-major grid of `i32`s:
//! `[arrival, departure]` per stop position, one row per trip,
//! with a sentinel row at each end (all `-INFINITY`, then all `+INFINITY`).
//! "No trip yet" is simply the sentinel row at the far end for the direction being searched,
//! so the scan reads a time unconditionally,
//! and an unreachable sentinel time never improves anything.
//! Scanning along a boarded trip is a sequential read of one row;
//! looking for an earlier trip reads the previous row.
//! Nothing in the scan looks at a trip's calendar or identity.

use std::fs::File;

use crate::error::BuildError;
use crate::ids::{DaySlot, RouteId, StopId, TripId};
use crate::timetable::column::{Column, Plain, Sink, Spill};
use crate::timetable::lanes::{RULE_WHEELCHAIR_SHIFT, ResolvedBlock, ResolvedLane};

/// A clock value beyond every real time: an unreachable label.
///
/// It is above [`crate::TIME_LIMIT`] plus [`crate::SECONDS_LIMIT`],
/// and adding a [`crate::SECONDS_LIMIT`] duration to it can't overflow `i32`.
pub(crate) const INFINITY: i32 = 1 << 30;

/// One lane of a route on one day, in an arena.
///
/// Laid out in a fixed order, so that a window file can hold it as it is in memory.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub(crate) struct Lane {
    /// Start of the time grid, including the leading sentinel row.
    pub(crate) times_start: u32,
    /// Start of the stop sequence; shared by all lanes of the route.
    pub(crate) stops_start: u32,
    /// Start of the per-position rules.
    pub(crate) rules_start: u32,
    /// Start of the trip identifiers, one per real row.
    pub(crate) trips_start: u32,
    /// How many stop positions the route has.
    pub(crate) stop_count: u32,
    /// How many real trip rows there are (excluding the sentinels).
    pub(crate) trip_count: u32,
    /// The route this lane belongs to.
    pub(crate) route: RouteId,
    /// The service day this lane's trips run on.
    pub(crate) day: DaySlot,
    /// Zero: the padding a `Lane` would have anyway, as a field so that every byte is written.
    pub(crate) padding: [u8; 3],
}

// SAFETY: `repr(C)` with every byte a field (the padding is `padding`), all of them integers or
// `repr(transparent)` integers without validation, so any bit pattern is valid.
unsafe impl Plain for Lane {}

/// One route on one day: a run of lanes.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub(crate) struct Block {
    pub(crate) lanes_start: u32,
    pub(crate) lane_count: u32,
    /// The earliest arrival anywhere in the block.
    pub(crate) earliest_arrival: i32,
    /// The latest departure anywhere in the block.
    pub(crate) latest_departure: i32,
}

// SAFETY: `repr(C)` of four 32-bit integers, so no padding, and any bit pattern is valid.
unsafe impl Plain for Block {}

impl Block {
    /// A block with no lanes, which every search prunes without touching any time.
    const EMPTY: Self = Self {
        lanes_start: 0,
        lane_count: 0,
        earliest_arrival: INFINITY,
        latest_departure: -INFINITY,
    };
}

/// Where a route's block for a day lives.
///
/// Stored flat, by `(route, day)`.
/// `arena` indexes the snapshot's `[base, overlay]` pair,
/// so choosing the arena costs an array index rather than a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockRef {
    pub(crate) arena: u8,
    pub(crate) block: u32,
}

impl BlockRef {
    /// The empty block that every arena keeps at index zero.
    pub(crate) const EMPTY: Self = Self { arena: 0, block: 0 };
}

/// How much an arena holds, for reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArenaUsage {
    /// Route-and-day blocks, not counting the empty block every arena starts with.
    pub blocks: usize,
    /// Lanes across those blocks.
    pub lanes: usize,
    /// Trip rows across those lanes.
    pub trips: usize,
    /// Bytes of block, lane, time, stop, rule, and trip storage.
    pub bytes: usize,
}

/// A flat store of blocks: the base window has one, and an overlay has one.
///
/// Its columns are on the heap, or sections of a mapped window file; the scan can't tell.
#[derive(Debug)]
pub(crate) struct Arena {
    pub(crate) blocks: Column<Block>,
    pub(crate) lanes: Column<Lane>,
    pub(crate) times: Column<i32>,
    pub(crate) stops: Column<StopId>,
    pub(crate) rules: Column<u8>,
    pub(crate) trips: Column<TripId>,
}

impl Arena {
    /// An arena holding only the empty block.
    pub(crate) fn new() -> Self {
        ArenaBuilder::<OnHeap>::new().finish()
    }

    /// How much this arena holds.
    pub(crate) fn usage(&self) -> ArenaUsage {
        ArenaUsage {
            blocks: self.blocks.len().saturating_sub(1),
            lanes: self.lanes.len(),
            trips: self.trips.len(),
            bytes: size_of_val(&*self.blocks)
                + size_of_val(&*self.lanes)
                + size_of_val(&*self.times)
                + size_of_val(&*self.stops)
                + size_of_val(&*self.rules)
                + size_of_val(&*self.trips),
        }
    }

    /// The contiguous time grid of a lane, including both sentinel rows.
    #[inline]
    pub(crate) fn lane_times(&self, lane: &Lane) -> &[i32] {
        let rows = lane.trip_count as usize + 2;
        let len = rows * lane.stop_count as usize * 2;
        &self.times[lane.times_start as usize..][..len]
    }

    /// The stop sequence of a lane.
    #[inline]
    pub(crate) fn lane_stops(&self, lane: &Lane) -> &[StopId] {
        &self.stops[lane.stops_start as usize..][..lane.stop_count as usize]
    }

    /// The per-position rule flags of a lane.
    #[inline]
    pub(crate) fn lane_rules(&self, lane: &Lane) -> &[u8] {
        &self.rules[lane.rules_start as usize..][..lane.stop_count as usize]
    }
}

/// Where an [`ArenaBuilder`] writes its columns.
pub(crate) trait ArenaStore {
    /// One column being written.
    type Sink<T: Plain>: Sink<T>;
}

/// Columns in `Vec`s: an overlay's arena, or a window on the heap.
pub(crate) struct OnHeap;

impl ArenaStore for OnHeap {
    type Sink<T: Plain> = Vec<T>;
}

/// Columns written to files as they grow: a window file being built.
pub(crate) struct Spilled;

impl ArenaStore for Spilled {
    type Sink<T: Plain> = Spill<T>;
}

/// An arena being laid out, block by block.
///
/// Stop sequences are kept on the heap whatever the store, since lanes read them back; they are
/// a route's worth each, not a day's.
pub(crate) struct ArenaBuilder<K: ArenaStore> {
    pub(crate) blocks: K::Sink<Block>,
    pub(crate) lanes: K::Sink<Lane>,
    pub(crate) times: K::Sink<i32>,
    pub(crate) stops: Vec<StopId>,
    pub(crate) rules: K::Sink<u8>,
    pub(crate) trips: K::Sink<TripId>,
}

impl<K: ArenaStore> core::fmt::Debug for ArenaBuilder<K> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ArenaBuilder")
            .field("blocks", &self.blocks.len())
            .field("lanes", &self.lanes.len())
            .field("times", &self.times.len())
            .finish_non_exhaustive()
    }
}

impl ArenaBuilder<OnHeap> {
    /// An arena on the heap holding only the empty block.
    pub(crate) fn new() -> Self {
        Self {
            blocks: vec![Block::EMPTY],
            lanes: Vec::new(),
            times: Vec::new(),
            stops: Vec::new(),
            rules: Vec::new(),
            trips: Vec::new(),
        }
    }

    /// The finished arena.
    pub(crate) fn finish(self) -> Arena {
        Arena {
            blocks: self.blocks.into(),
            lanes: self.lanes.into(),
            times: self.times.into(),
            stops: self.stops.into(),
            rules: self.rules.into(),
            trips: self.trips.into(),
        }
    }
}

/// The files a [`Spilled`] arena writes its columns to, each from its current position.
pub(crate) struct SpillFiles {
    pub(crate) blocks: File,
    pub(crate) lanes: File,
    pub(crate) times: File,
    pub(crate) rules: File,
    pub(crate) trips: File,
}

impl ArenaBuilder<Spilled> {
    /// An arena written to `files`, holding only the empty block so far.
    pub(crate) fn spilled(files: SpillFiles) -> Self {
        let mut blocks = Spill::new(files.blocks);
        blocks.push(Block::EMPTY);
        Self {
            blocks,
            lanes: Spill::new(files.lanes),
            times: Spill::new(files.times),
            stops: Vec::new(),
            rules: Spill::new(files.rules),
            trips: Spill::new(files.trips),
        }
    }
}

impl<K: ArenaStore> ArenaBuilder<K> {
    /// Appends the stop sequence of a route, returning its start.
    pub(crate) fn push_stops(&mut self, stops: &[StopId]) -> Result<u32, BuildError> {
        let start = offset_of(self.stops.len())?;
        self.stops.extend_from_slice(stops);
        Ok(start)
    }

    /// Lays out a block, returning its index.
    ///
    /// `stops_start` must be the route's sequence in this arena,
    /// and every lane's trips must have exactly `stop_count` events.
    pub(crate) fn push_block(
        &mut self,
        route: RouteId,
        day: DaySlot,
        stops_start: u32,
        stop_count: usize,
        block: &ResolvedBlock,
        stop_access: &[bool],
    ) -> Result<u32, BuildError> {
        if block.trip_count() == 0 {
            return Ok(0);
        }
        let lanes_start = offset_of(Sink::len(&self.lanes))?;
        let mut earliest_arrival = INFINITY;
        let mut latest_departure = -INFINITY;
        for lane in block.lanes() {
            let (lane_earliest, lane_latest) =
                self.push_lane(route, day, stops_start, stop_count, lane, stop_access)?;
            earliest_arrival = earliest_arrival.min(lane_earliest);
            latest_departure = latest_departure.max(lane_latest);
        }
        let index = offset_of(Sink::len(&self.blocks))?;
        self.blocks.push(Block {
            lanes_start,
            lane_count: offset_of(block.lanes().len())?,
            earliest_arrival,
            latest_departure,
        });
        Ok(index)
    }

    fn push_lane(
        &mut self,
        route: RouteId,
        day: DaySlot,
        stops_start: u32,
        stop_count: usize,
        lane: &ResolvedLane,
        stop_access: &[bool],
    ) -> Result<(i32, i32), BuildError> {
        for trip in lane.trips() {
            if trip.events.len() != stop_count {
                return Err(BuildError::WrongStopCount {
                    trip: trip.trip,
                    expected: stop_count,
                    got: trip.events.len(),
                });
            }
        }

        // A lane's reference spends one bit on its arena; see `LaneRef`.
        if Sink::len(&self.lanes) >= 1 << 31 {
            return Err(BuildError::TableTooLarge);
        }
        let times_start = offset_of(Sink::len(&self.times))?;
        let rules_start = offset_of(Sink::len(&self.rules))?;
        let trips_start = offset_of(Sink::len(&self.trips))?;

        // Each position's byte holds the rules twice, the wheelchair copy only at stops a rider
        // in a wheelchair may use, so the scan tests one byte against one mask either way.
        let stops = &self.stops[stops_start as usize..][..stop_count];
        for (position, byte) in lane.rules_bytes().into_iter().enumerate() {
            let accessible = stop_access
                .get(stops[position].index())
                .copied()
                .unwrap_or(true);
            let wheelchair = if accessible {
                byte << RULE_WHEELCHAIR_SHIFT
            } else {
                0
            };
            self.rules.push(byte | wheelchair);
        }
        self.times.extend_repeat(-INFINITY, stop_count * 2);
        let mut earliest_arrival = INFINITY;
        let mut latest_departure = -INFINITY;
        for trip in lane.trips() {
            self.trips.push(trip.trip);
            for event in &trip.events {
                let arrival = event.arrival.into_inner();
                let departure = event.departure.into_inner();
                earliest_arrival = earliest_arrival.min(arrival);
                latest_departure = latest_departure.max(departure);
                self.times.push(arrival);
                self.times.push(departure);
            }
        }
        self.times.extend_repeat(INFINITY, stop_count * 2);

        self.lanes.push(Lane {
            times_start,
            stops_start,
            rules_start,
            trips_start,
            stop_count: offset_of(stop_count)?,
            trip_count: offset_of(lane.trips().len())?,
            route,
            day,
            padding: [0; 3],
        });
        Ok((earliest_arrival, latest_departure))
    }
}

/// Converts a length to a `u32` table offset.
pub(crate) fn offset_of(len: usize) -> Result<u32, BuildError> {
    u32::try_from(len).map_err(|_| BuildError::TableTooLarge)
}
