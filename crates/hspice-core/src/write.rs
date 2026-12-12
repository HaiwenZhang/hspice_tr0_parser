//! HSPICE and SPICE3 writers, and streaming conversion between formats.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use tracing::info;

use crate::encode::{self, Check, Field, Part, Rejected, Width};
use crate::error::{Error, Result};
use crate::file::{StreamOptions, Threads, WaveformFile};
use crate::model::{Analysis, Column, Metadata, PostVersion, SignalKind, Waveform};

const HEADER_FIXED_BYTES: usize = 256;
const MAX_RECORD_BYTES: usize = 8192;
const MAX_HEADER_VARIABLES: usize = 9999;
const NAME_ALIGNMENT: usize = 16;
const END_MARKER_F32: f32 = 1.0e30;
const END_MARKER_F64: f64 = 1.0e30;

/// Bytes of rows encoded per batch, which bounds the memory a write adds.
const BATCH_BYTES: usize = 16 << 20;
/// Batches smaller than this are encoded on one thread under
/// [`Threads::Auto`].
const ENCODE_PARALLEL_MIN_BYTES: u64 = 4 << 20;
/// Most threads [`Threads::Auto`] uses for encoding; past this the writes,
/// not the encoding, set the pace.
const ENCODE_MAX_THREADS: usize = 8;

/// The columns of a table, each checked to hold at least `rows` values.
fn present_columns(columns: &[Option<Column>], rows: usize) -> Result<Vec<&Column>> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let column = column
                .as_ref()
                .ok_or_else(|| Error::inconsistent("a column is missing"))?;
            if column.len() < rows {
                return Err(Error::inconsistent(format!(
                    "column {index} is shorter than the scale"
                )));
            }
            Ok(column)
        })
        .collect()
}

/// Encodes `rows` rows of `columns` as `fields` in batches of at most
/// [`BATCH_BYTES`], reusing `block`, and hands each batch to `emit`.
#[expect(
    clippy::too_many_arguments,
    reason = "a private helper shared by both writers"
)]
fn encode_batches(
    fields: &[Field],
    row_bytes: usize,
    columns: &[&Column],
    rows: usize,
    threads: Threads,
    block: &mut Vec<u8>,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
    reject: impl Fn(Rejected) -> Error,
) -> Result<()> {
    if row_bytes == 0 || !encode::fits(fields, row_bytes) {
        return Err(Error::Internal {
            detail: "a row format does not fit its rows",
        });
    }
    let batch_rows = (BATCH_BYTES / row_bytes).max(1);
    let mut start = 0;
    while start < rows {
        let end = rows.min(start + batch_rows);
        let len = (end - start) * row_bytes;
        block.resize(len, 0);
        let threads = threads.resolve(len as u64, ENCODE_PARALLEL_MIN_BYTES, ENCODE_MAX_THREADS);
        encode::encode_rows(fields, row_bytes, columns, start..end, block, threads)
            .map_err(&reject)?;
        emit(block)?;
        start = end;
    }
    Ok(())
}

// ============================================================================
// Output files
// ============================================================================

/// Writes to `<path>.partial` and renames it over `path` on success, so a
/// failed write never leaves a truncated file under the final name.
struct Output {
    path: PathBuf,
    temporary: PathBuf,
    writer: BufWriter<File>,
}

impl Output {
    fn create(path: &Path) -> Result<Self> {
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".partial");
        let temporary = PathBuf::from(temporary);
        let file = File::create(&temporary).map_err(|error| Error::io_at(&temporary, error))?;
        Ok(Self {
            path: path.to_owned(),
            temporary,
            writer: BufWriter::with_capacity(1 << 20, file),
        })
    }

    fn commit(self) -> Result<()> {
        let Self {
            path,
            temporary,
            writer,
        } = self;
        {
            // Scoped so the file is closed before the rename (Windows needs it).
            let file = writer
                .into_inner()
                .map_err(|error| Error::io_at(&temporary, error.into_error()))?;
            file.sync_all()
                .map_err(|error| Error::io_at(&temporary, error))?;
        }
        std::fs::rename(&temporary, &path).map_err(|error| Error::io_at(&path, error))
    }

    fn abort(self) {
        let temporary = self.temporary.clone();
        drop(self);
        let _ = std::fs::remove_file(temporary);
    }
}

fn with_output(path: &Path, write: impl FnOnce(&mut BufWriter<File>) -> Result<()>) -> Result<()> {
    let mut output = Output::create(path)?;
    match write(&mut output.writer) {
        Ok(()) => output.commit(),
        Err(error) => {
            output.abort();
            Err(error)
        }
    }
}

