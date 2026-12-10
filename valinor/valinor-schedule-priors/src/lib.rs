//! Traffic priors from static transit schedules (`docs/traffic-priors-from-schedules.md`).
//!
//! Stage 1, the survey, reads every feed of a planet's transit build and decides, for each
//! agency, whether its schedule can say anything about traffic.
//!
//! - [`feed`]: reading a feed's bus service, streamed, into compact tables.
//! - [`calendar`]: when services run, counted by weekday within the survey window.
//! - [`clock`]: a stop's scheduled time as the local hour of the week where the stop is.
//! - [`distance`]: great-circle distances, and the unit of `shape_dist_traveled`.
//! - [`timepoints`]: how a feed marks timepoints, and finding interpolated stops.
//! - [`stretches`]: stretches between timepoints, and their merging.
//! - [`patterns`]: patterns and how their scheduled time varies over the week.
//! - [`survey`]: one feed's survey and verdict ([`survey::survey_feed`]).
//! - [`region`]: the 4° squares evidence is counted in.
//! - [`run`]: the planet run: every feed, in parallel, cached by hash and reference date.
//! - [`report`]: the combined tables and the summary.
//! - [`time`]: GTFS times and dates.
//! - [`table`]: streaming one GTFS file at a time, by column name.
//! - [`stats`]: sparse histograms that add up across feeds, and weighted medians.
//! - [`error`]: what can go wrong reading a feed, and running the job's stages.
//! - [`constants`]: every provisional constant, with its reason.

pub mod calendar;
pub mod clock;
pub mod constants;
pub mod distance;
pub mod error;
pub mod feed;
pub mod patterns;
pub mod region;
pub mod report;
pub mod run;
pub mod stats;
pub mod stretches;
pub mod survey;
pub mod table;
pub mod time;
pub mod timepoints;

pub use error::{FeedError, RunError};
pub use survey::{FeedSurvey, SurveyOptions, survey_feed};
