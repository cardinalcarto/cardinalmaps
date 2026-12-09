//! # Live traffic documents
//!
//! Live traffic reaches a router in three steps, on three machines:
//!
//! 1. One central fetcher queries each provider's API (providers limit request rates,
//!    so nothing else may query them), turns each response into a [`Document`],
//!    and publishes it to object storage.
//! 2. A conflator beside each router pulls the documents, matches their locations to the
//!    router's graph, and writes Valhalla traffic tiles.
//! 3. The router reads the traffic tiles.
//!
//! This crate is the contract between steps 1 and 2: the [`Document`] and what its fields mean
//! ([`document`]), and one module per provider that parses the provider's own responses into
//! documents ([`providers`]), and the [`Manifest`] that lists what a fetcher publishes.
//! It does no I/O and knows nothing about the graph, so the fetcher stays cheap:
//! everything that needs the graph (and CPU) belongs to the conflator.

pub mod document;
pub mod manifest;
pub mod providers;

pub use document::{
    CorridorTime, Direction, Document, DocumentError, Event, EventCategory, FORMAT, FlowLevel,
    PointReading, Ramp, RampKind, RoadEffect, RoadLocation, VERSION,
};
pub use manifest::{
    MANIFEST_FORMAT, MANIFEST_KEY, MANIFEST_VERSION, Manifest, ManifestDocument, ManifestError,
    document_key,
};
pub use providers::{
    Feed, FeedInput, FeedKind, InputBody, ParseError, Parsed, Provider, Request, Tally,
};
