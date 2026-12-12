//! Public data model: metadata, signals, columns, tables, and chunks.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

pub use num_complex::{Complex32, Complex64};

use crate::error::{Error, Result};

// ============================================================================
// Formats
// ============================================================================

/// HSPICE post format version, which determines value precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PostVersion {
    /// 9007/9601: every value is `f32`.
    V9601,
    /// 2001: every value is `f64`.
    V2001,
    /// 2013: scale values are `f64`; signal and sweep values are `f32`.
    V2013,
}

impl PostVersion {
    /// Size in bytes of a signal or sweep value.
    #[must_use]
    pub const fn value_size(self) -> usize {
        match self {
            Self::V9601 | Self::V2013 => 4,
            Self::V2001 => 8,
        }
    }

    /// Size in bytes of a scale value.
    #[must_use]
    pub const fn scale_size(self) -> usize {
        match self {
            Self::V9601 => 4,
            Self::V2001 | Self::V2013 => 8,
        }
    }

    /// Four-character version string stored in the header.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V9601 => "9601",
            Self::V2001 => "2001",
            Self::V2013 => "2013",
        }
    }
}

impl fmt::Display for PostVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PostVersion {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "9601" | "9007" => Ok(Self::V9601),
            "2001" => Ok(Self::V2001),
            "2013" => Ok(Self::V2013),
            other => Err(Error::argument(format!(
                "unknown HSPICE post version {other:?}; expected 9601, 2001, or 2013"
            ))),
        }
    }
}

/// How an HSPICE file stores its values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// Fortran-style binary records.
    Binary,
    /// Fixed-width ASCII fields (`.OPTION POST=2`).
    Ascii,
}

/// File format detected when a file is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// HSPICE `.trN`, `.acN`, or `.swN` output.
    Hspice {
        /// Post format version.
        version: PostVersion,
        /// Binary records or ASCII text.
        encoding: Encoding,
    },
    /// SPICE3/ngspice raw output.
    Spice3 {
        /// Whether the values are binary (`Binary:`) rather than ASCII (`Values:`).
        binary: bool,
    },
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hspice { version, encoding } => {
                let encoding = match encoding {
                    Encoding::Binary => "binary",
                    Encoding::Ascii => "ascii",
                };
                write!(f, "hspice-{version}-{encoding}")
            }
            Self::Spice3 { binary: true } => f.write_str("spice3-binary"),
            Self::Spice3 { binary: false } => f.write_str("spice3-ascii"),
        }
    }
}

// ============================================================================
// Analysis and signal kinds
// ============================================================================

/// Simulation analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Analysis {
    /// Transient analysis (`.trN`).
    Transient,
    /// AC small-signal analysis (`.acN`).
    Ac,
    /// DC sweep (`.swN`).
    Dc,
    /// Operating point.
    OperatingPoint,
    /// Noise analysis.
    Noise,
    /// Not determined.
    #[default]
    Unknown,
}

impl Analysis {
    /// Canonical lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Ac => "ac",
            Self::Dc => "dc",
            Self::OperatingPoint => "op",
            Self::Noise => "noise",
            Self::Unknown => "unknown",
        }
    }

    /// Infers the analysis from an HSPICE extension such as `tr0` or `ac12`.
    #[must_use]
    pub fn from_extension(ext: &str) -> Self {
        let (Some(prefix), Some(index)) = (ext.get(..2), ext.get(2..)) else {
            return Self::Unknown;
        };
        if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
            return Self::Unknown;
        }
        if prefix.eq_ignore_ascii_case("tr") {
            Self::Transient
        } else if prefix.eq_ignore_ascii_case("ac") {
            Self::Ac
        } else if prefix.eq_ignore_ascii_case("sw") {
            Self::Dc
        } else {
            Self::Unknown
        }
    }

    /// Infers the analysis from a scale name. Any name other than time or
    /// frequency is taken to be a DC sweep parameter.
    #[must_use]
    pub fn from_scale_name(name: &str) -> Self {
        if name.eq_ignore_ascii_case("time") {
            Self::Transient
        } else if is_frequency_name(name) {
            Self::Ac
        } else {
            Self::Dc
        }
    }

    /// Whether the scale of this analysis increases monotonically.
    pub(crate) const fn has_ascending_scale(self) -> bool {
        matches!(self, Self::Transient | Self::Ac)
    }
}

