//! Recording a session on a thread of its own, so the app's UI thread never waits on disk.

use crate::proto::{self, record::Payload, text_log};
use crate::{SessionWriter, file_name, prune};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The longest a written record waits to be flushed: one that doesn't flush by itself
/// reaches the disk within this long of being written, whether the trip then goes quiet or
/// more such records keep coming, so a crash loses about a second of them at most.
const IDLE_FLUSH: Duration = Duration::from_secs(1);

/// A record on its way to the recording thread: its elapsed time and its payload.
type Entry = (u64, Payload);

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
    sender: Sender<Entry>,
    /// The recording thread, or why it couldn't be started.
    thread: Result<JoinHandle<io::Result<()>>, io::Error>,
}

impl SessionLog {
    /// Starts recording a session in `dir`, to the file named for the header's start
    /// time, keeping at most `keep` session files there including this one, oldest
    /// deleted first (`keep` of 0 is treated as 1: the session being recorded is always
    /// kept). Creates the directory if needed. Returns at once, and never fails: any
    /// trouble with the file comes out of [`finish`](Self::finish).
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
        let path = dir.join(file_name(header.started_unix_ms));
        let started = Instant::now();
        let (sender, receiver) = mpsc::channel();
        let recording = Recording {
            dir,
            keep: keep.max(1),
            path: path.clone(),
            idle_flush,
        };
        let thread = thread::Builder::new()
            .name("nav-log".into())
            .spawn(move || recording.run(header, receiver));
        SessionLog {
            path,
            started,
            sender,
            thread,
        }
    }

    /// Where the session is written, or will be once the recording thread has created
    /// it: `dir` joined with [`file_name`] of the header's start time.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queues a record, stamped with the time since [`start`](Self::start) was called.
    /// Never blocks on I/O, never fails and never panics, whatever has happened to the
    /// file; after a write error, records are quietly dropped.
    pub fn append(&self, payload: Payload) {
        let elapsed_us = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        // Sending fails only when the recording thread has gone, which it does only after
        // the sender is dropped or if it couldn't start; there's nothing to do then.
        let _ = self.sender.send((elapsed_us, payload));
    }

    /// Stops recording: everything queued is written, flushed and synced to disk. Returns
    /// at once; join the handle to wait for that and to learn whether recording hit an
    /// I/O error. Dropping a `SessionLog` instead also writes everything queued, but
    /// leaves no way to wait for it or hear how it went.
    pub fn finish(self) -> JoinHandle<io::Result<()>> {
        let SessionLog { sender, thread, .. } = self;
        // Disconnecting the channel is the signal to finish: the thread drains what is
        // queued and then sees the disconnect.
        drop(sender);
        match thread {
            Ok(handle) => handle,
            // The recording thread never started, so the error that stopped it is the
            // result. This spawn, like `thread::spawn`, panics only if the system still
            // can't start a thread.
            Err(err) => thread::spawn(move || Err(err)),
        }
    }
}

/// What the recording thread needs to know to write the session.
struct Recording {
    dir: PathBuf,
    keep: usize,
    path: PathBuf,
    idle_flush: Duration,
}

impl Recording {
    /// The recording thread: opens the file, writes records until the channel is
    /// disconnected, then flushes and syncs. On the first I/O error it stops writing but
    /// keeps receiving, so senders never notice, and returns that error at the end.
    fn run(self, header: proto::SessionHeader, receiver: Receiver<Entry>) -> io::Result<()> {
        let mut prune_error = None;
        let mut error = None;
        let mut writer = match self.open(header, &mut prune_error) {
            Ok(writer) => Some(writer),
            Err(err) => {
                error = Some(err);
                None
            }
        };
        // When the oldest record written but not yet flushed was written; the header is one.
        let mut unflushed_since = writer.is_some().then(Instant::now);
        loop {
            let (elapsed_us, payload) = if let Some(since) = unflushed_since {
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
            let Some(w) = writer.as_mut() else {
                continue;
            };
            let urgent = flushes_at_once(&payload);
            let written = w
                .append(elapsed_us, payload)
                .and_then(|()| if urgent { w.flush() } else { Ok(()) });
            match written {
                Ok(()) if urgent => unflushed_since = None,
                Ok(()) => {
                    unflushed_since.get_or_insert_with(Instant::now);
                }
                Err(err) => fail(&mut writer, &mut error, err),
            }
        }
        if let Some(w) = writer
            && let Err(err) = close(w)
        {
            error.get_or_insert(err);
        }
        // A failed prune leaves old files behind but doesn't stop recording, so it's
        // reported only when nothing worse happened.
        match error.or(prune_error) {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Creates the directory, makes room for the new file, and starts it with the header.
    /// A prune failure goes to `prune_error` and the file is opened anyway.
    fn open(
        &self,
        header: proto::SessionHeader,
        prune_error: &mut Option<io::Error>,
    ) -> io::Result<SessionWriter<BufWriter<File>>> {
        fs::create_dir_all(&self.dir)?;
        if let Err(err) = prune(&self.dir, self.keep - 1) {
            *prune_error = Some(err);
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)?;
        SessionWriter::new(BufWriter::new(file), header)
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

/// Flushes the session and syncs it to disk, so a finished session survives a power loss.
fn close(writer: SessionWriter<BufWriter<File>>) -> io::Result<()> {
    let file = writer
        .into_inner()
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.sync_all()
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
        log.finish().join().unwrap().unwrap();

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
        log.finish().join().unwrap().unwrap();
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
        log.finish().join().unwrap().unwrap();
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
        assert!(log.finish().join().unwrap().is_err());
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
        assert!(readable(log.path()).is_empty(), "nothing flushed yet");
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
}
