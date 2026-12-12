//! Python bindings (`hspice_tr0_parser._core`).
//!
//! Arrays are handed to NumPy without copying, at the file's own precision
//! unless `dtype="float64"` is requested. Decoding runs with the GIL released.

use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::{Arc, Once};

use hspice_core::{
    Chunk, Column, ConvertOptions, Error, IoMode, Metadata, OpenOptions, PostVersion, Precision,
    ReadOptions, StreamOptions, Table, Threads, WaveformFile,
};
use numpy::IntoPyArray;
use pyo3::exceptions::{PyIndexError, PyStopIteration, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyList, PyModule};

// ============================================================================
// Exceptions
// ============================================================================

const EXCEPTIONS: &std::ffi::CStr = cr#"
class HspiceError(Exception):
    """Base class of every error raised by hspice_tr0_parser."""
    __module__ = "hspice_tr0_parser"

class HspiceIOError(HspiceError, OSError):
    """The file could not be read or written."""
    __module__ = "hspice_tr0_parser"

class FormatError(HspiceError, ValueError):
    """The data is not a valid waveform file, or cannot be represented."""
    __module__ = "hspice_tr0_parser"

class TruncatedError(FormatError):
    """The data ends inside a table (raised only with strict=True)."""
    __module__ = "hspice_tr0_parser"

class SignalNotFoundError(HspiceError, KeyError):
    """No signal matches the requested name."""
    __module__ = "hspice_tr0_parser"

class InvalidArgumentError(HspiceError, ValueError):
    """An argument is out of range or contradictory."""
    __module__ = "hspice_tr0_parser"
"#;

const EXCEPTION_NAMES: [&str; 6] = [
    "HspiceError",
    "HspiceIOError",
    "FormatError",
    "TruncatedError",
    "SignalNotFoundError",
    "InvalidArgumentError",
];

static EXCEPTION_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

fn exceptions(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    EXCEPTION_MODULE
        .get_or_try_init(py, || {
            PyModule::from_code(
                py,
                EXCEPTIONS,
                c"hspice_tr0_parser/_errors.py",
                c"hspice_tr0_parser._errors",
            )
            .map(Bound::unbind)
        })
        .map(|module| module.bind(py))
}

fn to_py_err(error: &Error) -> PyErr {
    Python::attach(|py| {
        let class = match error {
            Error::Io { .. } => "HspiceIOError",
            Error::Truncated { .. } => "TruncatedError",
            Error::SignalNotFound { .. } => "SignalNotFoundError",
            Error::InvalidArgument { .. } => "InvalidArgumentError",
            Error::Internal { .. } => "HspiceError",
            _ => "FormatError",
        };
        let message = error.to_string();
        match exceptions(py).and_then(|module| module.getattr(class)) {
            Ok(class) => match class.call1((message,)) {
                Ok(instance) => PyErr::from_value(instance),
                Err(error) => error,
            },
            Err(error) => error,
        }
    })
}

trait IntoPy<T> {
    fn py_err(self) -> PyResult<T>;
}

impl<T> IntoPy<T> for hspice_core::Result<T> {
    fn py_err(self) -> PyResult<T> {
        self.map_err(|error| to_py_err(&error))
    }
}

// ============================================================================
// Option parsing
// ============================================================================

fn parse_precision(dtype: Option<&Bound<'_, PyAny>>) -> PyResult<Precision> {
    let Some(dtype) = dtype else {
        return Ok(Precision::Native);
    };
    if dtype.is_none() {
        return Ok(Precision::Native);
    }
    let text = dtype.str()?.to_string().to_ascii_lowercase();
    if text == "native" {
        Ok(Precision::Native)
    } else if ["float64", "complex128", "f64", "f8", "double"]
        .iter()
        .any(|name| text.contains(name))
    {
        Ok(Precision::F64)
    } else {
        Err(PyValueError::new_err(format!(
            "dtype must be None, 'native', or 'float64'; got {text}"
        )))
    }
}

