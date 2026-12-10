//! # Live traffic conflation
//!
//! The conflator runs beside a router.
//! It pulls provider-neutral live traffic documents ([`valinor_live_traffic`]),
//! matches their locations to the router's graph tiles,
//! and writes a Valhalla live traffic extract, updated in place, which the router reads.
//!
//! - [`source`] fetches the manifest and the documents, from a URL prefix or a directory.
//! - [`knowledge`] is the provider-specific part: what a provider's road designations and
//!   signed directions mean in the map. Everything else is common to all providers.
//! - [`chain`], [`carriageway`], [`line_placement`], [`extent`], and [`static_match`] match
//!   stations to edges: each road and direction's stations make a chain, the chain gets a
//!   line of edges, its stations are calibrated to the line by milepost and placed on it,
//!   and each governs a stretch of it. Done once per set of stations and tiles, and cached.
//! - [`speeds`] turns what stations say now into edge records: the cheap, per-cycle part.
//! - [`closure`] matches road closures to edges, along carriageway lines: those of a readings
//!   feed of the same provider where they cover the event ([`closure_lines`]), or else lines
//!   built from the event itself.
//! - [`extract`] makes and writes the traffic extract.
//! - [`conflator`] ties these into one cycle, with the staleness rules.
//! - [`report`], [`line_report`], and [`placement_report`] write what was matched,
//!   for checking by hand and in a GIS.
//! - [`progress`] logs how far along the phases that take minutes on a planet are.
//!
//! The costly errors are a road wrongly closed and a speed on the wrong carriageway.
//! So whatever can't be matched confidently is left unknown and counted,
//! and the rules are simple enough that their failures can be read off a report.

pub mod carriageway;
pub mod chain;
pub mod closure;
pub mod closure_lines;
pub mod conflator;
pub mod extent;
pub mod extract;
pub mod graph;
pub mod knowledge;
pub mod line_placement;
pub mod line_report;
pub mod placement_report;
pub mod progress;
pub mod report;
pub mod settings;
pub mod source;
pub mod speeds;
pub mod static_match;
pub mod tiles;

#[cfg(test)]
mod test_graph;