// ============================================================================
// HSPICE
// ============================================================================

/// Role of a value, which selects its precision in the 2013 format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Scale,
    Value,
}

impl Role {
    const fn is_f64(self, version: PostVersion) -> bool {
        match self {
            Self::Scale => version.scale_size() == 8,
            Self::Value => version.value_size() == 8,
        }
    }
}

/// Encodes waveform rows into HSPICE header and data records.
struct HspiceEncoder {
    version: PostVersion,
    analysis: Analysis,
    has_sweep: bool,
    payload: Vec<u8>,
    row: Vec<u8>,
    block: Vec<u8>,
    threads: Threads,
}

fn resolve_analysis(metadata: &Metadata) -> Result<Analysis> {
    let analysis = match metadata.analysis() {
        Analysis::Unknown => Analysis::from_scale_name(&metadata.scale().name),
        analysis => analysis,
    };
    match analysis {
        Analysis::Transient | Analysis::Ac | Analysis::Dc => Ok(analysis),
        other => Err(Error::Unsupported {
            feature: format!("HSPICE output of {other} analysis"),
        }),
    }
}

fn normalize_name(name: &str) -> Result<String> {
    if name.is_empty() || !name.is_ascii() || name.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(Error::inconsistent(format!(
            "HSPICE names must be non-empty ASCII without whitespace: {name:?}"
        )));
    }
    let is_probe = name.get(..2).is_some_and(|prefix| {
        prefix.eq_ignore_ascii_case("v(") || prefix.eq_ignore_ascii_case("i(")
    });
    Ok(if is_probe && name.ends_with(')') {
        name[..name.len() - 1].to_owned()
    } else {
        name.to_owned()
    })
}

fn hspice_names(metadata: &Metadata, analysis: Analysis) -> Result<Vec<String>> {
    if metadata.column_count() > MAX_HEADER_VARIABLES {
        return Err(Error::Unsupported {
            feature: format!("more than {MAX_HEADER_VARIABLES} HSPICE variables"),
        });
    }
    let mut names = Vec::with_capacity(metadata.column_count());
    names.push(match analysis {
        Analysis::Transient => "TIME".to_owned(),
        Analysis::Ac => "HERTZ".to_owned(),
        _ => normalize_name(&metadata.scale().name)?,
    });
    for signal in metadata.signals() {
        names.push(normalize_name(&signal.name)?);
    }
    let mut sorted = names.clone();
    sorted.sort_unstable();
    if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(Error::inconsistent(
            "variable names are not unique after HSPICE normalization",
        ));
    }
    Ok(names)
}

fn put_ascii(buffer: &mut [u8], start: usize, value: &str) {
    buffer[start..start + value.len()].copy_from_slice(value.as_bytes());
}

fn put_truncated(buffer: &mut [u8], start: usize, width: usize, value: &str) {
    for (written, &byte) in value.as_bytes().iter().take(width).enumerate() {
        buffer[start + written] = if byte.is_ascii() { byte } else { b'?' };
    }
}

fn date_year(date: &str) -> Option<&str> {
    date.as_bytes()
        .windows(4)
        .enumerate()
        .rev()
        .find(|(_, bytes)| bytes.iter().all(u8::is_ascii_digit))
        .map(|(start, _)| &date[start..start + 4])
}

const fn slot_width(name_len: usize) -> usize {
    (name_len / NAME_ALIGNMENT + 1) * NAME_ALIGNMENT
}

fn append_slot(header: &mut Vec<u8>, name: &str, width: usize) {
    header.extend_from_slice(name.as_bytes());
    header.resize(header.len() + width - name.len(), b' ');
}

fn pad_to(bytes: &mut Vec<u8>, alignment: usize) {
    let remainder = bytes.len() % alignment;
    if remainder != 0 {
        bytes.resize(bytes.len() + alignment - remainder, b' ');
    }
}

