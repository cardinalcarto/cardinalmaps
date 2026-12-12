//! Matches transit shapes to the routing graph, and measures distance along them.
//!
//! Kept apart from any one pipeline, so everything that places transit shapes on the graph
//! matches them the same way:
//!
//! - [`polyline`]: a shape as a densified line with distances along it, the one frame of
//!   "meters along the shape" that matching, stop placement, and ping projection share.
//! - [`shape_match`]: matching a shape with Meili and bus costing ([`shape_match::bus_matcher`]),
//!   giving the ordered edges with where each lies along the shape, and quality figures.

pub mod polyline;
pub mod shape_match;
