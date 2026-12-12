//! [`WaveformFile`]: the single entry point for reading waveforms.

use std::num::NonZeroUsize;
use std::ops::{Range, RangeInclusive};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use tracing::{debug, warn};

use crate::decode::collect::{Collector, ParallelCollector, Part};
use crate::decode::direct::{self, ChunkPipeline, Locate, RowAccess, RowSource};
use crate::decode::layout::{read_prim, ColumnPlan, Precision, RowLayout};
use crate::decode::machine::{Filter, Machine, Sink, ValueMachine};
use crate::decode::text::{self, Parsed};
use crate::error::{Error, Result};
use crate::hspice::ascii::AsciiValues;
use crate::hspice::header::{self, HspiceHeader};
use crate::hspice::index::RecordIndex;
use crate::hspice::records::{Endian, Next, RecordScanner};
use crate::model::{
    Chunk, Column, Encoding, Format, Metadata, PostVersion, SignalId, Table, Waveform,
};
use crate::num::{clamp_to_usize, to_usize};
use crate::source::{HasSource, InMemory, IoMode, ScanOptions, SeqReader, Source};
use crate::spice3::{self, Spice3File};

// ============================================================================
// Options
// ============================================================================

/// Options for [`WaveformFile::open_with`].
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    io: IoMode,
}

impl OpenOptions {
    /// Default options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How the file is accessed.
    #[must_use]
    pub const fn io(mut self, io: IoMode) -> Self {
        self.io = io;
        self
    }
}

/// Number of decoding threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Threads {
    /// One thread for small inputs. For large inputs, as many as help: for
    /// binary data already in memory or the page cache, up to the available
    /// cores (each decoding a range of rows); otherwise up to one thread per
    /// pair of selected columns.
    #[default]
    Auto,
    /// Exactly this many decoding threads (1 decodes on the calling thread).
    Fixed(NonZeroUsize),
}

impl Threads {
    /// Threads for `bytes` of work: the fixed count, or under
    /// [`Threads::Auto`] one below `parallel_from` bytes and otherwise the
    /// available cores, at most `max`.
    pub(crate) fn resolve(self, bytes: u64, parallel_from: u64, max: usize) -> usize {
        match self {
            Self::Fixed(count) => count.get(),
            Self::Auto if bytes < parallel_from => 1,
            Self::Auto => std::thread::available_parallelism()
                .map_or(1, NonZeroUsize::get)
                .min(max),
        }
    }
}

/// Inputs smaller than this are decoded on one thread under [`Threads::Auto`].
const PARALLEL_MIN_BYTES: u64 = 64 << 20;
const PARALLEL_MAX_THREADS: usize = 8;
/// Row ranges smaller than this are decoded directly on one thread under
/// [`Threads::Auto`]; thread start-up would cost more than it saves.
const DIRECT_PARALLEL_MIN_BYTES: u64 = 8 << 20;
/// Most threads [`Threads::Auto`] uses for direct decoding. Beyond this the
/// memory system, not the cores, sets the pace.
const DIRECT_MAX_THREADS: usize = 16;
/// Text data smaller than this is parsed on one thread under
/// [`Threads::Auto`].
const TEXT_PARALLEL_MIN_BYTES: u64 = 8 << 20;
/// Most threads [`Threads::Auto`] uses to parse text data; the values are
/// still consumed in order on one thread, which bounds the gain.
const TEXT_MAX_THREADS: usize = 8;
/// Most threads [`Threads::Auto`] uses for streaming. Each has a chunk in
/// flight, so this also bounds the memory a stream holds.
const STREAM_MAX_THREADS: usize = 8;

/// Selection shared by reading and streaming.
#[derive(Debug, Clone, Default)]
struct Selection {
    names: Option<Vec<String>>,
    ids: Option<Vec<SignalId>>,
    rows: Option<Range<u64>>,
    scale: Option<(f64, f64)>,
    tables: Option<Range<usize>>,
    precision: Precision,
    strict: bool,
    no_cache: bool,
}

macro_rules! selection_methods {
    () => {
        /// Reads only these signals (the scale is always read). Names are
        /// resolved with [`Metadata::resolve`].
        #[must_use]
        pub fn signals<I, S>(mut self, names: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            self.selection.names = Some(names.into_iter().map(Into::into).collect());
            self
        }

        /// Reads only these columns (the scale is always read).
        #[must_use]
        pub fn ids(mut self, ids: impl IntoIterator<Item = SignalId>) -> Self {
            self.selection.ids = Some(ids.into_iter().collect());
            self
        }

        /// Reads only these row numbers of each table.
        #[must_use]
        pub fn rows(mut self, rows: Range<u64>) -> Self {
            self.selection.rows = Some(rows);
            self
        }

        /// Reads only rows whose scale value lies in this inclusive range.
        #[must_use]
        pub fn scale_range(mut self, range: RangeInclusive<f64>) -> Self {
            self.selection.scale = Some((*range.start(), *range.end()));
            self
        }

        /// Reads only this table.
        #[must_use]
        pub fn table(mut self, table: usize) -> Self {
            self.selection.tables = Some(table..table + 1);
            self
        }

        /// Reads only these tables.
        #[must_use]
        pub fn tables(mut self, tables: Range<usize>) -> Self {
            self.selection.tables = Some(tables);
            self
        }

        /// Output precision; [`Precision::Native`] by default.
        #[must_use]
        pub const fn precision(mut self, precision: Precision) -> Self {
            self.selection.precision = precision;
            self
        }

        /// Fail with [`Error::Truncated`] instead of keeping the complete
        /// rows of data that ends early.
        #[must_use]
        pub const fn strict(mut self, strict: bool) -> Self {
            self.selection.strict = strict;
            self
        }

        /// Ask the OS not to keep the file in its page cache (for one-off
        /// scans of files larger than memory). Applies to
        /// [`IoMode::Read`] access.
        #[must_use]
        pub const fn no_cache(mut self, no_cache: bool) -> Self {
            self.selection.no_cache = no_cache;
            self
        }
    };
}

/// Options for [`WaveformFile::read`].
#[derive(Debug, Clone, Default)]
pub struct ReadOptions {
    selection: Selection,
    threads: Threads,
}

impl ReadOptions {
    /// Reads everything at native precision.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    selection_methods!();

    /// Decoding threads; [`Threads::Auto`] by default.
    #[must_use]
    pub const fn threads(mut self, threads: Threads) -> Self {
        self.threads = threads;
        self
    }
}

