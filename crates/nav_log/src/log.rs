//! Recording a session on a thread of its own, so the app's UI thread never waits on disk.

use crate::proto::{self, record::Payload, text_log};
use crate::{RecordTooLarge, SessionWriter, file_name, prune};
use prost::Message;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The longest a written record waits to be flushed: one that doesn't flush by itself
/// reaches the disk within this long of being written, whether the trip then goes quiet or
/// more such records keep coming, so a crash loses about a second of them at most.
const IDLE_FLUSH: Duration = Duration::from_secs(1);

// Bound both small log lines and bursts of large routes. An otherwise empty queue
// can always take one record of the largest size the format allows.
const QUEUE_RECORDS: usize = 1024;
const QUEUE_BYTES: usize = crate::MAX_RECORD_BYTES;

struct Entry {
    elapsed_us: u64,
    payload: Payload,
    bytes: usize,
    refused: Option<RecordTooLarge>,
}

#[derive(Default)]
struct QueueStats {
    bytes: AtomicUsize,
    dropped: AtomicUsize,
}

/// The session files this process is recording to, from [`SessionLog::start`] until the
/// recording thread has closed the file (or never started). No two sessions here share a
/// file, and [`prune`] never deletes one of these.
static RECORDING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn recording() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    // Nothing panics while holding the lock, and the set is whole between calls anyway.
    RECORDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a [`SessionLog`] in this process is still recording to `path`. Paths are
/// compared as given, so `path` must name the file through the same directory that was
/// given to [`SessionLog::start`].
pub(crate) fn is_recording(path: &Path) -> bool {
    recording().contains(path)
}

/// A session file's place in [`RECORDING`], given up when dropped.
struct Reservation(PathBuf);

impl Reservation {
    /// Reserves the file in `dir` named for `started_unix_ms`, or for the first millisecond
    /// after it whose file no session in this process is recording to. Doesn't touch the
    /// disk.
    fn new(dir: &Path, started_unix_ms: i64) -> Reservation {
        let mut recording = recording();
        // file_name writes a negative time as 0, so start there to step past taken names.
        let mut ms = started_unix_ms.max(0);
        loop {
            let path = dir.join(file_name(ms));
            if recording.insert(path.clone()) {
                return Reservation(path);
            }
            ms = ms.saturating_add(1);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        recording().remove(&self.0);
    }
}

/// A navigation session being recorded to a file on its own thread.
///
/// The app calls this from its UI thread, so nothing here waits on the disk or fails:
/// [`start`](Self::start) returns before the file exists, and [`append`](Self::append) only
/// queues. If the file can't be written, records are dropped, and [`finish`](Self::finish)
/// is where the error comes out; a broken log never gets in the way of navigating.
///
/// What is written is flushed after each fix and each error-level log line, since those
/// are what a diagnosis needs if the app dies, and otherwise after a second without new
/// records. Records are written in the order they were queued. Each is stamped with the
/// time since `start` when its `append` was called, so records queued from different
/// threads at nearly the same moment may appear a few microseconds out of order by
/// `elapsed_us`.
pub struct SessionLog {
    path: PathBuf,
    started: Instant,
    sender: SyncSender<Entry>,
    stats: Arc<QueueStats>,
    /// The recording thread, or why it couldn't be started.
    thread: Result<JoinHandle<io::Result<()>>, io::Error>,
}

impl SessionLog {
    /// Starts recording a session in `dir`, to the file named for the header's start time,
    /// keeping at most `keep` session files there including this one, oldest deleted first
    /// (`keep` of 0 is treated as 1: the session being recorded is always kept). Creates
    /// the directory if needed. Returns at once, and never fails: any trouble with the file
    /// comes out of [`finish`](Self::finish).
    ///
    /// Two sessions recording at once in this process never share a file: if one still
    /// has the name, as when a session that ended is still being written as the next one
    /// starts in the same millisecond, this one is named for the next free millisecond. A
    /// file left at the name by an earlier run, whose session started in the same
    /// millisecond (a clock that reads zero or less names every session 0), is replaced,
    /// and the new session says so in a warning line after its header. No file is deleted
    /// until the new header has been flushed. Sessions still being written are never deleted,
    /// so while more than `keep` are, the directory holds them all.
    pub fn start(dir: PathBuf, keep: usize, header: proto::SessionHeader) -> SessionLog {
        Self::start_with(dir, keep, header, IDLE_FLUSH)
    }