/// `None` or 0 means automatic.
fn parse_threads(threads: Option<usize>) -> Threads {
    threads
        .and_then(NonZeroUsize::new)
        .map_or(Threads::Auto, Threads::Fixed)
}

fn parse_post_version(version: &Bound<'_, PyAny>) -> PyResult<PostVersion> {
    version
        .str()?
        .to_string()
        .parse()
        .map_err(|_| PyValueError::new_err("post_version must be 9601, 2001, or 2013"))
}

fn parse_io(io: &str) -> PyResult<IoMode> {
    match io {
        "auto" => Ok(IoMode::Auto),
        "mmap" => Ok(IoMode::Mmap),
        "read" => Ok(IoMode::Read),
        other => Err(PyValueError::new_err(format!(
            "io must be 'auto', 'mmap', or 'read'; got {other:?}"
        ))),
    }
}

/// Selection shared by `read`, `signal`, and `stream`.
struct Selection {
    signals: Option<Vec<String>>,
    t0: Option<f64>,
    t1: Option<f64>,
    rows: Option<Range<u64>>,
    table: Option<usize>,
    precision: Precision,
    strict: bool,
}

impl Selection {
    fn scale_range(&self) -> Option<std::ops::RangeInclusive<f64>> {
        match (self.t0, self.t1) {
            (None, None) => None,
            (t0, t1) => Some(t0.unwrap_or(f64::NEG_INFINITY)..=t1.unwrap_or(f64::INFINITY)),
        }
    }

    fn read_options(&self) -> ReadOptions {
        let mut options = ReadOptions::new()
            .precision(self.precision)
            .strict(self.strict);
        if let Some(signals) = &self.signals {
            options = options.signals(signals.clone());
        }
        if let Some(range) = self.scale_range() {
            options = options.scale_range(range);
        }
        if let Some(rows) = &self.rows {
            options = options.rows(rows.clone());
        }
        if let Some(table) = self.table {
            options = options.table(table);
        }
        options
    }

    fn stream_options(&self) -> StreamOptions {
        let mut options = StreamOptions::new()
            .precision(self.precision)
            .strict(self.strict);
        if let Some(signals) = &self.signals {
            options = options.signals(signals.clone());
        }
        if let Some(range) = self.scale_range() {
            options = options.scale_range(range);
        }
        if let Some(rows) = &self.rows {
            options = options.rows(rows.clone());
        }
        if let Some(table) = self.table {
            options = options.table(table);
        }
        options
    }
}

fn parse_rows(rows: Option<(u64, u64)>) -> PyResult<Option<Range<u64>>> {
    match rows {
        Some((start, end)) if start > end => Err(PyValueError::new_err(format!(
            "rows=({start}, {end}): start is after end"
        ))),
        Some((start, end)) => Ok(Some(start..end)),
        None => Ok(None),
    }
}

// ============================================================================
// Columns
// ============================================================================

fn column_to_numpy(py: Python<'_>, column: Column) -> Py<PyAny> {
    match column {
        Column::F32(values) => values.into_pyarray(py).into_any().unbind(),
        Column::F64(values) => values.into_pyarray(py).into_any().unbind(),
        Column::C32(values) => values.into_pyarray(py).into_any().unbind(),
        Column::C64(values) => values.into_pyarray(py).into_any().unbind(),
    }
}

/// NumPy arrays of one table or chunk, by column index.
struct Arrays {
    metadata: Arc<Metadata>,
    columns: Vec<Option<Py<PyAny>>>,
    rows: usize,
}

impl Arrays {
    fn new(py: Python<'_>, metadata: Arc<Metadata>, columns: Vec<Option<Column>>) -> Self {
        let rows = columns
            .first()
            .and_then(Option::as_ref)
            .map_or(0, Column::len);
        let arrays: Vec<_> = columns
            .into_iter()
            .map(|column| column.map(|column| column_to_numpy(py, column)))
            .collect();
        Self {
            metadata,
            columns: arrays,
            rows,
        }
    }

