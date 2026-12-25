//! Service windows as files in a cache directory, and the clock that says when to build them.
//!
//! A server's window is far larger than its heap (see "Service window" in `docs/transit.md`),
//! so it is written to a file in a writable directory on local disk as it's built, published by
//! renaming, and mapped. A file is named by the build's manifest ID, the loaded feeds, the
//! window's first service date, and a hash of its key, and holds that key in its header, so a
//! restart maps the window it left behind instead of building it again.
//!
//! One server uses a cache directory at a time: opening one deletes the files of other builds
//! and feed sets, and whatever a crash left half written.

use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest as _, Sha256};
use valinor_gtfs::TimetableSet;
use valinor_transit::{BaseWindow, WINDOW_FILE_MAGIC, WindowKey};

use crate::error::StateError;
use crate::window::WindowPlan;

/// What says what time it is, for building windows before they're needed.
///
/// Queries carry their own `now`; this clock is only for the windows' own schedule,
/// so that a test can move time on without sleeping.
pub trait WallClock: fmt::Debug + Send + Sync {
    /// POSIX seconds now.
    fn now(&self) -> i64;

    /// Waits until `unix` or a little before; waking early is fine, since the caller checks
    /// again. It returns within a minute, so a waiting thread notices it's no longer needed.
    fn sleep_until(&self, unix: i64);
}

/// The system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl WallClock for SystemClock {
    fn now(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
            .unwrap_or(0)
    }

    fn sleep_until(&self, unix: i64) {
        let seconds = unix.saturating_sub(self.now()).clamp(1, 60);
        std::thread::sleep(Duration::from_secs(seconds.unsigned_abs()));
    }
}

/// A writable directory of window files for one build and feed set; see the module docs.
#[derive(Debug)]
pub struct WindowCache {
    directory: PathBuf,
    manifest_id: u64,
    /// A hash of the loaded feeds and their order.
    feed_set: [u8; 32],
}

/// Every window file's name starts with this.
const FILE_PREFIX: &str = "window-";

impl WindowCache {
    /// Opens `directory` for the windows of a build (by its manifest ID) and its loaded feeds.
    ///
    /// Checks that the directory can be written, then deletes the window files of other
    /// manifests and feed sets, and temporary files a crash left behind.
    ///
    /// # Errors
    ///
    /// If `directory` isn't a directory this process can create files in.
    pub fn open(
        directory: &Path,
        manifest_id: u64,
        set: &TimetableSet,
    ) -> Result<Self, StateError> {
        let unusable = |source| StateError::CacheDirectory {
            path: directory.to_owned(),
            source,
        };
        if !std::fs::metadata(directory).map_err(unusable)?.is_dir() {
            return Err(unusable(io::Error::new(
                ErrorKind::NotADirectory,
                "not a directory",
            )));
        }
        // Creating a file is the only real test of whether files can be created.
        tempfile::Builder::new()
            .prefix(".window-check-")
            .tempfile_in(directory)
            .map_err(unusable)?;
        let mut feed_set = Sha256::new();
        // Windows include route attributes. Keep assumed bike eligibility distinct from permission.
        feed_set.update(b"transit-window-feeds-3\n");
        for (feed, part) in set.feeds() {
            feed_set.update((feed.len() as u64).to_le_bytes());
            feed_set.update(feed.as_bytes());
            feed_set.update((part as u64).to_le_bytes());
        }
        let cache = Self {
            directory: directory.to_owned(),
            manifest_id,
            feed_set: feed_set.finalize().into(),
        };
        cache.remove_files(|name| !name.starts_with(&cache.set_prefix()));
        Ok(cache)
    }

    /// The directory's path.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// `window-<manifest>-<feed set>-`: every file of this build and feed set.
    fn set_prefix(&self) -> String {
        format!(
            "{FILE_PREFIX}{:016x}-{}-",
            self.manifest_id,
            hex(&self.feed_set[..8])
        )
    }

