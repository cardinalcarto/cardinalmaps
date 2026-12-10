//! Streams one GTFS CSV file at a time, by column name.
//!
//! The survey reads national feeds whose `stop_times.txt` runs to gigabytes,
//! so rows are read one at a time into a reused record and never collected.
//! Feeds are untrusted: rows may be shorter than the header (a missing field reads as empty),
//! fields may not be UTF-8 (they read as empty, and are counted), and a header may carry a
//! byte-order mark or stray spaces.

use std::collections::HashMap;
use std::io::Read;

use csv::{ByteRecord, ReaderBuilder, Trim};
use valinor_gtfs::GtfsSource;

use crate::error::{FeedError, GtfsFile};

/// An open GTFS file with its header understood.
pub struct Table<'r> {
    reader: csv::Reader<Box<dyn Read + 'r>>,
    file: GtfsFile,
    columns: HashMap<String, usize>,
    /// Fields that were not UTF-8, read as empty.
    pub non_utf8_fields: u64,
}

impl<'r> Table<'r> {
    /// Opens `file`, which may be absent. A file with an empty header counts as absent.
    ///
    /// # Errors
    ///
    /// If the archive can't open the file or its header can't be read.
    pub fn open(source: &'r mut dyn GtfsSource, file: GtfsFile) -> Result<Option<Self>, FeedError> {
        let input = source
            .open(file.name())
            .map_err(|error| FeedError::Archive(error.to_string()))?;
        let Some(input) = input else {
            return Ok(None);
        };
        let mut reader = ReaderBuilder::new()
            .flexible(true)
            .trim(Trim::All)
            .from_reader(input);
        let headers = reader
            .byte_headers()
            .map_err(|source| FeedError::Csv { file, source })?;
        if headers.iter().all(<[u8]>::is_empty) {
            return Ok(None);
        }
        let columns = headers
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let name = String::from_utf8_lossy(name);
                let name = name.trim_start_matches('\u{feff}').trim().to_owned();
                (name, index)
            })
            .collect();
        Ok(Some(Self {
            reader,
            file,
            columns,
            non_utf8_fields: 0,
        }))
    }

    /// Opens `file`, which must be present.
    ///
    /// # Errors
    ///
    /// If the file is missing, or can't be opened.
    pub fn require(source: &'r mut dyn GtfsSource, file: GtfsFile) -> Result<Self, FeedError> {
        Self::open(source, file)?.ok_or(FeedError::MissingFile(file))
    }

    /// The position of a column the file must have.
    ///
    /// # Errors
    ///
    /// If the header has no such column.
    pub fn column(&self, name: &'static str) -> Result<usize, FeedError> {
        self.columns
            .get(name)
            .copied()
            .ok_or(FeedError::MissingColumn {
                file: self.file,
                column: name,
            })
    }

    /// The position of a column the file may have.
    pub fn optional(&self, name: &str) -> Option<usize> {
        self.columns.get(name).copied()
    }

    /// Reads the next row into `record`, returning `false` at the end of the file.
    ///
    /// # Errors
    ///
    /// If the CSV is malformed past recovery (an I/O error or a broken archive entry).
    pub fn read(&mut self, record: &mut ByteRecord) -> Result<bool, FeedError> {
        self.reader
            .read_byte_record(record)
            .map_err(|source| FeedError::Csv {
                file: self.file,
                source,
            })
    }

    /// A field of a row; empty when the column or the field is absent.
    /// A field that is not UTF-8 reads as empty and is counted.
    pub fn field<'a>(&mut self, record: &'a ByteRecord, column: Option<usize>) -> &'a str {
        let Some(bytes) = column.and_then(|column| record.get(column)) else {
            return "";
        };
        if let Ok(text) = core::str::from_utf8(bytes) {
            text
        } else {
            self.non_utf8_fields += 1;
            ""
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use valinor_gtfs::InMemorySource;

    #[test]
    fn reads_by_column_name_with_short_rows_and_bom() {
        let mut source = InMemorySource::new().with(
            "stops.txt",
            "\u{feff}stop_id , stop_lat,stop_lon\n a ,1.5,2.5\nb,3\n",
        );
        let mut table = Table::require(&mut source, GtfsFile::Stops).expect("opens");
        let id = table.column("stop_id").expect("has stop_id");
        let lon = table.optional("stop_lon");
        assert!(table.optional("missing").is_none());
        let mut record = ByteRecord::new();
        let mut rows = Vec::new();
        while table.read(&mut record).expect("reads") {
            let id = table.field(&record, Some(id)).to_owned();
            let lon = table.field(&record, lon).to_owned();
            rows.push((id, lon));
        }
        assert_eq!(
            rows,
            [
                ("a".to_owned(), "2.5".to_owned()),
                ("b".to_owned(), String::new())
            ]
        );
    }

    #[test]
    fn missing_file_and_column() {
        let mut source = InMemorySource::new().with("stops.txt", "stop_id\nx\n");
        assert!(matches!(
            Table::require(&mut source, GtfsFile::Trips),
            Err(FeedError::MissingFile(GtfsFile::Trips))
        ));
        let table = Table::require(&mut source, GtfsFile::Stops).expect("opens");
        assert!(matches!(
            table.column("stop_lat"),
            Err(FeedError::MissingColumn { .. })
        ));
    }

    #[test]
    fn empty_file_is_absent() {
        let mut source = InMemorySource::new().with("frequencies.txt", "");
        assert!(
            Table::open(&mut source, GtfsFile::Frequencies)
                .expect("opens")
                .is_none()
        );
    }
}