    fn get(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let id = self.metadata.resolve(name).py_err()?;
        self.columns
            .get(id.index())
            .and_then(Option::as_ref)
            .map(|array| array.clone_ref(py))
            .ok_or_else(|| {
                to_py_err(&Error::SignalNotFound {
                    name: format!("{name} (not selected)"),
                })
            })
    }

    fn contains(&self, name: &str) -> bool {
        self.metadata
            .resolve(name)
            .is_ok_and(|id| self.columns.get(id.index()).is_some_and(Option::is_some))
    }

    fn keys(&self) -> Vec<String> {
        self.columns
            .iter()
            .enumerate()
            .filter(|(_, array)| array.is_some())
            .map(|(index, _)| self.metadata.columns()[index].name.clone())
            .collect()
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
        let dict = pyo3::types::PyDict::new(py);
        for (index, array) in self.columns.iter().enumerate() {
            if let Some(array) = array {
                dict.set_item(&self.metadata.columns()[index].name, array.clone_ref(py))?;
            }
        }
        Ok(dict)
    }
}

// ============================================================================
// Table and Waveform
// ============================================================================

/// One table (sweep point) of a waveform.
#[pyclass(name = "Table", module = "hspice_tr0_parser", frozen)]
pub struct PyTable {
    sweep_value: Option<f64>,
    arrays: Arrays,
}

impl PyTable {
    fn new(py: Python<'_>, metadata: Arc<Metadata>, table: Table) -> Self {
        let sweep_value = table.sweep_value();
        Self {
            sweep_value,
            arrays: Arrays::new(py, metadata, table.into_columns()),
        }
    }
}

#[pymethods]
impl PyTable {
    /// Sweep value of this table, or None.
    #[getter]
    fn sweep_value(&self) -> Option<f64> {
        self.sweep_value
    }

    /// The scale (time, frequency, or swept variable).
    #[getter]
    fn scale(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.arrays
            .columns
            .first()?
            .as_ref()
            .map(|array| array.clone_ref(py))
    }

    fn __getitem__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.arrays.get(py, name)
    }

    fn __contains__(&self, name: &str) -> bool {
        self.arrays.contains(name)
    }

    #[pyo3(signature = (name, default=None))]
    fn get(&self, py: Python<'_>, name: &str, default: Option<Py<PyAny>>) -> Option<Py<PyAny>> {
        self.arrays.get(py, name).ok().or(default)
    }

    /// Names of the columns read.
    fn keys(&self) -> Vec<String> {
        self.arrays.keys()
    }

    /// The columns as a dict of NumPy arrays.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
        self.arrays.to_dict(py)
    }

    fn __len__(&self) -> usize {
        self.arrays.rows
    }

    fn __repr__(&self) -> String {
        format!(
            "Table(rows={}, columns={}, sweep_value={:?})",
            self.arrays.rows,
            self.arrays.keys().len(),
            self.sweep_value
        )
    }
}

/// Decoded waveform data: one or more tables sharing the same columns.
#[pyclass(name = "Waveform", module = "hspice_tr0_parser", frozen)]
pub struct PyWaveform {
    metadata: Arc<Metadata>,
    tables: Vec<Py<PyTable>>,
}

impl PyWaveform {
    /// The first table, which the mapping methods read.
    fn first_table(&self) -> Option<&Py<PyTable>> {
        self.tables.first()
    }
}

#[pymethods]
impl PyWaveform {
    #[getter]
    fn title(&self) -> &str {
        self.metadata.title()
    }

    #[getter]
    fn analysis(&self) -> String {
        self.metadata.analysis().to_string()
    }

    #[getter]
    fn scale_name(&self) -> &str {
        &self.metadata.scale().name
    }

    #[getter]
    fn sweep(&self) -> Option<&str> {
        self.metadata.sweep()
    }

