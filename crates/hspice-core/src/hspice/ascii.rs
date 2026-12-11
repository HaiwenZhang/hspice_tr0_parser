//! HSPICE ASCII post format (`.OPTION POST=2`).
//!
//! The ASCII header carries the same fixed-width fields as the binary header,
//! wrapped into 80-character lines. Data values are fixed-width Fortran
//! E-format fields with no separators (for example
//! `0.1000000E+01-.5000000E-03`), wrapped at line boundaries, in the same
//! logical order as binary data. Fortran drops the `E` when an exponent needs
//! three digits (`0.1000000-100`); such fields are accepted too.

use crate::error::{Error, Result};
use crate::hspice::header::{find, HEADER_END_MARKER};

/// Returns whether `data` starts like an HSPICE ASCII post file.
pub(crate) fn looks_like_ascii(data: &[u8]) -> bool {
    if data.len() < 24 || data[0] < b' ' {
        return false;
    }
    let digits_end = if matches!(&data[20..24], b"2001" | b"2013") {
        20
    } else if matches!(&data[16..20], b"9601" | b"9007" | b"2001" | b"2013") {
        16
    } else {
        return false;
    };
    data[..digits_end]
        .iter()
        .all(|&byte| byte.is_ascii_digit() || byte == b' ')
}

/// Line width HSPICE uses to wrap the ASCII header.
const WRAP_WIDTH: usize = 80;
const TITLE_START: usize = 24;
const DATE_START: usize = 88;
const DESCRIPTION_START: usize = 256;