    /// Deletes window files whose names `doomed` picks, and every leftover temporary file.
    ///
    /// Best effort: a file left behind costs disk, never correctness.
    fn remove_files(&self, doomed: impl Fn(&str) -> bool) {
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let window = name.starts_with(FILE_PREFIX)
                && Path::new(name).extension().is_some_and(|ext| ext == "bin");
            let leftover = name.starts_with(".window-")
                && Path::new(name).extension().is_some_and(|ext| ext == "tmp");
            if leftover || (window && doomed(name)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Deletes this set's window files other than `keep`.
    pub(crate) fn remove_others(&self, keep: &[&WindowFile]) {
        let prefix = self.set_prefix();
        self.remove_files(|name| {
            name.starts_with(&prefix) && !keep.iter().any(|file| file.path.ends_with(name))
        });
    }

    /// What a window's file must hold: everything the layout depends on.
    fn key(&self, set: &TimetableSet, plan: &WindowPlan) -> WindowKey {
        let mut key = Sha256::new();
        key.update(WINDOW_FILE_MAGIC);
        key.update(self.manifest_id.to_le_bytes());
        key.update(self.feed_set);
        for part in set.parts() {
            key.update((part.compiled().stop_count() as u64).to_le_bytes());
            key.update((part.compiled().pattern_count() as u64).to_le_bytes());
            key.update(part.first_trip().to_le_bytes());
        }
        for day in &plan.service_days {
            key.update(day.date.into_inner().to_le_bytes());
            key.update(day.offset.into_inner().to_le_bytes());
        }
        for offsets in &plan.offsets {
            for offset in offsets {
                key.update(
                    offset
                        .map_or(i64::MIN, |o| i64::from(o.into_inner()))
                        .to_le_bytes(),
                );
            }
        }
        key.finalize().into()
    }

    /// The window `plan` lays out, mapped from its file here: the one already here if its key
    /// matches, else a new one, written and published by renaming.
    ///
    /// # Errors
    ///
    /// If the window can't be laid out, or its file can't be written or mapped.
    pub(crate) fn window(
        &self,
        set: &TimetableSet,
        plan: &WindowPlan,
    ) -> Result<(BaseWindow, WindowFile), StateError> {
        let key = self.key(set, plan);
        let first = plan
            .days
            .first()
            .map_or_else(String::new, |day| day.date.to_string());
        let name = format!("{}{first}-{}.bin", self.set_prefix(), hex(&key[..8]));
        let path = self.directory.join(&name);
        if let Ok(file) = File::open(&path)
            // SAFETY: a window file is only ever published by renaming over it, never modified.
            && let Ok(base) = unsafe { BaseWindow::map_window_file(&file, &key) }
        {
            return Ok((base, WindowFile::new(path, &file)));
        }
        let failed = |source| StateError::WindowFile {
            path: path.clone(),
            source,
        };
        let temp = tempfile::Builder::new()
            .prefix(&format!(".{name}."))
            .suffix(".tmp")
            .tempfile_in(&self.directory)
            .map_err(|error| failed(error.into()))?;
        let mut writer = temp.reopen().map_err(|error| failed(error.into()))?;
        valinor_transit::write_window_file(
            &plan.parts(set),
            &plan.service_days,
            &mut writer,
            &self.directory,
            &key,
        )
        .map_err(failed)?;
        writer.sync_all().map_err(|error| failed(error.into()))?;
        drop(writer);
        let file = temp
            .persist(&path)
            .map_err(|error| failed(error.error.into()))?;
        File::open(&self.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| failed(error.into()))?;
        // SAFETY: as above; this process wrote the file and nothing writes it now.
        let base = unsafe { BaseWindow::map_window_file(&file, &key) }.map_err(failed)?;
        Ok((base, WindowFile::new(path, &file)))
    }
}

/// A window's file, deleted once the window is retired and nothing holds it any more.
///
/// A window still in service when the process ends keeps its file, for the next start to map.
#[derive(Debug)]
pub(crate) struct WindowFile {
    path: PathBuf,
    identity: Option<FileIdentity>,
    retired: AtomicBool,
}

impl WindowFile {
    fn new(path: PathBuf, file: &File) -> Self {
        Self {
            identity: file.metadata().ok().as_ref().and_then(file_identity),
            path,
            retired: AtomicBool::new(false),
        }
    }

    /// Marks the window as replaced, so its file goes when the last holder lets go.
    pub(crate) fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    /// The file's path.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for WindowFile {
    fn drop(&mut self) {
        if !self.retired.load(Ordering::Acquire) {
            return;
        }
        // Only if the path still names this file: a window of the same name may have been
        // published over it since.
        let unchanged = self.identity.is_some()
            && std::fs::symlink_metadata(&self.path)
                .ok()
                .as_ref()
                .and_then(file_identity)
                == self.identity;
        if unchanged {
            // Best effort, as for any window file.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Which file a path names, to tell whether it was replaced.
type FileIdentity = (u64, u64);

#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "other platforms have no identity to give"
)]
fn file_identity(metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    Some((metadata.dev(), metadata.ino()))
}

/// Without a file identity, nothing can be told apart, so nothing is removed.
#[cfg(not(unix))]
fn file_identity(_metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    None
}

fn hex(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