    /// Every column name, scale first.
    #[getter]
    fn names(&self) -> Vec<String> {
        self.metadata
            .columns()
            .iter()
            .map(|signal| signal.name.clone())
            .collect()
    }

    #[getter]
    fn tables<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, self.tables.iter().map(|table| table.clone_ref(py)))
    }

    /// Sweep value of every table.
    #[getter]
    fn sweep_values(&self, py: Python<'_>) -> Vec<Option<f64>> {
        self.tables
            .iter()
            .map(|table| table.bind(py).get().sweep_value)
            .collect()
    }

    /// A column of the first table.
    fn __getitem__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.first_table()
            .ok_or_else(|| PyIndexError::new_err("the waveform has no tables"))?
            .bind(py)
            .get()
            .arrays
            .get(py, name)
    }

    fn __contains__(&self, py: Python<'_>, name: &str) -> bool {
        self.first_table()
            .is_some_and(|table| table.bind(py).get().arrays.contains(name))
    }

    #[pyo3(signature = (name, default=None))]
    fn get(&self, py: Python<'_>, name: &str, default: Option<Py<PyAny>>) -> Option<Py<PyAny>> {
        self.first_table()
            .and_then(|table| table.bind(py).get().arrays.get(py, name).ok())
            .or(default)
    }

    fn keys(&self, py: Python<'_>) -> Vec<String> {
        self.first_table()
            .map(|table| table.bind(py).get().arrays.keys())
            .unwrap_or_default()
    }

    /// Rows of the first table.
    fn __len__(&self, py: Python<'_>) -> usize {
        self.first_table()
            .map_or(0, |table| table.bind(py).get().arrays.rows)
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        format!(
            "Waveform(analysis='{}', columns={}, tables={}, rows={})",
            self.metadata.analysis(),
            self.keys(py).len(),
            self.tables.len(),
            self.__len__(py)
        )
    }
}

// ============================================================================
// Streaming
// ============================================================================

/// A chunk of consecutive rows of one table.
#[pyclass(name = "Chunk", module = "hspice_tr0_parser", frozen)]
pub struct PyChunk {
    index: usize,
    table: usize,
    sweep_value: Option<f64>,
    first_row: u64,
    scale_range: Option<(f64, f64)>,
    arrays: Arrays,
}

impl PyChunk {
    fn new(py: Python<'_>, chunk: Chunk) -> Self {
        Self {
            index: chunk.index(),
            table: chunk.table(),
            sweep_value: chunk.sweep_value(),
            first_row: chunk.first_row(),
            scale_range: chunk.scale_range(),
            arrays: Arrays::new(py, Arc::clone(chunk.metadata()), chunk.into_columns()),
        }
    }
}

#[pymethods]
impl PyChunk {
    /// Position of this chunk in the stream.
    #[getter]
    fn index(&self) -> usize {
        self.index
    }

    /// Table (sweep point) the rows belong to.
    #[getter]
    fn table(&self) -> usize {
        self.table
    }

    #[getter]
    fn sweep_value(&self) -> Option<f64> {
        self.sweep_value
    }

    /// Row number of the first row within its table.
    #[getter]
    fn first_row(&self) -> u64 {
        self.first_row
    }

    /// (first, last) scale value of the chunk.
    #[getter]
    fn scale_range(&self) -> Option<(f64, f64)> {
        self.scale_range
    }

    #[getter]
    fn scale(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.arrays
            .columns
            .first()?
            .as_ref()
            .map(|array| array.clone_ref(py))
    }

    fn __getitem__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.arrays.get(py, name)
    }

    fn __contains__(&self, name: &str) -> bool {
        self.arrays.contains(name)
    }

    fn keys(&self) -> Vec<String> {
        self.arrays.keys()
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
        self.arrays.to_dict(py)
    }

    fn __len__(&self) -> usize {
        self.arrays.rows
    }

    fn __repr__(&self) -> String {
        format!(
            "Chunk(index={}, table={}, first_row={}, rows={})",
            self.index, self.table, self.first_row, self.arrays.rows
        )
    }
}