fn is_frequency_name(name: &str) -> bool {
    ["hertz", "freq", "frequency"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

impl fmt::Display for Analysis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Analysis {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let lower = s.trim().to_ascii_lowercase();
        Ok(match lower.as_str() {
            "transient" | "tran" => Self::Transient,
            "ac" => Self::Ac,
            "dc" => Self::Dc,
            "op" | "operating" | "operatingpoint" | "operating point" => Self::OperatingPoint,
            "noise" => Self::Noise,
            "unknown" => Self::Unknown,
            _ => return Err(Error::argument(format!("unknown analysis {s:?}"))),
        })
    }
}

/// Physical meaning of a signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SignalKind {
    /// Time (transient scale).
    Time,
    /// Frequency (AC scale).
    Frequency,
    /// Node voltage.
    Voltage,
    /// Branch current.
    Current,
    /// Anything else (DC sweep parameter, expression, power, ...).
    #[default]
    Other,
}

impl SignalKind {
    /// Infers the kind from a signal name.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        let prefix = name.get(..2);
        let starts = |a: &str, b: &str| {
            prefix
                .is_some_and(|value| value.eq_ignore_ascii_case(a) || value.eq_ignore_ascii_case(b))
        };
        if name.eq_ignore_ascii_case("time") {
            Self::Time
        } else if is_frequency_name(name) {
            Self::Frequency
        } else if starts("v(", "v_") {
            Self::Voltage
        } else if starts("i(", "i_") {
            Self::Current
        } else {
            Self::Other
        }
    }

    /// Resolves the kind of an HSPICE signal from its header type code,
    /// falling back to the name when the code is not a known one.
    pub(crate) fn from_hspice(name: &str, code: i32) -> Self {
        match Self::from_name(name) {
            Self::Other => match code {
                1 => Self::Voltage,
                8 => Self::Current,
                _ => Self::Other,
            },
            kind => kind,
        }
    }

    /// Canonical lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::Frequency => "frequency",
            Self::Voltage => "voltage",
            Self::Current => "current",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for SignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ============================================================================
// Signals and metadata
// ============================================================================

/// Index of a column: `0` is the scale, `1..` are the signals in file order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SignalId(usize);

impl SignalId {
    /// The scale (independent variable) column.
    pub const SCALE: Self = Self(0);

    /// Creates an id from a column index.
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        Self(index)
    }

    /// Column index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Description of one column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    /// Name as stored in the file (HSPICE omits the closing parenthesis:
    /// `v(out`).
    pub name: String,
    /// Physical meaning.
    pub kind: SignalKind,
    /// Whether values are complex.
    pub complex: bool,
}

impl Signal {
    /// Creates a real signal whose kind is inferred from its name.
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        let kind = SignalKind::from_name(&name);
        Self {
            name,
            kind,
            complex: false,
        }
    }

    /// Sets the kind.
    #[must_use]
    pub fn with_kind(mut self, kind: SignalKind) -> Self {
        self.kind = kind;
        self
    }

    /// Marks the signal as complex.
    #[must_use]
    pub fn complex(mut self, complex: bool) -> Self {
        self.complex = complex;
        self
    }
}

/// Normalizes a name for lenient lookup: lowercase, and `v(out)` and
/// `v(out` compare equal.
fn normalize(name: &str) -> String {
    let mut lower = name.trim().to_ascii_lowercase();
    if lower.ends_with(')') && lower.contains('(') {
        lower.pop();
    }
    lower
}

