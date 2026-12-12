//! Prototype: traffic speeds for routing tiles from historical GTFS-realtime vehicle positions.
//!
//! Buses report sparse positions (about every 16 s for King County Metro), and only on the
//! streets they serve. Rather than map-match those pings, this matches each GTFS shape to the
//! graph once ([`shape_match`]); pings are later placed by their distance along their trip's
//! shape, which turns every trip into a distance-time curve over known edges.
//!
//! Stages so far:
//! - [`feed_profile`] measures a vehicle-positions feed against its static feed and infers the
//!   conventions the stages below follow (which stop `STOPPED_AT` names, where dwell comes
//!   from), so no stage assumes one agency's quirks; [`dwell`] applies the dwell convention.
//! - [`gtfs`] reads the static feed's shapes and how many trips use each, from one feed or
//!   several versions of one ([`gtfs::FeedSet`]).
//! - [`shape_match`] (from `valinor-shape-match`) matches a shape with Meili and bus costing,
//!   giving the ordered edges with where each lies along the shape, and quality figures for
//!   spotting bad matches.
//! - [`road_units`] cuts the union of every shape's matched edges into links and segments of
//!   the road, shared by every route along them, as an alternative to per-shape stretches
//!   ([`ratios::stretches`]) for keying [`passages`].
//! - [`stop_effects`] takes what scheduled stops cost a bus beyond dwell out of covered edges'
//!   bus times, per stop and only for the shapes that stop ([`separated`]).
//! - [`control_scales`] estimates how much of costing's control-delay table each controlled
//!   approach bears, so running speeds and costing take out and charge back the same delay.
//! - [`context`] corrects the separated prior ([`separated`]) by static road context: POIs
//!   ([`point_index`]) and the street around each edge ([`street`]).

pub mod context;
pub mod control_scales;
pub mod dwell;
pub mod feed_profile;
pub mod gtfs;
pub mod motorway;
pub mod passages;
pub mod point_index;
pub mod predicted;
pub mod project;
pub mod ratios;
pub mod road_units;
pub mod separated;
pub mod separated_fit;
pub mod shape_edges;
pub mod stop_effects;
pub mod street;
pub mod time_bin;
pub mod travel_times;
pub mod vehicle_positions;

// Shape matching and distance along shapes live in `valinor-shape-match`, so other jobs can
// match shapes the same way without depending on this crate; re-exported under their old paths.
pub use valinor_shape_match::{polyline, shape_match};
