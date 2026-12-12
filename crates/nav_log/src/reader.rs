//! Reading a session file back.

use crate::proto;
use crate::{FORMAT_VERSION, MAGIC};
use prost::Message;
use std::io::{self, BufReader, ErrorKind, Read};

/// The largest record a reader accepts. Real records are a few hundred bytes, and a route
/// a few megabytes at most; a length beyond this means the file is damaged, and reading it
/// as a length would have the reader wait on, or allocate for, data that was never written.
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

/// Why a session file couldn't be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// Reading the underlying file failed.
    #[error("reading the session file failed: {0}")]
    Io(#[from] io::Error),
    /// The file doesn't start with [`MAGIC`] and a version byte, so it isn't a session
    /// file at all (or is shorter than those 8 bytes).
    #[error("not a navigation session file")]
    BadMagic,
    /// The file is a session file in a format version this reader doesn't know.
    #[error("unsupported session file format version {0}")]
    UnsupportedVersion(u8),
    /// The record whose length prefix starts at `offset` bytes into the file is damaged:
    /// its length is impossibly large, or its bytes are all there but don't decode. A torn
    /// last record is not damage; see [`SessionReader::truncated`].
    #[error("corrupt record at byte {offset}")]
    Corrupt {
        /// Where the damaged record's length prefix starts, from the start of the file.
        offset: u64,
    },
}

/// Reads a session file back, yielding its records in file order, the header first.
///
/// The writing process may have died partway through the last record, so a file that ends
/// inside a record ends iteration quietly, as if the torn record had never been started,
/// and [`truncated`](Self::truncated) says so afterwards. Damage anywhere else is an error,
/// yielded once, after which iteration ends: nothing after a bad record can be trusted to
/// start where the reader would look for it.
///
/// One kind of damage looks exactly like a torn tail: a length prefix that was damaged to
/// promise more bytes than the rest of the file holds. Everything after it is then taken
/// for the torn record, so [`torn_bytes`](Self::torn_bytes) says how much that was; a torn
/// tail far longer than the records around it is a sign of damage, not of a crash.
pub struct SessionReader<R: Read> {
    inner: BufReader<R>,
    /// Where the next record's length prefix starts, from the start of the file.
    offset: u64,
    /// Iteration has ended, by end of file or by error.
    done: bool,
    truncated: bool,
    /// How many bytes the torn record left at the end of the file.
    torn_bytes: u64,
}

impl<R: Read> SessionReader<R> {
    /// Opens a session for reading from `inner`, typically a `File`; it is buffered here.
    /// Checks the magic and the version byte, and reads no records: the header is the
    /// first thing iteration yields.
    pub fn new(inner: R) -> Result<Self, ReadError> {
        let mut inner = BufReader::new(inner);
        let mut start = [0u8; MAGIC.len() + 1];
        let got = read_up_to(&mut inner, &mut start)?;
        if got < start.len() || start[..MAGIC.len()] != MAGIC {
            return Err(ReadError::BadMagic);
        }
        let version = start[MAGIC.len()];
        if version != FORMAT_VERSION {
            return Err(ReadError::UnsupportedVersion(version));
        }
        Ok(SessionReader {
            inner,
            offset: start.len() as u64,
            done: false,
            truncated: false,
            torn_bytes: 0,
        })
    }

    /// After iteration has ended: whether the file ended inside a record, which is what a
    /// writer dying mid-record leaves behind. False while iterating, after an error, and
    /// when the file ended exactly between records.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// After iteration has ended in a torn record ([`truncated`](Self::truncated)): how
    /// many bytes it left at the end of the file, its length prefix included, which were
    /// not read as a record. Zero otherwise.
    pub fn torn_bytes(&self) -> u64 {
        if self.truncated { self.torn_bytes } else { 0 }
    }

    /// Reads the next record, or None at the end of the file, torn or not.
    fn read_record(&mut self) -> Result<Option<proto::Record>, ReadError> {
        let record_offset = self.offset;
        let corrupt = ReadError::Corrupt {
            offset: record_offset,
        };
        let Some((len, prefix_bytes)) = self.read_length()? else {
            return Ok(None);
        };
        let len = match usize::try_from(len) {
            Ok(len) if len <= MAX_RECORD_BYTES => len,
            _ => return Err(corrupt),
        };
        // Grow the buffer as bytes actually arrive rather than trusting the length up
        // front: a torn file may promise far more than it holds.
        let mut body = Vec::with_capacity(len.min(64 * 1024));
        (&mut self.inner).take(len as u64).read_to_end(&mut body)?;
        if body.len() < len {
            self.truncated = true;
            self.torn_bytes = prefix_bytes + body.len() as u64;
            return Ok(None);
        }
        self.offset = record_offset + prefix_bytes + len as u64;
        proto::Record::decode(body.as_slice())
            .map(Some)
            .map_err(|_| corrupt)
    }