/// Default rows per chunk.
pub const DEFAULT_CHUNK_ROWS: usize = 100_000;

/// Options for [`WaveformFile::stream`].
#[derive(Debug, Clone)]
pub struct StreamOptions {
    selection: Selection,
    chunk_rows: usize,
    threads: Threads,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            selection: Selection::default(),
            chunk_rows: DEFAULT_CHUNK_ROWS,
            threads: Threads::Auto,
        }
    }
}

impl StreamOptions {
    /// Streams everything in chunks of [`DEFAULT_CHUNK_ROWS`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    selection_methods!();

    /// Rows per chunk. Every chunk has exactly this many rows except the
    /// last chunk of each table.
    #[must_use]
    pub fn chunk_rows(mut self, rows: usize) -> Self {
        self.chunk_rows = rows.max(1);
        self
    }

    /// Threads that decode chunks ahead of the reader; [`Threads::Auto`] by
    /// default. Each holds about one chunk, so memory grows with the count.
    /// Parallel decoding applies when rows can be located directly (a single
    /// table of binary data already in memory or the page cache); other data
    /// is decoded on the calling thread.
    #[must_use]
    pub const fn threads(mut self, threads: Threads) -> Self {
        self.threads = threads;
        self
    }
}

// ============================================================================
// File
// ============================================================================

#[derive(Debug)]
struct HspiceData {
    version: PostVersion,
    encoding: Encoding,
    layout: Arc<RowLayout>,
    data_start: u64,
    table_count: usize,
    endian: Endian,
    index: OnceLock<Option<RecordIndex>>,
}

#[derive(Debug)]
enum Kind {
    Hspice(HspiceData),
    Spice3(Box<Spice3File>),
}

#[derive(Debug)]
pub(crate) struct Inner {
    source: Source,
    metadata: Arc<Metadata>,
    format: Format,
    kind: Kind,
}

impl HasSource for Inner {
    fn source(&self) -> &Source {
        &self.source
    }
}

/// An open waveform file. Opening parses only the header; data is decoded by
/// [`read`](Self::read) and [`stream`](Self::stream).
///
/// Cloning is cheap and shares the underlying file.
#[derive(Debug, Clone)]
pub struct WaveformFile {
    inner: Arc<Inner>,
}