fn build_header(
    metadata: &Metadata,
    analysis: Analysis,
    version: PostVersion,
    names: &[String],
    tables: usize,
) -> Result<Vec<u8>> {
    let sweep = metadata.sweep();
    let mut header = vec![b' '; HEADER_FIXED_BYTES];
    put_ascii(&mut header, 0, &format!("{:04}", names.len()));
    put_ascii(&mut header, 4, "0000");
    put_ascii(
        &mut header,
        8,
        if sweep.is_some() { "0001" } else { "0000" },
    );
    put_ascii(&mut header, 12, "0000");
    put_ascii(
        &mut header,
        16,
        match version {
            PostVersion::V9601 => "9601    ",
            PostVersion::V2001 => "00002001",
            PostVersion::V2013 => "00002013",
        },
    );
    put_truncated(&mut header, 24, 64, metadata.title());
    put_truncated(&mut header, 88, 24, metadata.date());
    let year = date_year(metadata.date()).unwrap_or("2026");
    let copyright = format!(" Copyright (c) 1986 - {year} by Synopsys, Inc. All Rights Reserved.");
    put_truncated(&mut header, 112, 65, &copyright);

    let sweep_size = if sweep.is_some() { tables } else { 0 };
    let field = format!("{sweep_size:<10}");
    if field.len() != 10 {
        return Err(Error::Unsupported {
            feature: format!("{sweep_size} sweep points"),
        });
    }
    if sweep.is_some() && version == PostVersion::V9601 {
        put_ascii(&mut header, 176, &field);
    }
    put_ascii(&mut header, 187, &field);

    header.extend_from_slice(b"   ");
    let scale_code = match analysis {
        Analysis::Transient => 1,
        Analysis::Ac => 2,
        _ => 3,
    };
    header.extend_from_slice(format!("{scale_code:>8}").as_bytes());
    for signal in metadata.signals() {
        let code = if signal.kind == SignalKind::Current {
            8
        } else {
            1
        };
        header.extend_from_slice(format!("{code:>8}").as_bytes());
    }
    // HSPICE starts the name list on an 8-byte boundary.
    pad_to(&mut header, 8);

    append_slot(&mut header, &names[0], slot_width(names[0].len()));
    let width = names
        .iter()
        .skip(1)
        .map(String::len)
        .max()
        .map_or(NAME_ALIGNMENT, slot_width);
    for name in names.iter().skip(1) {
        append_slot(&mut header, name, width);
    }
    if let Some(sweep) = sweep {
        let sweep = normalize_name(sweep)?;
        append_slot(&mut header, &sweep, slot_width(sweep.len()));
    }
    header.extend_from_slice(b"$&%#");
    pad_to(&mut header, 8);
    Ok(header)
}

fn write_record<W: Write>(writer: &mut W, payload: &[u8], item_size: usize) -> Result<()> {
    let byte_count = i32::try_from(payload.len())
        .map_err(|_| Error::inconsistent("HSPICE record is too large"))?;
    let item_count = i32::try_from(payload.len() / item_size.max(1))
        .map_err(|_| Error::inconsistent("HSPICE record is too large"))?;
    let mut head = [0_u8; 16];
    for (slot, word) in head
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([4, item_count, 4, byte_count])
    {
        slot.copy_from_slice(&word.to_le_bytes());
    }
    writer.write_all(&head)?;
    writer.write_all(payload)?;
    writer.write_all(&byte_count.to_le_bytes())?;
    Ok(())
}

fn check_value(value: f64, version: PostVersion, role: Role) -> Result<()> {
    let representable = value.is_finite()
        && if role.is_f64(version) {
            value < END_MARKER_F64
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "checks the value HSPICE stores as f32"
            )]
            let encoded = value as f32;
            encoded.is_finite() && encoded < END_MARKER_F32
        };
    if representable {
        Ok(())
    } else {
        Err(Error::inconsistent(format!(
            "value {value} cannot be written in HSPICE {version} format"
        )))
    }
}

impl HspiceEncoder {
    /// Validates the metadata and writes the header.
    fn begin<W: Write>(
        writer: &mut W,
        metadata: &Metadata,
        version: PostVersion,
        tables: usize,
    ) -> Result<Self> {
        let analysis = resolve_analysis(metadata)?;
        if tables > 1 && metadata.sweep().is_none() {
            return Err(Error::inconsistent(
                "HSPICE output with several tables needs a sweep parameter",
            ));
        }
        let names = hspice_names(metadata, analysis)?;
        let header = build_header(metadata, analysis, version, &names, tables)?;
        for payload in header.chunks(MAX_RECORD_BYTES) {
            write_record(writer, payload, 8)?;
        }
        Ok(Self {
            version,
            analysis,
            has_sweep: metadata.sweep().is_some(),
            payload: Vec::with_capacity(MAX_RECORD_BYTES),
            row: Vec::new(),
            block: Vec::new(),
            threads: Threads::Auto,
        })
    }