/// Static description of a waveform: title, analysis, and columns.
#[derive(Debug, Clone)]
pub struct Metadata {
    title: String,
    date: String,
    analysis: Analysis,
    format: Option<Format>,
    columns: Vec<Signal>,
    sweep: Option<String>,
    exact: HashMap<String, usize>,
    normalized: HashMap<String, Option<usize>>,
}

impl Metadata {
    /// Creates metadata for a waveform built in memory.
    ///
    /// `columns[0]` is the scale and must be real.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Inconsistent`] if there are no columns or the scale
    /// is complex.
    pub fn new(title: impl Into<String>, analysis: Analysis, columns: Vec<Signal>) -> Result<Self> {
        let Some(scale) = columns.first() else {
            return Err(Error::inconsistent(
                "a waveform needs at least a scale column",
            ));
        };
        if scale.complex {
            return Err(Error::inconsistent("the scale column must be real"));
        }
        let mut exact = HashMap::with_capacity(columns.len());
        let mut normalized: HashMap<String, Option<usize>> = HashMap::with_capacity(columns.len());
        for (index, column) in columns.iter().enumerate() {
            exact.entry(column.name.clone()).or_insert(index);
            normalized
                .entry(normalize(&column.name))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(index));
        }
        Ok(Self {
            title: title.into(),
            date: String::new(),
            analysis,
            format: None,
            columns,
            sweep: None,
            exact,
            normalized,
        })
    }

    /// Sets the date string.
    #[must_use]
    pub fn with_date(mut self, date: impl Into<String>) -> Self {
        self.date = date.into();
        self
    }

    /// Sets the sweep parameter name.
    #[must_use]
    pub fn with_sweep(mut self, name: impl Into<String>) -> Self {
        self.sweep = Some(name.into());
        self
    }

    pub(crate) fn with_format(mut self, format: Format) -> Self {
        self.format = Some(format);
        self
    }

    /// Simulation title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Simulation date as written by the simulator.
    #[must_use]
    pub fn date(&self) -> &str {
        &self.date
    }

    /// Analysis type.
    #[must_use]
    pub const fn analysis(&self) -> Analysis {
        self.analysis
    }

    /// Format of the file this metadata was read from; `None` for
    /// waveforms built in memory.
    #[must_use]
    pub const fn format(&self) -> Option<Format> {
        self.format
    }

    /// All columns; index 0 is the scale.
    #[must_use]
    pub fn columns(&self) -> &[Signal] {
        &self.columns
    }

    /// The scale column.
    #[must_use]
    pub fn scale(&self) -> &Signal {
        &self.columns[0]
    }

    /// Signal columns, excluding the scale.
    #[must_use]
    pub fn signals(&self) -> &[Signal] {
        &self.columns[1..]
    }

    /// Number of columns including the scale.
    #[must_use]
    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    /// Column description by id.
    #[must_use]
    pub fn column(&self, id: SignalId) -> Option<&Signal> {
        self.columns.get(id.0)
    }

    /// Sweep parameter name, if the waveform has one table per sweep point.
    #[must_use]
    pub fn sweep(&self) -> Option<&str> {
        self.sweep.as_deref()
    }

    /// Finds a column by name.
    ///
    /// An exact match wins. Otherwise names are compared ignoring ASCII case
    /// and a trailing `)`, so `V(OUT)` finds HSPICE's `v(out`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SignalNotFound`] when no column matches, or when the
    /// lenient comparison matches more than one column.
    pub fn resolve(&self, name: &str) -> Result<SignalId> {
        if let Some(&index) = self.exact.get(name) {
            return Ok(SignalId(index));
        }
        match self.normalized.get(&normalize(name)) {
            Some(Some(index)) => Ok(SignalId(*index)),
            _ => Err(Error::SignalNotFound {
                name: name.to_owned(),
            }),
        }
    }

    /// Resolves several names, in order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SignalNotFound`] for the first unknown name.
    pub fn resolve_all<I, S>(&self, names: I) -> Result<Vec<SignalId>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        names
            .into_iter()
            .map(|name| self.resolve(name.as_ref()))
            .collect()
    }

    pub(crate) fn check_id(&self, id: SignalId) -> Result<()> {
        if id.0 < self.columns.len() {
            Ok(())
        } else {
            Err(Error::argument(format!(
                "signal id {} is out of range for {} columns",
                id.0,
                self.columns.len()
            )))
        }
    }
}

