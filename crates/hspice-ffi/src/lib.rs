//! C interface to `hspice-core`.
//!
//! Every fallible function returns an [`hspice_status`]; on failure,
//! [`hspice_last_error`] describes the error on the calling thread. Callers
//! pass the buffers that receive values, so data is copied once. Strings
//! returned by accessors stay valid until the handle they came from is
//! closed. See `include/hspice_tr0_parser.h`.

#![expect(
    non_camel_case_types,
    reason = "C type names follow the header's snake_case convention"
)]
#![expect(
    clippy::too_many_arguments,
    reason = "C entry points take their arguments flat"
)]

use std::cell::RefCell;
use std::ffi::{c_char, c_int, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::sync::Once;

use hspice_core::{
    Chunk, ChunkReader, Column, ConvertOptions, Error, PostVersion, Precision, ReadOptions,
    SignalId, SignalKind, StreamOptions, WaveformFile,
};

// ============================================================================
// Status and errors
// ============================================================================

/// Result of a call.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum hspice_status {
    /// The call succeeded.
    HSPICE_OK = 0,
    /// The file could not be read or written.
    HSPICE_ERR_IO = 1,
    /// The data is not a valid waveform, or cannot be represented.
    HSPICE_ERR_FORMAT = 2,
    /// The data ends inside a table (strict reads only).
    HSPICE_ERR_TRUNCATED = 3,
    /// No signal matches the name.
    HSPICE_ERR_NOT_FOUND = 4,
    /// An argument is null, out of range, or of the wrong kind.
    HSPICE_ERR_ARG = 5,
    /// The output buffer is too small; the needed size was written.
    HSPICE_ERR_BUFFER = 6,
    /// An internal error (a bug); the handle should be closed.
    HSPICE_ERR_INTERNAL = 7,
}

use hspice_status::{
    HSPICE_ERR_ARG, HSPICE_ERR_BUFFER, HSPICE_ERR_FORMAT, HSPICE_ERR_INTERNAL, HSPICE_ERR_IO,
    HSPICE_ERR_NOT_FOUND, HSPICE_ERR_TRUNCATED, HSPICE_OK,
};

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

fn set_error(message: impl Into<String>) {
    let message = message.into().replace('\0', " ");
    LAST_ERROR.with(|last| *last.borrow_mut() = CString::new(message).unwrap_or_default());
}

fn fail(status: hspice_status, message: impl Into<String>) -> hspice_status {
    set_error(message);
    status
}

fn status_of(error: &Error) -> hspice_status {
    match error {
        Error::Io { .. } => HSPICE_ERR_IO,
        Error::Truncated { .. } => HSPICE_ERR_TRUNCATED,
        Error::SignalNotFound { .. } => HSPICE_ERR_NOT_FOUND,
        Error::InvalidArgument { .. } => HSPICE_ERR_ARG,
        Error::Internal { .. } => HSPICE_ERR_INTERNAL,
        _ => HSPICE_ERR_FORMAT,
    }
}

fn from_error(error: &Error) -> hspice_status {
    fail(status_of(error), error.to_string())
}

/// Runs `body`, turning panics into `HSPICE_ERR_INTERNAL`.
fn guard(body: impl FnOnce() -> hspice_status) -> hspice_status {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(status) => status,
        Err(_) => fail(HSPICE_ERR_INTERNAL, "internal error (panic)"),
    }
}

/// Description of the last failure on this thread; never null. Valid until
/// the next call on this thread.
#[no_mangle]
pub extern "C" fn hspice_last_error() -> *const c_char {
    LAST_ERROR.with(|last| last.borrow().as_ptr())
}

/// Library version, for example "2.0.0".
#[no_mangle]
pub extern "C" fn hspice_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

static LOGGING_INIT: Once = Once::new();