/// Splits an ASCII file into a binary-equivalent header and the data offset.
///
/// HSPICE wraps the binary header layout into 80-character lines; removing the
/// line breaks restores the fixed field positions. Headers that are not
/// wrapped that way (count line, title line, date line, then type codes and
/// names, as some third-party writers emit) are rebuilt into the fixed layout.
/// The returned header ends before the `$&%#` marker.
pub(crate) fn split_header(data: &[u8]) -> Result<(Vec<u8>, usize)> {
    let marker = find(data, HEADER_END_MARKER)
        .ok_or_else(|| Error::header("end marker", "ASCII header end marker $&%# not found"))?;
    let region = &data[..marker];
    let lines: Vec<&[u8]> = region
        .split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();

    let header = if lines.len() > 3 && lines[..3].iter().all(|line| line.len() >= WRAP_WIDTH) {
        region
            .iter()
            .copied()
            .filter(|&byte| byte != b'\r' && byte != b'\n')
            .collect()
    } else {
        rebuild_loose_header(&lines)
    };
    let data_start = data[marker..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(data.len(), |newline| marker + newline + 1);
    Ok((header, data_start))
}

fn rebuild_loose_header(lines: &[&[u8]]) -> Vec<u8> {
    let mut header = vec![b' '; DESCRIPTION_START];
    let mut put = |start: usize, width: usize, line: Option<&&[u8]>| {
        if let Some(line) = line {
            let len = line.len().min(width);
            header[start..start + len].copy_from_slice(&line[..len]);
        }
    };
    put(0, TITLE_START, lines.first());
    put(TITLE_START, DATE_START - TITLE_START, lines.get(1));
    put(DATE_START, 24, lines.get(2));
    for line in lines.iter().skip(3) {
        header.push(b' ');
        header.extend_from_slice(line);
    }
    header
}

/// Line-oriented decoder for the fixed-width ASCII data section.
#[derive(Debug, Clone)]
pub(crate) struct AsciiValues {
    pos: usize,
    width: Option<usize>,
}

impl AsciiValues {
    pub(crate) const fn new(start: usize) -> Self {
        Self {
            pos: start,
            width: None,
        }
    }

    /// Decodes the next non-empty line into `out`; returns `false` at the end.
    pub(crate) fn next_line(&mut self, data: &[u8], out: &mut Vec<f64>) -> Result<bool> {
        loop {
            let Some(rest) = data.get(self.pos..).filter(|rest| !rest.is_empty()) else {
                self.pos = data.len();
                return Ok(false);
            };
            let line_start = self.pos;
            let line_end = rest
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(rest.len());
            self.pos += (line_end + 1).min(rest.len());

            let line = trim_line(&rest[..line_end]);
            if line.is_empty() {
                continue;
            }
            let width = match self.width {
                Some(width) => width,
                None => {
                    let width = detect_field_width(line, line_start)?;
                    self.width = Some(width);
                    width
                }
            };
            if !line.len().is_multiple_of(width) {
                return Err(Error::corrupt(
                    line_start as u64,
                    format!(
                        "ASCII line has {} characters, not a multiple of the {width}-character field width",
                        line.len()
                    ),
                ));
            }
            for (index, field) in line.chunks(width).enumerate() {
                out.push(parse_field(field, line_start + index * width)?);
            }
            return Ok(true);
        }
    }
}

fn trim_line(line: &[u8]) -> &[u8] {
    let end = line
        .iter()
        .rposition(|&byte| !matches!(byte, b'\r' | b' ' | b'\t' | b'\0'))
        .map_or(0, |last| last + 1);
    &line[..end]
}

/// Field width is the mantissa (sign, digits, and point) plus the exponent:
/// `E`, a sign, and two digits, or a sign and three digits without `E`.
/// Either way the exponent part is four characters.
fn detect_field_width(line: &[u8], offset: usize) -> Result<usize> {
    let point = line
        .iter()
        .position(|&byte| byte == b'.')
        .ok_or_else(|| Error::corrupt(offset as u64, "ASCII data is not in exponent notation"))?;
    let exponent = line[point + 1..]
        .iter()
        .position(|&byte| matches!(byte, b'E' | b'e' | b'D' | b'd' | b'+' | b'-'))
        .map(|at| point + 1 + at)
        .ok_or_else(|| Error::corrupt(offset as u64, "ASCII data is not in exponent notation"))?;
    let width = exponent + 4;
    if width > line.len() {
        return Err(Error::corrupt(
            offset as u64,
            "ASCII data has a truncated exponent",
        ));
    }
    Ok(width)
}

fn parse_field(field: &[u8], offset: usize) -> Result<f64> {
    let invalid = || {
        Error::corrupt(
            offset as u64,
            format!("invalid ASCII value {:?}", String::from_utf8_lossy(field)),
        )
    };
    let text = std::str::from_utf8(field).map_err(|_| invalid())?.trim();
    if let Ok(value) = text.parse::<f64>() {
        return Ok(value);
    }
    // Fortran forms: `D` exponents, or a missing `E` before a 3-digit exponent.
    let normalized = text.replace(['D', 'd'], "E");
    if let Ok(value) = normalized.parse::<f64>() {
        return Ok(value);
    }
    let sign_at = normalized
        .char_indices()
        .skip(1)
        .filter(|&(_, c)| c == '+' || c == '-')
        .map(|(index, _)| index)
        .last()
        .ok_or_else(invalid)?;
    let (mantissa, exponent) = normalized.split_at(sign_at);
    format!("{mantissa}E{exponent}")
        .parse()
        .map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ascii_versions() {
        assert!(looks_like_ascii(b"000600000001000000002001two-dim"));
        assert!(looks_like_ascii(b"00050000000000009601    title"));
        assert!(!looks_like_ascii(b"\x04\x00\x00\x000500000000000000002001"));
        assert!(!looks_like_ascii(b"Title: ngspice raw file........"));
    }

    #[test]
    fn splits_wrapped_header() {
        let line = |text: &str| format!("{text:<80}\r\n");
        let text = format!(
            "{}{}{}{}0.1000000E+01\r\n",
            line("000500000000000000002001title"),
            line("date"),
            line("copyright"),
            "   1 1 TIME v(a $&%#   \r\n"
        );
        let (header, start) = split_header(text.as_bytes()).unwrap();
        assert_eq!(header.len(), 240 + "   1 1 TIME v(a ".len());
        assert_eq!(&header[..29], b"000500000000000000002001title");
        assert_eq!(&text.as_bytes()[start..], b"0.1000000E+01\r\n");
    }

    #[test]
    fn rebuilds_unwrapped_header_into_fixed_layout() {
        let text =
            b"   3   0   0   09601\n* title\n11/19/2026 11:36:00\n 1 1 1\nTIME v(a) v(b) $&%#\n";
        let (header, _) = split_header(text).unwrap();
        assert_eq!(&header[..20], b"   3   0   0   09601");
        assert_eq!(&header[24..31], b"* title");
        assert_eq!(&header[88..107], b"11/19/2026 11:36:00");
        assert_eq!(&header[256..], b"  1 1 1 TIME v(a) v(b) ");
    }

    #[test]
    fn decodes_concatenated_fixed_width_fields() {
        let data = b"0.0000000E+00-.5000000E-03\r\n\r\n0.1000000E+31\r\n";
        let mut values = AsciiValues::new(0);
        let mut out = Vec::new();

        assert!(values.next_line(data, &mut out).unwrap());
        assert!(values.next_line(data, &mut out).unwrap());
        assert!(!values.next_line(data, &mut out).unwrap());
        assert_eq!(out, [0.0, -0.0005, 1e30]);
    }

    #[test]
    fn decodes_9601_field_width() {
        let mut out = Vec::new();
        AsciiValues::new(0)
            .next_line(b"0.12345E+01-.50000E-03", &mut out)
            .unwrap();
        assert_eq!(out, [1.2345, -0.0005]);
    }

    #[test]
    fn decodes_three_digit_exponents_without_e() {
        let mut out = Vec::new();
        AsciiValues::new(0)
            .next_line(b"0.1000000-1000.2500000E+01-.5000000+101", &mut out)
            .unwrap();
        assert_eq!(out, [1e-101, 2.5, -0.5e101]);
    }

    #[test]
    fn rejects_misaligned_lines() {
        let mut out = Vec::new();
        let error = AsciiValues::new(0)
            .next_line(b"0.1000000E+011.0", &mut out)
            .unwrap_err();
        assert!(error.to_string().contains("field width"));
    }
}
