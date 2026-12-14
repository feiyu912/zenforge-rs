//! One durable schedule: the task, when it runs next, and what happened the
//! last time something ran it.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Result, ScheduleError};

/// One durable schedule.
///
/// Everything the loop needs lives in the entry, because the process that runs
/// it may not be the one that added it — that is what makes a schedule survive
/// a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Stable identifier, `sched_<nanos>` unless supplied.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// The raw schedule text.
    #[serde(default)]
    pub spec: String,
    /// The task the schedule fires.
    #[serde(default)]
    pub task: String,
    /// Optional workspace the task belongs to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace: String,
    /// When the entry was added.
    #[serde(default, rename = "createdAt")]
    pub created_at: Option<DateTime<Utc>>,
    /// When it fires next; `None` means it is exhausted, not overdue.
    #[serde(default, rename = "nextRunAt")]
    pub next_run_at: Option<DateTime<Utc>>,
    /// When it last ran.
    #[serde(default, rename = "lastRunAt", skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
    /// Id of the run that last fired this schedule.
    #[serde(
        default,
        rename = "lastRunId",
        skip_serializing_if = "String::is_empty"
    )]
    pub last_run_id: String,
    /// Outcome of the last run: completed, failed, or cancelled.
    #[serde(
        default,
        rename = "lastStatus",
        skip_serializing_if = "String::is_empty"
    )]
    pub last_status: String,
    /// Windows that passed while nothing ran them. A scheduler that starts
    /// after downtime reports them instead of replaying them: a weekend of
    /// downtime must not mean a hundred queued runs.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub missed: u32,
}

impl Entry {
    /// Builds an entry from just a spec and a task, with every filled-in field
    /// left empty for the store to populate.
    pub fn new(spec: impl Into<String>, task: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            spec: spec.into(),
            task: task.into(),
            workspace: String::new(),
            created_at: None,
            next_run_at: None,
            last_run_at: None,
            last_run_id: String::new(),
            last_status: String::new(),
            missed: 0,
        }
    }

    /// Reports whether the entry has a next run at or before `now`.
    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        self.next_run_at.is_some_and(|next| next <= now)
    }

    /// Trims the caller-supplied text fields the way the Go store does.
    pub(crate) fn normalize(&mut self) {
        self.task = self.task.trim().to_string();
        self.workspace = self.workspace.trim().to_string();
        self.id = self.id.trim().to_string();
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Generates the default identifier for an entry added at `now`.
pub(crate) fn new_id(now: DateTime<Utc>) -> String {
    format!("sched_{}", now.timestamp_nanos_opt().unwrap_or_default())
}

/// Rejects an entry that is missing its task, matching the Go store's check.
pub(crate) fn require_task(entry: &Entry) -> Result<()> {
    if entry.task.is_empty() {
        Err(ScheduleError::MissingTask)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_round_trips_through_json_with_camel_case_keys() {
        let now = crate::spec::parse_utc("2026-03-01 09:00").unwrap();
        let entry = Entry {
            id: new_id(now),
            spec: "every 1h".into(),
            task: "review the repo".into(),
            workspace: "w1".into(),
            created_at: Some(now),
            next_run_at: Some(now + chrono::TimeDelta::hours(1)),
            last_run_at: Some(now),
            last_run_id: "run_1".into(),
            last_status: "completed".into(),
            missed: 2,
        };
        let text = serde_json::to_string(&entry).unwrap();
        assert!(text.contains("\"createdAt\""));
        assert!(text.contains("\"nextRunAt\""));
        assert!(text.contains("\"lastStatus\""));
        let back: Entry = serde_json::from_str(&text).unwrap();
        assert_eq!(back, entry);
        assert!(back.is_due(now + chrono::TimeDelta::hours(2)));
        assert!(!back.is_due(now));
        assert_eq!(
            new_id(now),
            format!("sched_{}", now.timestamp_nanos_opt().unwrap())
        );
    }

    #[test]
    fn entry_tolerates_missing_optional_fields() {
        let entry: Entry =
            serde_json::from_str(r#"{"id":"sched_a","spec":"every 1h","task":"x"}"#).unwrap();
        assert!(entry.next_run_at.is_none());
        assert_eq!(entry.missed, 0);
        assert!(!entry.is_due(chrono::Utc::now()));
        let mut empty = Entry::new("every 1h", "  ");
        empty.normalize();
        assert!(require_task(&empty).is_err());
        empty.task = " x ".into();
        empty.normalize();
        assert!(require_task(&empty).is_ok());
    }
}