/// Sends diagnostics to stderr at `level` ("trace" … "error"). Only the
/// first call has an effect.
///
/// # Safety
///
/// `level` must be null or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn hspice_init_logging(level: *const c_char) -> hspice_status {
    // SAFETY: forwarded from the caller.
    let level = match unsafe { text(level, "level") } {
        Ok(level) => level.to_owned(),
        Err(status) => return status,
    };
    LOGGING_INIT.call_once(|| {
        use tracing_subscriber::EnvFilter;
        let filter = EnvFilter::try_new(&level).unwrap_or_else(|_| EnvFilter::new("warn"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_writer(std::io::stderr)
            .try_init();
    });
    HSPICE_OK
}

/// Reads a NUL-terminated UTF-8 argument.
///
/// # Safety
///
/// `value` must be null or a NUL-terminated string valid for `'a`.
unsafe fn text<'a>(value: *const c_char, name: &str) -> Result<&'a str, hspice_status> {
    if value.is_null() {
        return Err(fail(HSPICE_ERR_ARG, format!("{name} is null")));
    }
    // SAFETY: the caller guarantees a NUL-terminated string.
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map_err(|_| fail(HSPICE_ERR_ARG, format!("{name} is not valid UTF-8")))
}

fn c_string(value: &str) -> CString {
    CString::new(value.replace('\0', " ")).unwrap_or_default()
}

macro_rules! out_arg {
    ($pointer:ident) => {
        if $pointer.is_null() {
            return fail(HSPICE_ERR_ARG, concat!(stringify!($pointer), " is null"));
        }
    };
}

// ============================================================================
// Files
// ============================================================================

/// An open waveform file.
pub struct hspice_file {
    file: WaveformFile,
    title: CString,
    date: CString,
    analysis: CString,
    format: CString,
    sweep: Option<CString>,
    names: Vec<CString>,
}

impl hspice_file {
    fn new(file: WaveformFile) -> Self {
        let metadata = file.metadata().clone();
        Self {
            title: c_string(metadata.title()),
            date: c_string(metadata.date()),
            analysis: c_string(&metadata.analysis().to_string()),
            format: c_string(&file.format().to_string()),
            sweep: metadata.sweep().map(c_string),
            names: metadata
                .columns()
                .iter()
                .map(|signal| c_string(&signal.name))
                .collect(),
            file,
        }
    }

    fn column(&self, id: usize) -> Result<SignalId, hspice_status> {
        if id < self.names.len() {
            Ok(SignalId::from_index(id))
        } else {
            Err(fail(
                HSPICE_ERR_ARG,
                format!("column {id} is out of range (0..{})", self.names.len()),
            ))
        }
    }

    fn table(&self, table: usize) -> Result<(), hspice_status> {
        if table < self.file.table_count() {
            Ok(())
        } else {
            Err(fail(
                HSPICE_ERR_ARG,
                format!(
                    "table {table} is out of range (0..{})",
                    self.file.table_count()
                ),
            ))
        }
    }
}

/// Borrows a file handle.
///
/// # Safety
///
/// `file` must be null or a live handle from `hspice_open*`.
unsafe fn handle<'a>(file: *const hspice_file) -> Result<&'a hspice_file, hspice_status> {
    // SAFETY: forwarded from the caller.
    unsafe { file.as_ref() }.ok_or_else(|| fail(HSPICE_ERR_ARG, "file handle is null"))
}

fn finish_open(
    result: hspice_core::Result<WaveformFile>,
    out: *mut *mut hspice_file,
) -> hspice_status {
    match result {
        Ok(file) => {
            // SAFETY: `out` was checked to be non-null by the caller of this helper.
            unsafe { *out = Box::into_raw(Box::new(hspice_file::new(file))) };
            HSPICE_OK
        }
        Err(error) => from_error(&error),
    }
}

/// Opens a file (HSPICE binary/ASCII or SPICE3 raw), reading only its
/// header. Close it with `hspice_close`.
///
/// # Safety
///
/// `path` must be a NUL-terminated string and `out` a valid pointer.
#[no_mangle]
pub unsafe extern "C" fn hspice_open(
    path: *const c_char,
    out: *mut *mut hspice_file,
) -> hspice_status {
    out_arg!(out);
    // SAFETY: `out` is non-null and the caller guarantees it is writable.
    unsafe { *out = ptr::null_mut() };
    guard(|| {
        // SAFETY: forwarded from the caller.
        let path = match unsafe { text(path, "path") } {
            Ok(path) => PathBuf::from(path),
            Err(status) => return status,
        };
        finish_open(WaveformFile::open(path), out)
    })
}

/// Parses waveform data held in memory (the bytes are copied).
///
/// # Safety
///
/// `data` must point to `len` readable bytes and `out` must be valid.
#[no_mangle]
pub unsafe extern "C" fn hspice_open_bytes(
    data: *const u8,
    len: usize,
    out: *mut *mut hspice_file,
) -> hspice_status {
    out_arg!(out);
    out_arg!(data);
    // SAFETY: `out` is non-null and the caller guarantees it is writable.
    unsafe { *out = ptr::null_mut() };
    guard(|| {
        // SAFETY: the caller guarantees `len` readable bytes.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        finish_open(WaveformFile::from_bytes(bytes), out)
    })
}

/// Closes a file. Null is ignored.
///
/// # Safety
///
/// `file` must be null or a handle not yet closed; streams opened from it
/// stay usable.
#[no_mangle]
pub unsafe extern "C" fn hspice_close(file: *mut hspice_file) {
    if !file.is_null() {
        // SAFETY: the handle came from Box::into_raw and is closed once.
        drop(unsafe { Box::from_raw(file) });
    }
}

macro_rules! string_getter {
    ($name:ident, $field:ident, $doc:literal) => {
        #[doc = $doc]
        ///
        /// # Safety
        ///
        /// `file` must be null or a live handle.
        #[no_mangle]
        pub unsafe extern "C" fn $name(file: *const hspice_file) -> *const c_char {
            // SAFETY: forwarded from the caller.
            unsafe { file.as_ref() }.map_or(ptr::null(), |file| file.$field.as_ptr())
        }
    };
}

string_getter!(hspice_title, title, "Title, or null for a null handle.");
string_getter!(
    hspice_date,
    date,
    "Date string as written by the simulator."
);
string_getter!(
    hspice_analysis,
    analysis,
    "Analysis: transient, ac, dc, op, noise, or unknown."
);
string_getter!(
    hspice_format,
    format,
    "Format, for example hspice-9601-binary or spice3-ascii."
);

/// Sweep parameter name, or null when the file has none.
///
/// # Safety
///
/// `file` must be null or a live handle.
#[no_mangle]
pub unsafe extern "C" fn hspice_sweep_name(file: *const hspice_file) -> *const c_char {
    // SAFETY: forwarded from the caller.
    unsafe { file.as_ref() }
        .and_then(|file| file.sweep.as_ref())
        .map_or(ptr::null(), |sweep| sweep.as_ptr())
}

/// Number of columns, scale included (column 0 is the scale).
///
/// # Safety
///
/// `file` must be null or a live handle.
#[no_mangle]
pub unsafe extern "C" fn hspice_column_count(file: *const hspice_file) -> usize {
    // SAFETY: forwarded from the caller.
    unsafe { file.as_ref() }.map_or(0, |file| file.names.len())
}

/// Number of tables (sweep points or raw plots).
///
/// # Safety
///
/// `file` must be null or a live handle.
#[no_mangle]
pub unsafe extern "C" fn hspice_table_count(file: *const hspice_file) -> usize {
    // SAFETY: forwarded from the caller.
    unsafe { file.as_ref() }.map_or(0, |file| file.file.table_count())
}

/// Column kind.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum hspice_kind {
    /// Time scale of a transient analysis.
    HSPICE_KIND_TIME = 0,
    /// Frequency scale of an AC analysis.
    HSPICE_KIND_FREQUENCY = 1,
    /// A node voltage.
    HSPICE_KIND_VOLTAGE = 2,
    /// A branch current.
    HSPICE_KIND_CURRENT = 3,
    /// Anything else, including DC sweep scales.
    HSPICE_KIND_OTHER = 4,
}

