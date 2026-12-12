//! Writing a session file, synchronously, to anything that takes bytes.

use crate::proto::{self, record::Payload};
use crate::{FORMAT_VERSION, MAGIC, MAX_RECORD_BYTES};
use prost::Message;
use std::io::{self, ErrorKind, Write};

/// Why [`SessionWriter::append`] refused a record: it is longer than [`MAX_RECORD_BYTES`],
/// so no reader would accept it. Carried inside the `io::Error` (of kind `InvalidInput`)
/// the append returns, for a caller to tell this apart from a failed write.
#[derive(Debug, thiserror::Error)]
#[error("a {bytes}-byte record is over the {MAX_RECORD_BYTES}-byte limit")]
pub struct RecordTooLarge {
    /// How long the record would have been, its length prefix not counted.
    pub bytes: usize,
}

impl RecordTooLarge {
    /// The refusal `err` carries, if it is one.
    pub fn of(err: &io::Error) -> Option<&RecordTooLarge> {
        err.get_ref()?.downcast_ref()
    }
}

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
    /// started. The record goes to `inner` in a single `write_all`. A record longer than
    /// [`MAX_RECORD_BYTES`] is refused with [`RecordTooLarge`], and nothing is written, so
    /// everything this writes can be read back.
    pub fn append(&mut self, elapsed_us: u64, payload: Payload) -> io::Result<()> {
        let record = proto::Record {
            elapsed_us,
            payload: Some(payload),
        };
        let bytes = record.encoded_len();
        if bytes > MAX_RECORD_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                RecordTooLarge { bytes },
            ));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionReader, testdata};

    #[test]
    fn record_over_the_limit_is_refused_and_not_written() {
        let mut writer = SessionWriter::new(Vec::new(), testdata::header(5)).unwrap();
        let before = writer.inner.len();
        let err = writer
            .append(1, testdata::route_over_limit_by(1))
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            RecordTooLarge::of(&err).map(|e| e.bytes),
            Some(MAX_RECORD_BYTES + 1)
        );
        assert_eq!(writer.inner.len(), before, "nothing written");

        // The largest record allowed is written, and read back.
        writer.append(2, testdata::route_over_limit_by(0)).unwrap();
        let bytes = writer.into_inner();
        let mut reader = SessionReader::new(bytes.as_slice()).unwrap();
        let records: Vec<_> = reader.by_ref().map(Result::unwrap).collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].encoded_len(), MAX_RECORD_BYTES);
        assert!(!reader.truncated());
    }

    #[test]
    fn other_errors_are_not_refusals() {
        assert!(RecordTooLarge::of(&io::Error::other("disk full")).is_none());
        assert!(RecordTooLarge::of(&io::Error::from(ErrorKind::InvalidInput)).is_none());
    }
}
