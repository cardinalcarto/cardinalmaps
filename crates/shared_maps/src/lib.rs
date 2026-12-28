//! Collaborative maps. Each map owns an independent OpenMLS group.
#![forbid(unsafe_code)]

pub mod document;
pub mod group;
pub mod invite;
pub mod lists;
pub mod wire;

pub use document::Place;
pub use wire::{Mode, Reason, Role};

fn valid_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