/// Name, kind, and complexity of column `id`.
///
/// # Safety
///
/// `file` must be a live handle; each output pointer may be null.
#[no_mangle]
pub unsafe extern "C" fn hspice_column(
    file: *const hspice_file,
    id: usize,
    name: *mut *const c_char,
    kind: *mut hspice_kind,
    complex: *mut c_int,
) -> hspice_status {
    // SAFETY: forwarded from the caller.
    let file = match unsafe { handle(file) } {
        Ok(file) => file,
        Err(status) => return status,
    };
    let column = match file.column(id) {
        Ok(column) => column,
        Err(status) => return status,
    };
    let signal = &file.file.metadata().columns()[column.index()];
    // SAFETY: each pointer is null or writable, per the contract.
    unsafe {
        if let Some(name) = name.as_mut() {
            *name = file.names[id].as_ptr();
        }
        if let Some(kind) = kind.as_mut() {
            *kind = match signal.kind {
                SignalKind::Time => hspice_kind::HSPICE_KIND_TIME,
                SignalKind::Frequency => hspice_kind::HSPICE_KIND_FREQUENCY,
                SignalKind::Voltage => hspice_kind::HSPICE_KIND_VOLTAGE,
                SignalKind::Current => hspice_kind::HSPICE_KIND_CURRENT,
                SignalKind::Other => hspice_kind::HSPICE_KIND_OTHER,
            };
        }
        if let Some(complex) = complex.as_mut() {
            *complex = c_int::from(signal.complex);
        }
    }
    HSPICE_OK
}