    fn encode(&mut self, value: f64, role: Role) -> Result<()> {
        check_value(value, self.version, role)?;
        if role.is_f64(self.version) {
            self.row.extend_from_slice(&value.to_le_bytes());
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "HSPICE stores these values as f32; check_value ran above"
            )]
            self.row.extend_from_slice(&(value as f32).to_le_bytes());
        }
        Ok(())
    }

    fn begin_table<W: Write>(&mut self, writer: &mut W, sweep: Option<f64>) -> Result<()> {
        if self.has_sweep {
            let sweep =
                sweep.ok_or_else(|| Error::inconsistent("table is missing its sweep value"))?;
            self.row.clear();
            self.encode(sweep, Role::Value)?;
            self.push_row(writer)?;
        }
        Ok(())
    }

    /// The fields of a data row: each value at its version's width, plus
    /// the imaginary parts AC data stores. Other imaginary parts must be
    /// zero.
    fn row_format(&self, columns: &[&Column]) -> (Vec<Field>, usize) {
        let mut fields = Vec::with_capacity(columns.len() * 2);
        let mut offset = 0;
        let check = Check::Below {
            limit: END_MARKER_F64,
        };
        for (index, column) in columns.iter().enumerate() {
            let role = if index == 0 { Role::Scale } else { Role::Value };
            let width = if role.is_f64(self.version) {
                Width::F64
            } else {
                Width::F32
            };
            let field = Field {
                column: index,
                part: Part::Re,
                width,
                offset,
                check,
            };
            fields.push(field);
            offset += width.bytes();
            if self.analysis == Analysis::Ac && index > 0 {
                fields.push(Field {
                    part: Part::Im,
                    offset,
                    ..field
                });
                offset += width.bytes();
            } else if matches!(column, Column::C32(_) | Column::C64(_)) {
                fields.push(Field {
                    part: Part::Im,
                    check: Check::Zero,
                    ..field
                });
            }
        }
        (fields, offset)
    }

    fn write_rows<W: Write>(
        &mut self,
        writer: &mut W,
        columns: &[Option<Column>],
        rows: usize,
    ) -> Result<()> {
        let columns = present_columns(columns, rows)?;
        let (fields, row_bytes) = self.row_format(&columns);
        let (version, analysis, threads) = (self.version, self.analysis, self.threads);
        let reject = |rejected: Rejected| match fields.get(rejected.field) {
            Some(field) if field.check == Check::Zero => Error::inconsistent(format!(
                "complex value in column {} cannot be written as {analysis} data",
                field.column
            )),
            _ => Error::inconsistent(format!(
                "value {} cannot be written in HSPICE {version} format",
                rejected.value
            )),
        };
        let mut block = std::mem::take(&mut self.block);
        let written = encode_batches(
            &fields,
            row_bytes,
            &columns,
            rows,
            threads,
            &mut block,
            |bytes| self.push_rows(writer, bytes, row_bytes),
            reject,
        );
        self.block = block;
        written
    }

    /// Appends the encoded row in `self.row`.
    fn push_row<W: Write>(&mut self, writer: &mut W) -> Result<()> {
        let row = std::mem::take(&mut self.row);
        let pushed = self.push_rows(writer, &row, row.len());
        self.row = row;
        pushed
    }

    /// Appends encoded rows of `row_bytes` bytes. 9601/2001 records are
    /// filled to exactly 8192 bytes, splitting rows as HSPICE does; 2013
    /// records hold whole rows (one row at least).
    fn push_rows<W: Write>(&mut self, writer: &mut W, rows: &[u8], row_bytes: usize) -> Result<()> {
        let item = self.version.value_size();
        let mut rest = rows;
        if self.version == PostVersion::V2013 {
            let row_bytes = row_bytes.max(1);
            while !rest.is_empty() {
                let room = MAX_RECORD_BYTES.saturating_sub(self.payload.len()) / row_bytes;
                if room == 0 && !self.payload.is_empty() {
                    self.flush(writer)?;
                    continue;
                }
                let whole = room.max(1) * row_bytes;
                let (now, later) = rest.split_at(whole.min(rest.len()));
                if self.payload.is_empty() && now.len() == whole {
                    // A full record straight from the rows, without a copy.
                    write_record(writer, now, item)?;
                } else {
                    self.payload.extend_from_slice(now);
                }
                rest = later;
            }
            return Ok(());
        }
        if !self.payload.is_empty() {
            let take = MAX_RECORD_BYTES
                .saturating_sub(self.payload.len())
                .min(rest.len());
            let (now, later) = rest.split_at(take);
            self.payload.extend_from_slice(now);
            rest = later;
            if self.payload.len() >= MAX_RECORD_BYTES {
                self.flush(writer)?;
            }
        }
        let (records, remainder) = rest.as_chunks::<MAX_RECORD_BYTES>();
        for record in records {
            write_record(writer, record, item)?;
        }
        self.payload.extend_from_slice(remainder);
        Ok(())
    }

    fn end_table<W: Write>(&mut self, writer: &mut W) -> Result<()> {
        self.row.clear();
        match self.version {
            PostVersion::V2013 => {
                // HSPICE writes the f64 marker of a 2013 table in its own record.
                self.flush(writer)?;
                write_record(
                    writer,
                    &END_MARKER_F64.to_le_bytes(),
                    self.version.value_size(),
                )?;
                return Ok(());
            }
            PostVersion::V9601 => self.row.extend_from_slice(&END_MARKER_F32.to_le_bytes()),
            PostVersion::V2001 => self.row.extend_from_slice(&END_MARKER_F64.to_le_bytes()),
        }
        self.push_row(writer)?;
        self.flush(writer)
    }

    fn flush<W: Write>(&mut self, writer: &mut W) -> Result<()> {
        if !self.payload.is_empty() {
            write_record(writer, &self.payload, self.version.value_size())?;
            self.payload.clear();
        }
        Ok(())
    }
}