impl WaveformFile {
    /// Opens a file, detecting HSPICE binary, HSPICE ASCII, or SPICE3 raw
    /// from its content.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or its header is invalid.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, &OpenOptions::default())
    }

    /// Opens a file with explicit options.
    ///
    /// # Errors
    ///
    /// See [`open`](Self::open).
    pub fn open_with(path: impl AsRef<Path>, options: &OpenOptions) -> Result<Self> {
        Self::from_source(Source::open(path.as_ref(), options.io)?)
    }

    /// Parses a waveform held in memory.
    ///
    /// # Errors
    ///
    /// See [`open`](Self::open).
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Result<Self> {
        Self::from_source(Source::Bytes(bytes.into()))
    }

    fn from_source(mut source: Source) -> Result<Self> {
        let head = source.read_at(0, 64)?.into_owned();
        if head.is_empty() {
            return Err(Error::header("file", "file is empty"));
        }
        if spice3::sniff(&head) {
            let (first, _) = spice3::header_at(&source, 0)?;
            if !first.binary {
                source = source.into_memory()?;
            }
            let parsed = spice3::parse(&source)?;
            return Ok(Self {
                inner: Arc::new(Inner {
                    metadata: Arc::new(parsed.metadata.clone()),
                    format: Format::Spice3 {
                        binary: first.binary,
                    },
                    kind: Kind::Spice3(Box::new(parsed)),
                    source,
                }),
            });
        }
        if !header::sniff(&head) {
            return Err(Error::UnknownFormat);
        }
        if head[0] >= b' ' {
            source = source.into_memory()?;
        }
        let parsed: HspiceHeader = header::read_header(&source)?;
        let layout = match parsed.encoding {
            Encoding::Binary => RowLayout::hspice(
                parsed.version,
                parsed.columns.len(),
                parsed.complex_signals,
                parsed.sweep.is_some(),
                parsed.endian.unwrap_or(Endian::Little),
            ),
            Encoding::Ascii => RowLayout::hspice_ascii(
                parsed.columns.len(),
                parsed.complex_signals,
                parsed.sweep.is_some(),
            ),
        };
        let format = Format::Hspice {
            version: parsed.version,
            encoding: parsed.encoding,
        };
        let mut metadata = Metadata::new(parsed.title, parsed.analysis, parsed.columns)?
            .with_date(parsed.date)
            .with_format(format);
        if let Some(sweep) = parsed.sweep {
            metadata = metadata.with_sweep(sweep);
        }
        debug!(
            version = %parsed.version,
            columns = metadata.column_count(),
            tables = parsed.table_count,
            "HSPICE header parsed"
        );
        Ok(Self {
            inner: Arc::new(Inner {
                source,
                metadata: Arc::new(metadata),
                format,
                kind: Kind::Hspice(HspiceData {
                    version: parsed.version,
                    encoding: parsed.encoding,
                    layout: Arc::new(layout),
                    data_start: parsed.data_start,
                    table_count: parsed.table_count,
                    endian: parsed.endian.unwrap_or(Endian::Little),
                    index: OnceLock::new(),
                }),
            }),
        })
    }

    /// Header information.
    #[must_use]
    pub fn metadata(&self) -> &Arc<Metadata> {
        &self.inner.metadata
    }

    /// Detected format.
    #[must_use]
    pub fn format(&self) -> Format {
        self.inner.format
    }

    /// Number of tables (sweep points, or SPICE3 plots).
    #[must_use]
    pub fn table_count(&self) -> usize {
        match &self.inner.kind {
            Kind::Hspice(data) => data.table_count,
            Kind::Spice3(file) => file.plots.len(),
        }
    }

    /// Finds a column by name (see [`Metadata::resolve`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::SignalNotFound`] when no column matches.
    pub fn resolve(&self, name: &str) -> Result<SignalId> {
        self.inner.metadata.resolve(name)
    }

    /// Exact number of rows of a table, when it can be known without
    /// decoding: binary SPICE3 plots, and single-table HSPICE binary files whose
    /// records can be indexed.
    #[must_use]
    pub fn row_count(&self, table: usize) -> Option<u64> {
        match &self.inner.kind {
            Kind::Spice3(file) => {
                let plot = file.plots.get(table)?;
                let available = (plot.data_end - plot.data_start) / file.layout.row_bytes as u64;
                // ASCII data is only counted by decoding it.
                plot.binary.then(|| plot.points.min(available))
            }
            Kind::Hspice(data) if table == 0 => self.hspice_row_count(data),
            Kind::Hspice(_) => None,
        }
    }

    fn index<'a>(&'a self, data: &'a HspiceData) -> Option<&'a RecordIndex> {
        if data.encoding != Encoding::Binary {
            return None;
        }
        data.index
            .get_or_init(|| {
                RecordIndex::build(
                    &self.inner.source,
                    data.data_start,
                    data.endian,
                    data.version.value_size(),
                )
            })
            .as_ref()
    }

    fn hspice_row_count(&self, data: &HspiceData) -> Option<u64> {
        if data.table_count != 1 || data.layout.sweep.is_some() {
            return None;
        }
        let index = self.index(data)?;
        let marker = data.layout.scale_prim().size() as u64;
        let row_bytes = data.layout.row_bytes as u64;
        let rows = index.total.checked_sub(marker)? / row_bytes;
        let scale = self.logical_scale(data, index, rows).ok()?;
        crate::decode::layout::is_end_marker(scale).then_some(rows)
    }

    fn logical_scale(&self, data: &HspiceData, index: &RecordIndex, row: u64) -> Result<f64> {
        let prim = data.layout.scale_prim();
        let bytes = index.read(
            &self.inner.source,
            row * data.layout.row_bytes as u64,
            prim.size(),
        )?;
        if bytes.len() < prim.size() {
            return Err(Error::argument(format!(
                "row {row} is past the end of the data"
            )));
        }
        Ok(read_prim(data.endian, prim, &bytes))
    }

    fn selection_plan(&self, selection: &Selection, layout: &RowLayout) -> Result<ColumnPlan> {
        let metadata = &self.inner.metadata;
        let mut ids: Option<Vec<SignalId>> = None;
        if let Some(names) = &selection.names {
            ids = Some(metadata.resolve_all(names)?);
        }
        if let Some(extra) = &selection.ids {
            for &id in extra {
                metadata.check_id(id)?;
            }
            ids.get_or_insert_with(Vec::new).extend(extra);
        }
        Ok(ColumnPlan::new(layout, ids.as_deref(), selection.precision))
    }

    fn filter(&self, selection: &Selection) -> Result<Filter> {
        let tables = self.table_count();
        if let Some(range) = &selection.tables {
            if range.start >= range.end || range.end > tables {
                return Err(Error::argument(format!(
                    "table range {range:?} is outside 0..{tables}"
                )));
            }
        }
        if let Some((low, high)) = selection.scale {
            if low.is_nan() || high.is_nan() || low > high {
                return Err(Error::argument(format!(
                    "invalid scale range {low}..={high}"
                )));
            }
        }
        Ok(Filter {
            tables: selection.tables.clone(),
            rows: selection.rows.clone(),
            scale: selection.scale,
            ascending: self.inner.metadata.analysis().has_ascending_scale(),
        })
    }

    fn layout(&self) -> Arc<RowLayout> {
        match &self.inner.kind {
            Kind::Hspice(data) => Arc::clone(&data.layout),
            Kind::Spice3(file) => Arc::new(file.layout.clone()),
        }
    }

    /// Plans where to start reading. For single-table binary data with a row
    /// or ascending-scale selection, locates the first row directly.
    fn plan_feed(&self, selection: &Selection, filter: &mut Filter) -> Result<FeedPlan> {
        let start = FeedPlan {
            start_row: 0,
            end_row: None,
        };
        let wants_window = filter.rows.is_some() || (filter.scale.is_some() && filter.ascending);
        if !wants_window || self.table_count() != 1 {
            return Ok(start);
        }
        let Some(total) = self.row_count(0) else {
            return Ok(start);
        };
        if !matches!(
            self.format(),
            Format::Hspice {
                encoding: Encoding::Binary,
                ..
            } | Format::Spice3 { binary: true }
        ) {
            return Ok(start);
        }
        let mut low = filter.rows.as_ref().map_or(0, |rows| rows.start.min(total));
        let mut high = filter
            .rows
            .as_ref()
            .map_or(total, |rows| rows.end.min(total))
            .max(low);
        if let (Some((t0, t1)), true) = (selection.scale, filter.ascending) {
            low = self.partition_rows(low, high, |value| value < t0)?;
            high = self.partition_rows(low, high, |value| value <= t1)?;
        }
        filter.rows = Some(low..high);
        Ok(FeedPlan {
            start_row: low,
            end_row: Some(high),
        })
    }

    /// First row in `low..high` whose scale does not satisfy `before`.
    fn partition_rows(
        &self,
        mut low: u64,
        mut high: u64,
        before: impl Fn(f64) -> bool,
    ) -> Result<u64> {
        while low < high {
            let middle = low + (high - low) / 2;
            if before(self.scale_at(middle)?) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Ok(low)
    }

    fn scale_at(&self, row: u64) -> Result<f64> {
        match &self.inner.kind {
            Kind::Hspice(data) => {
                let index = self
                    .index(data)
                    .ok_or_else(|| Error::argument("no record index"))?;
                self.logical_scale(data, index, row)
            }
            Kind::Spice3(file) => {
                let plot = file
                    .plots
                    .first()
                    .ok_or_else(|| Error::argument("the file has no plots"))?;
                let at = plot.data_start + row * file.layout.row_bytes as u64;
                let bytes = self.inner.source.read_at(at, 8)?;
                if bytes.len() < 8 {
                    return Err(Error::argument(format!(
                        "row {row} is past the end of the data"
                    )));
                }
                Ok(read_prim(Endian::Little, file.layout.scale_prim(), &bytes))
            }
        }
    }

    fn feeder(
        &self,
        selection: &Selection,
        plan: FeedPlan,
        filter: Filter,
        threads: Threads,
    ) -> Result<Feeder> {
        let options = ScanOptions {
            no_cache: selection.no_cache,
        };
        let inner = &self.inner;
        match &inner.kind {
            Kind::Hspice(data) if data.encoding == Encoding::Binary => {
                let (position, skip) = if plan.start_row > 0 {
                    // plan_feed starts past row 0 only when the index exists.
                    let index = self.index(data).ok_or(Error::Internal {
                        detail: "window read without a record index",
                    })?;
                    let logical = plan.start_row * data.layout.row_bytes as u64;
                    let (record, offset) = index
                        .locate(logical)
                        .ok_or_else(|| Error::argument("start row is past the end of the data"))?;
                    (record, to_usize(offset, "record offset")?)
                } else {
                    (data.data_start, 0)
                };
                let reader = SeqReader::new(inner, position, inner.source.len(), options)?;
                let scanner =
                    RecordScanner::new(reader, position, data.endian, data.version.value_size());
                let mut machine =
                    Machine::new(Arc::clone(&data.layout), data.table_count, None, filter);
                if plan.start_row > 0 {
                    machine = machine.starting_at_row(plan.start_row);
                }
                Ok(Feeder::Records {
                    scanner,
                    machine,
                    skip,
                })
            }
            Kind::Hspice(data) => {
                let text = inner.source.len().saturating_sub(data.data_start);
                Ok(Feeder::HspiceAscii {
                    inner: Arc::clone(inner),
                    values: AsciiValues::new(
                        to_usize(data.data_start, "header size")?,
                        threads.resolve(text, TEXT_PARALLEL_MIN_BYTES, TEXT_MAX_THREADS),
                    ),
                    machine: ValueMachine::new(&data.layout, data.table_count, None, filter),
                    parts: Vec::new(),
                })
            }
            Kind::Spice3(file) => {
                let rows: Arc<[u64]> = file.plots.iter().map(|plot| plot.points).collect();
                let Some(first) = file.plots.first() else {
                    return Err(Error::Internal {
                        detail: "SPICE3 file without plots",
                    });
                };
                let plots = file
                    .plots
                    .iter()
                    .map(|plot| (plot.data_start, plot.data_end))
                    .collect();
                if first.binary {
                    let start = first.data_start + plan.start_row * file.layout.row_bytes as u64;
                    let end = file
                        .plots
                        .last()
                        .map_or(first.data_end, |plot| plot.data_end);
                    let reader = SeqReader::new(inner, start, end, options)?;
                    let mut machine =
                        Machine::new(self.layout(), file.plots.len(), Some(rows), filter);
                    if plan.start_row > 0 {
                        machine = machine.starting_at_row(plan.start_row);
                    }
                    Ok(Feeder::RawBinary {
                        reader,
                        machine,
                        cursor: PlotCursor::new(plots, start),
                    })
                } else {
                    let text = inner.source.len().saturating_sub(first.data_start);
                    Ok(Feeder::RawAscii {
                        inner: Arc::clone(inner),
                        machine: ValueMachine::new(
                            &file.layout,
                            file.plots.len(),
                            Some(rows),
                            filter,
                        ),
                        complex: file.complex,
                        cursor: PlotCursor::new(plots, first.data_start),
                        threads: threads.resolve(text, TEXT_PARALLEL_MIN_BYTES, TEXT_MAX_THREADS),
                        parts: Vec::new(),
                    })
                }
            }
        }
    }

    fn estimate_rows(&self, selection: &Selection, plan: FeedPlan) -> usize {
        if let Some(end) = plan.end_row {
            return clamp_to_usize(end - plan.start_row, usize::MAX);
        }
        let estimate = match &self.inner.kind {
            Kind::Hspice(data) => {
                let bytes = self.inner.source.len().saturating_sub(data.data_start);
                let row_bytes = match data.encoding {
                    Encoding::Binary => data.layout.row_bytes,
                    // ASCII fields are at least 11 characters wide.
                    Encoding::Ascii => data.layout.values_per_row * 11,
                };
                bytes / data.table_count.max(1) as u64 / row_bytes.max(1) as u64
            }
            // The header's point count is only trusted as far as the data
            // can hold that many rows (an ASCII value takes at least 2 bytes).
            Kind::Spice3(file) => file
                .plots
                .iter()
                .map(|plot| {
                    let row_bytes = if plot.binary {
                        file.layout.row_bytes
                    } else {
                        2 * file.layout.values_per_row
                    };
                    plot.points
                        .min((plot.data_end - plot.data_start) / row_bytes.max(1) as u64)
                })
                .max()
                .unwrap_or(0),
        };
        let estimate = clamp_to_usize(estimate, usize::MAX);
        match (&selection.rows, selection.scale) {
            (Some(rows), _) => estimate.min(clamp_to_usize(
                rows.end.saturating_sub(rows.start),
                usize::MAX,
            )),
            (None, Some(_)) => estimate.min(1 << 16),
            (None, None) => estimate,
        }
    }

    fn thread_count(&self, threads: Threads, plan: &ColumnPlan) -> usize {
        let binary = matches!(
            self.format(),
            Format::Hspice {
                encoding: Encoding::Binary,
                ..
            } | Format::Spice3 { binary: true }
        );
        if !binary {
            return 1;
        }
        match threads {
            Threads::Fixed(count) => count.get().min(plan.entries.len()),
            Threads::Auto => {
                if self.inner.source.len() < PARALLEL_MIN_BYTES || plan.entries.len() < 4 {
                    return 1;
                }
                let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
                cores
                    .min(plan.entries.len() / 2)
                    .clamp(1, PARALLEL_MAX_THREADS)
            }
        }
    }

    /// Rows that can be decoded directly, in parallel by row range: one
    /// table, a known row count, no per-row filter left after
    /// [`plan_feed`](Self::plan_feed), and the data in memory or the page
    /// cache. `None` when that does not hold.
    fn direct_plan(
        &self,
        selection: &Selection,
        layout: &RowLayout,
        filter: &Filter,
        feed: FeedPlan,
    ) -> Option<DirectPlan<'_>> {
        let windowed = feed.end_row.is_some();
        if self.table_count() != 1
            || layout.sweep.is_some()
            || selection.no_cache
            || ((filter.scale.is_some() || filter.rows.is_some()) && !windowed)
        {
            return None;
        }
        let total = self.row_count(0)?;
        let end = feed.end_row.unwrap_or(total).min(total);
        let rows = feed.start_row.min(end)..end;
        let row_bytes = layout.row_bytes as u64;
        // Where contiguous rows start (SPICE3), and roughly which bytes of
        // the file hold the rows.
        let (data_start, span) = match &self.inner.kind {
            Kind::Hspice(data) => {
                let index = self.index(data)?;
                let physical = |row: u64| {
                    index
                        .locate(row * row_bytes)
                        .map_or(self.inner.source.len(), |(record, offset)| record + offset)
                };
                (None, physical(rows.start)..physical(rows.end))
            }
            Kind::Spice3(file) => match file.plots.as_slice() {
                // A plot cut short is decoded sequentially, which reports it.
                [plot]
                    if plot.binary
                        && plot.points.checked_mul(row_bytes).is_some_and(|need| {
                            plot.data_end.saturating_sub(plot.data_start) >= need
                        }) =>
                {
                    (
                        Some(plot.data_start),
                        plot.data_start + rows.start * row_bytes
                            ..plot.data_start + rows.end * row_bytes,
                    )
                }
                _ => return None,
            },
        };
        let Some(memory) = self.inner.source.in_memory(span) else {
            debug!("rows are not in the page cache; decoding sequentially");
            return None;
        };
        Some(DirectPlan {
            rows,
            memory,
            data_start,
        })
    }

    /// Decodes rows straight into place, in parallel by row range, when
    /// [`direct_plan`](Self::direct_plan) allows. `None` otherwise.
    fn read_direct(
        &self,
        selection: &Selection,
        plan: &ColumnPlan,
        layout: &RowLayout,
        filter: &Filter,
        feed: FeedPlan,
        threads: Threads,
    ) -> Result<Option<Waveform>> {
        let Some(direct) = self.direct_plan(selection, layout, filter, feed) else {
            return Ok(None);
        };
        let rows_at = row_source(&self.inner, direct.memory, direct.data_start)?;
        let rows = direct.rows;
        let bytes = (rows.end - rows.start).saturating_mul(layout.row_bytes as u64);
        let threads = threads.resolve(bytes, DIRECT_PARALLEL_MIN_BYTES, DIRECT_MAX_THREADS);
        if threads == 1 && matches!(direct.memory, InMemory::File(_)) {
            // One thread is faster on the sequential path, whose reads
            // overlap decoding on a prefetch thread.
            return Ok(None);
        }
        debug!(threads, rows = rows.end - rows.start, "reading directly");
        let Some(columns) = direct::read_rows(&rows_at, layout, plan, rows, threads)? else {
            debug!("data does not match its index; decoding sequentially");
            return Ok(None);
        };
        Ok(Some(Waveform::from_parts(
            Arc::clone(&self.inner.metadata),
            vec![Table::from_parts(None, columns)],
        )))
    }

    /// A parallel stream engine when [`direct_plan`](Self::direct_plan)
    /// allows and more than one thread would be used. `None` otherwise.
    fn direct_stream(
        &self,
        options: &StreamOptions,
        layout: &Arc<RowLayout>,
        plan: &Arc<ColumnPlan>,
        filter: &Filter,
        feed: FeedPlan,
    ) -> Option<Engine> {
        let direct = self.direct_plan(&options.selection, layout, filter, feed)?;
        let rows = direct.rows;
        let bytes = (rows.end - rows.start).saturating_mul(layout.row_bytes as u64);
        let threads = options
            .threads
            .resolve(bytes, DIRECT_PARALLEL_MIN_BYTES, STREAM_MAX_THREADS);
        if threads <= 1 {
            return None;
        }
        debug!(threads, rows = rows.end - rows.start, "streaming directly");
        let access = Arc::new(DirectRows {
            inner: Arc::clone(&self.inner),
            data_start: direct.data_start,
        });
        let pipeline = match ChunkPipeline::start(
            &access,
            layout,
            plan,
            rows.clone(),
            options.chunk_rows,
            threads,
        ) {
            Ok(pipeline) => pipeline,
            Err(error) => {
                debug!(%error, "cannot start stream threads; decoding sequentially");
                return None;
            }
        };
        Some(Engine::Direct(Box::new(DirectEngine {
            pipeline,
            restart: Restart {
                file: self.clone(),
                options: options.clone(),
                end_row: rows.end,
            },
        })))
    }

    /// The sequential stream engine for `feed`.
    fn sequential_stream(
        &self,
        options: &StreamOptions,
        layout: &Arc<RowLayout>,
        plan: Arc<ColumnPlan>,
        filter: Filter,
        feed: FeedPlan,
    ) -> Result<Sequential> {
        let feeder = self.feeder(&options.selection, feed, filter, options.threads)?;
        Ok(Sequential {
            feeder,
            collector: Collector::new(
                Arc::clone(layout),
                plan,
                Collector::chunk_capacity(layout, options.chunk_rows),
            ),
            chunk_rows: options.chunk_rows,
            finished: false,
            strict: options.selection.strict,
        })
    }

    /// Decodes the selected data.
    ///
    /// # Errors
    ///
    /// Returns an error for unknown signal names, invalid ranges, I/O
    /// failures, corrupt records, and (with [`ReadOptions::strict`]) data
    /// that ends early.
    pub fn read(&self, options: &ReadOptions) -> Result<Waveform> {
        let selection = &options.selection;
        let layout = self.layout();
        let plan = Arc::new(self.selection_plan(selection, &layout)?);
        let mut filter = self.filter(selection)?;
        let feed_plan = self.plan_feed(selection, &mut filter)?;
        if let Some(waveform) = self.read_direct(
            selection,
            &plan,
            &layout,
            &filter,
            feed_plan,
            options.threads,
        )? {
            return Ok(waveform);
        }
        let capacity = self.estimate_rows(selection, feed_plan);
        let threads = self.thread_count(options.threads, &plan);
        debug!(threads, capacity, columns = plan.entries.len(), "reading");

        let mut feeder = self.feeder(selection, feed_plan, filter, options.threads)?;
        let (mut parts, partial) = if threads > 1 {
            let mut sink = ParallelCollector::new(&layout, &plan, threads, capacity)?;
            let partial = run_to_end(&mut feeder, &mut sink, selection.strict)?;
            (sink.finish()?, partial)
        } else {
            let mut sink = Collector::new(layout, plan, capacity);
            let partial = run_to_end(&mut feeder, &mut sink, selection.strict)?;
            (sink.into_parts()?, partial)
        };
        // An empty table cut off by the end of the data adds nothing.
        if partial && parts.len() > 1 && parts.last().is_some_and(|part| part.len() == 0) {
            parts.pop();
        }
        let tables = parts
            .into_iter()
            .map(|part| Table::from_parts(part.sweep, part.columns))
            .collect();
        Ok(Waveform::from_parts(
            Arc::clone(&self.inner.metadata),
            tables,
        ))
    }

    /// Streams the selected data in chunks of bounded size.
    ///
    /// # Errors
    ///
    /// Returns an error for unknown signal names or invalid ranges.
    pub fn stream(&self, options: &StreamOptions) -> Result<ChunkReader> {
        let selection = &options.selection;
        let layout = self.layout();
        let plan = Arc::new(self.selection_plan(selection, &layout)?);
        let mut filter = self.filter(selection)?;
        let feed_plan = self.plan_feed(selection, &mut filter)?;
        let engine = match self.direct_stream(options, &layout, &plan, &filter, feed_plan) {
            Some(engine) => engine,
            None => Engine::Sequential(Box::new(
                self.sequential_stream(options, &layout, plan, filter, feed_plan)?,
            )),
        };
        Ok(ChunkReader {
            metadata: Arc::clone(&self.inner.metadata),
            engine,
            chunk_rows: options.chunk_rows,
            next_index: 0,
        })
    }
}