/// Finds a column by name (exact, then ignoring case and a trailing ')').
///
/// # Safety
///
/// `file` must be a live handle, `name` a NUL-terminated string, and `id`
/// writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_resolve(
    file: *const hspice_file,
    name: *const c_char,
    id: *mut usize,
) -> hspice_status {
    out_arg!(id);
    // SAFETY: forwarded from the caller.
    let (file, name) = match unsafe { (handle(file), text(name, "name")) } {
        (Ok(file), Ok(name)) => (file, name),
        (Err(status), _) | (_, Err(status)) => return status,
    };
    match file.file.resolve(name) {
        Ok(found) => {
            // SAFETY: checked non-null; the caller guarantees it is writable.
            unsafe { *id = found.index() };
            HSPICE_OK
        }
        Err(error) => from_error(&error),
    }
}

/// Exact rows of `table`. Uses the record index when it can, otherwise
/// decodes the scale.
///
/// # Safety
///
/// `file` must be a live handle and `rows` writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_row_count(
    file: *const hspice_file,
    table: usize,
    rows: *mut u64,
) -> hspice_status {
    out_arg!(rows);
    guard(|| {
        // SAFETY: forwarded from the caller.
        let file = match unsafe { handle(file) } {
            Ok(file) => file,
            Err(status) => return status,
        };
        if let Err(status) = file.table(table) {
            return status;
        }
        let count = match file.file.row_count(table) {
            Some(count) => count,
            None => match file.file.read(&ReadOptions::new().ids([]).table(table)) {
                Ok(waveform) => waveform
                    .tables()
                    .first()
                    .map_or(0, |table| table.len() as u64),
                Err(error) => return from_error(&error),
            },
        };
        // SAFETY: checked non-null; the caller guarantees it is writable.
        unsafe { *rows = count };
        HSPICE_OK
    })
}

/// Sweep value of `table`; `has_value` is set to 0 when the file has no
/// sweep.
///
/// # Safety
///
/// `file` must be a live handle; the outputs must be writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_sweep_value(
    file: *const hspice_file,
    table: usize,
    value: *mut f64,
    has_value: *mut c_int,
) -> hspice_status {
    out_arg!(value);
    out_arg!(has_value);
    guard(|| {
        // SAFETY: forwarded from the caller.
        let file = match unsafe { handle(file) } {
            Ok(file) => file,
            Err(status) => return status,
        };
        if let Err(status) = file.table(table) {
            return status;
        }
        let options = ReadOptions::new().ids([]).table(table).rows(0..1);
        let sweep = match file.file.read(&options) {
            Ok(waveform) => waveform
                .tables()
                .first()
                .and_then(hspice_core::Table::sweep_value),
            Err(error) => return from_error(&error),
        };
        // SAFETY: checked non-null; the caller guarantees they are writable.
        unsafe {
            *value = sweep.unwrap_or(f64::NAN);
            *has_value = c_int::from(sweep.is_some());
        }
        HSPICE_OK
    })
}

/// Rows of `table` whose scale lies in [t0, t1]: the first row and the count.
///
/// # Safety
///
/// `file` must be a live handle; the outputs must be writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_find_rows(
    file: *const hspice_file,
    table: usize,
    t0: f64,
    t1: f64,
    start: *mut u64,
    count: *mut u64,
) -> hspice_status {
    out_arg!(start);
    out_arg!(count);
    guard(|| {
        // SAFETY: forwarded from the caller.
        let file = match unsafe { handle(file) } {
            Ok(file) => file,
            Err(status) => return status,
        };
        if let Err(status) = file.table(table) {
            return status;
        }
        let options = StreamOptions::new()
            .ids([])
            .table(table)
            .scale_range(t0..=t1)
            .chunk_rows(1 << 20);
        let mut chunks = match file.file.stream(&options) {
            Ok(chunks) => chunks,
            Err(error) => return from_error(&error),
        };
        let (mut first, mut total) = (None, 0_u64);
        for chunk in &mut chunks {
            match chunk {
                Ok(chunk) => {
                    first.get_or_insert(chunk.first_row());
                    total += chunk.len() as u64;
                }
                Err(error) => return from_error(&error),
            }
        }
        // SAFETY: checked non-null; the caller guarantees they are writable.
        unsafe {
            *start = first.unwrap_or(0);
            *count = total;
        }
        HSPICE_OK
    })
}

// ============================================================================
// Reading values
// ============================================================================

/// A caller buffer, typed by what it receives.
#[derive(Clone, Copy)]
enum Out {
    F32(*mut f32),
    F64(*mut f64),
    /// Two doubles (re, im) per row.
    C64(*mut f64),
}

