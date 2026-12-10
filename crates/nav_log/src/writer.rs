//! Writing a session file, synchronously, to anything that takes bytes.

use crate::proto::{self, record::Payload};
use crate::{FORMAT_VERSION, MAGIC};
use prost::Message;
use std::io::{self, Write};

/// Writes a session file to any [`Write`]: the magic and version, the header, then each
/// record as it is appended. It buffers nothing itself and never seeks, so what reaches
/// `inner` is always a valid file followed by at most one partly written record; wrap a
/// `File` in a `BufWriter` for speed. [`SessionLog`](crate::SessionLog) is the writer the
/// app uses; this is the part of it that knows the format.
pub struct SessionWriter<W: Write> {
    inner: W,
}

impl<W: Write> SessionWriter<W> {
    /// Starts a session file in `inner`: writes the magic, the version byte and `header`
    /// as the first record, at elapsed time 0, so every file says what trip it is before
    /// anything else.
    pub fn new(mut inner: W, header: proto::SessionHeader) -> io::Result<Self> {
        inner.write_all(&MAGIC)?;
        inner.write_all(&[FORMAT_VERSION])?;
        let mut writer = SessionWriter { inner };
        writer.append(0, Payload::Header(header))?;
        Ok(writer)
    }

    /// Appends one record: `payload`, stamped `elapsed_us` microseconds after the session
    /// started. The record goes to `inner` in a single `write_all`.
    pub fn append(&mut self, elapsed_us: u64, payload: Payload) -> io::Result<()> {
        let record = proto::Record {
            elapsed_us,
            payload: Some(payload),
        };
        self.inner
            .write_all(&record.encode_length_delimited_to_vec())
    }

    /// Flushes `inner`, so the records appended so far reach whatever it writes to.
    pub fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }

    /// Gives back `inner`, for the caller to finish with: to flush and sync a file, or to
    /// look at the bytes written to a buffer.
    pub fn into_inner(self) -> W {
        self.inner
    }
}