/// Rows to decode directly, and the data holding them.
struct DirectPlan<'a> {
    rows: Range<u64>,
    memory: InMemory<'a>,
    /// Where rows start, for contiguous rows (SPICE3); `None` for indexed
    /// HSPICE records.
    data_start: Option<u64>,
}

/// Locates rows of `inner` in `data`.
fn row_source<'a>(
    inner: &'a Inner,
    data: InMemory<'a>,
    data_start: Option<u64>,
) -> Result<RowSource<'a>> {
    let (locate, row_bytes) = match (&inner.kind, data_start) {
        (Kind::Spice3(file), Some(start)) => (Locate::Contiguous { start }, file.layout.row_bytes),
        (Kind::Hspice(hspice), None) => {
            let index = hspice
                .index
                .get()
                .and_then(Option::as_ref)
                .ok_or(Error::Internal {
                    detail: "direct decoding without a record index",
                })?;
            (Locate::Records(index), hspice.layout.row_bytes)
        }
        _ => {
            return Err(Error::Internal {
                detail: "direct decoding of rows that cannot be located",
            })
        }
    };
    Ok(RowSource {
        data,
        locate,
        row_bytes,
    })
}

/// Shared ownership of the data a parallel stream decodes.
struct DirectRows {
    inner: Arc<Inner>,
    data_start: Option<u64>,
}