impl Out {
    fn is_null(self) -> bool {
        match self {
            Self::F32(out) => out.is_null(),
            Self::F64(out) | Self::C64(out) => out.is_null(),
        }
    }
}

/// Reads rows `start..start+count` of one column into a caller buffer.
///
/// # Safety
///
/// `out` must hold `capacity` rows of its type (complex rows take two
/// doubles each).
unsafe fn read_into(
    file: *const hspice_file,
    table: usize,
    id: usize,
    start: u64,
    count: u64,
    out: Out,
    capacity: u64,
    written: *mut u64,
) -> hspice_status {
    out_arg!(written);
    // SAFETY: checked non-null; the caller guarantees it is writable.
    unsafe { *written = 0 };
    guard(|| {
        // SAFETY: forwarded from the caller.
        let file = match unsafe { handle(file) } {
            Ok(file) => file,
            Err(status) => return status,
        };
        let column = match file
            .column(id)
            .and_then(|column| file.table(table).map(|()| column))
        {
            Ok(column) => column,
            Err(status) => return status,
        };
        let complex = file.file.metadata().columns()[id].complex;
        if complex != matches!(out, Out::C64(_)) {
            return fail(
                HSPICE_ERR_ARG,
                if complex {
                    "column is complex; use hspice_read_c64"
                } else {
                    "column is real; use hspice_read_f64 or hspice_read_f32"
                },
            );
        }
        let precision = if matches!(out, Out::F32(_)) {
            Precision::Native
        } else {
            Precision::F64
        };
        let options = ReadOptions::new()
            .ids([column])
            .table(table)
            .rows(start..start.saturating_add(count))
            .precision(precision);
        let waveform = match file.file.read(&options) {
            Ok(waveform) => waveform,
            Err(error) => return from_error(&error),
        };
        let Some(values) = waveform
            .tables()
            .first()
            .and_then(|table| table.column(column))
        else {
            return fail(HSPICE_ERR_INTERNAL, "selected column is missing");
        };
        let rows = values.len();
        // SAFETY: checked non-null above.
        unsafe { *written = rows as u64 };
        if rows as u64 > capacity {
            return fail(
                HSPICE_ERR_BUFFER,
                format!("buffer holds {capacity} values; {rows} are needed"),
            );
        }
        if rows > 0 && out.is_null() {
            return fail(HSPICE_ERR_ARG, "out is null");
        }
        // SAFETY: `out` is non-null when rows > 0, and the caller guarantees
        // it holds `capacity >= rows` rows of its type.
        unsafe {
            match (out, values) {
                (Out::F32(out), Column::F32(values)) => {
                    ptr::copy_nonoverlapping(values.as_ptr(), out, rows);
                }
                (Out::F32(out), Column::F64(values)) => {
                    let out = std::slice::from_raw_parts_mut(out, rows);
                    for (slot, &value) in out.iter_mut().zip(values) {
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "hspice_read_f32 documents that 64-bit data is rounded"
                        )]
                        let narrowed = value as f32;
                        *slot = narrowed;
                    }
                }
                (Out::F64(out), Column::F64(values)) => {
                    ptr::copy_nonoverlapping(values.as_ptr(), out, rows);
                }
                (Out::C64(out), Column::C64(values)) => {
                    // Complex64 is #[repr(C)] { re, im }.
                    ptr::copy_nonoverlapping(values.as_ptr().cast::<f64>(), out, 2 * rows);
                }
                _ => return fail(HSPICE_ERR_INTERNAL, "unexpected column type"),
            }
        }
        HSPICE_OK
    })
}

/// Reads up to `count` rows of a real column, starting at row `start` of
/// `table`, as doubles. Pass `count = UINT64_MAX` for "to the end". On
/// `HSPICE_ERR_BUFFER`, `written` holds the number of rows needed.
///
/// # Safety
///
/// `file` must be a live handle, `out` must hold `capacity` doubles, and
/// `written` must be writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_read_f64(
    file: *const hspice_file,
    table: usize,
    id: usize,
    start: u64,
    count: u64,
    out: *mut f64,
    capacity: u64,
    written: *mut u64,
) -> hspice_status {
    // SAFETY: forwarded from the caller.
    unsafe {
        read_into(
            file,
            table,
            id,
            start,
            count,
            Out::F64(out),
            capacity,
            written,
        )
    }
}

