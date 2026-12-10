//! Finding and bounding the session files in a directory.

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
/// directory is left alone. A missing `dir` is an empty list rather than an error: no
/// session has been recorded there yet.
pub fn list(dir: &Path) -> io::Result<Vec<SessionFile>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(started) = entry.file_name().to_str().and_then(started_unix_ms) else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            // Deleted since the directory was read, as by another prune.
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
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
/// ever touched. A file that disappears before it can be deleted is not an error.
pub fn prune(dir: &Path, keep: usize) -> io::Result<Vec<PathBuf>> {
    let mut deleted = Vec::new();
    for file in list(dir)?.into_iter().skip(keep) {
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
}