    /// [`start`](Self::start), with the wait before an idle flush given.
    fn start_with(
        dir: PathBuf,
        keep: usize,
        header: proto::SessionHeader,
        idle_flush: Duration,
    ) -> SessionLog {
        let reservation = Reservation::new(&dir, header.started_unix_ms);
        let path = reservation.0.clone();
        let started = Instant::now();
        let (sender, receiver) = mpsc::sync_channel(QUEUE_RECORDS);
        let stats = Arc::new(QueueStats::default());
        let recording = Recording {
            dir,
            keep: keep.max(1),
            reservation,
            stats: stats.clone(),
            idle_flush,
        };
        // If the thread can't be spawned, the closure is dropped and the name given up.
        let thread = thread::Builder::new()
            .name("nav-log".into())
            .spawn(move || recording.run(header, receiver));
        SessionLog {
            path,
            started,
            sender,
            stats,
            thread,
        }
    }

    /// Where the session is written, or will be once the recording thread has created
    /// it: `dir` joined with [`file_name`] of the header's start time, or of the first
    /// free millisecond after it (see [`start`](Self::start)).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queues a record, stamped with the time since [`start`](Self::start) was called.
    /// Never waits for disk or queue space. If the queue is full, drops the incoming
    /// record. The file ends with a count of these losses and finishing reports an error.
    pub fn append(&self, payload: Payload) {
        let elapsed_us = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let record = proto::Record {
            elapsed_us,
            payload: Some(payload),
        };
        let mut bytes = record.encoded_len();
        let mut payload = record.payload.unwrap();
        // Retain only a diagnostic for a record that cannot be written.
        let refused = if bytes > crate::MAX_RECORD_BYTES {
            let err = RecordTooLarge { bytes };
            payload = note(
                text_log::Level::Error,
                format!("dropped a {} record: {err}", kind(&payload)),
            );
            bytes = 0; // Small fixed-size diagnostic, bounded by the entry count.
            Some(err)
        } else {
            None
        };
        let reserved =
            self.stats
                .bytes
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    (used + bytes <= QUEUE_BYTES).then_some(used + bytes)
                });
        if reserved.is_ok() {
            let entry = Entry {
                elapsed_us,
                payload,
                bytes,
                refused,
            };
            if self.sender.try_send(entry).is_ok() {
                return;
            }
            self.stats.bytes.fetch_sub(bytes, Ordering::Relaxed);
        }
        self.stats.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Stops recording: everything queued is written, flushed and synced to disk. Returns
    /// at once, never fails and never panics; [`Finishing::wait`] waits for that and says
    /// whether recording hit an I/O error. Dropping a `SessionLog` instead also writes
    /// everything queued, but leaves no way to wait for it or hear how it went.
    pub fn finish(self) -> Finishing {
        let SessionLog { sender, thread, .. } = self;
        // Disconnecting the channel is the signal to finish: the thread drains what is
        // queued and then sees the disconnect.
        drop(sender);
        Finishing(thread)
    }
}

/// A session that [`SessionLog::finish`] has stopped, still being written on its recording
/// thread, or one whose recording thread never started.
#[derive(Debug)]
pub struct Finishing(Result<JoinHandle<io::Result<()>>, io::Error>);

impl Finishing {
    /// Waits until the session has been completely written and synced, and says whether
    /// that went without an error. When the recording thread never started, its error is
    /// the result at once; when it panicked, the result is an error saying so.
    pub fn wait(self) -> io::Result<()> {
        match self.0 {
            Ok(handle) => handle.join().unwrap_or_else(|_| {
                Err(io::Error::other(
                    "the session log's recording thread panicked",
                ))
            }),
            Err(err) => Err(err),
        }
    }
}

/// What the recording thread needs to know to write the session.
struct Recording {
    dir: PathBuf,
    keep: usize,
    /// The session file's name, held until the thread is done with the file.
    reservation: Reservation,
    stats: Arc<QueueStats>,
    idle_flush: Duration,
}

