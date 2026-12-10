//! The nightly job of traffic priors from users' driving (Part 3 of
//! `docs/traffic-priors-from-traces.md`): it reads every stored row inside a retention window
//! from a local mirror of the bucket and writes a version 4 speed profile (the priors file) and
//! a pointer to it. See the crate's README for how to run it.
//!
//! The job is a computation only: it reads and writes local directories, and a separate sync
//! moves files between them and storage.
//!
//! - [`read`]: listing and streaming stored Parquet parts, refusing anything not this build's.
//! - [`weeks`]: ages of weeks and how much they count.
//! - [`pace`]: a robust typical pace for an hour of driving, from pace bins.
//! - [`observe`]: rows added up into units' hours, by fold of weeks.
//! - [`model`]: the model, the curve's rank-1 fit, and the penalised fit of level and depths.
//! - [`shrink`]: the hierarchy of parents, and `k` estimated by holding weeks out.
//! - [`seed`]: the bus-based priors as the parent of curve regions.
//! - [`controls`]: control-delay multipliers.
//! - [`output`]: the grid written, and the `latest` pointer.
//! - [`score`]: the score of the check before publishing.
//! - [`job`]: all of it in order ([`job::run`]).
//! - [`publish`]: writing the files, so a refused file never takes a published name.
//! - [`constants`]: every provisional constant, with its reason.

pub mod constants;
pub mod controls;
pub mod job;
pub mod model;
pub mod observe;
pub mod output;
pub mod pace;
pub mod publish;
pub mod read;
pub mod score;
pub mod seed;
pub mod shrink;
pub mod weeks;

pub use job::{Check, JobConfig, JobError, JobOutput, run};