/// Iterator over chunks; memory use is bounded by the chunk size.
#[pyclass(name = "ChunkStream", module = "hspice_tr0_parser", frozen)]
pub struct PyChunkStream {
    reader: std::sync::Mutex<hspice_core::ChunkReader>,
}

#[pymethods]
impl PyChunkStream {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<PyChunk> {
        let next = py.detach(|| {
            let mut reader = self
                .reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reader.next_chunk()
        });
        match next.py_err()? {
            Some(chunk) => Ok(PyChunk::new(py, chunk)),
            None => Err(PyStopIteration::new_err(())),
        }
    }
}

// ============================================================================
// WaveformFile
// ============================================================================

/// An open waveform file. Opening reads only the header.
#[pyclass(name = "WaveformFile", module = "hspice_tr0_parser", frozen)]
pub struct PyWaveformFile {
    file: WaveformFile,
    path: Option<String>,
}

impl PyWaveformFile {
    fn read_waveform(&self, py: Python<'_>, options: &ReadOptions) -> PyResult<PyWaveform> {
        let file = &self.file;
        let waveform = py.detach(|| file.read(options)).py_err()?;
        let metadata = Arc::clone(waveform.metadata());
        let tables = waveform
            .into_tables()
            .into_iter()
            .map(|table| Py::new(py, PyTable::new(py, Arc::clone(&metadata), table)))
            .collect::<PyResult<_>>()?;
        Ok(PyWaveform { metadata, tables })
    }
}

#[pymethods]
impl PyWaveformFile {
    /// Path the file was opened from, or None for in-memory data.
    #[getter]
    fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    #[getter]
    fn title(&self) -> &str {
        self.file.metadata().title()
    }

    #[getter]
    fn date(&self) -> &str {
        self.file.metadata().date()
    }

    /// 'transient', 'ac', 'dc', 'op', 'noise', or 'unknown'.
    #[getter]
    fn analysis(&self) -> String {
        self.file.metadata().analysis().to_string()
    }

    /// For example 'hspice-9601-binary' or 'spice3-ascii'.
    #[getter]
    fn format(&self) -> String {
        self.file.format().to_string()
    }

    #[getter]
    fn scale_name(&self) -> &str {
        &self.file.metadata().scale().name
    }

    /// Every column name, scale first.
    #[getter]
    fn names(&self) -> Vec<String> {
        let metadata = self.file.metadata();
        metadata
            .columns()
            .iter()
            .map(|signal| signal.name.clone())
            .collect()
    }

    /// Signal names, without the scale.
    #[getter]
    fn signal_names(&self) -> Vec<String> {
        let metadata = self.file.metadata();
        metadata
            .signals()
            .iter()
            .map(|signal| signal.name.clone())
            .collect()
    }

    /// Sweep parameter name, or None.
    #[getter]
    fn sweep(&self) -> Option<String> {
        self.file.metadata().sweep().map(str::to_owned)
    }

    /// Number of tables (sweep points or raw plots).
    #[getter]
    fn table_count(&self) -> usize {
        self.file.table_count()
    }

    /// Exact rows of a table when known without decoding, else None.
    #[pyo3(signature = (table=0))]
    fn row_count(&self, py: Python<'_>, table: usize) -> Option<u64> {
        let file = &self.file;
        py.detach(|| file.row_count(table))
    }

    /// Whether a signal of this name exists.
    fn __contains__(&self, name: &str) -> bool {
        self.file.resolve(name).is_ok()
    }

