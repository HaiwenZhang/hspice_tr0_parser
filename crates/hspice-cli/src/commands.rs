//! Subcommand implementations.

use std::fs::File;
use std::io::{self, BufWriter, Write};

use hspice_core::{
    Column, ConvertOptions, Metadata, PostVersion, ReadOptions, SignalId, StreamOptions,
    WaveformFile,
};
use serde_json::{json, Value};

/// Errors of the CLI: library errors, output errors, and a closed pipe
/// (which ends the program quietly).
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Waveform(#[from] hspice_core::Error),
    #[error("{0}")]
    Io(io::Error),
    #[error("broken pipe")]
    BrokenPipe,
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::BrokenPipe {
            Self::BrokenPipe
        } else {
            Self::Io(error)
        }
    }
}

impl From<serde_json::Error> for CliError {
    fn from(error: serde_json::Error) -> Self {
        io::Error::from(error).into()
    }
}

type Result<T = ()> = std::result::Result<T, CliError>;

fn signals_json(metadata: &Metadata) -> Value {
    metadata
        .columns()
        .iter()
        .enumerate()
        .map(|(index, signal)| {
            json!({
                "index": index,
                "name": signal.name,
                "kind": signal.kind.to_string(),
                "complex": signal.complex,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// info
// ---------------------------------------------------------------------------

pub fn info(path: &str, as_json: bool) -> Result {
    let file = WaveformFile::open(path)?;
    let metadata = file.metadata();
    let rows: Vec<Option<u64>> = (0..file.table_count())
        .map(|table| file.row_count(table))
        .collect();
    let mut out = io::stdout().lock();
    if as_json {
        let view = json!({
            "file": path,
            "format": file.format().to_string(),
            "title": metadata.title(),
            "date": metadata.date(),
            "analysis": metadata.analysis().to_string(),
            "sweep": metadata.sweep(),
            "tables": file.table_count(),
            "rows": rows,
            "signals": signals_json(metadata),
        });
        serde_json::to_writer_pretty(&mut out, &view)?;
        writeln!(out)?;
        return Ok(());
    }
    writeln!(out, "File:      {path}")?;
    writeln!(out, "Format:    {}", file.format())?;
    writeln!(out, "Title:     {}", metadata.title())?;
    writeln!(out, "Date:      {}", metadata.date())?;
    writeln!(out, "Analysis:  {}", metadata.analysis())?;
    match metadata.sweep() {
        Some(sweep) => writeln!(out, "Sweep:     {sweep} ({} tables)", file.table_count())?,
        None if file.table_count() > 1 => writeln!(out, "Tables:    {}", file.table_count())?,
        None => writeln!(out, "Sweep:     (none)")?,
    }
    let known: Option<u64> = rows.iter().copied().sum();
    match known {
        Some(total) => writeln!(out, "Rows:      {total}")?,
        None => writeln!(out, "Rows:      (unknown until read)")?,
    }
    writeln!(out, "Columns:   {}", metadata.column_count())?;
    let width = metadata
        .columns()
        .iter()
        .map(|signal| signal.name.len())
        .max()
        .unwrap_or(0);
    for (index, signal) in metadata.columns().iter().enumerate() {
        let complex = if signal.complex { ", complex" } else { "" };
        writeln!(
            out,
            "  [{index:>4}] {:<width$}  ({}{complex})",
            signal.name, signal.kind
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// read
// ---------------------------------------------------------------------------

pub fn read(path: &str, options: &ReadOptions, values: bool, as_json: bool) -> Result {
    let file = WaveformFile::open(path)?;
    let started = std::time::Instant::now();
    let waveform = file.read(options)?;
    let elapsed = started.elapsed();
    let metadata = waveform.metadata();
    let mut out = BufWriter::new(io::stdout().lock());

    if values {
        for table in waveform.tables() {
            let columns: Vec<(SignalId, &Column)> = table.columns().collect();
            write_header(
                &mut out,
                metadata,
                &columns,
                metadata.sweep().is_some(),
                ',',
            )?;
            write_rows(&mut out, table.sweep_value(), &columns, table.len(), ',')?;
        }
        out.flush()?;
        return Ok(());
    }

    let tables: Vec<Value> = waveform
        .tables()
        .iter()
        .enumerate()
        .map(|(index, table)| {
            let scale = table.scale().and_then(Column::to_f64);
            let range = scale
                .as_ref()
                .and_then(|scale| Some([*scale.first()?, *scale.last()?]));
            json!({"index": index, "sweep_value": table.sweep_value(), "rows": table.len(), "scale_range": range})
        })
        .collect();
    if as_json {
        let view = json!({
            "file": path,
            "title": metadata.title(),
            "analysis": metadata.analysis().to_string(),
            "sweep": metadata.sweep(),
            "signals": signals_json(metadata),
            "tables": tables,
            "seconds": elapsed.as_secs_f64(),
        });
        serde_json::to_writer_pretty(&mut out, &view)?;
        writeln!(out)?;
    } else {
        writeln!(out, "File:      {path}")?;
        writeln!(out, "Analysis:  {}", metadata.analysis())?;
        let columns = waveform
            .tables()
            .first()
            .map_or(0, |table| table.columns().count());
        writeln!(out, "Columns:   {columns} of {}", metadata.column_count())?;
        writeln!(out, "Rows:      {}", waveform.len())?;
        for table in &tables {
            writeln!(
                out,
                "  table {}: {} rows{}{}",
                table["index"],
                table["rows"],
                table["sweep_value"]
                    .as_f64()
                    .map_or(String::new(), |value| format!(", sweep={value}")),
                table["scale_range"]
                    .as_array()
                    .map_or(String::new(), |range| format!(
                        ", scale {}..{}",
                        range[0], range[1]
                    )),
            )?;
        }
        writeln!(out, "Decoded in {:.3} s", elapsed.as_secs_f64())?;
    }
    out.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// convert
// ---------------------------------------------------------------------------

pub fn convert(input: &str, output: &str, version: PostVersion) -> Result {
    let started = std::time::Instant::now();
    hspice_core::convert(input, output, &ConvertOptions::new().version(version))?;
    eprintln!(
        "Converted {input} -> {output} in {:.2} s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// stream
// ---------------------------------------------------------------------------

fn column_json(column: &Column) -> Value {
    if column.is_complex() {
        (0..column.len())
            .filter_map(|row| column.get(row))
            .map(|(re, im)| json!([re, im]))
            .collect()
    } else {
        column
            .to_f64()
            .map_or(Value::Null, |values| json!(values.as_ref()))
    }
}

pub fn stream(path: &str, options: &StreamOptions) -> Result {
    let file = WaveformFile::open(path)?;
    let metadata = file.metadata().clone();
    let mut out = BufWriter::new(io::stdout().lock());
    for chunk in file.stream(options)? {
        let chunk = chunk?;
        let data: serde_json::Map<String, Value> = chunk
            .columns()
            .map(|(id, column)| {
                (
                    metadata.columns()[id.index()].name.clone(),
                    column_json(column),
                )
            })
            .collect();
        let view = json!({
            "index": chunk.index(),
            "table": chunk.table(),
            "sweep_value": chunk.sweep_value(),
            "first_row": chunk.first_row(),
            "scale_range": chunk.scale_range().map(|(low, high)| [low, high]),
            "data": data,
        });
        serde_json::to_writer(&mut out, &view)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// scan
// ---------------------------------------------------------------------------

pub fn scan(path: &str, chunk_rows: usize) -> Result {
    let started = std::time::Instant::now();
    let file = WaveformFile::open(path)?;
    let mut reader = file.stream(&StreamOptions::new().chunk_rows(chunk_rows))?;
    let mut chunk = reader.empty_chunk();
    let (mut chunks, mut rows, mut checksum) = (0_u64, 0_u64, 0.0_f64);
    let (mut first, mut last) = (None, None);
    while reader.next_into(&mut chunk)? {
        chunks += 1;
        rows += chunk.len() as u64;
        if let Some((low, high)) = chunk.scale_range() {
            first = first.or(Some(low));
            last = Some(high);
        }
        for (_, column) in chunk.columns() {
            checksum += match column {
                Column::F32(values) => values.iter().map(|&v| f64::from(v)).sum::<f64>(),
                Column::F64(values) => values.iter().sum(),
                Column::C32(values) => values.iter().map(|v| f64::from(v.re + v.im)).sum(),
                Column::C64(values) => values.iter().map(|v| v.re + v.im).sum(),
            };
        }
    }
    let mut out = io::stdout().lock();
    writeln!(out, "File:      {path}")?;
    writeln!(out, "Signals:   {}", file.metadata().signals().len())?;
    writeln!(out, "Tables:    {}", file.table_count())?;
    writeln!(out, "Chunks:    {chunks}")?;
    writeln!(out, "Rows:      {rows}")?;
    writeln!(
        out,
        "Scale:     {} .. {}",
        first.unwrap_or(0.0),
        last.unwrap_or(0.0)
    )?;
    writeln!(out, "Checksum:  {checksum:.17e}")?;
    writeln!(out, "Time:      {:.3} s", started.elapsed().as_secs_f64())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// export (CSV)
// ---------------------------------------------------------------------------

fn write_header<W: Write>(
    out: &mut W,
    metadata: &Metadata,
    columns: &[(SignalId, &Column)],
    sweep: bool,
    delimiter: char,
) -> io::Result<()> {
    let mut fields = Vec::new();
    if sweep {
        fields.push(metadata.sweep().unwrap_or("sweep").to_owned());
    }
    for (id, column) in columns {
        let name = &metadata.columns()[id.index()].name;
        if column.is_complex() {
            fields.push(format!("{name}.re"));
            fields.push(format!("{name}.im"));
        } else {
            fields.push(name.clone());
        }
    }
    writeln!(out, "{}", fields.join(&delimiter.to_string()))
}

fn write_rows<W: Write>(
    out: &mut W,
    sweep: Option<f64>,
    columns: &[(SignalId, &Column)],
    rows: usize,
    delimiter: char,
) -> io::Result<()> {
    let mut line = String::new();
    for row in 0..rows {
        line.clear();
        if let Some(sweep) = sweep {
            line += &sweep.to_string();
            line.push(delimiter);
        }
        for (index, (_, column)) in columns.iter().enumerate() {
            if index > 0 {
                line.push(delimiter);
            }
            push_value(&mut line, column, row, delimiter);
        }
        line.push('\n');
        out.write_all(line.as_bytes())?;
    }
    Ok(())
}

/// Appends one value in its shortest exact form at the column's precision.
fn push_value(line: &mut String, column: &Column, row: usize, delimiter: char) {
    use std::fmt::Write as _;
    let _ = match column {
        Column::F32(values) => write!(line, "{}", values[row]),
        Column::F64(values) => write!(line, "{}", values[row]),
        Column::C32(values) => write!(line, "{}{delimiter}{}", values[row].re, values[row].im),
        Column::C64(values) => write!(line, "{}{delimiter}{}", values[row].re, values[row].im),
    };
}

pub fn export(
    path: &str,
    options: &StreamOptions,
    output: Option<&str>,
    delimiter: char,
) -> Result {
    let file = WaveformFile::open(path)?;
    let metadata = file.metadata().clone();
    let mut out: Box<dyn Write> = match output {
        Some(target) => Box::new(BufWriter::new(File::create(target).map_err(|error| {
            CliError::Io(io::Error::new(error.kind(), format!("{target}: {error}")))
        })?)),
        None => Box::new(BufWriter::new(io::stdout().lock())),
    };
    let mut reader = file.stream(&options.clone().chunk_rows(1 << 14))?;
    let mut chunk = reader.empty_chunk();
    let mut header_written = false;
    while reader.next_into(&mut chunk)? {
        let columns: Vec<(SignalId, &Column)> = chunk.columns().collect();
        if !header_written {
            write_header(
                &mut out,
                &metadata,
                &columns,
                metadata.sweep().is_some(),
                delimiter,
            )?;
            header_written = true;
        }
        write_rows(
            &mut out,
            chunk.sweep_value(),
            &columns,
            chunk.len(),
            delimiter,
        )?;
    }
    out.flush()?;
    if let Some(target) = output {
        eprintln!("Wrote CSV: {target}");
    }
    Ok(())
}
