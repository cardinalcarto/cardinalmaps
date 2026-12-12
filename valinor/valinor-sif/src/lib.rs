//! Valhalla-compatible costing: mainline's Sif.
//!
//! See `docs/routing.md` for where this sits in the stage chain:
//! Loki and Thor call it to decide which edges a travel mode may use
//! and what it costs to traverse them.
//!
//! - [`costing_options`] parses a request's costing options and fills in mainline's defaults.
//! - [`Costing`] is the interface Loki and Thor call (mainline's `DynamicCost`),
//!   implemented by [`AutoCost`], [`PedestrianCost`], [`BicycleCost`], and [`NoCost`],
//!   with [`AnyCosting`] to pick one at run time.
//!   [`DynamicCost`] holds what they share, including complex restrictions
//!   ([`DynamicCost::restricted`]) and hierarchy limits.
//! - [`Label`] is what costing reads about the predecessor edge,
//!   which Thor's edge labels provide (see [`label`] for the contract).
//! - [`datetime`] resolves time zones and evaluates timed restrictions.
//! - [`json`] is the rapidjson-like document requests are read from.
//! - [`speed_profile`] is a Valinor extension: regional speed profiles that give auto costing
//!   speeds by road class and time where tiles have none (off unless a server loads one).
//! - [`control_scales`] is a Valinor extension: per-approach scales on the control delays of
//!   auto's `valinor_control_delays` (off unless a server loads them).
//!
//! Predicted speeds are used when a route has a time, and so is live traffic, when the
//! tiles carry it ([`GraphTile::live_speed`](valhalla_graphtile::graph_tile::GraphTile::live_speed)):
//! live speeds fade into the other speeds over the hour from now, and edges closed by live
//! traffic are filtered, pruned, or penalized as in mainline (see [`Costing`]).

#![expect(
    clippy::similar_names,
    reason = "costing reads `tile`s and `time`s side by side, as mainline names them"
)]

extern crate alloc;

mod auto;
mod bicycle;
pub mod control_delay;
pub mod control_scales;
mod cost;
mod costing;
pub mod costing_options;
pub mod datetime;
mod dynamic;
pub mod json;
pub mod label;
mod nocost;
mod pedestrian;
pub mod recost;
pub mod speed_profile;
pub mod time_info;

#[cfg(test)]
mod bench_tests;
#[cfg(test)]
mod control_delay_tests;
#[cfg(test)]
mod control_scales_tests;
#[cfg(test)]
mod oracle_tests;
#[cfg(test)]
mod regional_control_delay_tests;
#[cfg(test)]
mod speed_profile_tests;
#[cfg(test)]
mod trip_tests;

pub use auto::{AutoCost, TRAFFIC_LIGHT_PENALTY};
pub use bicycle::{BicycleCost, BicycleType};
pub use control_scales::{ControlScales, ControlScalesError};
pub use cost::{Cost, InternalTurn, SHORT_INTERNAL_LENGTH, TravelMode};
pub use costing::{AnyCosting, CongestionSpeeds, Costing, CostingError, EdgeCostResult};
pub use dynamic::{
    DisallowMask, DynamicCost, EdgeAccess, INVALID_RESTRICTION, TimeContext, UNLIMITED_TRANSITIONS,
    stop_expanding, stop_expanding_bidirectional, tile_is_closed,
};
pub use label::{EdgeLabel, Label, LabelState, LabelStore};
pub use nocost::NoCost;
pub use pedestrian::{PedestrianCost, PedestrianType};
pub use recost::{RecostError, RecostedEdge, recost_forward};
pub use speed_profile::{SpeedProfile, SpeedProfileError};
pub use time_info::{LIVE_CLOSURE_WINDOW, TimeInfo};
