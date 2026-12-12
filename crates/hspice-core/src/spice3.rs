//! SPICE3/ngspice raw files (binary and ASCII, one or more plots).
//!
//! Every plot whose variables match the first plot becomes one table; the
//! values themselves go through the same decoding machinery as HSPICE data.

use tracing::warn;

use crate::decode::layout::RowLayout;
use crate::error::{Error, Result};
use crate::hspice::header::find;
use crate::model::{Analysis, Format, Metadata, Signal, SignalKind};
use crate::num::{clamp_to_usize, parse_decimal, to_usize};
use crate::source::Source;

/// One plot of a raw file.
#[derive(Debug, Clone)]
pub(crate) struct Plot {
    pub points: u64,
    pub binary: bool,
    pub data_start: u64,
    pub data_end: u64,
}

/// Parsed structure of a raw file.
#[derive(Debug, Clone)]
pub(crate) struct Spice3File {
    pub metadata: Metadata,
    pub complex: bool,
    pub plots: Vec<Plot>,
    pub layout: RowLayout,
}

/// Whether `head` looks like a raw file.
pub(crate) fn sniff(head: &[u8]) -> bool {
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = text
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(0);
    text[start..].starts_with(b"Title:")
}

#[derive(Debug, Default)]
struct PlotHeader {
    title: String,
    date: String,
    plotname: String,
    complex: bool,
    num_variables: usize,
    num_points: u64,
    variables: Vec<(String, String)>,
}

/// Parses one plot header starting at `pos`. Returns the header, whether the
/// data is binary, and the offset of the first data byte.
fn parse_plot_header(data: &[u8], mut pos: usize) -> Result<(PlotHeader, bool, usize)> {
    let mut header = PlotHeader::default();
    let mut in_variables = false;
    while pos < data.len() {
        let end = data[pos..]
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(data.len(), |newline| pos + newline + 1);
        let line = String::from_utf8_lossy(&data[pos..end]);
        let trimmed = line.trim();
        pos = end;

        if trimmed == "Binary:" {
            return Ok((header, true, pos));
        }
        if trimmed == "Values:" {
            return Ok((header, false, pos));
        }
        let field = |prefix: &str| trimmed.strip_prefix(prefix).map(str::trim);
        if let Some(value) = field("Title:") {
            value.clone_into(&mut header.title);
            in_variables = false;
        } else if let Some(value) = field("Date:") {
            value.clone_into(&mut header.date);
            in_variables = false;
        } else if let Some(value) = field("Plotname:") {
            value.clone_into(&mut header.plotname);
            in_variables = false;
        } else if let Some(value) = field("Flags:") {
            header.complex = value.split_whitespace().any(|flag| flag == "complex");
            in_variables = false;
        } else if let Some(value) = field("No. Variables:") {
            header.num_variables = to_usize(parse_count(value, "No. Variables")?, "No. Variables")?;
            in_variables = false;
        } else if let Some(value) = field("No. Points:") {
            header.num_points = parse_count(value, "No. Points")?;
            in_variables = false;
        } else if trimmed.starts_with("Variables:") {
            in_variables = true;
        } else if in_variables && !trimmed.is_empty() {
            let mut fields = trimmed.split_whitespace();
            if let (Some(_), Some(name), Some(kind)) = (fields.next(), fields.next(), fields.next())
            {
                header.variables.push((name.to_owned(), kind.to_owned()));
                in_variables = header.variables.len() < header.num_variables;
            }
        }
    }
    Err(Error::header(
        "data section",
        "no Binary: or Values: line found",
    ))
}

fn parse_count(value: &str, field: &'static str) -> Result<u64> {
    value
        .parse()
        .map_err(|error| Error::header(field, format!("{value:?}: {error}")))
}

