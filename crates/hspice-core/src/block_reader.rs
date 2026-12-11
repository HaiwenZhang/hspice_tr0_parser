//! Zero-copy HSPICE record-block reader.

use std::io::ErrorKind;

use crate::reader::MmapReader;
use crate::types::{Endian, PostVersion, Result, WaveformError};

/// Encoded values borrowed directly from a data block.
pub(crate) struct RawBlock<'a> {
    pub bytes: &'a [u8],
    pub endian: Endian,
    /// Whether the header item count equals `bytes.len() / item_size`.
    pub count_matches: bool,
}

/// Reads record framing while leaving numeric decoding to the caller.
pub(crate) struct BlockReader<'a> {
    reader: MmapReader<'a>,
    version: PostVersion,
}

impl<'a> BlockReader<'a> {
    /// Create a new block reader from the given data slice
    pub(crate) fn new(data: &'a [u8], version: PostVersion) -> Self {
        Self {
            reader: MmapReader::new(data),
            version,
        }
    }

    /// Reads one record without allocating or converting its values.
    ///
    /// Returns `None` at the end of the data, including when only a short run
    /// of whitespace or NUL padding remains.
    pub(crate) fn next_raw_block(&mut self) -> Result<Option<RawBlock<'a>>> {
        let rest = self.reader.remaining_bytes();
        if rest.is_empty() || (rest.len() < 20 && rest.iter().all(|&b| is_padding(b))) {
            return Ok(None);
        }

        let item_size = self.version.value_size();
        let header = self.reader.read_block_header(item_size)?;
        let bytes = self.reader.read_bytes(header.byte_count)?;
        self.reader.read_block_trailer(header.trailer)?;
        let endian = self
            .reader
            .endian
            .ok_or_else(|| WaveformError::FormatError("missing endianness".into()))?;

        let expected_count = header.byte_count / item_size;
        let count_matches = usize::try_from(header.count_field) == Ok(expected_count);

        Ok(Some(RawBlock {
            bytes,
            endian,
            count_matches,
        }))
    }

    /// Get the number of bytes consumed
    #[inline]
    pub(crate) fn bytes_consumed(&self) -> usize {
        self.reader.position()
    }
}

#[inline]
const fn is_padding(byte: u8) -> bool {
    matches!(byte, b'\n' | b'\r' | b' ' | b'\0')
}

/// Whether an error means the data ended inside a record.
pub(crate) fn is_truncation(error: &WaveformError) -> bool {
    matches!(error, WaveformError::IoError(io) if io.kind() == ErrorKind::UnexpectedEof)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(payload: &[u8], item_size: usize) -> Vec<u8> {
        let size = payload.len() as i32;
        let count = (payload.len() / item_size) as i32;
        let mut bytes = Vec::new();
        for value in [4, count, 4, size] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes
    }

    #[test]
    fn trailing_padding_ends_the_data() {
        let mut bytes = record(&[0; 8], 4);
        bytes.extend_from_slice(b"\r\n\0");
        let mut reader = BlockReader::new(&bytes, PostVersion::V9601);

        assert_eq!(reader.next_raw_block().unwrap().unwrap().bytes.len(), 8);
        assert!(reader.next_raw_block().unwrap().is_none());
    }

    #[test]
    fn truncated_record_is_reported_as_truncation() {
        let bytes = record(&[0; 16], 4);
        let mut reader = BlockReader::new(&bytes[..bytes.len() - 6], PostVersion::V9601);

        let error = reader.next_raw_block().err().unwrap();
        assert!(is_truncation(&error));
    }
}
