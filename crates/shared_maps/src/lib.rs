//! Collaborative maps. Each map owns an independent OpenMLS group.
#![forbid(unsafe_code)]

mod client;
mod document;
mod group;
mod invite;
mod lists;
mod replica;
mod sync;
mod vault;
mod visibility;
mod wire;

pub use client::{Action, ActionLimit, ActionOptions, Client};
pub use document::Place;
pub use wire::{Mode, Reason, Request, Role};

fn valid_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
