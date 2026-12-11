//! Feeds binary records or ASCII lines into a [`DataTableBuilder`].

use tracing::{debug, warn};

use crate::ascii::AsciiValues;
use crate::block_reader::{is_truncation, BlockReader};
use crate::data_builder::{DataTableBuilder, TableLayout};
use crate::types::{DataTable, PostVersion, Result};

/// How the data section of a file is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DataEncoding {
    /// Fortran-style binary records.
    Binary,
    /// Fixed-width ASCII fields (`POST=2`).
    Ascii,
}

/// Position in a file's data section.
#[derive(Debug, Clone)]
pub(crate) struct DataCursor {
    encoding: DataEncoding,
    version: PostVersion,
    pos: usize,
    ascii: AsciiValues,
    values: Vec<f64>,
    blocks: usize,
    count_mismatches: usize,
}

impl DataCursor {
    pub(crate) fn new(encoding: DataEncoding, version: PostVersion, start: usize) -> Self {
        Self {
            encoding,
            version,
            pos: start,
            ascii: AsciiValues::new(start),
            values: Vec::new(),
            blocks: 0,
            count_mismatches: 0,
        }
    }

    /// Feeds the next record (binary) or line (ASCII) of `data`.
    ///
    /// Returns `Ok(false)` at the end of the data. Data ending inside a record
    /// is logged and treated as the end so complete rows remain usable.
    pub(crate) fn feed(&mut self, data: &[u8], builder: &mut DataTableBuilder) -> Result<bool> {
        match self.encoding {
            DataEncoding::Binary => self.feed_record(data, builder),
            DataEncoding::Ascii => {
                self.values.clear();
                if !self.ascii.next_line(data, &mut self.values)? {
                    return Ok(false);
                }
                for &value in &self.values {
                    builder.push_value(value);
                }
                Ok(true)
            }
        }
    }

    fn feed_record(&mut self, data: &[u8], builder: &mut DataTableBuilder) -> Result<bool> {
        let rest = data.get(self.pos..).unwrap_or_default();
        let mut reader = BlockReader::new(rest, self.version);
        match reader.next_raw_block() {
            Ok(Some(block)) => {
                if !block.count_matches {
                    if self.count_mismatches == 0 {
                        warn!(
                            offset = self.pos,
                            "HSPICE record item count does not match its byte count"
                        );
                    }
                    self.count_mismatches += 1;
                }
                builder.push_raw_block(block.bytes, block.endian);
                self.pos += reader.bytes_consumed();
                self.blocks += 1;
                Ok(true)
            }
            Ok(None) => {
                self.pos = data.len();
                Ok(false)
            }
            Err(error) if is_truncation(&error) => {
                warn!(offset = self.pos, "HSPICE data ends inside a record");
                self.pos = data.len();
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Number of binary records consumed.
    pub(crate) fn blocks(&self) -> usize {
        self.blocks
    }
}

/// Logs that data ended before every expected table was terminated.
pub(crate) fn warn_missing_end_marker(builder: &DataTableBuilder, expected_tables: usize) {
    warn!(
        complete_tables = builder.completed_tables(),
        expected_tables,
        partial_rows = builder.current_len(),
        trailing = builder.trailing_len(),
        "HSPICE data ended before the end-of-table marker; keeping complete rows"
    );
}

/// Decodes every table of a file's data section.
pub(crate) fn collect_tables(
    data: &[u8],
    mut cursor: DataCursor,
    layout: TableLayout,
    expected_tables: usize,
    capacity: usize,
) -> Result<Vec<DataTable>> {
    let mut builder = DataTableBuilder::new(layout, None, expected_tables, capacity);
    let mut tables = Vec::with_capacity(expected_tables);

    while !builder.is_done() && cursor.feed(data, &mut builder)? {
        while let Some(part) = builder.pop_completed() {
            tables.push(part.into_data_table());
        }
    }
    while let Some(part) = builder.pop_completed() {
        tables.push(part.into_data_table());
    }

    if !builder.is_done() {
        warn_missing_end_marker(&builder, expected_tables);
        let partial = builder.take_current(0);
        if partial.len() > 0 || tables.is_empty() {
            tables.push(partial.into_data_table());
        }
    }

    debug!(
        blocks = cursor.blocks(),
        tables = tables.len(),
        "Read data tables"
    );
    Ok(tables)
}