impl RowAccess for DirectRows {
    fn row_source(&self) -> Result<RowSource<'_>> {
        // `direct_plan` checked the page cache before the stream started.
        row_source(
            &self.inner,
            self.inner.source.as_in_memory(),
            self.data_start,
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct FeedPlan {
    start_row: u64,
    end_row: Option<u64>,
}

// ============================================================================
// Feeding
// ============================================================================

enum Step {
    Fed,
    End,
    Truncated(u64),
}

enum Feeder {
    Records {
        scanner: RecordScanner<Inner>,
        machine: Machine,
        skip: usize,
    },
    HspiceAscii {
        inner: Arc<Inner>,
        values: AsciiValues,
        machine: ValueMachine,
        parts: Vec<Parsed>,
    },
    RawBinary {
        reader: SeqReader<Inner>,
        machine: Machine,
        cursor: PlotCursor,
    },
    RawAscii {
        inner: Arc<Inner>,
        machine: ValueMachine,
        complex: bool,
        cursor: PlotCursor,
        threads: usize,
        parts: Vec<Parsed>,
    },
}

/// Position within the data sections of SPICE3 plots.
struct PlotCursor {
    /// `(data_start, data_end)` of each plot.
    plots: Vec<(u64, u64)>,
    plot: usize,
    pos: u64,
    /// The machine has been told about the current plot.
    primed: bool,
}

impl PlotCursor {
    fn new(plots: Vec<(u64, u64)>, pos: u64) -> Self {
        Self {
            plots,
            plot: 0,
            pos,
            primed: false,
        }
    }

    /// End of the current plot's data, or `None` after the last plot.
    fn end(&self) -> Option<u64> {
        self.plots.get(self.plot).map(|&(_, end)| end)
    }

    /// Moves to the start of the next plot.
    fn next_plot(&mut self) {
        self.plot += 1;
        self.primed = false;
        if let Some(&(start, _)) = self.plots.get(self.plot) {
            self.pos = start;
        }
    }
}

/// Bytes of raw binary data fed per step.
const RAW_STEP: usize = 1 << 20;

/// The whole content of a text source, which `from_source` loads into memory.
fn text_data(inner: &Inner) -> Result<&[u8]> {
    inner.source.as_slice().ok_or(Error::Internal {
        detail: "text data is not in memory",
    })
}

const fn fed_or_end(done: bool) -> Step {
    if done {
        Step::End
    } else {
        Step::Fed
    }
}

impl Feeder {
    fn is_done(&self) -> bool {
        match self {
            Self::Records { machine, .. } | Self::RawBinary { machine, .. } => machine.is_done(),
            Self::HspiceAscii { machine, .. } | Self::RawAscii { machine, .. } => machine.is_done(),
        }
    }

    fn step(&mut self, sink: &mut dyn Sink) -> Result<Step> {
        match self {
            Self::Records {
                scanner,
                machine,
                skip,
            } => step_records(scanner, machine, skip, sink),
            Self::HspiceAscii {
                inner,
                values,
                machine,
                parts,
            } => step_hspice_ascii(inner, values, machine, parts, sink),
            Self::RawBinary {
                reader,
                machine,
                cursor,
            } => step_raw_binary(reader, machine, cursor, sink),
            Self::RawAscii {
                inner,
                machine,
                complex,
                cursor,
                threads,
                parts,
            } => step_raw_ascii(inner, machine, *complex, cursor, (*threads, parts), sink),
        }
    }

    /// Where the current table stands, for truncation reports.
    fn progress(&self) -> (usize, u64) {
        match self {
            Self::Records { machine, .. } | Self::RawBinary { machine, .. } => {
                (machine.table(), machine.rows_in_table())
            }
            Self::HspiceAscii { machine, .. } | Self::RawAscii { machine, .. } => {
                (machine.table(), machine.rows_in_table())
            }
        }
    }

    fn finish_partial(&mut self, sink: &mut dyn Sink) -> Result<bool> {
        match self {
            Self::Records { machine, .. } | Self::RawBinary { machine, .. } => {
                machine.finish_partial(sink)
            }
            Self::HspiceAscii { machine, .. } | Self::RawAscii { machine, .. } => {
                machine.finish_partial(sink)
            }
        }
    }
}

/// Feeds the next HSPICE binary record.
fn step_records(
    scanner: &mut RecordScanner<Inner>,
    machine: &mut Machine,
    skip: &mut usize,
    sink: &mut dyn Sink,
) -> Result<Step> {
    match scanner.next()? {
        Next::Record => {
            let payload = scanner.payload(*skip)?;
            *skip = 0;
            machine.push(payload, sink)?;
            Ok(fed_or_end(machine.is_done()))
        }
        Next::End => Ok(Step::End),
        Next::Truncated => Ok(Step::Truncated(scanner.position())),
    }
}

/// Feeds the values of the next batch of HSPICE ASCII lines.
fn step_hspice_ascii(
    inner: &Inner,
    values: &mut AsciiValues,
    machine: &mut ValueMachine,
    parts: &mut Vec<Parsed>,
    sink: &mut dyn Sink,
) -> Result<Step> {
    let data = text_data(inner)?;
    if !values.next_batch(data, parts)? {
        return Ok(Step::End);
    }
    for part in parts.iter_mut() {
        for &value in &part.values {
            machine.push(value, sink)?;
            if machine.is_done() {
                return Ok(Step::End);
            }
        }
        // Lines past the end of the data are never looked at sequentially,
        // so an error only counts once the values before it were needed.
        if let Some(error) = part.error.take() {
            return Err(error);
        }
    }
    Ok(Step::Fed)
}

/// Feeds up to [`RAW_STEP`] bytes of SPICE3 binary data.
fn step_raw_binary(
    reader: &mut SeqReader<Inner>,
    machine: &mut Machine,
    cursor: &mut PlotCursor,
    sink: &mut dyn Sink,
) -> Result<Step> {
    let Some(end) = cursor.end() else {
        return Ok(Step::End);
    };
    if !cursor.primed {
        machine.push(&[], sink)?;
        cursor.primed = true;
    }
    if cursor.pos >= end {
        cursor.next_plot();
        return Ok(fed_or_end(machine.is_done()));
    }
    let want = clamp_to_usize(end - cursor.pos, RAW_STEP);
    let bytes = reader.fill(cursor.pos, want)?;
    let take = want.min(bytes.len());
    if take == 0 {
        return Ok(Step::Truncated(cursor.pos));
    }
    machine.push(&bytes[..take], sink)?;
    cursor.pos += take as u64;
    Ok(fed_or_end(machine.is_done()))
}

/// Feeds the next batch of lines of SPICE3 ASCII data, parsed with
/// `threads` threads into `parts`.
fn step_raw_ascii(
    inner: &Inner,
    machine: &mut ValueMachine,
    complex: bool,
    cursor: &mut PlotCursor,
    (threads, parts): (usize, &mut Vec<Parsed>),
    sink: &mut dyn Sink,
) -> Result<Step> {
    let data = text_data(inner)?;
    let Some(end) = cursor.end() else {
        return Ok(Step::End);
    };
    if !cursor.primed {
        machine.prime(sink)?;
        cursor.primed = true;
    }
    if machine.is_done() {
        return Ok(Step::End);
    }
    let end = clamp_to_usize(end, data.len());
    let start = clamp_to_usize(cursor.pos, end);
    if start >= end {
        cursor.next_plot();
        return Ok(Step::Fed);
    }
    let stop = text::parse_batch(data, start..end, threads, parts, |line, at, out| {
        spice3::parse_ascii_line(line, at, complex, out)
    });
    cursor.pos = stop as u64;
    for part in parts.iter_mut() {
        for &value in &part.values {
            machine.push(value, sink)?;
            if machine.is_done() {
                return Ok(Step::End);
            }
        }
        // Lines after the last value needed are never looked at.
        if let Some(error) = part.error.take() {
            return Err(error);
        }
    }
    Ok(Step::Fed)
}

/// Handles data that ends before every table is complete.
fn finish_early(
    feeder: &mut Feeder,
    sink: &mut dyn Sink,
    offset: Option<u64>,
    strict: bool,
) -> Result<bool> {
    let (table, complete_rows) = feeder.progress();
    if strict {
        return Err(Error::Truncated {
            offset: offset.unwrap_or(0),
            table,
            complete_rows,
        });
    }
    warn!(
        table,
        complete_rows,
        truncated = offset.is_some(),
        "data ended before the end of the last table; keeping complete rows"
    );
    feeder.finish_partial(sink)
}

/// Feeds everything; returns whether a partial last table was emitted.
fn run_to_end<S: Sink>(feeder: &mut Feeder, sink: &mut S, strict: bool) -> Result<bool> {
    loop {
        match feeder.step(sink)? {
            Step::Fed => {}
            Step::End => {
                return if feeder.is_done() {
                    Ok(false)
                } else {
                    finish_early(feeder, sink, None, strict)
                };
            }
            Step::Truncated(offset) => return finish_early(feeder, sink, Some(offset), strict),
        }
    }
}

// ============================================================================
// Streaming
// ============================================================================

/// Iterator over [`Chunk`]s, created by [`WaveformFile::stream`].
///
/// Memory use is bounded by the chunk size, independent of the file size.
pub struct ChunkReader {
    metadata: Arc<Metadata>,
    engine: Engine,
    chunk_rows: usize,
    next_index: usize,
}

impl std::fmt::Debug for ChunkReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkReader")
            .field("chunk_rows", &self.chunk_rows)
            .field("next_index", &self.next_index)
            .finish_non_exhaustive()
    }
}