impl Recording {
    /// The recording thread: opens the file, prunes, writes records until the channel is
    /// disconnected, then flushes and syncs. On the first I/O error it stops writing but
    /// keeps receiving, so senders never notice, and returns that error at the end.
    fn run(self, header: proto::SessionHeader, receiver: Receiver<Entry>) -> io::Result<()> {
        // Trouble that doesn't stop recording: a failed prune, which leaves old files
        // behind, or a record refused as too large. Reported only when nothing worse
        // happened.
        let mut lesser = None;
        let mut error = None;
        let mut writer = match self.open(header) {
            Ok(writer) => Some(writer),
            Err(err) => {
                error = Some(err);
                None
            }
        };
        // Only prune once the new file has a readable header.
        if writer.is_some()
            && let Err(err) = prune(&self.dir, self.keep)
        {
            lesser = Some(err);
        }
        // The header was flushed before publishing the file.
        let mut unflushed_since: Option<Instant> = None;
        let mut last_elapsed_us = 0;
        loop {
            let entry = if let Some(since) = unflushed_since {
                let wait = self.idle_flush.saturating_sub(since.elapsed());
                // Checked before receiving, so records that keep coming can't put the
                // flush off for good.
                let received = if wait.is_zero() {
                    Err(RecvTimeoutError::Timeout)
                } else {
                    receiver.recv_timeout(wait)
                };
                match received {
                    Ok(entry) => entry,
                    Err(RecvTimeoutError::Timeout) => {
                        unflushed_since = None;
                        if let Some(w) = writer.as_mut()
                            && let Err(err) = w.flush()
                        {
                            fail(&mut writer, &mut error, err);
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match receiver.recv() {
                    Ok(entry) => entry,
                    Err(_) => break,
                }
            };
            let Entry {
                elapsed_us,
                payload,
                bytes,
                refused,
            } = entry;
            self.stats.bytes.fetch_sub(bytes, Ordering::Relaxed);
            last_elapsed_us = elapsed_us;
            let Some(w) = writer.as_mut() else {
                continue;
            };
            if let Some(err) = refused {
                lesser.get_or_insert_with(|| io::Error::new(ErrorKind::InvalidInput, err));
            }
            let urgent = flushes_at_once(&payload);
            let written = w.append(elapsed_us, payload).and_then(|()| {
                if urgent {
                    w.flush().map(|()| true)
                } else {
                    Ok(false)
                }
            });
            match written {
                Ok(true) => unflushed_since = None,
                Ok(false) => {
                    unflushed_since.get_or_insert_with(Instant::now);
                }
                Err(err) => fail(&mut writer, &mut error, err),
            }
        }
        let dropped = self.stats.dropped.load(Ordering::Relaxed);
        if dropped > 0
            && let Some(w) = writer.as_mut()
        {
            let message = format!("queue full: dropped {dropped} records");
            lesser.get_or_insert_with(|| io::Error::other(message.clone()));
            if let Err(err) = w.append(last_elapsed_us, note(text_log::Level::Error, message)) {
                fail(&mut writer, &mut error, err);
            }
        }
        if let Some(w) = writer
            && let Err(err) = close(w, &self.dir)
        {
            error.get_or_insert(err);
        }
        match error.or(lesser) {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Creates the directory and the session file, and starts the file with the header.
    /// A file already at the path is from an earlier run (in this process the name is
    /// reserved), so it is replaced, and a warning line after the header says so.
    fn open(&self, header: proto::SessionHeader) -> io::Result<SessionWriter<BufWriter<File>>> {
        let path = &self.reservation.0;
        fs::create_dir_all(&self.dir)?;
        // Publish only after the header reaches the file. Until then even a concurrent
        // prune ignores it, and a failed write leaves a same-name session intact.
        let (file, temporary) = tempfile::NamedTempFile::new_in(&self.dir)?.into_parts();
        let mut writer = SessionWriter::new(BufWriter::new(file), header)?;
        if path.try_exists()? {
            writer.append(
                0,
                note(
                    text_log::Level::Warning,
                    "replaced an earlier session's file of the same name (sessions that start \
                     in the same millisecond, or while the clock reads zero or less, share a \
                     name)"
                        .into(),
                ),
            )?;
        }
        writer.flush()?;
        temporary.persist(path).map_err(|err| err.error)?;
        Ok(writer)
    }
}

/// A line of this crate's own in the session's log.
fn note(level: text_log::Level, message: String) -> Payload {
    Payload::Text(proto::TextLog {
        level: level as i32,
        source: text_log::Source::Rust as i32,
        message: format!("nav_log: {message}"),
    })
}

/// What kind of record a payload makes, for saying which was dropped.
fn kind(payload: &Payload) -> &'static str {
    match payload {
        Payload::Header(_) => "header",
        Payload::Fix(_) => "fix",
        Payload::Route(_) => "route",
        Payload::Command(_) => "command",
        Payload::LocationProblem(_) => "location problem",
        Payload::State(_) => "state",
        Payload::Outcome(_) => "outcome",
        Payload::RerouteRequest(_) => "reroute request",
        Payload::Spoken(_) => "spoken",
        Payload::Text(_) => "text",
    }
}

/// Whether a record is flushed as soon as it is written: a fix, which a replay can't do
/// without, or an error-level log line, which is likely the last thing before trouble.
fn flushes_at_once(payload: &Payload) -> bool {
    match payload {
        Payload::Fix(_) => true,
        Payload::Text(text) => text.level == text_log::Level::Error as i32,
        _ => false,
    }
}

/// Stops writing after an error, keeping the first error, and drops the buffered bytes
/// unwritten rather than risk adding a torn record after the failure.
fn fail(
    writer: &mut Option<SessionWriter<BufWriter<File>>>,
    error: &mut Option<io::Error>,
    err: io::Error,
) {
    if let Some(w) = writer.take() {
        let (_file, _unwritten) = w.into_inner().into_parts();
    }
    error.get_or_insert(err);
}

/// Flushes the session and syncs it to disk, then syncs `dir`, which holds it, so that
/// the file's name is on disk too: a finished session survives a power loss.
fn close(writer: SessionWriter<BufWriter<File>>, dir: &Path) -> io::Result<()> {
    let file = writer
        .into_inner()
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.sync_all()?;
    sync_dir(dir)
}

/// Syncs a directory, so the names in it survive a power loss.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Windows can't open a directory as a file to sync it, so there the file's own sync is
/// all there is.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionReader, list, testdata};

    /// The records readable from `path` right now, torn tail or not; none if the file
    /// doesn't exist or doesn't have its start yet.
    fn readable(path: &Path) -> Vec<proto::Record> {
        let Ok(file) = File::open(path) else {
            return Vec::new();
        };
        let Ok(reader) = SessionReader::new(file) else {
            return Vec::new();
        };
        reader
            .map(|record| record.expect("no corruption"))
            .collect()
    }

    /// Polls until `done` holds or `limit` has passed; whether it held.
    fn poll(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if done() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn spoken(text: &str) -> Payload {
        Payload::Spoken(proto::Spoken { text: text.into() })
    }

    #[test]
    fn finished_session_reads_back_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let header = testdata::header(1_765_395_045_123);
        let log = SessionLog::start(dir.path().join("logs"), 10, header.clone());
        let path = log.path().to_path_buf();
        assert_eq!(path, dir.path().join("logs/nav-1765395045123.cnavlog"));
        let payloads = testdata::every_payload();
        for payload in &payloads {
            log.append(payload.clone());
        }
        log.finish().wait().unwrap();

        let mut reader = SessionReader::new(File::open(&path).unwrap()).unwrap();
        let records: Vec<_> = reader.by_ref().map(Result::unwrap).collect();
        assert!(!reader.truncated());
        assert_eq!(records[0].elapsed_us, 0);
        assert_eq!(records[0].payload, Some(Payload::Header(header)));
        let rest: Vec<_> = records[1..].iter().map(|r| r.payload.clone()).collect();
        assert_eq!(rest, payloads.into_iter().map(Some).collect::<Vec<_>>());
        assert!(
            records
                .windows(2)
                .all(|w| w[0].elapsed_us <= w[1].elapsed_us)
        );
    }

    #[test]
    fn keeps_only_the_newest_sessions() {
        let dir = tempfile::tempdir().unwrap();
        for t in 1..=5 {
            fs::write(dir.path().join(file_name(t * 1000)), b"old").unwrap();
        }
        let log = SessionLog::start(dir.path().to_path_buf(), 3, testdata::header(10_000));
        log.append(spoken("hello"));
        log.finish().wait().unwrap();
        let times: Vec<i64> = list(dir.path())
            .unwrap()
            .iter()
            .map(|f| f.started_unix_ms)
            .collect();
        assert_eq!(times, [10_000, 5_000, 4_000]);
    }

    #[test]
    fn keep_zero_keeps_the_new_session() {
        let dir = tempfile::tempdir().unwrap();
        for t in 1..=2 {
            fs::write(dir.path().join(file_name(t * 1000)), b"old").unwrap();
        }
        let log = SessionLog::start(dir.path().to_path_buf(), 0, testdata::header(10_000));
        log.finish().wait().unwrap();
        let files = list(dir.path()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].started_unix_ms, 10_000);
        assert_eq!(readable(&files[0].path).len(), 1);
    }

    #[test]
    fn unusable_dir_is_reported_at_finish() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, b"not a directory").unwrap();
        let log = SessionLog::start(blocker.join("logs"), 3, testdata::header(10_000));
        let started = Instant::now();
        for payload in testdata::every_payload() {
            log.append(payload);
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(log.finish().wait().is_err());
    }

    #[test]
    fn fix_is_flushed_at_once() {
        let dir = tempfile::tempdir().unwrap();
        // An idle flush an hour away, so only the fix can be what flushes.
        let log = SessionLog::start_with(
            dir.path().to_path_buf(),
            3,
            testdata::header(10_000),
            Duration::from_secs(3600),
        );
        log.append(spoken("before the fix"));
        thread::sleep(Duration::from_millis(100));
        assert!(
            poll(Duration::from_secs(3), || readable(log.path()).len() == 1),
            "only the header should be flushed"
        );
        log.append(Payload::Fix(testdata::fix_full(1000)));
        assert!(poll(Duration::from_secs(3), || readable(log.path()).len() == 3));
        drop(log);
    }

    #[test]
    fn error_log_is_flushed_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = SessionLog::start_with(
            dir.path().to_path_buf(),
            3,
            testdata::header(10_000),
            Duration::from_secs(3600),
        );
        log.append(Payload::Text(proto::TextLog {
            level: text_log::Level::Error as i32,
            source: text_log::Source::Dart as i32,
            message: "trouble".into(),
        }));
        assert!(poll(Duration::from_secs(3), || readable(log.path()).len() == 2));
        drop(log);
    }