// ============================================================================
// Columns
// ============================================================================

/// Values of one column, stored at the precision of the source file unless
/// [`Precision::F64`](crate::Precision::F64) was requested.
#[derive(Debug, Clone, PartialEq)]
pub enum Column {
    /// Real `f32` values (HSPICE 9601 and 2013 signals).
    F32(Vec<f32>),
    /// Real `f64` values.
    F64(Vec<f64>),
    /// Complex values with `f32` parts.
    C32(Vec<Complex32>),
    /// Complex values with `f64` parts.
    C64(Vec<Complex64>),
}

/// Element type of a [`Column`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DType {
    /// `f32`.
    F32,
    /// `f64`.
    F64,
    /// [`Complex32`].
    C32,
    /// [`Complex64`].
    C64,
}

impl DType {
    /// Whether the element type is complex.
    #[must_use]
    pub const fn is_complex(self) -> bool {
        matches!(self, Self::C32 | Self::C64)
    }
}

/// Mutable view of a column's values, for decoders that write in place.
#[derive(Debug)]
pub(crate) enum ColumnMut<'a> {
    F32(&'a mut [f32]),
    F64(&'a mut [f64]),
    C32(&'a mut [Complex32]),
    C64(&'a mut [Complex64]),
}

impl ColumnMut<'_> {
    /// Number of values.
    pub(crate) const fn len(&self) -> usize {
        match self {
            Self::F32(values) => values.len(),
            Self::F64(values) => values.len(),
            Self::C32(values) => values.len(),
            Self::C64(values) => values.len(),
        }
    }

    /// A shorter view of values `range`, borrowing this one.
    pub(crate) fn slice(&mut self, range: std::ops::Range<usize>) -> ColumnMut<'_> {
        match self {
            Self::F32(values) => ColumnMut::F32(&mut values[range]),
            Self::F64(values) => ColumnMut::F64(&mut values[range]),
            Self::C32(values) => ColumnMut::C32(&mut values[range]),
            Self::C64(values) => ColumnMut::C64(&mut values[range]),
        }
    }

    /// Splits into consecutive views of `size` values (the last may be
    /// shorter).
    pub(crate) fn chunks(self, size: usize) -> Vec<Self> {
        let size = size.max(1);
        match self {
            Self::F32(values) => values.chunks_mut(size).map(Self::F32).collect(),
            Self::F64(values) => values.chunks_mut(size).map(Self::F64).collect(),
            Self::C32(values) => values.chunks_mut(size).map(Self::C32).collect(),
            Self::C64(values) => values.chunks_mut(size).map(Self::C64).collect(),
        }
    }
}

impl Column {
    /// A column of `len` zeros. Real columns are allocated as zeroed memory,
    /// which the OS supplies lazily, so no thread pays for a fill pass and
    /// pages are first touched by whichever thread decodes into them.
    pub(crate) fn zeroed(dtype: DType, len: usize) -> Self {
        match dtype {
            DType::F32 => Self::F32(vec![0.0; len]),
            DType::F64 => Self::F64(vec![0.0; len]),
            DType::C32 => Self::C32(vec![Complex32::default(); len]),
            DType::C64 => Self::C64(vec![Complex64::default(); len]),
        }
    }

    /// Mutable view of every value.
    pub(crate) fn values_mut(&mut self) -> ColumnMut<'_> {
        match self {
            Self::F32(values) => ColumnMut::F32(values),
            Self::F64(values) => ColumnMut::F64(values),
            Self::C32(values) => ColumnMut::C32(values),
            Self::C64(values) => ColumnMut::C64(values),
        }
    }

    pub(crate) fn with_capacity(dtype: DType, capacity: usize) -> Self {
        match dtype {
            DType::F32 => Self::F32(Vec::with_capacity(capacity)),
            DType::F64 => Self::F64(Vec::with_capacity(capacity)),
            DType::C32 => Self::C32(Vec::with_capacity(capacity)),
            DType::C64 => Self::C64(Vec::with_capacity(capacity)),
        }
    }

    /// Element type.
    #[must_use]
    pub const fn dtype(&self) -> DType {
        match self {
            Self::F32(_) => DType::F32,
            Self::F64(_) => DType::F64,
            Self::C32(_) => DType::C32,
            Self::C64(_) => DType::C64,
        }
    }

    /// Number of values.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::F32(values) => values.len(),
            Self::F64(values) => values.len(),
            Self::C32(values) => values.len(),
            Self::C64(values) => values.len(),
        }
    }

    /// Whether the column has no values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether values are complex.
    #[must_use]
    pub const fn is_complex(&self) -> bool {
        self.dtype().is_complex()
    }

    /// Real values as `f64`, borrowed when already `f64`. `None` for complex
    /// columns.
    #[must_use]
    pub fn to_f64(&self) -> Option<Cow<'_, [f64]>> {
        match self {
            Self::F64(values) => Some(Cow::Borrowed(values)),
            Self::F32(values) => Some(Cow::Owned(values.iter().map(|&v| f64::from(v)).collect())),
            Self::C32(_) | Self::C64(_) => None,
        }
    }

    /// Values as [`Complex64`], borrowed when already `C64`. Real values get a
    /// zero imaginary part.
    #[must_use]
    pub fn to_c64(&self) -> Cow<'_, [Complex64]> {
        match self {
            Self::C64(values) => Cow::Borrowed(values),
            Self::C32(values) => Cow::Owned(
                values
                    .iter()
                    .map(|v| Complex64::new(f64::from(v.re), f64::from(v.im)))
                    .collect(),
            ),
            Self::F32(values) => Cow::Owned(
                values
                    .iter()
                    .map(|&v| Complex64::new(f64::from(v), 0.0))
                    .collect(),
            ),
            Self::F64(values) => {
                Cow::Owned(values.iter().map(|&v| Complex64::new(v, 0.0)).collect())
            }
        }
    }

    /// Converts to an owned `f64` vector without copying when already `f64`.
    /// Complex columns yield `None`.
    #[must_use]
    pub fn into_f64(self) -> Option<Vec<f64>> {
        match self {
            Self::F64(values) => Some(values),
            Self::F32(values) => Some(values.into_iter().map(f64::from).collect()),
            Self::C32(_) | Self::C64(_) => None,
        }
    }

    /// One value as `(re, im)`; real values have `im == 0`.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<(f64, f64)> {
        match self {
            Self::F32(values) => values.get(index).map(|&v| (f64::from(v), 0.0)),
            Self::F64(values) => values.get(index).map(|&v| (v, 0.0)),
            Self::C32(values) => values
                .get(index)
                .map(|v| (f64::from(v.re), f64::from(v.im))),
            Self::C64(values) => values.get(index).map(|v| (v.re, v.im)),
        }
    }

    /// Borrows `f32` values.
    #[must_use]
    pub fn as_f32(&self) -> Option<&[f32]> {
        match self {
            Self::F32(values) => Some(values),
            _ => None,
        }
    }

    /// Borrows `f64` values.
    #[must_use]
    pub fn as_f64(&self) -> Option<&[f64]> {
        match self {
            Self::F64(values) => Some(values),
            _ => None,
        }
    }

    /// Borrows [`Complex32`] values.
    #[must_use]
    pub fn as_c32(&self) -> Option<&[Complex32]> {
        match self {
            Self::C32(values) => Some(values),
            _ => None,
        }
    }

    /// Borrows [`Complex64`] values.
    #[must_use]
    pub fn as_c64(&self) -> Option<&[Complex64]> {
        match self {
            Self::C64(values) => Some(values),
            _ => None,
        }
    }

    /// First and last real values.
    pub(crate) fn real_bounds(&self) -> Option<(f64, f64)> {
        let first = self.get(0)?.0;
        let last = self.get(self.len() - 1)?.0;
        Some((first, last))
    }

    pub(crate) fn clear(&mut self) {
        match self {
            Self::F32(values) => values.clear(),
            Self::F64(values) => values.clear(),
            Self::C32(values) => values.clear(),
            Self::C64(values) => values.clear(),
        }
    }

    /// Moves values from `at` onward into a new column of the same type.
    /// Moves rows `at..` into `tail` (of the same type), replacing its
    /// contents but keeping its allocation.
    /// Whether a real value from `start` on is an HSPICE end marker.
    pub(crate) fn has_end_marker_from(&self, start: usize) -> bool {
        let marker = crate::decode::layout::is_end_marker;
        match self {
            Self::F32(values) => values
                .get(start..)
                .is_some_and(|values| values.iter().any(|&value| marker(f64::from(value)))),
            Self::F64(values) => values
                .get(start..)
                .is_some_and(|values| values.iter().any(|&value| marker(value))),
            Self::C32(_) | Self::C64(_) => false,
        }
    }

    pub(crate) fn move_tail(&mut self, at: usize, tail: &mut Self) {
        fn moved<T: Copy>(values: &mut Vec<T>, at: usize, tail: &mut Vec<T>) {
            tail.clear();
            tail.extend_from_slice(&values[at..]);
            values.truncate(at);
        }
        match (self, tail) {
            (Self::F32(values), Self::F32(tail)) => moved(values, at, tail),
            (Self::F64(values), Self::F64(tail)) => moved(values, at, tail),
            (Self::C32(values), Self::C32(tail)) => moved(values, at, tail),
            (Self::C64(values), Self::C64(tail)) => moved(values, at, tail),
            (values, tail) => *tail = values.split_off(at, 0),
        }
    }

    pub(crate) fn split_off(&mut self, at: usize, capacity: usize) -> Self {
        fn split<T: Copy>(values: &mut Vec<T>, at: usize, capacity: usize) -> Vec<T> {
            let mut tail = Vec::with_capacity(capacity.max(values.len() - at));
            tail.extend_from_slice(&values[at..]);
            values.truncate(at);
            tail
        }
        match self {
            Self::F32(values) => Self::F32(split(values, at, capacity)),
            Self::F64(values) => Self::F64(split(values, at, capacity)),
            Self::C32(values) => Self::C32(split(values, at, capacity)),
            Self::C64(values) => Self::C64(split(values, at, capacity)),
        }
    }
}

