//! Index of the data records of an HSPICE binary file.
//!
//! HSPICE writes almost every data record with the same payload size (8192
//! bytes) and flushes a shorter record roughly every tenth of the file. The
//! data section is therefore a handful of segments of equally sized records,
//! and the index finds the segment boundaries by probing record headers with
//! a galloping binary search instead of reading the file. Within a segment
//! the position of any logical byte is computed arithmetically.

use std::convert::Infallible;

use tracing::debug;

use crate::error::Result;
use crate::hspice::records::{probe_record, Endian};
use crate::num::clamp_to_usize;
use crate::source::Source;

/// A run of records with equal payload size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Segment {
    /// Offset of the first record header.
    pub physical: u64,
    /// Logical (payload-only) offset of the first payload byte.
    pub logical: u64,
    pub payload: u64,
    pub count: u64,
}

impl Segment {
    const fn stride(&self) -> u64 {
        self.payload + 20
    }

    const fn logical_end(&self) -> u64 {
        self.logical + self.payload * self.count
    }

    /// Record header offset and payload offset of a logical byte inside this
    /// segment.
    fn locate(&self, logical: u64) -> Option<(u64, u64)> {
        let within = logical.checked_sub(self.logical)?;
        let record = within.checked_div(self.payload)?;
        (record < self.count).then(|| {
            (
                self.physical + record * self.stride(),
                within % self.payload,
            )
        })
    }
}

/// Segments covering the whole data section.
#[derive(Debug, Clone)]
pub(crate) struct RecordIndex {
    pub segments: Vec<Segment>,
    /// Payload bytes in the data section.
    pub total: u64,
}

/// Samples checked inside each segment found by the binary search.
const SAMPLES: u64 = 16;

