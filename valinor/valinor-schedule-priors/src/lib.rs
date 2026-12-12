//! Traffic priors from static transit schedules (`docs/traffic-priors-from-schedules.md`).
//!
//! Stage 1, the survey, reads every feed of a planet's transit build and decides, for each
//! agency, whether its schedule can say anything about traffic. Stage 2 matches the passing
//! agencies' bus shapes to the routing graph and places the survey's patterns on them.
//! Stage 3 times each placed pattern by hour of the week.
//! Stage 4 fits one priors file from those times and checks it on held-out patterns.
//! Stage 5 writes the same fit as one file per curve region, packs them in a squashfs image, and
//! checks it.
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
//! - [`placement`]: placing a trip's stops along its shape (stage 2).
//! - [`apportion`]: dividing a placed stretch's default time by cell and road class (stage 2).
//! - [`matching`]: stage 2 for one feed ([`matching::match_feed`]).
//! - [`match_run`] and [`match_report`]: the stage 2 run, cached by feed hash, tile build, matcher
//!   settings, and reference date, and its combined outputs.
//! - [`times`]: stage 3 for one feed ([`times::time_feed`]).
//! - [`times_run`]: the stage 3 run, cached by everything stage 2's is and by the dwell cap,
//!   within a memory budget, and its table.
//! - [`fit`]: the priors fitted from every feed's timed placements (stage 4, [`fit::fit`]).
//! - [`fit_run`]: the stage 4 run: the priors file, its check on held-out patterns, and its
//!   report.
//! - [`image_run`]: the stage 5 run: the files by region, their image, and its checks.
//! - [`image_check`]: the image's own checks: each file is enough on its own, and what changed
//!   from the previous image.
//! - [`feed_report`]: the feed report, each feed's and each region's (stage 5).
//! - [`time`]: GTFS times and dates.
//! - [`table`]: streaming one GTFS file at a time, by column name.
//! - [`stats`]: sparse histograms that add up across feeds, and weighted medians.
//! - [`error`]: what can go wrong reading a feed, and running the job's stages.
//! - [`constants`]: every provisional constant, with its reason.

pub mod apportion;
pub mod calendar;
pub mod clock;
pub mod constants;
pub mod distance;
pub mod error;
pub mod feed;
pub mod feed_report;
pub mod fit;
pub mod fit_run;
pub mod image_check;
pub mod image_run;
pub mod match_report;
pub mod match_run;
pub mod matching;
pub mod patterns;
pub mod placement;
pub mod region;
pub mod report;
pub mod run;
pub mod stats;
pub mod stretches;
pub mod survey;
pub mod table;
pub mod time;
pub mod timepoints;
pub mod times;
pub mod times_run;

pub use error::{FeedError, RunError};
pub use survey::{FeedSurvey, SurveyOptions, survey_feed};