// ============================================================================
// Tables, waveforms, and chunks
// ============================================================================

/// One data table: all rows for one sweep point (or the only table).
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    sweep_value: Option<f64>,
    columns: Vec<Option<Column>>,
}

impl Table {
    /// Creates a table with every column present. `columns[0]` is the scale.
    #[must_use]
    pub fn new(sweep_value: Option<f64>, columns: Vec<Column>) -> Self {
        Self {
            sweep_value,
            columns: columns.into_iter().map(Some).collect(),
        }
    }

    pub(crate) const fn from_parts(sweep_value: Option<f64>, columns: Vec<Option<Column>>) -> Self {
        Self {
            sweep_value,
            columns,
        }
    }

    /// Sweep parameter value of this table.
    #[must_use]
    pub const fn sweep_value(&self) -> Option<f64> {
        self.sweep_value
    }

    /// Number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.scale().map_or(0, Column::len)
    }

    /// Whether the table has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The scale column.
    #[must_use]
    pub fn scale(&self) -> Option<&Column> {
        self.columns.first().and_then(Option::as_ref)
    }

    /// A column by id; `None` if the id is out of range or the column was
    /// not selected when reading.
    #[must_use]
    pub fn column(&self, id: SignalId) -> Option<&Column> {
        self.columns.get(id.0).and_then(Option::as_ref)
    }

    /// Present columns with their ids.
    pub fn columns(&self) -> impl Iterator<Item = (SignalId, &Column)> {
        self.columns
            .iter()
            .enumerate()
            .filter_map(|(index, column)| Some((SignalId(index), column.as_ref()?)))
    }

    /// Takes the columns; unselected columns are `None`.
    #[must_use]
    pub fn into_columns(self) -> Vec<Option<Column>> {
        self.columns
    }

    pub(crate) fn raw_columns(&self) -> &[Option<Column>] {
        &self.columns
    }
}