/// Infers the analysis from a plot name.
fn analysis_from_plotname(plotname: &str) -> Analysis {
    let lower = plotname.trim().to_ascii_lowercase();
    match lower.as_str() {
        "transient analysis" => return Analysis::Transient,
        "ac analysis" => return Analysis::Ac,
        "dc transfer characteristic" | "dc analysis" => return Analysis::Dc,
        "operating point" => return Analysis::OperatingPoint,
        "noise spectral density curves" | "integrated noise" | "noise analysis" => {
            return Analysis::Noise
        }
        _ => {}
    }
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let has = |word: &str| words.contains(&word);
    if has("transient") || has("tran") {
        Analysis::Transient
    } else if has("ac") {
        Analysis::Ac
    } else if has("dc") {
        Analysis::Dc
    } else if has("noise") {
        Analysis::Noise
    } else if has("operating") || has("op") {
        Analysis::OperatingPoint
    } else {
        Analysis::Unknown
    }
}

fn kind_from_type(name: &str, kind: &str) -> SignalKind {
    match kind.to_ascii_lowercase().as_str() {
        "time" => SignalKind::Time,
        "frequency" => SignalKind::Frequency,
        "voltage" => SignalKind::Voltage,
        "current" => SignalKind::Current,
        _ => SignalKind::from_name(name),
    }
}

/// Parses the plot header at `pos`, reading as much of the source as needed.
pub(crate) fn header_at(source: &Source, pos: u64) -> Result<(PlotHeaderInfo, u64)> {
    let mut window = 64 << 10;
    loop {
        let bytes = source.read_at(pos, window)?;
        match parse_plot_header(&bytes, 0) {
            Ok((header, binary, end)) => {
                return Ok((PlotHeaderInfo { header, binary }, pos + end as u64));
            }
            Err(error) if bytes.len() < window => return Err(error),
            Err(_) => window *= 4,
        }
    }
}

/// A plot header and the encoding of its values.
pub(crate) struct PlotHeaderInfo {
    header: PlotHeader,
    pub binary: bool,
}

/// Parses every plot header of a raw file. ASCII plots require the source
/// to be in memory.
pub(crate) fn parse(source: &Source) -> Result<Spice3File> {
    let len = source.len();
    let (first, data_start) = header_at(source, 0)?;
    let PlotHeaderInfo { header, binary } = first;
    if header.variables.len() != header.num_variables || header.num_variables == 0 {
        return Err(Error::header(
            "Variables",
            format!(
                "declared {} variables, listed {}",
                header.num_variables,
                header.variables.len()
            ),
        ));
    }
    let complex = header.complex;
    let (title, date, plotname) = (
        header.title.clone(),
        header.date.clone(),
        header.plotname.clone(),
    );
    let row_bytes = (header.num_variables * if complex { 16 } else { 8 }) as u64;
    let reference = header.variables.clone();

    let mut plots = Vec::new();
    let (mut points, mut binary_now, mut start) = (header.num_points, binary, data_start);
    loop {
        let (end, next) = if binary_now {
            let end = start
                .saturating_add(points.saturating_mul(row_bytes))
                .min(len);
            (end, Some(end).filter(|&end| end < len))
        } else {
            let bytes = source
                .as_slice()
                .ok_or_else(|| Error::argument("ASCII raw plots are parsed from memory"))?;
            match find(&bytes[clamp_to_usize(start, bytes.len())..], b"\nTitle:") {
                Some(at) => {
                    let next = start + at as u64 + 1;
                    (next, Some(next))
                }
                None => (len, None),
            }
        };
        plots.push(Plot {
            points,
            binary: binary_now,
            data_start: start,
            data_end: end,
        });
        let Some(next) = next else { break };
        let head = source.read_at(next, 64)?;
        if !sniff(&head) {
            break;
        }
        match header_at(source, next) {
            Ok((info, next_start))
                if info.header.variables == reference
                    && info.header.complex == complex
                    && info.binary == binary =>
            {
                points = info.header.num_points;
                binary_now = info.binary;
                start = next_start;
            }
            Ok((info, _)) => {
                warn!(
                    plot = plots.len(),
                    plotname = %info.header.plotname,
                    "raw plot has different variables; it and later plots are ignored"
                );
                break;
            }
            Err(error) => {
                warn!(%error, "unreadable raw plot header; later plots are ignored");
                break;
            }
        }
    }

    let columns: Vec<Signal> = reference
        .iter()
        .enumerate()
        .map(|(index, (name, kind))| {
            Signal::new(name.as_str())
                .with_kind(kind_from_type(name, kind))
                .complex(complex && index > 0)
        })
        .collect();
    let metadata = Metadata::new(title, analysis_from_plotname(&plotname), columns)?
        .with_date(date)
        .with_format(Format::Spice3 { binary });
    Ok(Spice3File {
        metadata,
        complex,
        layout: RowLayout::spice3(reference.len(), complex),
        plots,
    })
}