    /// One signal of the first table, at native precision.
    fn __getitem__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.signal(py, name, None, None, 0, None)
    }

    /// One signal, optionally within a scale window.
    #[pyo3(signature = (name, t0=None, t1=None, table=0, dtype=None))]
    fn signal(
        &self,
        py: Python<'_>,
        name: &str,
        t0: Option<f64>,
        t1: Option<f64>,
        table: usize,
        dtype: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let id = self.file.resolve(name).py_err()?;
        let selection = Selection {
            signals: None,
            t0,
            t1,
            rows: None,
            table: Some(table),
            precision: parse_precision(dtype)?,
            strict: false,
        };
        let options = selection.read_options().ids([id]);
        let file = &self.file;
        let waveform = py.detach(|| file.read(&options)).py_err()?;
        let column = waveform
            .into_tables()
            .into_iter()
            .next()
            .and_then(|table| table.into_columns().into_iter().nth(id.index()).flatten())
            .ok_or_else(|| {
                to_py_err(&Error::SignalNotFound {
                    name: name.to_owned(),
                })
            })?;
        Ok(column_to_numpy(py, column))
    }

    /// Reads the selected data.
    ///
    /// Args:
    ///     signals: names to read (the scale is always read); default all.
    ///     t0, t1: keep rows whose scale lies in [t0, t1].
    ///     rows: (start, end) row numbers within each table.
    ///     table: read only this table.
    ///     dtype: None for native precision, or 'float64'.
    ///     threads: decoding threads; None or 0 for automatic.
    ///     strict: raise `TruncatedError` instead of keeping complete rows.
    #[pyo3(signature = (signals=None, t0=None, t1=None, rows=None, table=None, dtype=None, threads=None, strict=false))]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the keyword arguments of the Python method"
    )]
    fn read(
        &self,
        py: Python<'_>,
        signals: Option<Vec<String>>,
        t0: Option<f64>,
        t1: Option<f64>,
        rows: Option<(u64, u64)>,
        table: Option<usize>,
        dtype: Option<&Bound<'_, PyAny>>,
        threads: Option<usize>,
        strict: bool,
    ) -> PyResult<PyWaveform> {
        let selection = Selection {
            signals,
            t0,
            t1,
            rows: parse_rows(rows)?,
            table,
            precision: parse_precision(dtype)?,
            strict,
        };
        let options = selection.read_options().threads(parse_threads(threads));
        self.read_waveform(py, &options)
    }

    /// Streams the selected data in chunks of `chunk_rows` rows.
    #[pyo3(signature = (signals=None, chunk_rows=100_000, t0=None, t1=None, rows=None, table=None, dtype=None, strict=false))]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the keyword arguments of the Python method"
    )]
    fn stream(
        &self,
        signals: Option<Vec<String>>,
        chunk_rows: usize,
        t0: Option<f64>,
        t1: Option<f64>,
        rows: Option<(u64, u64)>,
        table: Option<usize>,
        dtype: Option<&Bound<'_, PyAny>>,
        strict: bool,
    ) -> PyResult<PyChunkStream> {
        if chunk_rows == 0 {
            return Err(PyValueError::new_err("chunk_rows must be positive"));
        }
        let selection = Selection {
            signals,
            t0,
            t1,
            rows: parse_rows(rows)?,
            table,
            precision: parse_precision(dtype)?,
            strict,
        };
        let reader = self
            .file
            .stream(&selection.stream_options().chunk_rows(chunk_rows))
            .py_err()?;
        Ok(PyChunkStream {
            reader: std::sync::Mutex::new(reader),
        })
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[expect(
        clippy::unused_self,
        reason = "the context-manager protocol passes self"
    )]
    fn __exit__(
        &self,
        _kind: Option<&Bound<'_, PyAny>>,
        _value: Option<&Bound<'_, PyAny>>,
        _traceback: Option<&Bound<'_, PyAny>>,
    ) -> bool {
        false
    }

    fn __repr__(&self) -> String {
        format!(
            "WaveformFile(path={:?}, format='{}', analysis='{}', signals={}, tables={})",
            self.path.as_deref().unwrap_or("<memory>"),
            self.file.format(),
            self.file.metadata().analysis(),
            self.file.metadata().signals().len(),
            self.file.table_count()
        )
    }
}