/// A decoded waveform: metadata plus one table per sweep point.
#[derive(Debug, Clone)]
pub struct Waveform {
    metadata: Arc<Metadata>,
    tables: Vec<Table>,
}

impl Waveform {
    /// Creates a waveform after checking its invariants: every table has one
    /// column per metadata column, all columns of a table have the same
    /// length, the scale is real, and every table has a sweep value when the
    /// metadata names a sweep parameter.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Inconsistent`] when an invariant does not hold.
    pub fn new(metadata: Metadata, tables: Vec<Table>) -> Result<Self> {
        let metadata = Arc::new(metadata);
        if tables.is_empty() {
            return Err(Error::inconsistent("a waveform needs at least one table"));
        }
        for (index, table) in tables.iter().enumerate() {
            if table.columns.len() != metadata.column_count() {
                return Err(Error::inconsistent(format!(
                    "table {index} has {} columns; metadata has {}",
                    table.columns.len(),
                    metadata.column_count()
                )));
            }
            if metadata.sweep().is_some() && table.sweep_value.is_none() {
                return Err(Error::inconsistent(format!(
                    "table {index} is missing its sweep value"
                )));
            }
            let rows = table.len();
            for (column_index, column) in table.columns.iter().enumerate() {
                let Some(column) = column else {
                    return Err(Error::inconsistent(format!(
                        "table {index} is missing column {column_index}"
                    )));
                };
                if column.len() != rows {
                    return Err(Error::inconsistent(format!(
                        "table {index} column {column_index} has {} rows; the scale has {rows}",
                        column.len()
                    )));
                }
                if column_index == 0 && column.is_complex() {
                    return Err(Error::inconsistent("the scale column must be real"));
                }
                if column.is_complex() != metadata.columns[column_index].complex && column_index > 0
                {
                    return Err(Error::inconsistent(format!(
                        "table {index} column {column_index} complexity does not match its metadata"
                    )));
                }
            }
        }
        Ok(Self { metadata, tables })
    }

