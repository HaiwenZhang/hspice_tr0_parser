//! Fortran-style record framing: `[4, count, 4, size] payload [size]`.

use tracing::warn;

use crate::error::{Error, Result};
use crate::num::clamp_to_usize;
use crate::source::{HasSource, SeqReader};

/// Byte order of a binary file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Endian {
    Little,
    Big,
}

impl Endian {
    pub(crate) fn read_i32(self, bytes: [u8; 4]) -> i32 {
        match self {
            Self::Little => i32::from_le_bytes(bytes),
            Self::Big => i32::from_be_bytes(bytes),
        }
    }
}

/// Decoded 16-byte record header.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordHeader {
    pub payload: usize,
    pub count: i32,
    pub trailer: i32,
    /// Byte order the header was written in.
    pub endian: Endian,
}

impl RecordHeader {
    /// Reads the trailer from `body`, the bytes that follow the 16-byte
    /// header; `None` when `body` is too short to hold it.
    pub(crate) fn trailer_in(&self, body: &[u8]) -> Option<i32> {
        word(body, self.payload).map(|bytes| self.endian.read_i32(bytes))
    }
}

/// The four bytes at `at`, if `bytes` holds them.
fn word(bytes: &[u8], at: usize) -> Option<[u8; 4]> {
    bytes.get(at..)?.first_chunk::<4>().copied()
}

/// Parses a record header. The first header fixes the byte order; later
/// headers must use the same order.
pub(crate) fn parse_record_header(
    bytes: &[u8],
    endian: &mut Option<Endian>,
    item_size: usize,
) -> std::result::Result<RecordHeader, String> {
    let (Some(first), Some(count), Some(third), Some(trailer)) = (
        word(bytes, 0),
        word(bytes, 4),
        word(bytes, 8),
        word(bytes, 12),
    ) else {
        return Err("record header is shorter than 16 bytes".into());
    };
    let detected = if i32::from_le_bytes(first) == 4 && i32::from_le_bytes(third) == 4 {
        Endian::Little
    } else if i32::from_be_bytes(first) == 4 && i32::from_be_bytes(third) == 4 {
        Endian::Big
    } else {
        return Err("corrupted record header".into());
    };
    match endian {
        Some(locked) if *locked != detected => {
            return Err("record byte order changes inside the file".into());
        }
        Some(_) => {}
        None => *endian = Some(detected),
    }
    let count = detected.read_i32(count);
    let trailer = detected.read_i32(trailer);
    let payload =
        usize::try_from(trailer).map_err(|_| format!("negative record size {trailer}"))?;
    if payload % item_size != 0 {
        return Err(format!(
            "record size {payload} is not a multiple of the {item_size}-byte item size"
        ));
    }
    Ok(RecordHeader {
        payload,
        count,
        trailer,
        endian: detected,
    })
}

/// Validates a 16-byte record header without side effects; used by index
/// probes, which also check the trailer. Returns the payload size.
pub(crate) fn probe_record(head: &[u8], endian: Endian, item_size: usize) -> Option<usize> {
    if head.len() < 16 {
        return None;
    }
    let mut locked = Some(endian);
    let header = parse_record_header(head, &mut locked, item_size).ok()?;
    (usize::try_from(header.count).ok()? == header.payload / item_size).then_some(header.payload)
}

/// What [`RecordScanner::next`] found.
pub(crate) enum Next {
    /// A record; its payload is available through [`RecordScanner::payload`].
    Record,
    /// Clean end of the data (possibly after a little padding).
    End,
    /// The data ends inside a record.
    Truncated,
}

/// Sequential record reader over a [`SeqReader`].
pub(crate) struct RecordScanner<S: HasSource> {
    reader: SeqReader<S>,
    pos: u64,
    endian: Option<Endian>,
    item_size: usize,
    /// Payload of the current record: `(offset, len)`, skipping `skip` bytes.
    current: Option<(u64, usize)>,
    count_mismatches: usize,
}

#[inline]
const fn is_padding(byte: u8) -> bool {
    matches!(byte, b'\n' | b'\r' | b' ' | b'\0')
}

impl<S: HasSource> RecordScanner<S> {
    pub(crate) fn new(reader: SeqReader<S>, start: u64, endian: Endian, item_size: usize) -> Self {
        Self {
            reader,
            pos: start,
            endian: Some(endian),
            item_size,
            current: None,
            count_mismatches: 0,
        }
    }

    /// Offset of the next record header.
    pub(crate) const fn position(&self) -> u64 {
        self.pos
    }

    /// Advances to the next record.
    pub(crate) fn next(&mut self) -> Result<Next> {
        self.current = None;
        let end = self.reader.end();
        if self.pos >= end {
            return Ok(Next::End);
        }
        let remaining = end - self.pos;
        let wanted = clamp_to_usize(remaining, 20);
        let head = self.reader.fill(self.pos, wanted)?;
        if remaining < 20 && head.iter().take(wanted).all(|&byte| is_padding(byte)) {
            return Ok(Next::End);
        }
        if remaining < 16 {
            return Ok(Next::Truncated);
        }
        let header = parse_record_header(&head[..16], &mut self.endian, self.item_size)
            .map_err(|detail| Error::corrupt(self.pos, detail))?;
        let total = 20 + header.payload;
        if remaining < total as u64 {
            return Ok(Next::Truncated);
        }
        let bytes = self.reader.fill(self.pos, total)?;
        let trailer = header
            .trailer_in(&bytes[16..])
            .ok_or_else(|| Error::corrupt(self.pos, "record ends before its trailer"))?;
        if trailer != header.trailer {
            return Err(Error::corrupt(
                self.pos,
                "record header and trailer disagree",
            ));
        }
        if usize::try_from(header.count) != Ok(header.payload / self.item_size) {
            if self.count_mismatches == 0 {
                warn!(
                    offset = self.pos,
                    "record item count does not match its byte count"
                );
            }
            self.count_mismatches += 1;
        }
        self.current = Some((self.pos + 16, header.payload));
        self.pos += total as u64;
        Ok(Next::Record)
    }

    /// Payload of the record returned by the last [`next`](Self::next),
    /// starting `skip` bytes in.
    pub(crate) fn payload(&mut self, skip: usize) -> Result<&[u8]> {
        let Some((offset, len)) = self.current else {
            return Err(Error::Internal {
                detail: "record payload requested before a record was read",
            });
        };
        let skip = skip.min(len);
        let bytes = self.reader.fill(offset + skip as u64, len - skip)?;
        Ok(&bytes[..len - skip])
    }
}