impl RecordIndex {
    /// Builds the index, or returns `None` when the records are not in a
    /// shape the index understands (the caller then reads sequentially).
    pub(crate) fn build(
        source: &Source,
        start: u64,
        endian: Endian,
        item_size: usize,
    ) -> Option<Self> {
        let len = source.len();
        // Reads only the 16-byte header and the 4-byte trailer of a record.
        let probe = |pos: u64| -> Option<u64> {
            let head = source.read_at(pos, 16).ok()?;
            let payload = probe_record(&head, endian, item_size)? as u64;
            if pos + 20 + payload > len {
                return None;
            }
            let trailer = source.read_at(pos + 16 + payload, 4).ok()?;
            let trailer = trailer.first_chunk::<4>().copied()?;
            let size = head.get(12..)?.first_chunk::<4>().copied()?;
            (endian.read_i32(trailer) == endian.read_i32(size)).then_some(payload)
        };

        let mut segments = Vec::new();
        let mut pos = start;
        let mut logical = 0;
        let mut probes = 0_u64;
        while pos < len {
            let remaining = len - pos;
            if remaining < 20 {
                let tail = source.read_at(pos, clamp_to_usize(remaining, 20)).ok()?;
                if tail
                    .iter()
                    .all(|&byte| matches!(byte, b'\n' | b'\r' | b' ' | 0))
                {
                    break;
                }
                return None;
            }
            let payload = probe(pos)?;
            probes += 1;
            let stride = payload + 20;
            let max = remaining / stride;
            let valid = |index: u64| probe(pos + index * stride) == Some(payload);

            // Gallop to bracket the first invalid record, then bisect.
            let mut low = 0;
            let mut step = 1;
            while low + step < max && valid(low + step) {
                low += step;
                step *= 2;
                probes += 1;
            }
            let mut high = (low + step).min(max);
            while high - low > 1 {
                let middle = low + (high - low) / 2;
                probes += 1;
                if valid(middle) {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            let mut count = low + 1;

            // Bisection assumes records stay aligned up to the boundary; a
            // coincidental realignment after a short record would break that,
            // so verify evenly spaced samples and fall back to walking.
            if count > 2 {
                let misaligned = (1..SAMPLES).any(|sample| !valid(sample * (count - 1) / SAMPLES));
                probes += SAMPLES;
                if misaligned {
                    count = 1;
                    while count < max && valid(count) {
                        count += 1;
                    }
                }
            }

            segments.push(Segment {
                physical: pos,
                logical,
                payload,
                count,
            });
            pos += count * stride;
            logical += count * payload;
        }
        debug!(segments = segments.len(), probes, "record index built");
        Some(Self {
            segments,
            total: logical,
        })
    }

    /// Record header offset and payload offset of a logical byte.
    pub(crate) fn locate(&self, logical: u64) -> Option<(u64, u64)> {
        let index = self
            .segments
            .partition_point(|segment| segment.logical_end() <= logical);
        self.segments.get(index)?.locate(logical)
    }

    /// File offset of a logical byte and how many logical bytes follow it
    /// contiguously, up to the end of its record.
    pub(crate) fn contiguous(&self, logical: u64) -> Option<(u64, u64)> {
        let index = self
            .segments
            .partition_point(|segment| segment.logical_end() <= logical);
        let segment = self.segments.get(index)?;
        let (record, offset) = segment.locate(logical)?;
        Some((record + 16 + offset, segment.payload - offset))
    }

    /// Reads `len` logical bytes starting at `logical`, across records.
    pub(crate) fn read(&self, source: &Source, logical: u64, len: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        self.read_into(source, logical, len, &mut out)?;
        Ok(out)
    }

    /// Appends `len` logical bytes starting at `logical` to `out`, across
    /// records; fewer only at the end of the data.
    pub(crate) fn read_into(
        &self,
        source: &Source,
        logical: u64,
        len: usize,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.walk(logical, len, |physical, take| {
            let before = out.len();
            source.read_into(physical, take, out)?;
            Ok(out.len() - before == take)
        })
    }

    /// Appends `len` logical bytes starting at `logical` to `out`, from
    /// `data`, which holds the file from offset `base`; fewer when `data`
    /// ends first.
    pub(crate) fn copy_logical(
        &self,
        data: &[u8],
        base: u64,
        logical: u64,
        len: usize,
        out: &mut Vec<u8>,
    ) {
        let Ok(()) = self.walk::<Infallible>(logical, len, |physical, take| {
            let piece = physical
                .checked_sub(base)
                .and_then(|start| usize::try_from(start).ok())
                .and_then(|start| data.get(start..start.checked_add(take)?));
            if let Some(piece) = piece {
                out.extend_from_slice(piece);
            }
            Ok(piece.is_some())
        });
    }

    /// Calls `visit(physical offset, length)` for each record piece of the
    /// logical bytes `logical..logical + len`, in order, until it returns
    /// `false` or the data ends.
    fn walk<E>(
        &self,
        mut logical: u64,
        len: usize,
        mut visit: impl FnMut(u64, usize) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        let mut remaining = len;
        let mut at = self
            .segments
            .partition_point(|segment| segment.logical_end() <= logical);
        while remaining > 0 {
            let Some(segment) = self.segments.get(at) else {
                break;
            };
            let Some((record, offset)) = segment.locate(logical) else {
                break;
            };
            let take = clamp_to_usize(segment.payload - offset, remaining);
            if !visit(record + 16 + offset, take)? {
                break;
            }
            remaining -= take;
            logical += take as u64;
            if logical >= segment.logical_end() {
                at += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::num::TryFromIntError;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn record(out: &mut Vec<u8>, payload: &[u8]) -> std::result::Result<(), TryFromIntError> {
        let size = i32::try_from(payload.len())?;
        for word in [4, size / 4, 4, size] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(payload);
        out.extend_from_slice(&size.to_le_bytes());
        Ok(())
    }

    #[test]
    fn finds_segments_and_maps_logical_offsets() -> TestResult {
        let mut bytes = Vec::new();
        let mut logical = Vec::new();
        let mut value = 0_u32;
        // 37 regular records, one short record, 5 regular, then the marker.
        for size in std::iter::repeat_n(64, 37)
            .chain([28])
            .chain(std::iter::repeat_n(64, 5))
            .chain([4])
        {
            let payload: Vec<u8> = (0..size / 4)
                .flat_map(|_| {
                    value += 1;
                    value.to_le_bytes()
                })
                .collect();
            logical.extend_from_slice(&payload);
            record(&mut bytes, &payload)?;
        }
        let source = Source::Bytes(bytes);
        let index = RecordIndex::build(&source, 0, Endian::Little, 4).ok_or("no record index")?;

        let counts: Vec<_> = index
            .segments
            .iter()
            .map(|s| (s.payload, s.count))
            .collect();
        assert_eq!(counts, [(64, 37), (28, 1), (64, 5), (4, 1)]);
        assert_eq!(index.total, logical.len() as u64);
        for at in [0_usize, 60, 63, 64, 2368, 2390, 2396, 2700] {
            assert_eq!(
                index.read(&source, at as u64, 12)?,
                logical[at..(at + 12).min(logical.len())],
                "logical offset {at}"
            );
        }
        Ok(())
    }

    #[test]
    fn truncated_data_has_no_index() -> TestResult {
        let mut bytes = Vec::new();
        record(&mut bytes, &[0; 64])?;
        record(&mut bytes, &[0; 64])?;
        bytes.truncate(bytes.len() - 10);
        assert!(RecordIndex::build(&Source::Bytes(bytes), 0, Endian::Little, 4).is_none());
        Ok(())
    }
}
