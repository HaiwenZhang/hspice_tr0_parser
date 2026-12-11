//! HSPICE header parsing (binary records and ASCII text).

use crate::error::{Error, Result};
use crate::hspice::ascii;
use crate::hspice::records::{parse_record_header, Endian};
use crate::model::{Analysis, Encoding, PostVersion, Signal, SignalKind};
use crate::source::Source;

const NUM_VARIABLES: (usize, usize) = (0, 4);
const NUM_PROBES: (usize, usize) = (4, 8);
const NUM_SWEEPS: (usize, usize) = (8, 12);
const POST1: usize = 16;
const POST2: usize = 20;
const TITLE_START: usize = 24;
const DATE: (usize, usize) = (88, 112);
const SWEEP_SIZE1: usize = 176;
const SWEEP_SIZE2: usize = 187;
pub(crate) const DESCRIPTION_START: usize = 256;
pub(crate) const HEADER_END_MARKER: &[u8] = b"$&%#";

/// Everything the header says about the data that follows it.
#[derive(Debug, Clone)]
pub(crate) struct HspiceHeader {
    pub title: String,
    pub date: String,
    pub version: PostVersion,
    pub encoding: Encoding,
    pub analysis: Analysis,
    /// Scale first, then signals.
    pub columns: Vec<Signal>,
    /// Leading signals (after the scale) stored as complex pairs.
    pub complex_signals: usize,
    pub sweep: Option<String>,
    pub table_count: usize,
    /// Offset of the first data byte.
    pub data_start: u64,
    /// Byte order of binary records.
    pub endian: Option<Endian>,
}

/// Reads the header of a binary or ASCII HSPICE file.
pub(crate) fn read_header(source: &Source) -> Result<HspiceHeader> {
    let first = source.read_at(0, 24)?;
    let Some(&lead) = first.first() else {
        return Err(Error::header("file", "file is empty"));
    };
    if lead < b' ' {
        let (header, data_start, endian) = read_binary_header_blocks(source)?;
        let mut parsed = parse_fields(&header, Encoding::Binary)?;
        parsed.data_start = data_start;
        parsed.endian = Some(endian);
        return Ok(parsed);
    }
    let data = source
        .as_slice()
        .ok_or_else(|| Error::argument("ASCII files are parsed from memory"))?;
    let (header, data_start) = ascii::split_header(data)?;
    let mut parsed = parse_fields(&header, Encoding::Ascii)?;
    parsed.data_start = data_start as u64;
    Ok(parsed)
}

/// Whether `head` (the first bytes of a file) looks like HSPICE output.
pub(crate) fn sniff(head: &[u8]) -> bool {
    head.first().is_some_and(|&byte| byte < b' ') && head.len() >= 16
        || ascii::looks_like_ascii(head)
}

/// Concatenates header record payloads up to the `$&%#` marker.
fn read_binary_header_blocks(source: &Source) -> Result<(Vec<u8>, u64, Endian)> {
    let mut header = Vec::with_capacity(4096);
    let mut endian = None;
    let mut pos = 0_u64;
    loop {
        let head = source.read_at(pos, 16)?;
        if head.len() < 16 {
            return Err(Error::header(
                "end marker",
                "the header ends before its $&%# marker",
            ));
        }
        let record = parse_record_header(&head, &mut endian, 1)
            .map_err(|detail| Error::corrupt(pos, detail))?;
        let body = source.read_at(pos + 16, record.payload + 4)?;
        if body.len() < record.payload + 4 {
            return Err(Error::header(
                "end marker",
                "the header ends before its $&%# marker",
            ));
        }
        let trailer = endian.expect("set by parse_record_header").read_i32(
            body[record.payload..record.payload + 4]
                .try_into()
                .expect("4 bytes"),
        );
        if trailer != record.trailer {
            return Err(Error::corrupt(pos, "record header and trailer disagree"));
        }
        // Search only the new bytes plus an overlap for a split marker.
        let search_from = header.len().saturating_sub(HEADER_END_MARKER.len() - 1);
        header.extend_from_slice(&body[..record.payload]);
        pos += 20 + record.payload as u64;
        if let Some(found) = find(&header[search_from..], HEADER_END_MARKER) {
            header.truncate(search_from + found);
            return Ok((header, pos, endian.expect("set by parse_record_header")));
        }
    }
}

pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn field_str(buf: &[u8], start: usize, end: usize) -> String {
    let Some(slice) = buf.get(start..end.min(buf.len())) else {
        return String::new();
    };
    let slice = slice.split(|&byte| byte == 0).next().unwrap_or_default();
    String::from_utf8_lossy(slice).trim().to_owned()
}

fn field_int(buf: &[u8], (start, end): (usize, usize), field: &'static str) -> Result<i64> {
    let text = field_str(buf, start, end);
    text.parse()
        .map_err(|error| Error::header(field, format!("{text:?} is not an integer: {error}")))
}

/// Parses the fixed-layout fields of a header (marker removed).
fn parse_fields(buf: &[u8], encoding: Encoding) -> Result<HspiceHeader> {
    if buf.len() < DESCRIPTION_START {
        return Err(Error::header(
            "length",
            format!(
                "header has {} bytes; expected at least {DESCRIPTION_START}",
                buf.len()
            ),
        ));
    }

    let post1 = field_str(buf, POST1, POST1 + 4);
    let post2 = field_str(buf, POST2, POST2 + 4);
    let (version, sweep_size_at) = match (post1.as_str(), post2.as_str()) {
        (_, "2001") => (PostVersion::V2001, SWEEP_SIZE2),
        (_, "2013") => (PostVersion::V2013, SWEEP_SIZE2),
        ("9007" | "9601", _) => (PostVersion::V9601, SWEEP_SIZE1),
        // Some third-party writers put 2001/2013 at the 9601 position.
        ("2001", _) => (PostVersion::V2001, SWEEP_SIZE1),
        ("2013", _) => (PostVersion::V2013, SWEEP_SIZE1),
        _ => {
            return Err(Error::header(
                "post version",
                format!("unknown post format {post1:?}/{post2:?}"),
            ))
        }
    };

    let date = field_str(buf, DATE.0, DATE.1);
    let title = field_str(buf, TITLE_START, DATE.0);

    let num_sweeps = field_int(buf, NUM_SWEEPS, "number of sweeps")?;
    if !(0..=1).contains(&num_sweeps) {
        return Err(Error::Unsupported {
            feature: format!("{num_sweeps}-dimensional sweeps"),
        });
    }
    let num_probes = field_int(buf, NUM_PROBES, "number of probes")?;
    let num_variables = field_int(buf, NUM_VARIABLES, "number of variables")?;
    let num_vectors = usize::try_from(num_probes + num_variables)
        .ok()
        .filter(|&count| count > 0)
        .ok_or_else(|| {
            Error::header(
                "vector count",
                format!("{num_variables} variables + {num_probes} probes"),
            )
        })?;

    // The end marker is not a name: a header missing names must not borrow it.
    let end = find(buf, HEADER_END_MARKER)
        .unwrap_or(buf.len())
        .max(DESCRIPTION_START);
    let description = String::from_utf8_lossy(&buf[DESCRIPTION_START..end]);
    let tokens: Vec<&str> = description.split_whitespace().collect();
    let needed = 2 * num_vectors + usize::from(num_sweeps == 1);
    if tokens.len() < needed {
        return Err(Error::header(
            "signal names",
            format!(
                "expected {num_vectors} type codes and {num_vectors} names{}, found {} tokens",
                if num_sweeps == 1 {
                    " plus a sweep name"
                } else {
                    ""
                },
                tokens.len()
            ),
        ));
    }
    let codes = tokens[..num_vectors]
        .iter()
        .map(|token| {
            token
                .parse::<i32>()
                .map_err(|_| Error::header("type codes", format!("{token:?} is not an integer")))
        })
        .collect::<Result<Vec<_>>>()?;

    let scale_code = codes[0];
    let is_ac = scale_code == 2;
    let complex_signals = if is_ac {
        usize::try_from(num_variables - 1)
            .ok()
            .filter(|&count| count < num_vectors)
            .ok_or_else(|| {
                Error::header(
                    "number of variables",
                    format!("{num_variables} for AC data"),
                )
            })?
    } else {
        0
    };

    let names = &tokens[num_vectors..2 * num_vectors];
    let scale_name = names[0];
    let analysis = match scale_code {
        1 => Analysis::Transient,
        2 => Analysis::Ac,
        3 => Analysis::Dc,
        _ => Analysis::from_scale_name(scale_name),
    };
    let scale_kind = match analysis {
        Analysis::Transient => SignalKind::Time,
        Analysis::Ac => SignalKind::Frequency,
        _ => SignalKind::Other,
    };
    let mut columns = Vec::with_capacity(num_vectors);
    columns.push(Signal::new(scale_name).with_kind(scale_kind));
    for (index, (&name, &code)) in names.iter().zip(&codes).enumerate().skip(1) {
        columns.push(
            Signal::new(name)
                .with_kind(SignalKind::from_hspice(name, code))
                .complex(index <= complex_signals),
        );
    }

    let (sweep, table_count) = if num_sweeps == 1 {
        let count = field_int(buf, (sweep_size_at, sweep_size_at + 10), "sweep size")?;
        let count = usize::try_from(count)
            .map_err(|_| Error::header("sweep size", format!("{count} is negative")))?;
        (Some(tokens[2 * num_vectors].to_owned()), count.max(1))
    } else {
        (None, 1)
    };

    Ok(HspiceHeader {
        title,
        date,
        version,
        encoding,
        analysis,
        columns,
        complex_signals,
        sweep,
        table_count,
        data_start: 0,
        endian: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(description: &str) -> Vec<u8> {
        let mut buf = b"00020000000000009601".to_vec();
        buf.resize(DESCRIPTION_START, b' ');
        buf.extend_from_slice(description.as_bytes());
        buf
    }

    #[test]
    fn parses_names_and_type_codes() {
        let parsed = parse_fields(&header("1 8 TIME xcur"), Encoding::Binary).unwrap();
        assert_eq!(parsed.columns[1].name, "xcur");
        assert_eq!(parsed.columns[1].kind, SignalKind::Current);
        assert_eq!(parsed.analysis, Analysis::Transient);
    }

    #[test]
    fn too_few_names_is_an_error() {
        let error = parse_fields(&header("1 1 TIME"), Encoding::Binary).unwrap_err();
        assert!(
            matches!(
                error,
                Error::InvalidHeader {
                    field: "signal names",
                    ..
                }
            ),
            "{error}"
        );
    }

    #[test]
    fn short_header_is_rejected() {
        assert!(parse_fields(b"00050000000000009601", Encoding::Binary).is_err());
    }

    #[test]
    fn marker_split_across_header_records_is_found() {
        let mut text = header("1 1 TIME v(a $&");
        let split = text.len();
        text.extend_from_slice(b"%#    ");
        let mut bytes = Vec::new();
        for part in [&text[..split], &text[split..]] {
            let size = part.len() as i32;
            for word in [4, size, 4, size] {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            bytes.extend_from_slice(part);
            bytes.extend_from_slice(&size.to_le_bytes());
        }
        let data_start = bytes.len() as u64;
        let parsed = read_header(&Source::Bytes(bytes)).unwrap();
        assert_eq!(parsed.columns[1].name, "v(a");
        assert_eq!(parsed.data_start, data_start);
    }

    #[test]
    fn missing_marker_is_reported_as_header_error() {
        let text = header("1 1 TIME v(a");
        let size = text.len() as i32;
        let mut bytes = Vec::new();
        for word in [4, size, 4, size] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes.extend_from_slice(&text);
        bytes.extend_from_slice(&size.to_le_bytes());
        let error = read_header(&Source::Bytes(bytes)).unwrap_err();
        assert!(matches!(
            error,
            Error::InvalidHeader {
                field: "end marker",
                ..
            }
        ));
    }
}