/// Like `hspice_read_f64`, as floats (64-bit data is rounded).
///
/// # Safety
///
/// As for `hspice_read_f64`, with `out` holding `capacity` floats.
#[no_mangle]
pub unsafe extern "C" fn hspice_read_f32(
    file: *const hspice_file,
    table: usize,
    id: usize,
    start: u64,
    count: u64,
    out: *mut f32,
    capacity: u64,
    written: *mut u64,
) -> hspice_status {
    // SAFETY: forwarded from the caller.
    unsafe {
        read_into(
            file,
            table,
            id,
            start,
            count,
            Out::F32(out),
            capacity,
            written,
        )
    }
}

/// Like `hspice_read_f64` for a complex column: each row is two doubles
/// (re, im); `capacity` and `written` count rows.
///
/// # Safety
///
/// As for `hspice_read_f64`, with `out` holding `2 * capacity` doubles.
#[no_mangle]
pub unsafe extern "C" fn hspice_read_c64(
    file: *const hspice_file,
    table: usize,
    id: usize,
    start: u64,
    count: u64,
    out: *mut f64,
    capacity: u64,
    written: *mut u64,
) -> hspice_status {
    // SAFETY: forwarded from the caller.
    unsafe {
        read_into(
            file,
            table,
            id,
            start,
            count,
            Out::C64(out),
            capacity,
            written,
        )
    }
}

// ============================================================================
// Streaming
// ============================================================================

/// A stream of chunks; values are exposed as doubles.
pub struct hspice_stream {
    reader: ChunkReader,
    chunk: Chunk,
    ready: bool,
}

/// Opens a stream over `table` (or every table when `table` is
/// `SIZE_MAX`) of the columns `ids[0..id_count]` (every column when
/// `id_count` is 0), `chunk_rows` rows at a time. The stream stays usable
/// after the file is closed.
///
/// # Safety
///
/// `file` must be a live handle, `ids` must hold `id_count` values, and
/// `out` must be writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_stream_open(
    file: *const hspice_file,
    ids: *const usize,
    id_count: usize,
    table: usize,
    chunk_rows: u64,
    out: *mut *mut hspice_stream,
) -> hspice_status {
    out_arg!(out);
    // SAFETY: checked non-null; the caller guarantees it is writable.
    unsafe { *out = ptr::null_mut() };
    guard(|| {
        // SAFETY: forwarded from the caller.
        let file = match unsafe { handle(file) } {
            Ok(file) => file,
            Err(status) => return status,
        };
        if chunk_rows == 0 {
            return fail(HSPICE_ERR_ARG, "chunk_rows must be positive");
        }
        let mut options = StreamOptions::new()
            .precision(Precision::F64)
            .chunk_rows(usize::try_from(chunk_rows).unwrap_or(usize::MAX));
        if id_count > 0 {
            if ids.is_null() {
                return fail(HSPICE_ERR_ARG, "ids is null");
            }
            // SAFETY: the caller guarantees `id_count` values.
            let ids = unsafe { std::slice::from_raw_parts(ids, id_count) };
            let mut selected = Vec::with_capacity(ids.len());
            for &id in ids {
                match file.column(id) {
                    Ok(column) => selected.push(column),
                    Err(status) => return status,
                }
            }
            options = options.ids(selected);
        }
        if table != usize::MAX {
            if let Err(status) = file.table(table) {
                return status;
            }
            options = options.table(table);
        }
        match file.file.stream(&options) {
            Ok(reader) => {
                let chunk = reader.empty_chunk();
                let stream = Box::new(hspice_stream {
                    reader,
                    chunk,
                    ready: false,
                });
                // SAFETY: checked non-null above.
                unsafe { *out = Box::into_raw(stream) };
                HSPICE_OK
            }
            Err(error) => from_error(&error),
        }
    })
}

/// Advances to the next chunk; `has_chunk` is set to 0 at the end.
///
/// # Safety
///
/// `stream` must be a live stream and `has_chunk` writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_stream_next(
    stream: *mut hspice_stream,
    has_chunk: *mut c_int,
) -> hspice_status {
    out_arg!(has_chunk);
    // SAFETY: checked non-null; the caller guarantees it is writable.
    unsafe { *has_chunk = 0 };
    guard(|| {
        // SAFETY: the caller guarantees a live stream.
        let Some(stream) = (unsafe { stream.as_mut() }) else {
            return fail(HSPICE_ERR_ARG, "stream is null");
        };
        match stream.reader.next_into(&mut stream.chunk) {
            Ok(ready) => {
                stream.ready = ready;
                // SAFETY: checked non-null above.
                unsafe { *has_chunk = c_int::from(ready) };
                HSPICE_OK
            }
            Err(error) => {
                stream.ready = false;
                from_error(&error)
            }
        }
    })
}