fn validate_extension(path: &Path, analysis: Analysis) -> Result<()> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let expected = match analysis {
        Analysis::Transient => "tr",
        Analysis::Ac => "ac",
        _ => "sw",
    };
    if Analysis::from_extension(extension) == analysis
        || (analysis == Analysis::Dc && Analysis::from_extension(extension) == Analysis::Dc)
    {
        return Ok(());
    }
    Err(Error::argument(format!(
        "{analysis} output needs a .{expected}N extension, not {:?}",
        path.display()
    )))
}

/// Writes a waveform as HSPICE binary records to any writer.
///
/// `V9601` is the most widely readable; `V2001` keeps `f64` precision;
/// `V2013` keeps the scale in `f64` and signals in `f32`.
///
/// # Errors
///
/// Returns [`Error::Inconsistent`] or [`Error::Unsupported`] when the
/// waveform cannot be represented, or an I/O error.
pub fn write_hspice_to<W: Write>(
    waveform: &Waveform,
    writer: &mut W,
    version: PostVersion,
) -> Result<()> {
    let metadata = waveform.metadata();
    let mut encoder = HspiceEncoder::begin(writer, metadata, version, waveform.tables().len())?;
    for table in waveform.tables() {
        encoder.begin_table(writer, table.sweep_value())?;
        encoder.write_rows(writer, table.raw_columns(), table.len())?;
        encoder.end_table(writer)?;
    }
    Ok(())
}

/// Writes a waveform to an HSPICE file whose extension (`.trN`, `.acN`, or
/// `.swN`) matches its analysis.
///
/// # Errors
///
/// See [`write_hspice_to`]; nothing is left at `path` on failure.
pub fn write_hspice(
    waveform: &Waveform,
    path: impl AsRef<Path>,
    version: PostVersion,
) -> Result<()> {
    let path = path.as_ref();
    validate_extension(path, resolve_analysis(waveform.metadata())?)?;
    with_output(path, |writer| write_hspice_to(waveform, writer, version))?;
    info!(path = %path.display(), "HSPICE file written");
    Ok(())
}

// ============================================================================
// SPICE3 raw
// ============================================================================

fn plot_name(analysis: Analysis) -> &'static str {
    match analysis {
        Analysis::Transient => "Transient Analysis",
        Analysis::Ac => "AC Analysis",
        Analysis::Dc => "DC transfer characteristic",
        Analysis::OperatingPoint => "Operating Point",
        Analysis::Noise => "Noise Spectral Density Curves",
        Analysis::Unknown => "Analysis",
    }
}

/// Width reserved for the point count when it is patched after streaming.
const POINTS_WIDTH: usize = 20;

struct Spice3Encoder {
    complex: bool,
    block: Vec<u8>,
    threads: Threads,
}

impl Spice3Encoder {
    fn new(metadata: &Metadata) -> Self {
        Self {
            complex: metadata.columns().iter().any(|signal| signal.complex),
            block: Vec::new(),
            threads: Threads::Auto,
        }
    }