    /// Reads a record's length prefix: the length and how many bytes the prefix took.
    /// None at the end of the file, setting `truncated` if it ended inside the prefix.
    fn read_length(&mut self) -> Result<Option<(u64, u64)>, ReadError> {
        let mut value: u64 = 0;
        // A u64 varint is at most 10 bytes; one that runs longer, or overflows in its
        // last byte, isn't a length this format could have written.
        for i in 0..10u32 {
            let mut byte = [0u8; 1];
            if read_up_to(&mut self.inner, &mut byte)? == 0 {
                self.truncated = i > 0;
                self.torn_bytes = u64::from(i);
                return Ok(None);
            }
            let bits = u64::from(byte[0] & 0x7f);
            if i == 9 && bits > 1 {
                break;
            }
            value |= bits << (7 * i);
            if byte[0] & 0x80 == 0 {
                return Ok(Some((value, u64::from(i) + 1)));
            }
        }
        Err(ReadError::Corrupt {
            offset: self.offset,
        })
    }
}

impl<R: Read> Iterator for SessionReader<R> {
    type Item = Result<proto::Record, ReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.read_record() {
            Ok(Some(record)) => Some(Ok(record)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(err) => {
                self.done = true;
                self.truncated = false;
                Some(Err(err))
            }
        }
    }
}

