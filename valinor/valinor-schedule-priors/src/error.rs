//! What can go wrong reading a feed, and running the job's stages.

use std::path::PathBuf;

use serde::Serialize;
use thiserror::Error;

/// A GTFS file the survey reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GtfsFile {
    Agency,
    Routes,
    Trips,
    Calendar,
    CalendarDates,
    Frequencies,
    Shapes,
    Stops,
    StopTimes,
}

impl GtfsFile {
    /// The file's name in a feed.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Agency => "agency.txt",
            Self::Routes => "routes.txt",
            Self::Trips => "trips.txt",
            Self::Calendar => "calendar.txt",
            Self::CalendarDates => "calendar_dates.txt",
            Self::Frequencies => "frequencies.txt",
            Self::Shapes => "shapes.txt",
            Self::Stops => "stops.txt",
            Self::StopTimes => "stop_times.txt",
        }
    }
}

impl core::fmt::Display for GtfsFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.name())
    }
}

/// Reading one feed failed; the feed is reported and left out, and the run goes on.
#[derive(Debug, Error)]
pub enum FeedError {
    #[error("open the feed: {0}")]
    Io(#[source] std::io::Error),
    #[error("read the archive: {0}")]
    Archive(String),
    #[error("find {0} in the feed")]
    MissingFile(GtfsFile),
    #[error("find column {column} in {file}")]
    MissingColumn {
        file: GtfsFile,
        column: &'static str,
    },
    #[error("parse {file}: {source}")]
    Csv {
        file: GtfsFile,
        #[source]
        source: csv::Error,
    },
    #[error("survey a feed with more than {limit} bus stop times")]
    TooManyStopTimes { limit: usize },
    #[error("survey the feed: internal error ({0})")]
    Panic(String),
}

impl FeedError {
    /// A short, stable name for the kind of failure, for tables and the summary.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Archive(_) => "archive",
            Self::MissingFile(_) => "missing_file",
            Self::MissingColumn { .. } => "missing_column",
            Self::Csv { .. } => "csv",
            Self::TooManyStopTimes { .. } => "too_many_stop_times",
            Self::Panic(_) => "internal_error",
        }
    }

    /// Whether a failure of this [`kind`](Self::kind) may not happen again to the same bytes,
    /// so a stored result saying so is not kept: a read error ([`Self::Io`], and
    /// [`Self::Archive`], which a read error inside the archive gives too) may be the disk's or a
    /// network mount's, and a panic is a bug that may be fixed without a new survey version.
    pub fn may_not_recur(kind: &str) -> bool {
        matches!(kind, "io" | "archive" | "internal_error")
    }
}

/// The run as a whole failed (not one feed: those are reported and skipped).
#[derive(Debug, Error)]
pub enum RunError {
    #[error("list feeds in {path}: {source}")]
    ListFeeds {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// A stale file a run replaces couldn't be removed.
    #[error("remove {path}: {source}")]
    Remove {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("encode {path}: {source}")]
    Encode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("write table {path}: {source}")]
    Table {
        path: PathBuf,
        #[source]
        source: csv::Error,
    },
    #[error("find any feed (*.gtfs.zip or *.zip) in {0}")]
    NoFeeds(PathBuf),
    #[error("open the routing tiles {path}: {source}")]
    Tiles {
        path: PathBuf,
        #[source]
        source: valhalla_graphtile::tile_provider::GraphTileProviderError,
    },
    #[error("read the matcher's config from {path}: {message}")]
    MatcherConfig { path: PathBuf, message: String },
}