    /// Writes one plot header; returns the offset of the point-count field.
    fn header<W: Write>(
        &self,
        writer: &mut W,
        metadata: &Metadata,
        points: Option<u64>,
        written: u64,
    ) -> Result<u64> {
        let prefix = format!(
            "Title: {}\nDate: {}\nPlotname: {}\nFlags: {}\nNo. Variables: {}\nNo. Points: ",
            metadata.title(),
            metadata.date(),
            plot_name(metadata.analysis()),
            if self.complex { "complex" } else { "real" },
            metadata.column_count(),
        );
        let points_at = written + prefix.len() as u64;
        // An unknown count is written as a padded 0 and patched at the end.
        let points = points.map_or_else(
            || format!("{:<POINTS_WIDTH$}", 0),
            |points| points.to_string(),
        );
        write!(writer, "{prefix}{points}\nVariables:\n")?;
        for (index, signal) in metadata.columns().iter().enumerate() {
            let kind = match signal.kind {
                SignalKind::Other => "voltage",
                kind => kind.as_str(),
            };
            writeln!(writer, "\t{index}\t{}\t{kind}", signal.name)?;
        }
        writer.write_all(b"Binary:\n")?;
        Ok(points_at)
    }

    /// Writes rows of `f64` values; complex data stores every column as a
    /// (real, imaginary) pair, the scale included.
    fn write_rows<W: Write>(
        &mut self,
        writer: &mut W,
        columns: &[Option<Column>],
        rows: usize,
    ) -> Result<()> {
        let columns = present_columns(columns, rows)?;
        let step = if self.complex { 16 } else { 8 };
        let mut fields = Vec::with_capacity(columns.len() * 2);
        for index in 0..columns.len() {
            let field = Field {
                column: index,
                part: Part::Re,
                width: Width::F64,
                offset: index * step,
                check: Check::Any,
            };
            fields.push(field);
            if self.complex {
                fields.push(Field {
                    part: Part::Im,
                    offset: field.offset + 8,
                    ..field
                });
            }
        }
        let mut block = std::mem::take(&mut self.block);
        let written = encode_batches(
            &fields,
            columns.len() * step,
            &columns,
            rows,
            self.threads,
            &mut block,
            |bytes| writer.write_all(bytes).map_err(Error::from),
            |_| Error::Internal {
                detail: "a SPICE3 value was refused",
            },
        );
        self.block = block;
        written
    }
}

/// Writes a waveform as SPICE3 binary raw data to any writer, one plot per
/// table.
///
/// # Errors
///
/// Returns an I/O error, or [`Error::Inconsistent`] for ragged tables.
pub fn write_spice3_to<W: Write>(waveform: &Waveform, writer: &mut W) -> Result<()> {
    let metadata = waveform.metadata();
    let mut encoder = Spice3Encoder::new(metadata);
    let mut written = 0;
    for table in waveform.tables() {
        let rows = table.len();
        let mut header = Vec::new();
        encoder.header(&mut header, metadata, Some(rows as u64), written)?;
        writer.write_all(&header)?;
        written += header.len() as u64;
        encoder.write_rows(writer, table.raw_columns(), rows)?;
        written += (rows * metadata.column_count() * if encoder.complex { 16 } else { 8 }) as u64;
    }
    Ok(())
}

/// Writes a waveform to a SPICE3 binary raw file, one plot per table.
///
/// # Errors
///
/// See [`write_spice3_to`]; nothing is left at `path` on failure.
pub fn write_spice3(waveform: &Waveform, path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    with_output(path, |writer| write_spice3_to(waveform, writer))?;
    info!(path = %path.display(), "SPICE3 raw file written");
    Ok(())
}

// ============================================================================
// Conversion
// ============================================================================

/// Options for [`convert`].
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    version: PostVersion,
    chunk_rows: usize,
    threads: Threads,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            version: PostVersion::V9601,
            chunk_rows: 1 << 16,
            threads: Threads::Auto,
        }
    }
}

impl ConvertOptions {
    /// Defaults: HSPICE output in 9601 format.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// HSPICE output version.
    #[must_use]
    pub const fn version(mut self, version: PostVersion) -> Self {
        self.version = version;
        self
    }

    /// Rows decoded per step.
    #[must_use]
    pub fn chunk_rows(mut self, rows: usize) -> Self {
        self.chunk_rows = rows.max(1);
        self
    }

    /// Threads for decoding and encoding; [`Threads::Auto`] by default.
    #[must_use]
    pub const fn threads(mut self, threads: Threads) -> Self {
        self.threads = threads;
        self
    }
}