/// Appends the value of one line of ASCII data: `index<TAB>value` starts a
/// point, continuation lines hold a value. Complex values are `re,im`,
/// optionally in parentheses, and append both parts.
pub(crate) fn parse_ascii_line(
    line: &[u8],
    offset: usize,
    complex: bool,
    out: &mut Vec<f64>,
) -> Result<()> {
    let line = line.trim_ascii();
    if line.is_empty() {
        return Ok(());
    }
    let token = line
        .iter()
        .rposition(u8::is_ascii_whitespace)
        .and_then(|at| line.get(at + 1..))
        .unwrap_or(line);
    let invalid = || {
        Error::corrupt(
            offset as u64,
            format!("invalid raw value {:?}", String::from_utf8_lossy(token)),
        )
    };
    if complex {
        let paren = |byte: &u8| matches!(byte, b'(' | b')');
        let start = token
            .iter()
            .position(|byte| !paren(byte))
            .unwrap_or(token.len());
        let end = token
            .iter()
            .rposition(|byte| !paren(byte))
            .map_or(start, |last| last + 1);
        let text = token.get(start..end).unwrap_or_default();
        let (re, im) = match text.iter().position(|&byte| byte == b',') {
            Some(comma) => (
                text.get(..comma).unwrap_or_default(),
                text.get(comma + 1..).unwrap_or_default(),
            ),
            None => (text, &b"0"[..]),
        };
        out.push(parse_value(re).ok_or_else(invalid)?);
        out.push(parse_value(im).ok_or_else(invalid)?);
    } else {
        out.push(parse_value(token).ok_or_else(invalid)?);
    }
    Ok(())
}

/// A raw-file value: the fast exact path, else the standard parser.
fn parse_value(text: &[u8]) -> Option<f64> {
    let text = text.trim_ascii();
    parse_decimal(text).or_else(|| std::str::from_utf8(text).ok()?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn plotnames_map_to_analyses() {
        assert_eq!(
            analysis_from_plotname("Transient Analysis"),
            Analysis::Transient
        );
        assert_eq!(analysis_from_plotname("AC Analysis"), Analysis::Ac);
        assert_eq!(
            analysis_from_plotname("DC transfer characteristic"),
            Analysis::Dc
        );
        assert_eq!(
            analysis_from_plotname("Noise Spectral Density Curves"),
            Analysis::Noise
        );
        // Substrings inside words no longer match.
        assert_eq!(analysis_from_plotname("Space charge"), Analysis::Unknown);
    }

    #[test]
    fn multiple_plots_with_equal_variables_are_found() -> TestResult {
        let plot = "Title: t\nDate: d\nPlotname: Transient Analysis\nFlags: real\nNo. Variables: 2\nNo. Points: 2\nVariables:\n\t0\ttime\ttime\n\t1\tv(a)\tvoltage\nValues:\n0\t0.0\n\t1.0\n1\t1.0\n\t2.0\n";
        let text = format!("{plot}{plot}");
        let parsed = parse(&Source::Bytes(text.into_bytes()))?;
        assert_eq!(parsed.plots.len(), 2);
        assert_eq!(parsed.metadata.analysis(), Analysis::Transient);
        assert_eq!(parsed.metadata.columns()[1].kind, SignalKind::Voltage);
        Ok(())
    }
}