/// Fills as much of `buf` as `inner` has before its end, retrying interrupted reads, and
/// says how many bytes that was.
fn read_up_to(inner: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match inner.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionWriter;
    use crate::proto::record::Payload;
    use crate::testdata;

    /// The records, whether the file was truncated, and how many bytes were torn.
    fn read_all(bytes: &[u8]) -> (Vec<proto::Record>, bool, u64) {
        let mut reader = SessionReader::new(bytes).expect("valid start");
        let records = reader
            .by_ref()
            .collect::<Result<Vec<_>, _>>()
            .expect("no errors");
        (records, reader.truncated(), reader.torn_bytes())
    }

    #[test]
    fn every_payload_round_trips_in_order() {
        let payloads = testdata::every_payload();
        let header = testdata::header(1_765_395_045_123);
        let mut writer = SessionWriter::new(Vec::new(), header.clone()).unwrap();
        for (i, payload) in payloads.iter().enumerate() {
            writer
                .append(1_000 * i as u64 + 7, payload.clone())
                .unwrap();
        }
        writer.flush().unwrap();
        let bytes = writer.into_inner();

        let (records, truncated, _) = read_all(&bytes);
        assert!(!truncated);
        assert_eq!(records.len(), payloads.len() + 1);
        assert_eq!(
            records[0],
            proto::Record {
                elapsed_us: 0,
                payload: Some(Payload::Header(header)),
            }
        );
        for (i, (record, payload)) in records[1..].iter().zip(payloads).enumerate() {
            assert_eq!(record.elapsed_us, 1_000 * i as u64 + 7);
            assert_eq!(record.payload, Some(payload));
        }
    }

    #[test]
    fn file_starts_with_magic_and_version() {
        let bytes = SessionWriter::new(Vec::new(), testdata::header(5))
            .unwrap()
            .into_inner();
        assert_eq!(&bytes[..8], b"CNAVLOG\x01");
    }

    /// The header and three records, and the offsets at which each record ends.
    fn three_records() -> (Vec<u8>, Vec<usize>) {
        let header = testdata::header(5);
        let mut writer = SessionWriter::new(Vec::new(), header.clone()).unwrap();
        let mut end = MAGIC.len() + 1 + encoded_len(0, Payload::Header(header));
        let mut ends = vec![end];
        let payloads = testdata::every_payload().into_iter().skip(1).take(3);
        for (i, payload) in payloads.enumerate() {
            writer.append(i as u64 + 1, payload.clone()).unwrap();
            end += encoded_len(i as u64 + 1, payload);
            ends.push(end);
        }
        (writer.into_inner(), ends)
    }

    /// How many bytes a record takes in a file, length prefix included.
    fn encoded_len(elapsed_us: u64, payload: Payload) -> usize {
        proto::Record {
            elapsed_us,
            payload: Some(payload),
        }
        .encode_length_delimited_to_vec()
        .len()
    }

    #[test]
    fn torn_tail_yields_whole_records_only() {
        let (bytes, ends) = three_records();
        assert_eq!(ends.last(), Some(&bytes.len()));
        let (full, truncated, torn) = read_all(&bytes);
        assert_eq!(full.len(), 4);
        assert!(!truncated);
        assert_eq!(torn, 0);
        // From exactly the header's end, which is a boundary, to one byte short of the end.
        for cut in ends[0]..bytes.len() {
            let (records, truncated, torn) = read_all(&bytes[..cut]);
            let whole = ends.iter().filter(|&&end| end <= cut).count();
            assert_eq!(records, full[..whole], "cut at {cut}");
            assert_eq!(truncated, !ends.contains(&cut), "cut at {cut}");
            assert_eq!(torn as usize, cut - ends[whole - 1], "cut at {cut}");
        }
    }

    #[test]
    fn length_damaged_past_the_end_shows_as_a_long_torn_tail() {
        let (mut bytes, ends) = three_records();
        // The second record's one-byte length prefix now promises 1 MiB.
        let at = ends[1];
        assert!(bytes[at] < 0x80);
        let rest = bytes.len() - at - 1;
        bytes.splice(at..=at, [0x80, 0x80, 0x40]);
        let (records, truncated, torn) = read_all(&bytes);
        assert_eq!(records.len(), 2);
        assert!(truncated);
        assert_eq!(torn as usize, 3 + rest);
    }

    #[test]
    fn wrong_start_is_bad_magic() {
        for bytes in [
            &b""[..],
            &b"CNA"[..],
            &b"CNAVLOG"[..],
            &b"CNAVLOF\x01"[..],
            &b"XNAVLOG\x01\x00"[..],
        ] {
            assert!(
                matches!(SessionReader::new(bytes), Err(ReadError::BadMagic)),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn other_version_is_unsupported() {
        let mut bytes = SessionWriter::new(Vec::new(), testdata::header(5))
            .unwrap()
            .into_inner();
        bytes[7] = 2;
        assert!(matches!(
            SessionReader::new(bytes.as_slice()),
            Err(ReadError::UnsupportedVersion(2))
        ));
    }

    #[test]
    fn undecodable_record_is_corrupt_once() {
        let mut bytes = SessionWriter::new(Vec::new(), testdata::header(5))
            .unwrap()
            .into_inner();
        let offset = bytes.len() as u64;
        // A key with field number 0 and the invalid wire type 7.
        let garbage = [0x07u8, 0xff, 0xff, 0xff];
        assert!(proto::Record::decode(&garbage[..]).is_err());
        bytes.push(garbage.len() as u8);
        bytes.extend_from_slice(&garbage);
        // A good record after it is never reached.
        bytes.extend_from_slice(
            &proto::Record {
                elapsed_us: 1,
                payload: None,
            }
            .encode_length_delimited_to_vec(),
        );

        let mut reader = SessionReader::new(bytes.as_slice()).unwrap();
        assert!(matches!(reader.next(), Some(Ok(_))));
        match reader.next() {
            Some(Err(ReadError::Corrupt { offset: at })) => assert_eq!(at, offset),
            other => panic!("expected Corrupt, got {other:?}"),
        }
        assert!(reader.next().is_none());
        assert!(reader.next().is_none());
        assert!(!reader.truncated());
    }

    #[test]
    fn oversized_length_is_corrupt_without_allocating() {
        for len in [MAX_RECORD_BYTES as u64 + 1, u64::MAX >> 1, u64::MAX] {
            let mut bytes = SessionWriter::new(Vec::new(), testdata::header(5))
                .unwrap()
                .into_inner();
            let offset = bytes.len() as u64;
            prost::encoding::encode_varint(len, &mut bytes);
            bytes.extend_from_slice(&[0u8; 16]);

            let mut reader = SessionReader::new(bytes.as_slice()).unwrap();
            assert!(matches!(reader.next(), Some(Ok(_))));
            match reader.next() {
                Some(Err(ReadError::Corrupt { offset: at })) => assert_eq!(at, offset),
                other => panic!("expected Corrupt for {len}, got {other:?}"),
            }
            assert!(reader.next().is_none());
        }
    }

    #[test]
    fn overlong_varint_is_corrupt() {
        let mut bytes = SessionWriter::new(Vec::new(), testdata::header(5))
            .unwrap()
            .into_inner();
        let offset = bytes.len() as u64;
        bytes.extend_from_slice(&[0x80; 11]);
        let mut reader = SessionReader::new(bytes.as_slice()).unwrap();
        assert!(matches!(reader.next(), Some(Ok(_))));
        assert!(matches!(
            reader.next(),
            Some(Err(ReadError::Corrupt { offset: at })) if at == offset
        ));
        assert!(reader.next().is_none());
    }

    #[test]
    fn io_error_is_yielded_once() {
        struct Failing(Vec<u8>);
        impl Read for Failing {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Err(io::Error::other("disk gone"));
                }
                let n = buf.len().min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0.drain(..n);
                Ok(n)
            }
        }
        let bytes = SessionWriter::new(Vec::new(), testdata::header(5))
            .unwrap()
            .into_inner();
        let mut reader = SessionReader::new(Failing(bytes)).unwrap();
        assert!(matches!(reader.next(), Some(Ok(_))));
        assert!(matches!(reader.next(), Some(Err(ReadError::Io(_)))));
        assert!(reader.next().is_none());
    }
}