/// How a [`ChunkReader`] produces chunks.
enum Engine {
    /// The record or line state machine on the calling thread.
    Sequential(Box<Sequential>),
    /// Worker threads decoding located rows ahead of the reader.
    Direct(Box<DirectEngine>),
    /// Stopped after an error.
    Finished,
}

/// The parallel engine, and how to continue sequentially if the data does
/// not match its index.
struct DirectEngine {
    pipeline: ChunkPipeline,
    restart: Restart,
}

/// What a direct stream needs to continue sequentially from a row.
struct Restart {
    file: WaveformFile,
    options: StreamOptions,
    end_row: u64,
}

impl Restart {
    fn sequential_from(&self, first_row: u64) -> Result<Sequential> {
        let file = &self.file;
        let selection = &self.options.selection;
        let layout = file.layout();
        let plan = Arc::new(file.selection_plan(selection, &layout)?);
        let mut filter = file.filter(selection)?;
        filter.rows = Some(first_row..self.end_row);
        let feed = FeedPlan {
            start_row: first_row,
            end_row: Some(self.end_row),
        };
        file.sequential_stream(&self.options, &layout, plan, filter, feed)
    }
}

/// The sequential engine: a feeder and the collector it fills.
struct Sequential {
    feeder: Feeder,
    collector: Collector,
    chunk_rows: usize,
    finished: bool,
    strict: bool,
}