// ============================================================================
// Module functions
// ============================================================================

/// Opens a waveform file (HSPICE binary/ASCII or SPICE3 raw), reading only
/// its header.
///
/// Args:
///     path: file path.
///     io: 'auto' (default), 'mmap', or 'read'.
#[pyfunction]
#[pyo3(signature = (path, io="auto"))]
#[expect(
    clippy::needless_pass_by_value,
    reason = "pyo3 extracts path arguments as owned PathBuf"
)]
fn open(py: Python<'_>, path: std::path::PathBuf, io: &str) -> PyResult<PyWaveformFile> {
    let options = OpenOptions::new().io(parse_io(io)?);
    let file = py
        .detach(|| WaveformFile::open_with(&path, &options))
        .py_err()?;
    Ok(PyWaveformFile {
        file,
        path: Some(path.to_string_lossy().into_owned()),
    })
}

/// Parses waveform data held in memory.
#[pyfunction]
fn from_bytes(py: Python<'_>, data: Vec<u8>) -> PyResult<PyWaveformFile> {
    let file = py.detach(|| WaveformFile::from_bytes(data)).py_err()?;
    Ok(PyWaveformFile { file, path: None })
}

/// Reads a whole file; shorthand for `open(path).read(...)`.
#[pyfunction]
#[pyo3(signature = (path, signals=None, t0=None, t1=None, rows=None, table=None, dtype=None, threads=None, strict=false))]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the keyword arguments of the Python function"
)]
fn read(
    py: Python<'_>,
    path: std::path::PathBuf,
    signals: Option<Vec<String>>,
    t0: Option<f64>,
    t1: Option<f64>,
    rows: Option<(u64, u64)>,
    table: Option<usize>,
    dtype: Option<&Bound<'_, PyAny>>,
    threads: Option<usize>,
    strict: bool,
) -> PyResult<PyWaveform> {
    open(py, path, "auto")?.read(py, signals, t0, t1, rows, table, dtype, threads, strict)
}

/// Converts between HSPICE and SPICE3 raw formats; the output extension
/// selects the format (.raw, or .trN/.acN/.swN). Streams the data.
#[pyfunction]
#[pyo3(signature = (input, output, post_version=None))]
#[expect(
    clippy::needless_pass_by_value,
    reason = "pyo3 extracts path arguments as owned PathBuf"
)]
fn convert(
    py: Python<'_>,
    input: std::path::PathBuf,
    output: std::path::PathBuf,
    post_version: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let version = post_version
        .map(parse_post_version)
        .transpose()?
        .unwrap_or(PostVersion::V9601);
    let options = ConvertOptions::new().version(version);
    py.detach(|| hspice_core::convert(&input, &output, &options))
        .py_err()
}

static LOGGING_INIT: Once = Once::new();

/// Sends library diagnostics to stderr at the given level ('trace', 'debug',
/// 'info', 'warn', or 'error'). Only the first call has an effect.
#[pyfunction]
#[pyo3(signature = (level="warn"))]
fn init_logging(level: &str) {
    use tracing_subscriber::EnvFilter;
    LOGGING_INIT.call_once(|| {
        let filter = EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("warn"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_writer(std::io::stderr)
            .try_init();
    });
}

#[pymodule]
#[pyo3(name = "_core")]
fn core_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let errors = exceptions(py)?;
    for name in EXCEPTION_NAMES {
        m.add(name, errors.getattr(name)?)?;
    }
    m.add_function(wrap_pyfunction!(open, m)?)?;
    m.add_function(wrap_pyfunction!(from_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(read, m)?)?;
    m.add_function(wrap_pyfunction!(convert, m)?)?;
    m.add_function(wrap_pyfunction!(init_logging, m)?)?;
    m.add_class::<PyWaveformFile>()?;
    m.add_class::<PyWaveform>()?;
    m.add_class::<PyTable>()?;
    m.add_class::<PyChunk>()?;
    m.add_class::<PyChunkStream>()?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