    #[test]
    fn quiet_session_is_flushed_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let log = SessionLog::start(dir.path().to_path_buf(), 3, testdata::header(10_000));
        log.append(spoken("turn left"));
        assert!(poll(Duration::from_secs(5), || readable(log.path()).len() == 2));
        drop(log);
    }

    #[test]
    fn busy_session_is_flushed_while_records_keep_coming() {
        let dir = tempfile::tempdir().unwrap();
        let log = SessionLog::start_with(
            dir.path().to_path_buf(),
            3,
            testdata::header(10_000),
            Duration::from_millis(200),
        );
        // Never 200 ms without a record, and far too few bytes to fill the buffer, so
        // only the deadline can be what flushes.
        let flushed = poll(Duration::from_secs(3), || {
            log.append(spoken("x"));
            readable(log.path()).len() >= 2
        });
        assert!(flushed);
        drop(log);
    }

    #[test]
    fn dropped_session_is_still_complete() {
        let dir = tempfile::tempdir().unwrap();
        let log = SessionLog::start(dir.path().to_path_buf(), 3, testdata::header(10_000));
        let path = log.path().to_path_buf();
        for i in 0..100 {
            log.append(spoken(&format!("announcement {i}")));
        }
        drop(log);
        assert!(poll(Duration::from_secs(3), || {
            let Ok(file) = File::open(&path) else {
                return false;
            };
            let Ok(mut reader) = SessionReader::new(file) else {
                return false;
            };
            let count = reader.by_ref().filter(Result::is_ok).count();
            count == 101 && !reader.truncated()
        }));
    }

    /// The payloads of the records readable from `path`.
    fn payloads(path: &Path) -> Vec<Payload> {
        readable(path)
            .into_iter()
            .map(|record| record.payload.expect("a payload"))
            .collect()
    }

    /// The text of a log line record.
    fn message(payload: &Payload) -> &str {
        match payload {
            Payload::Text(text) => &text.message,
            other => panic!("expected a log line, got {other:?}"),
        }
    }

    #[test]
    fn session_still_being_written_is_not_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let first = SessionLog::start(dir.path().to_path_buf(), 1, testdata::header(10_000));
        first.append(Payload::Fix(testdata::fix_full(1000)));
        assert!(poll(Duration::from_secs(3), || readable(first.path())
            .len()
            == 2));

        // The first session has ended but not been written out when the next one starts,
        // keeping only one.
        let second = SessionLog::start(dir.path().to_path_buf(), 1, testdata::header(20_000));
        second.append(Payload::Fix(testdata::fix_full(2000)));
        // Once its fix is on disk, its prune has run.
        assert!(poll(Duration::from_secs(3), || readable(second.path())
            .len()
            == 2));
        assert!(first.path().exists());
        first.append(spoken("still recording"));
        let first_path = first.path().to_path_buf();
        first.finish().wait().unwrap();
        assert_eq!(readable(&first_path).len(), 3);
        second.finish().wait().unwrap();

        // Finished now, it goes at the next start.
        let third = SessionLog::start(dir.path().to_path_buf(), 1, testdata::header(30_000));
        third.finish().wait().unwrap();
        let times: Vec<i64> = list(dir.path())
            .unwrap()
            .iter()
            .map(|f| f.started_unix_ms)
            .collect();
        assert_eq!(times, [30_000]);
    }

    #[test]
    fn sessions_starting_in_the_same_millisecond_get_files_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let start = |t| SessionLog::start(dir.path().to_path_buf(), 10, testdata::header(t));
        let logs = [start(10_000), start(10_000), start(-5), start(0)];
        let names: Vec<_> = logs.iter().map(|log| log.path().to_path_buf()).collect();
        for (log, name) in logs.iter().zip(["a", "b", "c", "d"]) {
            log.append(spoken(name));
        }
        for log in logs {
            log.finish().wait().unwrap();
        }
        let expected = [10_000, 10_001, 0, 1].map(|t| dir.path().join(file_name(t)));
        assert_eq!(names, expected);
        for ((path, name), t) in names
            .iter()
            .zip(["a", "b", "c", "d"])
            .zip([10_000, 10_000, -5, 0])
        {
            assert_eq!(
                payloads(path),
                [Payload::Header(testdata::header(t)), spoken(name)],
                "{path:?}"
            );
        }
    }

    #[test]
    fn file_left_by_an_earlier_session_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        for t in 1..=4 {
            fs::write(dir.path().join(file_name(t * 1000)), b"old").unwrap();
        }
        fs::write(dir.path().join(file_name(10_000)), b"old and the same name").unwrap();
        let log = SessionLog::start(dir.path().to_path_buf(), 3, testdata::header(10_000));
        let path = log.path().to_path_buf();
        log.append(spoken("hello"));
        log.finish().wait().unwrap();

        assert_eq!(path, dir.path().join(file_name(10_000)));
        let records = payloads(&path);
        assert_eq!(records.len(), 3);
        assert_eq!(records[0], Payload::Header(testdata::header(10_000)));
        assert!(message(&records[1]).contains("replaced"), "{records:?}");
        assert_eq!(records[2], spoken("hello"));
        let times: Vec<i64> = list(dir.path())
            .unwrap()
            .iter()
            .map(|f| f.started_unix_ms)
            .collect();
        assert_eq!(times, [10_000, 4_000, 3_000]);
    }

    #[test]
    fn session_that_cannot_be_created_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for t in 1..=4 {
            fs::write(dir.path().join(file_name(t * 1000)), b"old").unwrap();
        }
        // A directory where the session's file would go can't be replaced.
        fs::create_dir(dir.path().join(file_name(10_000))).unwrap();
        let log = SessionLog::start(dir.path().to_path_buf(), 1, testdata::header(10_000));
        log.append(spoken("lost"));
        assert!(log.finish().wait().is_err());
        assert_eq!(list(dir.path()).unwrap().len(), 4);
        assert!(dir.path().join(file_name(10_000)).is_dir());
    }

    #[test]
    fn failed_header_preserves_existing_sessions_and_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        for ms in [1000, 2000] {
            SessionLog::start(dir.path().to_owned(), 2, testdata::header(ms))
                .finish()
                .wait()
                .unwrap();
        }
        let before = list(dir.path()).unwrap();
        let mut header = testdata::header(2000);
        header.app_version = "x".repeat(crate::MAX_RECORD_BYTES);
        let err = SessionLog::start(dir.path().to_owned(), 1, header)
            .finish()
            .wait()
            .unwrap_err();
        assert!(RecordTooLarge::of(&err).is_some());
        assert_eq!(list(dir.path()).unwrap(), before);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        assert_eq!(
            payloads(&before[0].path),
            [Payload::Header(testdata::header(2000))]
        );
    }

    #[test]
    fn record_too_large_is_dropped_and_said_and_recording_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let log = SessionLog::start(dir.path().to_path_buf(), 3, testdata::header(10_000));
        let path = log.path().to_path_buf();
        log.append(testdata::route_over_limit_by(1));
        log.append(spoken("after"));
        let err = log.finish().wait().unwrap_err();
        assert!(RecordTooLarge::of(&err).is_some(), "{err}");

        let records = payloads(&path);
        assert_eq!(records.len(), 3);
        assert!(
            message(&records[1]).starts_with("nav_log: dropped a route record"),
            "{records:?}"
        );
        assert_eq!(records[2], spoken("after"));
    }

    #[test]
    fn stalled_writer_bounds_bytes_and_entries_and_reports_losses() {
        let dir = tempfile::tempdir().unwrap();
        let header = testdata::header(1000);
        let reservation = Reservation::new(dir.path(), header.started_unix_ms);
        let path = reservation.0.clone();
        let stats = Arc::new(QueueStats::default());
        let recording = Recording {
            dir: dir.path().to_owned(),
            keep: 1,
            reservation,
            stats: stats.clone(),
            idle_flush: IDLE_FLUSH,
        };
        // Keep the consumer stopped until both limits have been exercised.
        let (sender, receiver) = mpsc::sync_channel(2);
        let (resume, paused) = mpsc::channel();
        let log = SessionLog {
            path: path.clone(),
            started: Instant::now(),
            sender,
            stats: stats.clone(),
            thread: Ok(thread::spawn(move || {
                paused.recv().unwrap();
                recording.run(header, receiver)
            })),
        };
        log.append(spoken("first"));
        let first_bytes = stats.bytes.load(Ordering::Relaxed);
        assert!(first_bytes > 0);
        // Simulate other queued bytes without allocating a 64 MiB route.
        stats.bytes.store(QUEUE_BYTES, Ordering::Relaxed);
        log.append(spoken("over byte limit"));
        assert_eq!(
            stats.bytes.swap(first_bytes, Ordering::Relaxed),
            QUEUE_BYTES
        );
        log.append(spoken("second"));
        log.append(spoken("over entry limit"));
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 2);
        resume.send(()).unwrap();
        let err = log.finish().wait().unwrap_err();
        assert_eq!(stats.bytes.load(Ordering::Relaxed), 0);
        assert!(err.to_string().contains("dropped 2 records"));
        let records = payloads(&path);
        assert_eq!(records.len(), 4);
        assert_eq!(records[1..3], [spoken("first"), spoken("second")]);
        assert!(message(&records[3]).contains("dropped 2 records"));
    }

    #[test]
    fn finish_without_a_recording_thread_gives_its_error() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let log = SessionLog {
            path: PathBuf::from("nowhere"),
            started: Instant::now(),
            sender,
            stats: Arc::default(),
            thread: Err(io::Error::other("no threads to be had")),
        };
        log.append(spoken("dropped"));
        let err = log.finish().wait().unwrap_err();
        assert_eq!(err.to_string(), "no threads to be had");
    }
}
