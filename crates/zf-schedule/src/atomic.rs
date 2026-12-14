//! Crash-safe whole-file replacement.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::error::{Result, ScheduleError};

/// Writes `data` beside `path` and renames it into place, so a reader never
/// sees half a file and a crash leaves the previous set intact.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let (temp_path, mut temp) = create_temp(dir)?;
    let written = temp.write_all(data).and_then(|()| temp.flush());
    drop(temp);
    if let Err(error) = written {
        let _ = fs::remove_file(&temp_path);
        return Err(ScheduleError::Io(error));
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(ScheduleError::Io(error));
    }
    Ok(())
}

/// A uniquely named temporary file beside the target.
fn create_temp(dir: &Path) -> Result<(PathBuf, fs::File)> {
    use std::io::ErrorKind;
    for attempt in 0..32u32 {
        let candidate = dir.join(format!(".schedules-{}-{attempt}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ScheduleError::Io(error)),
        }
    }
    Err(ScheduleError::Io(std::io::Error::other(
        "could not create a temporary schedules file",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_target_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("schedules.jsonl");
        write_atomic(&target, b"first\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "first\n");
        write_atomic(&target, b"second\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "second\n");
        let leftovers = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(leftovers, 0);
    }
}
