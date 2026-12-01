//! Cron/interval schedules, durable storage and due-task scanning.
//!
//! The crate answers one question: when should this task run again? It parses
//! a small, explicit subset of cron plus interval syntax and hands back a
//! time, so the loop that runs tasks stays trivial and the parsing stays
//! testable without a clock.

mod atomic;
mod entry;
mod error;
mod field;
mod file;
mod interval;
mod next;
mod scan;
mod spec;

pub use entry::Entry;
pub use error::{Result, ScheduleError};
pub use field::Field;
pub use file::File;
pub use scan::MAX_MISSED_COUNT;
pub use spec::{Spec, parse_utc};
