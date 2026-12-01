//! Durable schedule storage: one [`Entry`] per JSON line, loaded and saved
//! whole.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use crate::atomic::write_atomic;
use crate::entry::{Entry, new_id, require_task};
use crate::error::{Result, ScheduleError};
use crate::spec::Spec;

/// A set of schedules stored as one JSONL file.
///
/// It is deliberately a plain readable file rather than a database: it is
/// small, a person may want to look at or edit it, and the run history it
/// points at lives elsewhere.
#[derive(Debug)]
pub struct File {
    pub(crate) path: PathBuf,
    pub(crate) entries: BTreeMap<String, Entry>,
}

impl File {
    /// Opens the schedules stored at `path`. A missing or empty file is an
    /// empty set, which is what a fresh install has.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if path.to_string_lossy().trim().is_empty() {
            return Err(ScheduleError::NoPath);
        }
        let mut file = Self {
            path,
            entries: BTreeMap::new(),
        };
        let text = match fs::read_to_string(&file.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(file),
            Err(error) => return Err(ScheduleError::Io(error)),
        };
        file.load(&text)?;
        Ok(file)
    }

    /// Returns where this set is stored.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns every schedule, soonest first.
    pub fn list(&self) -> Vec<Entry> {
        let mut out: Vec<Entry> = self.entries.values().cloned().collect();
        out.sort_by(|left, right| {
            left.next_run_at
                .cmp(&right.next_run_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        out
    }

    /// Returns one schedule by id.
    pub fn get(&self, id: &str) -> Option<Entry> {
        self.entries.get(id.trim()).cloned()
    }

    /// Validates and stores a new schedule, returning it with the fields this
    /// call filled in: the id, the creation time, and the first time it runs.
    ///
    /// `now` is a parameter rather than a clock read so a caller can place a
    /// schedule in time without waiting.
    pub fn add(&mut self, mut entry: Entry, now: DateTime<Utc>) -> Result<Entry> {
        let spec = Spec::parse(&entry.spec)?;
        entry.normalize();
        require_task(&entry)?;
        if entry.id.is_empty() {
            entry.id = new_id(now);
        }
        if self.entries.contains_key(&entry.id) {
            return Err(ScheduleError::AlreadyExists(entry.id));
        }
        let next = spec
            .next(now)
            .ok_or_else(|| ScheduleError::NeverMatches(spec.describe()))?;
        entry.created_at = Some(now);
        entry.next_run_at = Some(next);
        let id = entry.id.clone();
        self.entries.insert(id.clone(), entry.clone());
        if let Err(error) = self.save() {
            self.entries.remove(&id);
            return Err(error);
        }
        Ok(entry)
    }

    /// Deletes a schedule and returns what it was.
    pub fn remove(&mut self, id: &str) -> Result<Entry> {
        let id = id.trim();
        let entry = self
            .entries
            .remove(id)
            .ok_or_else(|| ScheduleError::NotFound(id.to_string()))?;
        if let Err(error) = self.save() {
            self.entries.insert(id.to_string(), entry);
            return Err(error);
        }
        Ok(entry)
    }

    fn load(&mut self, text: &str) -> Result<()> {
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let entry: Entry =
                serde_json::from_str(line).map_err(|source| ScheduleError::Corrupt {
                    path: format!("{}: line {}", self.path.display(), index + 1),
                    source,
                })?;
            self.entries.insert(entry.id.clone(), entry);
        }
        Ok(())
    }

    pub(crate) fn save(&self) -> Result<()> {
        let mut text = String::new();
        for entry in self.entries.values() {
            text.push_str(&serde_json::to_string(entry)?);
            text.push('\n');
        }
        write_atomic(&self.path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::parse_utc;

    fn open_temp(dir: &tempfile::TempDir) -> File {
        File::open(dir.path().join("schedules.jsonl")).unwrap()
    }

    #[test]
    fn add_get_list_remove_round_trips_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-03-01 09:00").unwrap();
        let mut file = open_temp(&dir);
        let first = file.add(Entry::new("every 1h", " review "), now).unwrap();
        assert!(!first.id.is_empty());
        assert_eq!(first.task, "review");
        assert_eq!(first.next_run_at, Some(now + chrono::TimeDelta::hours(1)));
        assert_eq!(file.get(&first.id).unwrap().task, "review");
        assert_eq!(file.list().len(), 1);

        // A restart is just another open of the same JSONL file.
        let reopened = File::open(file.path()).unwrap();
        assert_eq!(reopened.get(&first.id).unwrap(), first);
        assert_eq!(
            fs::read_to_string(reopened.path()).unwrap().lines().count(),
            1
        );

        let mut reopened = reopened;
        assert_eq!(reopened.remove(&first.id).unwrap(), first);
        assert!(File::open(reopened.path()).unwrap().list().is_empty());
        assert!(reopened.remove(&first.id).is_err());

        for bad in [
            Entry::new("not a schedule", "x"),
            Entry::new("every 1h", "  "),
        ] {
            assert!(file.add(bad, now).is_err());
        }
        // The default id is `sched_<unixnano>`, so two entries added for the
        // same instant collide rather than silently overwrite each other.
        assert!(file.add(Entry::new("every 2h", "y"), now).is_err());
        let mut clash = Entry::new("every 2h", "y");
        clash.id = "sched_a".into();
        file.add(clash.clone(), now).unwrap();
        assert!(file.add(clash, now).is_err());
    }
}
