#![forbid(unsafe_code)]
pub mod catalog;
mod intent;
mod search;
pub mod wof;
pub use search::{Region, merge};
