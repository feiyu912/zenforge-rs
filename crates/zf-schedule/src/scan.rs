//! Finding what is due and recording what happened when it fired.

use chrono::{DateTime, Utc};

use crate::entry::Entry;
use crate::error::{Result, ScheduleError};
use crate::file::File;
use crate::spec::Spec;

/// Upper bound on a catch-up scan: a schedule that has been down for years
/// reports a bounded count rather than walking every window.
pub const MAX_MISSED_COUNT: u32 = 1000;

impl File {
    /// Returns the schedules whose next run is at or before `now`, soonest
    /// first. A schedule with no next time is never due: it is exhausted, not
    /// overdue.
    pub fn due(&self, now: DateTime<Utc>) -> Vec<Entry> {
        self.list()
            .into_iter()
            .filter(|entry| entry.is_due(now))
            .collect()
    }

    /// Notes the outcome of a firing and advances the schedule past `now`.
    ///
    /// Returns the updated entry and whether the schedule is exhausted (its
    /// spec can never match again), in which case it has been removed: an entry
    /// that can never be due again would otherwise sit in the file looking
    /// active.
    pub fn record_run(
        &mut self,
        id: &str,
        run_id: &str,
        status: &str,
        now: DateTime<Utc>,
    ) -> Result<(Entry, bool)> {
        let id = id.trim();
        let mut entry = self
            .entries
            .get(id)
            .cloned()
            .ok_or_else(|| ScheduleError::NotFound(id.to_string()))?;
        let previous = entry.clone();
        let spec = Spec::parse(&entry.spec)?;
        entry.last_run_at = Some(now);
        entry.last_run_id = run_id.to_string();
        entry.last_status = status.to_string();
        entry.missed = entry
            .missed
            .saturating_add(missed_windows(&spec, entry.next_run_at, now));

        let next = spec.next(now);
        if let Some(next) = next {
            entry.next_run_at = Some(next);
            self.entries.insert(id.to_string(), entry.clone());
        } else {
            self.entries.remove(id);
        }
        if let Err(error) = self.save() {
            self.entries.insert(id.to_string(), previous);
            return Err(error);
        }
        Ok((entry, next.is_none()))
    }
}

/// Counts the windows between the last known next-run time and `now`. The
/// window at `from` itself is not counted: it is the one being run.
pub(crate) fn missed_windows(spec: &Spec, from: Option<DateTime<Utc>>, now: DateTime<Utc>) -> u32 {
    let Some(from) = from else {
        return 0;
    };
    if from >= now {
        return 0;
    }
    let mut count = 0;
    let mut cursor = from;
    while count < MAX_MISSED_COUNT {
        match spec.next(cursor) {
            Some(next) if next <= now => {
                count += 1;
                cursor = next;
            }
            _ => break,
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::spec::parse_utc;

    fn open_temp(dir: &tempfile::TempDir) -> File {
        File::open(dir.path().join("schedules.jsonl")).unwrap()
    }

    #[test]
    fn due_and_record_run_advance_without_replaying() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = open_temp(&dir);
        let start = parse_utc("2026-03-01 09:00").unwrap();
        let entry = file.add(Entry::new("every 1h", "x"), start).unwrap();
        assert!(file.due(start).is_empty());

        // The process was down for three and a half hours. This firing handles
        // the 10:00 window late, and the 11:00 and 12:00 windows are counted as
        // skipped rather than queued.
        let now = start + TimeDelta::minutes(210);
        let due = file.due(now);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, entry.id);

        let (updated, exhausted) = file
            .record_run(&entry.id, "run_1", "completed", now)
            .unwrap();
        assert!(!exhausted);
        assert_eq!(updated.missed, 2);
        assert!(updated.next_run_at.unwrap() > now);
        assert_eq!(updated.last_status, "completed");
        assert_eq!(updated.last_run_id, "run_1");
        assert_eq!(updated.last_run_at, Some(now));
        assert!(file.due(now).is_empty());
        assert_eq!(
            missed_windows(&Spec::parse("every 1h").unwrap(), Some(start), start),
            0
        );
        assert!(file.record_run("missing", "r", "failed", now).is_err());
    }

    #[test]
    fn record_run_removes_a_schedule_that_can_never_match_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = open_temp(&dir);
        let now = parse_utc("2026-03-01 09:00").unwrap();
        let mut entry = Entry::new("every 1h", "x");
        entry.id = "sched_a".into();
        file.add(entry, now).unwrap();

        // A leap-day schedule is legal and simply has no next time once the
        // last leap day has passed; the entry must not sit in the file looking
        // active. 2100 is not a leap year, so 2097 sees no 29 February.
        let stored = file.entries.get_mut("sched_a").unwrap();
        stored.spec = "0 0 29 2 *".into();
        let late = parse_utc("2097-03-01 00:00").unwrap();
        let (_, exhausted) = file
            .record_run("sched_a", "run_1", "completed", late)
            .unwrap();
        assert!(exhausted);
        assert!(file.list().is_empty());
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "");
    }
}
