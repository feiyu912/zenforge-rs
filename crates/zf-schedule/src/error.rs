//! Error type shared by schedule parsing and storage.

use thiserror::Error;

/// Everything that can go wrong while parsing a spec or persisting entries.
#[derive(Debug, Error)]
pub enum ScheduleError {
    /// The raw schedule text was empty after trimming.
    #[error("schedule is empty")]
    EmptySpec,
    /// The overall schedule did not match any accepted form.
    #[error(
        "schedule {0:?} must be 'every <duration>' or five cron fields \
         (minute hour day month weekday)"
    )]
    Shape(String),
    /// An interval was empty, unparsable, or outside the allowed bounds.
    #[error("schedule interval {0:?} is not a duration (want e.g. 30s, 5m, 2h)")]
    Duration(String),
    /// An interval was shorter than one second.
    #[error("schedule interval {0} is below the one second floor")]
    IntervalTooShort(String),
    /// An interval was longer than the 24h ceiling.
    #[error("schedule interval {0} is above the 24h ceiling")]
    IntervalTooLong(String),
    /// One cron field could not be parsed.
    #[error("{0}")]
    Field(String),
    /// A schedule legitimately has no next run inside the search horizon.
    #[error("schedule {0:?} never matches")]
    NeverMatches(String),
    /// A schedule referenced by id is absent.
    #[error("no schedule {0}")]
    NotFound(String),
    /// An entry with the same id already exists.
    #[error("schedule {0} already exists")]
    AlreadyExists(String),
    /// An entry had no task after trimming.
    #[error("a schedule needs a task")]
    MissingTask,
    /// The store was opened with a blank path.
    #[error("no schedules file path")]
    NoPath,
    /// A stored line could not be decoded.
    #[error("parse schedules {path}: {source}")]
    Corrupt {
        /// File that held the bad line.
        path: String,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
    /// Reading or writing the backing file failed.
    #[error("schedules io error: {0}")]
    Io(#[from] std::io::Error),
    /// Encoding an entry failed.
    #[error("encode schedules: {0}")]
    Encode(#[from] serde_json::Error),
}

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, ScheduleError>;