impl Sequential {
    fn next_part(&mut self) -> Result<Option<Part>> {
        loop {
            if let Some(mut part) = self.collector.completed.pop_front() {
                if part.len() == 0 {
                    continue;
                }
                if part.len() > self.chunk_rows {
                    let rest = part.split_off(self.chunk_rows);
                    self.collector.completed.push_front(rest);
                }
                return Ok(Some(part));
            }
            if self.finished {
                let part = self.collector.take_current(None, 0)?;
                return Ok((part.len() > 0).then_some(part));
            }
            if self.collector.current_len()? >= self.chunk_rows {
                let capacity = self.collector.capacity();
                return self
                    .collector
                    .take_current(Some(self.chunk_rows), capacity)
                    .map(Some);
            }
            match self.feeder.step(&mut self.collector) {
                Ok(Step::Fed) => {}
                Ok(Step::End) => {
                    self.finished = true;
                    if !self.feeder.is_done() {
                        finish_early(&mut self.feeder, &mut self.collector, None, self.strict)?;
                    }
                }
                Ok(Step::Truncated(offset)) => {
                    self.finished = true;
                    finish_early(
                        &mut self.feeder,
                        &mut self.collector,
                        Some(offset),
                        self.strict,
                    )?;
                }
                Err(error) => {
                    self.finished = true;
                    self.collector.completed.clear();
                    let _ = self.collector.take_current(None, 0);
                    return Err(error);
                }
            }
        }
    }
}

