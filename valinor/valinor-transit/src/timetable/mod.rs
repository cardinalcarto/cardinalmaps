//! Timetables: what compiled GTFS becomes, and the windows that searches read.
//!
//! [`TimetableBuilder`] takes patterns, trips, stop times, and calendars,
//! and produces a [`Timetable`], which holds service-day-relative times.
//! [`Timetable::materialize`] then resolves calendars for some service days and lays their
//! active trips out as contiguous blocks in a [`BaseWindow`].

mod arena;
mod builder;
mod column;
mod lanes;
mod pairs;
mod window;
mod window_file;

pub use arena::ArenaUsage;
pub(crate) use arena::{Arena, ArenaBuilder, BlockRef, INFINITY, Lane, OnHeap, offset_of};
pub use builder::{
    PatternKey, StopKey, StopTime, Timetable, TimetableBuilder, TimetableSource, WindowPart,
    materialize_parts,
};
pub(crate) use lanes::{RULE_DROP_OFF, RULE_PICKUP, RULE_WHEELCHAIR_SHIFT};
pub use lanes::{ResolvedBlock, ResolvedLane, ResolvedTrip, StopEvent, StopRules};
pub(crate) use pairs::FORBIDDEN_WALK;
pub use pairs::{PairRule, TransferPair, TransferPairs};
pub(crate) use window::NO_CHANGE;
pub(crate) use window::RouteOccurrence;
pub use window::{BaseWindow, RouteAttributes, StopRouteIndex};
pub use window_file::{WINDOW_FILE_MAGIC, WindowFileError, WindowKey, write_window_file};
