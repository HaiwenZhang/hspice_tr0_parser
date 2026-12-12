//! Parallel parsing of line-oriented text data.
//!
//! Text formats store one value stream across many lines. A batch of lines
//! is split at line boundaries, the pieces are parsed into value buffers on
//! several threads, and the caller then consumes the buffers in order.

use std::ops::Range;

use crate::error::{Error, Result};

/// Bytes of lines one thread parses per batch.
const PART_BYTES: usize = 1 << 20;

/// Values of a run of lines. `error` is set when a line cannot be parsed;
/// `values` then holds the values of the lines before it.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub(crate) values: Vec<f64>,
    pub(crate) error: Option<Error>,
}

/// Parses the non-empty lines of a batch starting at `range.start` (at most
/// `threads` parts of [`PART_BYTES`], ending at a line break or
/// `range.end`) into `parts`, in order, reusing their buffers. Returns where
/// the batch ends.
///
/// `parse_line` gets each line without its line break and trailing blanks,
/// and the line's offset in `data`. Its errors land in [`Parsed::error`]
/// rather than being returned, so a caller that stops consuming values
/// early never sees errors in lines it would not have read.
pub(crate) fn parse_batch(
    data: &[u8],
    range: Range<usize>,
    threads: usize,
    parts: &mut Vec<Parsed>,
    parse_line: impl Fn(&[u8], usize, &mut Vec<f64>) -> Result<()> + Sync,
) -> usize {
    let end = range.end.min(data.len());
    let start = range.start.min(end);
    let threads = threads.max(1);
    let stop = line_boundary(data, start.saturating_add(threads * PART_BYTES)).min(end);
    let pieces = split_at_lines(data, start..stop, threads);
    parts.resize_with(pieces.len(), Parsed::default);
    let tasks: Vec<_> = pieces.into_iter().zip(parts.iter_mut()).collect();
    crate::parallel::map(tasks, threads, |(piece, part)| {
        part.values.clear();
        part.error = None;
        for (line, at) in lines(data, piece) {
            if let Err(error) = parse_line(line, at, &mut part.values) {
                part.error = Some(error);
                return;
            }
        }
    });
    stop
}

/// The first non-empty line of `range` of `data`, and its offset.
pub(crate) fn first_line(data: &[u8], range: Range<usize>) -> Option<(&[u8], usize)> {
    lines(data, range).next()
}

/// Offset just past the line break at or after `at`, or the end of `data`.
fn line_boundary(data: &[u8], at: usize) -> usize {
    data.get(at..)
        .and_then(|rest| rest.iter().position(|&byte| byte == b'\n'))
        .map_or(data.len(), |newline| at + newline + 1)
}

/// Splits `range` of `data` into about `parts` runs of whole lines.
fn split_at_lines(data: &[u8], range: Range<usize>, parts: usize) -> Vec<Range<usize>> {
    let size = (range.end - range.start).div_ceil(parts.max(1)).max(1);
    let mut pieces = Vec::with_capacity(parts);
    let mut at = range.start;
    while at < range.end {
        let next = line_boundary(data, at + size).min(range.end);
        pieces.push(at..next);
        at = next;
    }
    pieces
}

/// The non-empty lines of `range` of `data`, without trailing blanks, with
/// their offsets.
fn lines(data: &[u8], range: Range<usize>) -> impl Iterator<Item = (&[u8], usize)> {
    let mut at = range.start;
    std::iter::from_fn(move || loop {
        let rest = data.get(at..range.end).filter(|rest| !rest.is_empty())?;
        let start = at;
        let len = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .unwrap_or(rest.len());
        at += (len + 1).min(rest.len());
        let line = trim_end(rest.get(..len).unwrap_or(rest));
        if !line.is_empty() {
            return Some((line, start));
        }
    })
}

/// `line` without trailing carriage returns, blanks, tabs, and NULs.
fn trim_end(line: &[u8]) -> &[u8] {
    let end = line
        .iter()
        .rposition(|&byte| !matches!(byte, b'\r' | b' ' | b'\t' | b'\0'))
        .map_or(0, |last| last + 1);
    line.get(..end).unwrap_or(line)
}

#[cfg(test)]
mod tests {
    use super::{parse_batch, Parsed};
    use crate::error::Error;

    /// One value per line: the line's length.
    fn lengths(data: &[u8], threads: usize) -> Vec<f64> {
        let mut parts: Vec<Parsed> = Vec::new();
        let mut out = Vec::new();
        let mut at = 0;
        while at < data.len() {
            at = parse_batch(data, at..data.len(), threads, &mut parts, |line, _, out| {
                out.push(f64::from(u32::try_from(line.len()).unwrap_or(u32::MAX)));
                Ok(())
            });
            for part in &mut parts {
                out.append(&mut part.values);
            }
        }
        out
    }

    #[test]
    fn batches_keep_line_order_and_skip_blank_lines() {
        let mut text = String::new();
        for n in 0..200_000 {
            text.push_str(&"x".repeat(n % 7 + 1));
            text.push_str("\r\n\n");
        }
        let expected: Vec<f64> = (0..200_000_u32).map(|n| f64::from(n % 7 + 1)).collect();
        assert_eq!(lengths(text.as_bytes(), 1), expected);
        assert_eq!(lengths(text.as_bytes(), 5), expected);
    }

    #[test]
    fn errors_stop_their_part_after_the_lines_before() {
        let mut parts = Vec::new();
        parse_batch(b"a\nb\nbad\nc\n", 0..10, 1, &mut parts, |line, at, out| {
            if line == b"bad" {
                return Err(Error::corrupt(at as u64, "bad line"));
            }
            out.push(1.0);
            Ok(())
        });
        assert_eq!(parts.len(), 1);
        assert_eq!(parts.first().map(|part| part.values.len()), Some(2));
        assert!(parts.first().is_some_and(|part| part.error.is_some()));
    }
}
