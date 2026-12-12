//! Subcommand implementations.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::sync::Mutex;

use crate::float;
use hspice_core::{
    Chunk, Column, ConvertOptions, Metadata, PostVersion, ReadOptions, SignalId, StreamOptions,
    WaveformFile,
};
use serde_json::{json, Value};

/// Errors of the CLI: library errors, output errors, and a closed pipe
/// (which ends the program quietly).
#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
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

pub(crate) fn info(path: &str, as_json: bool) -> Result {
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

pub(crate) fn read(path: &str, options: &ReadOptions, values: bool, as_json: bool) -> Result {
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

pub(crate) fn convert(input: &str, output: &str, version: PostVersion) -> Result {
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

pub(crate) fn stream(path: &str, options: &StreamOptions) -> Result {
    let file = WaveformFile::open(path)?;
    let metadata = file.metadata().clone();
    let mut out = BufWriter::new(io::stdout().lock());
    let threads = format_threads();
    let mut chunks = file.stream(options)?;
    let per_batch = threads * FORMAT_TASKS_PER_THREAD;
    let mut batch: Vec<Chunk> = Vec::with_capacity(per_batch);
    let mut lines: Vec<Vec<u8>> = Vec::new();
    loop {
        batch.clear();
        for chunk in chunks.by_ref().take(per_batch) {
            batch.push(chunk?);
        }
        if batch.is_empty() {
            break;
        }
        // Formatting dominates; chunks are formatted on several threads and
        // written in order.
        lines.resize_with(batch.len(), Vec::new);
        let tasks: Vec<_> = batch.iter().zip(lines.iter_mut()).collect();
        in_parallel(tasks, threads, |(chunk, line)| {
            line.clear();
            chunk_json(line, &metadata, chunk);
        });
        for line in &lines {
            out.write_all(line)?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Appends `chunk` as one line of JSON, laid out as `serde_json` writes
/// the equivalent `Value`: keys sorted, compact, non-finite floats as
/// `null`.
fn chunk_json(out: &mut Vec<u8>, metadata: &Metadata, chunk: &Chunk) {
    let mut buffer = ryu::Buffer::new();
    // Sorted like `serde_json::Map`; a repeated name keeps its last column.
    let columns: BTreeMap<&str, &Column> = chunk
        .columns()
        .filter_map(|(id, column)| {
            let signal = metadata.columns().get(id.index())?;
            Some((signal.name.as_str(), column))
        })
        .collect();
    out.extend_from_slice(b"{\"data\":{");
    for (index, (name, column)) in columns.into_iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        json_string(out, name);
        out.push(b':');
        column_json(out, &mut buffer, column);
    }
    out.extend_from_slice(b"},\"first_row\":");
    json_integer(out, chunk.first_row());
    out.extend_from_slice(b",\"index\":");
    json_integer(out, chunk.index() as u64);
    out.extend_from_slice(b",\"scale_range\":");
    match chunk.scale_range() {
        Some((low, high)) => {
            out.push(b'[');
            json_float(out, &mut buffer, low);
            out.push(b',');
            json_float(out, &mut buffer, high);
            out.push(b']');
        }
        None => out.extend_from_slice(b"null"),
    }
    out.extend_from_slice(b",\"sweep_value\":");
    match chunk.sweep_value() {
        Some(value) => json_float(out, &mut buffer, value),
        None => out.extend_from_slice(b"null"),
    }
    out.extend_from_slice(b",\"table\":");
    json_integer(out, chunk.table() as u64);
    out.extend_from_slice(b"}\n");
}

/// Appends a column's values as a JSON array of numbers, or of `[re, im]`
/// pairs for complex data.
fn column_json(out: &mut Vec<u8>, buffer: &mut ryu::Buffer, column: &Column) {
    out.push(b'[');
    match column {
        Column::F32(values) => {
            json_floats(out, buffer, values.iter().map(|&value| f64::from(value)));
        }
        Column::F64(values) => json_floats(out, buffer, values.iter().copied()),
        Column::C32(values) => json_pairs(
            out,
            buffer,
            values
                .iter()
                .map(|value| (f64::from(value.re), f64::from(value.im))),
        ),
        Column::C64(values) => {
            json_pairs(out, buffer, values.iter().map(|value| (value.re, value.im)));
        }
    }
    out.push(b']');
}

fn json_floats(out: &mut Vec<u8>, buffer: &mut ryu::Buffer, values: impl Iterator<Item = f64>) {
    for (index, value) in values.enumerate() {
        if index > 0 {
            out.push(b',');
        }
        json_float(out, buffer, value);
    }
}

fn json_pairs(
    out: &mut Vec<u8>,
    buffer: &mut ryu::Buffer,
    values: impl Iterator<Item = (f64, f64)>,
) {
    for (index, (re, im)) in values.enumerate() {
        if index > 0 {
            out.push(b',');
        }
        out.push(b'[');
        json_float(out, buffer, re);
        out.push(b',');
        json_float(out, buffer, im);
        out.push(b']');
    }
}

/// A float as `serde_json` writes it: ryu's shortest form, or `null` when
/// it is not finite.
fn json_float(out: &mut Vec<u8>, buffer: &mut ryu::Buffer, value: f64) {
    if value.is_finite() {
        out.extend_from_slice(buffer.format_finite(value).as_bytes());
    } else {
        out.extend_from_slice(b"null");
    }
}

fn json_integer(out: &mut Vec<u8>, value: u64) {
    // Writing to a `Vec` cannot fail.
    let _ = write!(out, "{value}");
}

fn json_string(out: &mut Vec<u8>, text: &str) {
    // Serializing a string into a `Vec` cannot fail.
    let _ = serde_json::to_writer(&mut *out, text);
}

// ---------------------------------------------------------------------------
// scan
// ---------------------------------------------------------------------------

pub(crate) fn scan(path: &str, chunk_rows: usize) -> Result {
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

/// Rows one thread formats per batch.
const FORMAT_ROWS: usize = 8192;
/// Most threads used to format values.
const FORMAT_MAX_THREADS: usize = 16;
/// Formatting tasks per thread in one batch. Several, so that threads on
/// faster cores take more of them instead of waiting for slower cores.
const FORMAT_TASKS_PER_THREAD: usize = 4;

/// Writes rows as delimited text. Formatting floats dominates, so batches
/// of rows are formatted on several threads and written in order; the
/// output is the same as formatting them one by one.
fn write_rows<W: Write>(
    out: &mut W,
    sweep: Option<f64>,
    columns: &[(SignalId, &Column)],
    rows: usize,
    delimiter: char,
) -> io::Result<()> {
    let threads = format_threads();
    let sweep = sweep.map(|value| format!("{value}{delimiter}"));
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    let mut start = 0;
    while start < rows {
        let end = rows.min(start + FORMAT_ROWS * threads * FORMAT_TASKS_PER_THREAD);
        let ranges: Vec<Range<usize>> = (start..end)
            .step_by(FORMAT_ROWS)
            .map(|first| first..end.min(first + FORMAT_ROWS))
            .collect();
        buffers.resize_with(ranges.len(), Vec::new);
        let tasks: Vec<_> = ranges.into_iter().zip(buffers.iter_mut()).collect();
        in_parallel(tasks, threads, |(range, text)| {
            text.clear();
            format_rows(text, sweep.as_deref(), columns, range, delimiter);
        });
        for text in &buffers {
            out.write_all(text)?;
        }
        start = end;
    }
    Ok(())
}

/// Appends rows `range` as delimited text lines.
fn format_rows(
    text: &mut Vec<u8>,
    sweep: Option<&str>,
    columns: &[(SignalId, &Column)],
    range: Range<usize>,
    delimiter: char,
) {
    let mut buffer = ryu::Buffer::new();
    let mut separator = [0; 4];
    let separator = delimiter.encode_utf8(&mut separator).as_bytes();
    for row in range {
        if let Some(sweep) = sweep {
            text.extend_from_slice(sweep.as_bytes());
        }
        for (index, (_, column)) in columns.iter().enumerate() {
            if index > 0 {
                text.extend_from_slice(separator);
            }
            push_value(text, &mut buffer, column, row, separator);
        }
        text.push(b'\n');
    }
}

/// Threads used to format text.
fn format_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(FORMAT_MAX_THREADS)
}

/// Runs `work` on every task with up to `threads` threads, the calling
/// thread included, and returns the results in task order. Threads that
/// cannot be started leave their tasks to the others.
fn in_parallel<T: Send, R: Send>(
    tasks: Vec<T>,
    threads: usize,
    work: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let helpers = threads.min(tasks.len()).saturating_sub(1);
    if helpers == 0 {
        return tasks.into_iter().map(work).collect();
    }
    let queue = Mutex::new(tasks.into_iter().enumerate());
    let drain = || {
        let mut done = Vec::new();
        loop {
            let next = match queue.lock() {
                Ok(mut queue) => queue.next(),
                Err(_) => None,
            };
            let Some((index, task)) = next else {
                return done;
            };
            done.push((index, work(task)));
        }
    };
    let mut results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..helpers)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, drain).ok())
            .collect();
        let mut results = drain();
        for handle in handles {
            // A panicking helper unwinds through `scope` instead.
            if let Ok(done) = handle.join() {
                results.extend(done);
            }
        }
        results
    });
    results.sort_unstable_by_key(|&(index, _)| index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Appends one value in its shortest exact form at the column's precision,
/// as `Display` writes it.
fn push_value(
    text: &mut Vec<u8>,
    buffer: &mut ryu::Buffer,
    column: &Column,
    row: usize,
    separator: &[u8],
) {
    match column {
        Column::F32(values) => {
            if let Some(&value) = values.get(row) {
                float::push(text, buffer, value);
            }
        }
        Column::F64(values) => {
            if let Some(&value) = values.get(row) {
                float::push(text, buffer, value);
            }
        }
        Column::C32(values) => {
            if let Some(value) = values.get(row) {
                float::push(text, buffer, value.re);
                text.extend_from_slice(separator);
                float::push(text, buffer, value.im);
            }
        }
        Column::C64(values) => {
            if let Some(value) = values.get(row) {
                float::push(text, buffer, value.re);
                text.extend_from_slice(separator);
                float::push(text, buffer, value.im);
            }
        }
    }
}

pub(crate) fn export(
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
    let mut reader = file.stream(&options.clone().chunk_rows(1 << 17))?;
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use hspice_core::{Column, SignalId, StreamOptions, WaveformFile};
    use serde_json::{json, Value};

    use super::{chunk_json, format_rows};

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    /// The example files, ac (complex) and swept data included.
    fn examples() -> Vec<PathBuf> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example");
        [
            "test_9601.tr0",
            "test_9601.ac0",
            "test_9601.sw0",
            "test_2001.tr0",
        ]
        .iter()
        .map(|name| dir.join(name))
        .collect()
    }

    /// One value or complex pair the way the CLI wrote it before: through
    /// `Display`.
    fn displayed(column: &Column, row: usize, delimiter: char) -> String {
        match column {
            Column::F32(values) => values.get(row).map(ToString::to_string),
            Column::F64(values) => values.get(row).map(ToString::to_string),
            Column::C32(values) => values
                .get(row)
                .map(|value| format!("{}{delimiter}{}", value.re, value.im)),
            Column::C64(values) => values
                .get(row)
                .map(|value| format!("{}{delimiter}{}", value.re, value.im)),
        }
        .unwrap_or_default()
    }

    #[test]
    fn csv_rows_match_display_formatting() -> TestResult {
        for path in examples() {
            let file = WaveformFile::open(&path)?;
            for chunk in file.stream(&StreamOptions::new())? {
                let chunk = chunk?;
                let columns: Vec<(SignalId, &Column)> = chunk.columns().collect();
                let sweep = chunk.sweep_value().map(|value| format!("{value};"));
                let mut text = Vec::new();
                format_rows(&mut text, sweep.as_deref(), &columns, 0..chunk.len(), ';');
                let mut expected = String::new();
                for row in 0..chunk.len() {
                    let fields: Vec<String> = columns
                        .iter()
                        .map(|(_, column)| displayed(column, row, ';'))
                        .collect();
                    expected += sweep.as_deref().unwrap_or_default();
                    expected += &fields.join(";");
                    expected.push('\n');
                }
                assert_eq!(String::from_utf8(text)?, expected, "{}", path.display());
            }
        }
        Ok(())
    }

    /// A chunk as the CLI built it before: a `serde_json` value.
    fn chunk_value(chunk: &hspice_core::Chunk) -> Value {
        let metadata = chunk.metadata();
        let data: serde_json::Map<String, Value> = chunk
            .columns()
            .filter_map(|(id, column)| {
                let name = metadata.columns().get(id.index())?.name.clone();
                let values = if column.is_complex() {
                    (0..column.len())
                        .filter_map(|row| column.get(row))
                        .map(|(re, im)| json!([re, im]))
                        .collect()
                } else {
                    column
                        .to_f64()
                        .map_or(Value::Null, |values| json!(values.as_ref()))
                };
                Some((name, values))
            })
            .collect();
        json!({
            "index": chunk.index(),
            "table": chunk.table(),
            "sweep_value": chunk.sweep_value(),
            "first_row": chunk.first_row(),
            "scale_range": chunk.scale_range().map(|(low, high)| [low, high]),
            "data": data,
        })
    }

    #[test]
    fn json_lines_match_serde_json_values() -> TestResult {
        for path in examples() {
            let file = WaveformFile::open(&path)?;
            let metadata = file.metadata().clone();
            for chunk in file.stream(&StreamOptions::new().chunk_rows(7))? {
                let chunk = chunk?;
                let mut line = Vec::new();
                chunk_json(&mut line, &metadata, &chunk);
                let expected = serde_json::to_string(&chunk_value(&chunk))? + "\n";
                assert_eq!(String::from_utf8(line)?, expected, "{}", path.display());
            }
        }
        Ok(())
    }
}