/// Converts between HSPICE and SPICE3 raw formats. The output format follows
/// the output extension: `.raw` for SPICE3, `.trN`/`.acN`/`.swN` for HSPICE.
///
/// Data is streamed, so memory use does not depend on the file size.
///
/// # Errors
///
/// Returns an error for unknown output extensions, unreadable input, or data
/// the target format cannot represent. Nothing is left at `output` on
/// failure.
pub fn convert(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: &ConvertOptions,
) -> Result<()> {
    let output = output.as_ref();
    let file = WaveformFile::open(input)?;
    let metadata = file.metadata().clone();
    let extension = output
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut chunks = file.stream(
        &StreamOptions::new()
            .chunk_rows(options.chunk_rows)
            .threads(options.threads),
    )?;
    let mut chunk = chunks.empty_chunk();

    if extension == "raw" {
        let mut encoder = Spice3Encoder::new(&metadata);
        encoder.threads = options.threads;
        return with_output(output, |writer| {
            let mut current: Option<(usize, u64, u64)> = None; // table, points offset, rows
            let mut written = 0_u64;
            let finish =
                |writer: &mut BufWriter<File>, state: Option<(usize, u64, u64)>| -> Result<()> {
                    if let Some((_, at, rows)) = state {
                        let end = writer.stream_position()?;
                        writer.seek(SeekFrom::Start(at))?;
                        writer.write_all(format!("{rows:<POINTS_WIDTH$}").as_bytes())?;
                        writer.seek(SeekFrom::Start(end))?;
                    }
                    Ok(())
                };
            while chunks.next_into(&mut chunk)? {
                if current.is_none_or(|(table, ..)| table != chunk.table()) {
                    finish(writer, current.take())?;
                    let mut header = Vec::new();
                    let at = encoder.header(&mut header, &metadata, None, written)?;
                    writer.write_all(&header)?;
                    written += header.len() as u64;
                    current = Some((chunk.table(), at, 0));
                }
                let rows = chunk.len();
                encoder.write_rows(writer, &chunk.columns, rows)?;
                written +=
                    (rows * metadata.column_count() * if encoder.complex { 16 } else { 8 }) as u64;
                if let Some(state) = current.as_mut() {
                    state.2 += rows as u64;
                }
            }
            finish(writer, current)
        });
    }

    let analysis = Analysis::from_extension(&extension);
    if analysis == Analysis::Unknown {
        return Err(Error::argument(format!(
            "output extension {extension:?} is neither .raw nor an HSPICE .trN/.acN/.swN"
        )));
    }
    validate_extension(output, resolve_analysis(&metadata)?)?;
    let tables = file.table_count();
    with_output(output, |writer| {
        let mut encoder = HspiceEncoder::begin(writer, &metadata, options.version, tables)?;
        encoder.threads = options.threads;
        let mut current = None;
        while chunks.next_into(&mut chunk)? {
            if current != Some(chunk.table()) {
                if current.is_some() {
                    encoder.end_table(writer)?;
                }
                encoder.begin_table(writer, chunk.sweep_value())?;
                current = Some(chunk.table());
            }
            let rows = chunk.len();
            encoder.write_rows(writer, &chunk.columns, rows)?;
        }
        if current.is_some() {
            encoder.end_table(writer)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::{ReadOptions, WaveformFile};
    use crate::model::{Complex64, Signal, Table};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn transient(points: u32) -> Result<Waveform> {
        let metadata = Metadata::new(
            "* generated test",
            Analysis::Transient,
            vec![
                Signal::new("time"),
                Signal::new("v(out)"),
                Signal::new("i(vdd)"),
            ],
        )?
        .with_date("08/01/2026      12:00:00");
        let table = Table::new(
            None,
            vec![
                Column::F64((0..points).map(f64::from).collect()),
                Column::F64((0..points).map(|v| f64::from(v) * 2.0).collect()),
                Column::F64((0..points).map(|v| -f64::from(v)).collect()),
            ],
        );
        Waveform::new(metadata, vec![table])
    }

    fn round_trip(waveform: &Waveform, version: PostVersion) -> Result<Waveform> {
        let mut bytes = Vec::new();
        write_hspice_to(waveform, &mut bytes, version)?;
        WaveformFile::from_bytes(bytes)?.read(&ReadOptions::new())
    }

    #[test]
    fn transient_round_trip_preserves_names_and_values() -> TestResult {
        let decoded = round_trip(&transient(3000)?, PostVersion::V9601)?;
        let names: Vec<_> = decoded
            .metadata()
            .columns()
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, ["TIME", "v(out", "i(vdd"]);
        assert_eq!(decoded.len(), 3000);
        assert_eq!(decoded.metadata().columns()[2].kind, SignalKind::Current);
        Ok(())
    }

    #[test]
    fn header_matches_reference_field_layout() -> TestResult {
        let waveform = transient(1)?;
        let names = hspice_names(waveform.metadata(), Analysis::Transient)?;
        let header = build_header(
            waveform.metadata(),
            Analysis::Transient,
            PostVersion::V9601,
            &names,
            1,
        )?;
        assert_eq!(&header[..24], b"00030000000000009601    ");
        assert_eq!(&header[256..288], b"          1       1       8     ");
        assert_eq!(
            &header[288..336],
            b"TIME            v(out           i(vdd           "
        );
        Ok(())
    }

    #[test]
    fn ac_round_trip_preserves_complex_signal() -> TestResult {
        let metadata = Metadata::new(
            "AC test",
            Analysis::Ac,
            vec![
                Signal::new("frequency"),
                Signal::new("v(out)").complex(true),
            ],
        )?;
        let table = Table::new(
            None,
            vec![
                Column::F64(vec![1.0]),
                Column::C64(vec![Complex64::new(2.0, -3.0)]),
            ],
        );
        let waveform = Waveform::new(metadata, vec![table])?;
        let decoded = round_trip(&waveform, PostVersion::V2001)?;
        assert_eq!(
            decoded.tables()[0]
                .column(crate::SignalId::from_index(1))
                .ok_or("column 1 is missing")?
                .as_c64(),
            Some(&[Complex64::new(2.0, -3.0)][..])
        );
        Ok(())
    }

    #[test]
    fn sweeps_round_trip_in_every_version() -> TestResult {
        let mut tables = transient(2)?.into_tables();
        let first = tables.pop().ok_or("no tables")?;
        let columns = first
            .into_columns()
            .into_iter()
            .map(|column| column.ok_or("missing column"))
            .collect::<Result<Vec<Column>, _>>()?;
        let tables = vec![
            Table::new(Some(1.0), columns.clone()),
            Table::new(Some(2.0), columns),
        ];
        let metadata = transient(1)?
            .metadata()
            .as_ref()
            .clone()
            .with_sweep("corner");
        let waveform = Waveform::new(metadata, tables)?;
        for version in [PostVersion::V9601, PostVersion::V2001, PostVersion::V2013] {
            let decoded = round_trip(&waveform, version)?;
            let sweeps: Vec<_> = decoded.tables().iter().map(Table::sweep_value).collect();
            assert_eq!(sweeps, [Some(1.0), Some(2.0)], "{version}");
        }
        Ok(())
    }

    #[test]
    fn complex_transient_values_are_rejected() -> TestResult {
        let metadata = Metadata::new(
            "t",
            Analysis::Transient,
            vec![Signal::new("TIME"), Signal::new("v(a").complex(true)],
        )?;
        let table = Table::new(
            None,
            vec![
                Column::F64(vec![0.0]),
                Column::C64(vec![Complex64::new(1.0, 2.0)]),
            ],
        );
        let waveform = Waveform::new(metadata, vec![table])?;
        let error = write_hspice_to(&waveform, &mut Vec::new(), PostVersion::V9601)
            .err()
            .ok_or("expected an error")?;
        assert!(
            error.to_string().contains("cannot be written as transient"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn spice3_writes_one_plot_per_table() -> TestResult {
        let metadata = transient(1)?
            .metadata()
            .as_ref()
            .clone()
            .with_sweep("corner");
        let columns = transient(3)?
            .into_tables()
            .into_iter()
            .next()
            .ok_or("no tables")?
            .into_columns()
            .into_iter()
            .map(|column| column.ok_or("missing column"))
            .collect::<Result<Vec<Column>, _>>()?;
        let waveform = Waveform::new(
            metadata,
            vec![
                Table::new(Some(1.0), columns.clone()),
                Table::new(Some(2.0), columns),
            ],
        )?;
        let mut bytes = Vec::new();
        write_spice3_to(&waveform, &mut bytes)?;
        let decoded = WaveformFile::from_bytes(bytes)?;
        assert_eq!(decoded.table_count(), 2);
        let read = decoded.read(&ReadOptions::new())?;
        assert_eq!(read.tables()[1].len(), 3);
        Ok(())
    }
}