/// Position of the current chunk.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct hspice_chunk_info {
    /// Rows in the chunk.
    pub rows: u64,
    /// Table the rows belong to.
    pub table: usize,
    /// Row number of the first row within its table.
    pub first_row: u64,
    /// Sweep value of the table, or NaN.
    pub sweep_value: f64,
}

/// Describes the current chunk.
///
/// # Safety
///
/// `stream` must be a live stream and `info` writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_chunk_info_get(
    stream: *const hspice_stream,
    info: *mut hspice_chunk_info,
) -> hspice_status {
    out_arg!(info);
    // SAFETY: the caller guarantees a live stream.
    let Some(stream) = (unsafe { stream.as_ref() }) else {
        return fail(HSPICE_ERR_ARG, "stream is null");
    };
    if !stream.ready {
        return fail(HSPICE_ERR_ARG, "no current chunk; call hspice_stream_next");
    }
    let chunk = &stream.chunk;
    // SAFETY: checked non-null; the caller guarantees it is writable.
    unsafe {
        *info = hspice_chunk_info {
            rows: chunk.len() as u64,
            table: chunk.table(),
            first_row: chunk.first_row(),
            sweep_value: chunk.sweep_value().unwrap_or(f64::NAN),
        };
    }
    HSPICE_OK
}

/// Borrows column `id` of the current chunk as doubles: `rows` values for
/// a real column, `2 * rows` interleaved (re, im) for a complex one. The
/// pointer is valid until the next `hspice_stream_next` or close.
///
/// # Safety
///
/// `stream` must be a live stream; the outputs must be writable.
#[no_mangle]
pub unsafe extern "C" fn hspice_chunk_values(
    stream: *const hspice_stream,
    id: usize,
    values: *mut *const f64,
    rows: *mut u64,
) -> hspice_status {
    out_arg!(values);
    out_arg!(rows);
    // SAFETY: the caller guarantees a live stream.
    let Some(stream) = (unsafe { stream.as_ref() }) else {
        return fail(HSPICE_ERR_ARG, "stream is null");
    };
    if !stream.ready {
        return fail(HSPICE_ERR_ARG, "no current chunk; call hspice_stream_next");
    }
    let (pointer, count) = match stream.chunk.column(SignalId::from_index(id)) {
        Some(Column::F64(data)) => (data.as_ptr(), data.len()),
        Some(Column::C64(data)) => (data.as_ptr().cast::<f64>(), data.len()),
        Some(_) => return fail(HSPICE_ERR_INTERNAL, "stream column is not 64-bit"),
        None => {
            return fail(
                HSPICE_ERR_NOT_FOUND,
                format!("column {id} is not in this stream"),
            )
        }
    };
    // SAFETY: checked non-null; the caller guarantees they are writable.
    unsafe {
        *values = pointer;
        *rows = count as u64;
    }
    HSPICE_OK
}

/// Closes a stream. Null is ignored.
///
/// # Safety
///
/// `stream` must be null or a stream not yet closed.
#[no_mangle]
pub unsafe extern "C" fn hspice_stream_close(stream: *mut hspice_stream) {
    if !stream.is_null() {
        // SAFETY: the stream came from Box::into_raw and is closed once.
        drop(unsafe { Box::from_raw(stream) });
    }
}

// ============================================================================
// Conversion
// ============================================================================