    pub(crate) const fn from_parts(metadata: Arc<Metadata>, tables: Vec<Table>) -> Self {
        Self { metadata, tables }
    }

    /// Metadata.
    #[must_use]
    pub fn metadata(&self) -> &Arc<Metadata> {
        &self.metadata
    }

    /// All tables.
    #[must_use]
    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    /// One table.
    #[must_use]
    pub fn table(&self, index: usize) -> Option<&Table> {
        self.tables.get(index)
    }

    /// Takes the tables.
    #[must_use]
    pub fn into_tables(self) -> Vec<Table> {
        self.tables
    }

    /// Number of rows in the first table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tables.first().map_or(0, Table::len)
    }

    /// Whether the first table has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Column of the first table by name (see [`Metadata::resolve`]).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Column> {
        let id = self.metadata.resolve(name).ok()?;
        self.tables.first()?.column(id)
    }
}

/// A contiguous run of rows of one table, produced by
/// [`ChunkReader`](crate::ChunkReader).
#[derive(Debug, Clone)]
pub struct Chunk {
    pub(crate) index: usize,
    pub(crate) table: usize,
    pub(crate) sweep_value: Option<f64>,
    pub(crate) first_row: u64,
    pub(crate) metadata: Arc<Metadata>,
    pub(crate) columns: Vec<Option<Column>>,
}