impl ChunkReader {
    /// Metadata of the file.
    #[must_use]
    pub fn metadata(&self) -> &Arc<Metadata> {
        &self.metadata
    }

    fn next_part(&mut self) -> Result<Option<Part>> {
        loop {
            let next = match &mut self.engine {
                Engine::Sequential(sequential) => sequential.next_part(),
                Engine::Direct(direct) => match direct.pipeline.next() {
                    Ok(direct::Next::Chunk(part)) => Ok(Some(part)),
                    Ok(direct::Next::End) => Ok(None),
                    Ok(direct::Next::Fallback { first_row }) => {
                        debug!(
                            first_row,
                            "data does not match its index; continuing sequentially"
                        );
                        match direct.restart.sequential_from(first_row) {
                            Ok(sequential) => {
                                self.engine = Engine::Sequential(Box::new(sequential));
                                continue;
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Err(error) => Err(error),
                },
                Engine::Finished => Ok(None),
            };
            if next.is_err() {
                self.engine = Engine::Finished;
            }
            return next;
        }
    }

    fn recycle(&mut self, columns: Vec<Option<Column>>) {
        match &mut self.engine {
            Engine::Sequential(sequential) => sequential.collector.recycle(columns),
            Engine::Direct(direct) => direct.pipeline.recycle(columns),
            Engine::Finished => {}
        }
    }

    /// Next chunk, or `None` at the end.
    ///
    /// # Errors
    ///
    /// Returns decoding errors; the reader is finished afterwards.
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>> {
        let Some(part) = self.next_part()? else {
            return Ok(None);
        };
        let chunk = Chunk {
            index: self.next_index,
            table: part.table,
            sweep_value: part.sweep,
            first_row: part.first_row,
            metadata: Arc::clone(&self.metadata),
            columns: part.columns,
        };
        self.next_index += 1;
        Ok(Some(chunk))
    }

    /// Reads the next chunk into `chunk`, reusing its buffers. Returns
    /// `false` at the end.
    ///
    /// # Errors
    ///
    /// See [`next_chunk`](Self::next_chunk).
    pub fn next_into(&mut self, chunk: &mut Chunk) -> Result<bool> {
        let Some(part) = self.next_part()? else {
            return Ok(false);
        };
        let old = std::mem::replace(&mut chunk.columns, part.columns);
        self.recycle(old);
        chunk.index = self.next_index;
        chunk.table = part.table;
        chunk.sweep_value = part.sweep;
        chunk.first_row = part.first_row;
        chunk.metadata = Arc::clone(&self.metadata);
        self.next_index += 1;
        Ok(true)
    }

    /// An empty chunk to pass to [`next_into`](Self::next_into).
    #[must_use]
    pub fn empty_chunk(&self) -> Chunk {
        Chunk {
            index: 0,
            table: 0,
            sweep_value: None,
            first_row: 0,
            metadata: Arc::clone(&self.metadata),
            columns: Vec::new(),
        }
    }
}

impl Iterator for ChunkReader {
    type Item = Result<Chunk>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_chunk().transpose()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::num::NonZeroUsize;
    use std::path::{Path, PathBuf};

    use super::{ReadOptions, StreamOptions, Threads, WaveformFile};
    use crate::model::SignalId;
    use crate::source::Source;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn example(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../example")
            .join(name)
    }

    /// `path` opened the way [`IoMode::Auto`](crate::IoMode::Auto) opens a
    /// large file: read with `pread`, mapped piecewise when cached.
    fn cached_large_file(path: &Path) -> Result<WaveformFile, Box<dyn std::error::Error>> {
        // Reading the file puts it in the page cache.
        let len = std::fs::read(path)?.len() as u64;
        let source = Source::File {
            file: File::open(path)?,
            len,
            path: path.to_owned(),
            auto: true,
        };
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(source.in_memory(0..len).is_some(), "not in the page cache");
        }
        Ok(WaveformFile::from_source(source)?)
    }

    #[test]
    fn cached_files_decode_through_mapped_windows() -> TestResult {
        let threads = Threads::Fixed(NonZeroUsize::new(3).ok_or("zero threads")?);
        for name in ["PinToPinSim.tr0", "test_2001.tr0", "test_9601.tr0"] {
            let file = cached_large_file(&example(name))?;
            let rows = file.row_count(0).ok_or("no row count")?;
            for options in [
                ReadOptions::new(),
                ReadOptions::new()
                    .rows(rows / 3..rows - 1)
                    .ids([SignalId::from_index(1)]),
            ] {
                let expected = file.read(&options.clone().no_cache(true))?;
                let got = file.read(&options.threads(threads))?;
                assert_eq!(got.tables(), expected.tables(), "{name}");
            }

            let options = StreamOptions::new().chunk_rows(333);
            let expected = file
                .stream(&options.clone().no_cache(true))?
                .collect::<Result<Vec<_>, _>>()?;
            let got = file
                .stream(&options.threads(threads))?
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(got.len(), expected.len(), "{name}");
            for (a, b) in got.iter().zip(&expected) {
                assert_eq!(a.first_row(), b.first_row(), "{name}");
                assert!(a.columns().eq(b.columns()), "{name}: chunk {}", a.index());
            }
        }
        Ok(())
    }
}