/// Converts between HSPICE and SPICE3 raw; the output extension selects the
/// format. `post_version` (9601, 2001, or 2013) applies to HSPICE output.
///
/// # Safety
///
/// `input` and `output` must be NUL-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn hspice_convert(
    input: *const c_char,
    output: *const c_char,
    post_version: c_int,
) -> hspice_status {
    guard(|| {
        // SAFETY: forwarded from the caller.
        let (input, output) = match unsafe { (text(input, "input"), text(output, "output")) } {
            (Ok(input), Ok(output)) => (input, output),
            (Err(status), _) | (_, Err(status)) => return status,
        };
        let version = match post_version {
            9601 => PostVersion::V9601,
            2001 => PostVersion::V2001,
            2013 => PostVersion::V2013,
            other => {
                return fail(
                    HSPICE_ERR_ARG,
                    format!("post_version {other} is not 9601, 2001, or 2013"),
                )
            }
        };
        match hspice_core::convert(input, output, &ConvertOptions::new().version(version)) {
            Ok(()) => HSPICE_OK,
            Err(error) => from_error(&error),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn example(name: &str) -> Result<CString, std::ffi::NulError> {
        CString::new(format!(
            "{}/../../example/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
    }

    fn last_error() -> String {
        // SAFETY: hspice_last_error never returns null.
        unsafe { CStr::from_ptr(hspice_last_error()) }
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn open_inspect_read_and_stream() -> TestResult {
        let path = example("test_9601.ac0")?;
        // SAFETY: every pointer passed is null-checked by the callee or
        // refers to a live local; handles are closed exactly once.
        unsafe {
            let mut file = ptr::null_mut();
            assert_eq!(hspice_open(path.as_ptr(), &raw mut file), HSPICE_OK);
            assert_eq!(hspice_column_count(file), 5);
            assert_eq!(CStr::from_ptr(hspice_analysis(file)).to_str()?, "ac");

            let mut id = 0;
            assert_eq!(
                hspice_resolve(file, c"V(VO)".as_ptr(), &raw mut id),
                HSPICE_OK
            );
            let (mut name, mut kind, mut complex) =
                (ptr::null(), hspice_kind::HSPICE_KIND_OTHER, 0);
            assert_eq!(
                hspice_column(file, id, &raw mut name, &raw mut kind, &raw mut complex),
                HSPICE_OK
            );
            assert_eq!(CStr::from_ptr(name).to_str()?, "v(vo");
            assert_eq!((kind, complex), (hspice_kind::HSPICE_KIND_VOLTAGE, 1));

            let mut rows = 0;
            assert_eq!(hspice_row_count(file, 0, &raw mut rows), HSPICE_OK);
            assert_eq!(rows, 41);

            // Too small a buffer reports the size needed.
            let mut small = [0.0_f64; 4];
            let mut written = 0;
            let status = hspice_read_c64(
                file,
                0,
                id,
                0,
                u64::MAX,
                small.as_mut_ptr(),
                2,
                &raw mut written,
            );
            assert_eq!((status, written), (HSPICE_ERR_BUFFER, 41));
            let mut values = vec![0.0_f64; 2 * 41];
            assert_eq!(
                hspice_read_c64(
                    file,
                    0,
                    id,
                    0,
                    u64::MAX,
                    values.as_mut_ptr(),
                    41,
                    &raw mut written
                ),
                HSPICE_OK
            );
            assert!((values[0] - 0.999_960_5).abs() < 1e-6);
            assert_eq!(
                hspice_read_f64(file, 0, id, 0, 1, values.as_mut_ptr(), 1, &raw mut written),
                HSPICE_ERR_ARG
            );

            let (mut start, mut count) = (0, 0);
            assert_eq!(
                hspice_find_rows(file, 0, 10.0, 100.0, &raw mut start, &raw mut count),
                HSPICE_OK
            );
            assert_eq!((start, count), (10, 11));

            let mut stream = ptr::null_mut();
            assert_eq!(
                hspice_stream_open(file, &raw const id, 1, usize::MAX, 16, &raw mut stream),
                HSPICE_OK
            );
            hspice_close(file);
            let (mut has, mut total) = (0, 0);
            loop {
                assert_eq!(hspice_stream_next(stream, &raw mut has), HSPICE_OK);
                if has == 0 {
                    break;
                }
                let mut info = hspice_chunk_info::default();
                assert_eq!(hspice_chunk_info_get(stream, &raw mut info), HSPICE_OK);
                let (mut data, mut len) = (ptr::null(), 0);
                assert_eq!(
                    hspice_chunk_values(stream, id, &raw mut data, &raw mut len),
                    HSPICE_OK
                );
                assert_eq!(len, info.rows);
                total += len;
            }
            hspice_stream_close(stream);
            assert_eq!(total, 41);
        }
        Ok(())
    }

    #[test]
    fn errors_have_status_and_message() -> TestResult {
        let path = example("test_9601.tr0")?;
        // SAFETY: as in `open_inspect_read_and_stream`.
        unsafe {
            let mut file = ptr::null_mut();
            assert_eq!(
                hspice_open(c"/nonexistent/x.tr0".as_ptr(), &raw mut file),
                HSPICE_ERR_IO
            );
            assert!(file.is_null());
            assert!(last_error().contains("x.tr0"), "{}", last_error());
            assert_eq!(hspice_open(ptr::null(), &raw mut file), HSPICE_ERR_ARG);

            assert_eq!(hspice_open(path.as_ptr(), &raw mut file), HSPICE_OK);
            let mut id = 0;
            assert_eq!(
                hspice_resolve(file, c"v(none)".as_ptr(), &raw mut id),
                HSPICE_ERR_NOT_FOUND
            );
            let mut rows = 0;
            assert_eq!(hspice_row_count(file, 7, &raw mut rows), HSPICE_ERR_ARG);
            hspice_close(file);
        }
        Ok(())
    }
}