impl Chunk {
    /// Zero-based chunk number.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Table this chunk belongs to; a chunk never spans two tables.
    #[must_use]
    pub const fn table(&self) -> usize {
        self.table
    }

    /// Sweep value of that table.
    #[must_use]
    pub const fn sweep_value(&self) -> Option<f64> {
        self.sweep_value
    }

    /// Row number, within the table, of the chunk's first row.
    #[must_use]
    pub const fn first_row(&self) -> u64 {
        self.first_row
    }

    /// Number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.columns
            .first()
            .and_then(Option::as_ref)
            .map_or(0, Column::len)
    }

    /// Whether the chunk has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Metadata of the file.
    #[must_use]
    pub fn metadata(&self) -> &Arc<Metadata> {
        &self.metadata
    }

    /// The scale column.
    #[must_use]
    pub fn scale(&self) -> Option<&Column> {
        self.columns.first().and_then(Option::as_ref)
    }

    /// First and last scale values.
    #[must_use]
    pub fn scale_range(&self) -> Option<(f64, f64)> {
        self.scale().and_then(Column::real_bounds)
    }

    /// Column by id; `None` if it was not selected.
    #[must_use]
    pub fn column(&self, id: SignalId) -> Option<&Column> {
        self.columns.get(id.0).and_then(Option::as_ref)
    }

    /// Column by name (see [`Metadata::resolve`]).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Column> {
        self.column(self.metadata.resolve(name).ok()?)
    }

    /// Present columns with their ids.
    pub fn columns(&self) -> impl Iterator<Item = (SignalId, &Column)> {
        self.columns
            .iter()
            .enumerate()
            .filter_map(|(index, column)| Some((SignalId(index), column.as_ref()?)))
    }

    /// Takes the columns; unselected columns are `None`.
    #[must_use]
    pub fn into_columns(self) -> Vec<Option<Column>> {
        self.columns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn metadata(names: &[&str]) -> Result<Metadata> {
        Metadata::new(
            "t",
            Analysis::Transient,
            names.iter().map(|name| Signal::new(*name)).collect(),
        )
    }

    #[test]
    fn resolve_prefers_exact_then_lenient_match() -> TestResult {
        let meta = metadata(&["TIME", "v(out", "i(vdd"])?;
        assert_eq!(meta.resolve("v(out")?.index(), 1);
        assert_eq!(meta.resolve("V(OUT)")?.index(), 1);
        assert_eq!(meta.resolve("time")?, SignalId::SCALE);
        assert!(matches!(
            meta.resolve("v(missing"),
            Err(Error::SignalNotFound { .. })
        ));
        Ok(())
    }

    #[test]
    fn ambiguous_lenient_names_require_exact_match() -> TestResult {
        let meta = metadata(&["TIME", "v(a", "V(A)"])?;
        assert_eq!(meta.resolve("V(A)")?.index(), 2);
        assert!(meta.resolve("v(A").is_err());
        Ok(())
    }

    #[test]
    fn hspice_codes_refine_unprefixed_names() {
        assert_eq!(SignalKind::from_hspice("xnode", 8), SignalKind::Current);
        assert_eq!(SignalKind::from_hspice("v(a", 8), SignalKind::Voltage);
        assert_eq!(SignalKind::from_hspice("p(m1", 15), SignalKind::Other);
    }

    #[test]
    fn waveform_rejects_ragged_tables() -> TestResult {
        let meta = metadata(&["TIME", "v(a"])?;
        let table = Table::new(
            None,
            vec![Column::F64(vec![0.0, 1.0]), Column::F32(vec![1.0])],
        );
        assert!(matches!(
            Waveform::new(meta, vec![table]),
            Err(Error::Inconsistent { .. })
        ));
        Ok(())
    }

    #[test]
    fn split_off_moves_tail() {
        let mut column = Column::F32(vec![1.0, 2.0, 3.0]);
        let tail = column.split_off(1, 8);
        assert_eq!(column, Column::F32(vec![1.0]));
        assert_eq!(tail, Column::F32(vec![2.0, 3.0]));
    }
}
