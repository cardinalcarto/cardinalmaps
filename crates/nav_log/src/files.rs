//! Finding and bounding the session files in a directory.

use crate::log::is_recording;
use crate::started_unix_ms;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// A session file found in a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile {
    /// Where the file is.
    pub path: PathBuf,
    /// When its session started, in Unix milliseconds, as its name says.
    pub started_unix_ms: i64,
    /// How large the file is, in bytes.
    pub bytes: u64,
}

/// The session files in `dir`, newest first by the start time in their names. Only regular
/// files whose names [`started_unix_ms`] accepts count, so anything else kept in the same
/// directory is left alone. An entry that can't be read or looked at is left out rather
/// than failing the whole list, so one bad file can't stop [`prune`] for good. A missing
/// `dir` is an empty list rather than an error: no session has been recorded there yet.
pub fn list(dir: &Path) -> io::Result<Vec<SessionFile>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut files = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Some(started) = entry.file_name().to_str().and_then(started_unix_ms) else {
            continue;
        };
        // Fails when the file was deleted since the directory was read, as by another
        // prune, or can't be looked at; either way it is no file to list.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        files.push(SessionFile {
            path: entry.path(),
            started_unix_ms: started,
            bytes: metadata.len(),
        });
    }
    files.sort_by(|a, b| {
        b.started_unix_ms
            .cmp(&a.started_unix_ms)
            .then_with(|| b.path.cmp(&a.path))
    });
    Ok(files)
}

/// Deletes the oldest session files in `dir` until at most `keep` remain, so recordings
/// can't fill the device; returns the paths it deleted. Only files [`list`] returns are
/// ever touched, and never one a [`SessionLog`](crate::SessionLog) in this process is still
/// writing: those count toward `keep`, and while there are more of them than `keep`, they
/// all remain. A file that disappears before it can be deleted is not an error.
pub fn prune(dir: &Path, keep: usize) -> io::Result<Vec<PathBuf>> {
    let (recording, finished): (Vec<_>, Vec<_>) = list(dir)?
        .into_iter()
        .partition(|file| is_recording(&file.path));
    let mut deleted = Vec::new();
    for file in finished
        .into_iter()
        .skip(keep.saturating_sub(recording.len()))
    {
        match fs::remove_file(&file.path) {
            Ok(()) => deleted.push(file.path),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_name;

    fn touch(dir: &Path, name: &str, bytes: usize) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, vec![0u8; bytes]).unwrap();
        path
    }

    /// Five sessions written out of order, and the foreign entries that must be ignored.
    fn populated() -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        for (i, t) in [30, 10, 50, 20, 40].into_iter().enumerate() {
            touch(dir.path(), &file_name(t), i + 1);
        }
        let foreign = vec![
            touch(dir.path(), "notes.txt", 3),
            touch(dir.path(), "nav-abc.cnavlog", 3),
            dir.path().join(file_name(60)),
            dir.path().join("subdir"),
        ];
        // A directory, even one named like a session, is not a session file.
        fs::create_dir(&foreign[2]).unwrap();
        fs::create_dir(&foreign[3]).unwrap();
        (dir, foreign)
    }

    #[test]
    fn lists_sessions_newest_first() {
        let (dir, _) = populated();
        let files = list(dir.path()).unwrap();
        let times: Vec<i64> = files.iter().map(|f| f.started_unix_ms).collect();
        assert_eq!(times, [50, 40, 30, 20, 10]);
        for file in &files {
            assert_eq!(file.path, dir.path().join(file_name(file.started_unix_ms)));
        }
        let sizes: Vec<u64> = files.iter().map(|f| f.bytes).collect();
        assert_eq!(sizes, [3, 5, 1, 4, 2]);
    }

    #[test]
    fn prune_deletes_oldest_and_spares_foreign_files() {
        let (dir, foreign) = populated();
        let deleted = prune(dir.path(), 2).unwrap();
        assert_eq!(deleted, [30, 20, 10].map(|t| dir.path().join(file_name(t))));
        let times: Vec<i64> = list(dir.path())
            .unwrap()
            .iter()
            .map(|f| f.started_unix_ms)
            .collect();
        assert_eq!(times, [50, 40]);
        assert!(foreign.iter().all(|path| path.exists()));

        assert!(prune(dir.path(), 2).unwrap().is_empty());
        assert_eq!(prune(dir.path(), 0).unwrap().len(), 2);
        assert!(list(dir.path()).unwrap().is_empty());
        assert!(foreign.iter().all(|path| path.exists()));
    }

    #[test]
    fn missing_dir_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("never-made");
        assert!(list(&missing).unwrap().is_empty());
        assert!(prune(&missing, 0).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn entries_that_cannot_be_looked_at_are_left_out() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        touch(&locked, &file_name(10), 1);
        // Its names can be read, but nothing in it can be looked at.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o400)).unwrap();
        let looked_at = fs::metadata(locked.join(file_name(10))).is_ok();
        let listed = list(&locked);
        let pruned = prune(&locked, 0);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        // Unless the test may look anyway, as root may.
        if !looked_at {
            assert!(listed.unwrap().is_empty());
            assert!(pruned.unwrap().is_empty());
            assert!(locked.join(file_name(10)).exists());
        }
    }
}
