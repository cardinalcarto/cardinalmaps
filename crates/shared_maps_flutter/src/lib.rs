#![deny(unsafe_code)]

#[forbid(unsafe_code)]
pub mod api;
// Only the generated FFI marshalling code needs raw pointers.
#[allow(unsafe_code)]
mod frb_generated;
