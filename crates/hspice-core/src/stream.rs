//! Memory-bounded streaming access to large HSPICE files.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use memmap2::Mmap;
use tracing::{info, instrument, trace};

use crate::data_builder::{DataTableBuilder, TableLayout, TablePart};
use crate::data_source::{warn_missing_end_marker, DataCursor, DataEncoding};
use crate::parser::{parse_header_from_bytes, HeaderMetadata};
use crate::types::{PostVersion, Result, VectorData, WaveformError, COMPLEX_VAR};

/// Default minimum number of points returned in each chunk.
pub const DEFAULT_CHUNK_SIZE: usize = 10_000;

/// One column-major data chunk from a streaming reader.
///
/// A chunk never spans two sweep tables.
#[derive(Debug, Clone)]
pub struct DataChunk {
    /// Zero-based chunk index.
    pub chunk_index: usize,
    /// Scale range covered by this chunk.
    pub time_range: (f64, f64),
    /// Scale and selected signal vectors, keyed by name.
    pub data: HashMap<String, VectorData>,
    /// Zero-based index of the sweep table this chunk belongs to.
    pub sweep_index: usize,
    /// Sweep parameter value of that table, if the file is swept.
    pub sweep_value: Option<f64>,
}

/// Header metadata exposed without decoding waveform samples.
#[derive(Debug, Clone)]
pub struct StreamMetadata {
    /// File title.
    pub title: String,
    /// File date.
    pub date: String,
    /// Scale name, such as `TIME` or `HERTZ`.
    pub scale_name: String,
    /// Signal names, excluding the scale vector.
    pub signal_names: Vec<String>,
    /// HSPICE post format version.
    pub post_version: PostVersion,
    /// Whether signal values are complex.
    pub is_complex: bool,
    /// Sweep parameter name, if the file is swept.
    pub sweep_param: Option<String>,
    /// Number of sweep tables declared by the header.
    pub num_sweeps: usize,
}

/// Incremental reader that decodes blocks directly into final column vectors.
///
/// Signals excluded by [`with_signals`](Self::with_signals) are skipped during
/// decoding rather than decoded and discarded.
pub struct HspiceStreamReader {
    mmap: Mmap,
    data_start: usize,
    encoding: DataEncoding,
    cursor: DataCursor,
    metadata: HeaderMetadata,
    layout: TableLayout,
    table_count: usize,
    min_chunk_size: usize,
    current_chunk: usize,
    signal_filter: Option<HashSet<String>>,
    finished: bool,
    builder: DataTableBuilder,
}

impl HspiceStreamReader {
    /// Opens an HSPICE file and parses only its header.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be opened, mapped, or parsed.
    #[instrument(skip_all, fields(path = %path.as_ref().display()))]
    pub fn open<P: AsRef<Path>>(path: P, min_chunk_size: usize) -> Result<Self> {
        let file = File::open(path.as_ref())?;
        // SAFETY: `file` remains alive until the map is created, and the resulting
        // read-only mapping owns its OS mapping independently of the file handle.
        let mmap = unsafe { Mmap::map(&file)? };
        #[cfg(unix)]
        if let Err(error) = mmap.advise(memmap2::Advice::Sequential) {
            trace!(%error, "Could not set sequential mapping advice");
        }

        let (metadata, data_start, encoding) = parse_header_from_bytes(&mmap)?;
        let min_chunk_size = min_chunk_size.max(1);
        let layout = metadata.table_layout()?;
        let table_count = metadata.table_count()?;
        let builder = DataTableBuilder::new(layout, None, table_count, min_chunk_size);

        info!(
            signals = metadata.names.len(),
            scale = %metadata.scale_name,
            ?encoding,
            chunk_size = min_chunk_size,
            "Stream reader opened"
        );

        Ok(Self {
            mmap,
            data_start,
            encoding,
            cursor: DataCursor::new(encoding, metadata.post_version, data_start),
            metadata,
            layout,
            table_count,
            min_chunk_size,
            current_chunk: 0,
            signal_filter: None,
            finished: false,
            builder,
        })
    }

    /// Restricts returned chunks to the requested signals and restarts
    /// iteration. Unselected signals are not decoded.
    #[must_use]
    pub fn with_signals(mut self, signals: Vec<String>) -> Self {
        self.signal_filter = Some(signals.into_iter().collect());
        self.reset();
        self
    }

    /// Returns file metadata.
    #[must_use]
    pub fn metadata(&self) -> StreamMetadata {
        StreamMetadata {
            title: self.metadata.title.clone(),
            date: self.metadata.date.clone(),
            scale_name: self.metadata.scale_name.clone(),
            signal_names: self.metadata.names.clone(),
            post_version: self.metadata.post_version,
            is_complex: self.metadata.var_type == COMPLEX_VAR,
            sweep_param: self.metadata.sweep_name.clone(),
            num_sweeps: self.table_count,
        }
    }

    /// Resets iteration to the first data block without reparsing the header.
    pub fn reset(&mut self) {
        self.cursor = DataCursor::new(self.encoding, self.metadata.post_version, self.data_start);
        self.current_chunk = 0;
        self.finished = false;
        self.builder = self.new_builder();
    }

    fn new_builder(&self) -> DataTableBuilder {
        let selection = self.signal_filter.as_ref().map(|filter| {
            std::iter::once(true)
                .chain(self.metadata.names.iter().map(|name| filter.contains(name)))
                .collect::<Vec<_>>()
        });
        DataTableBuilder::new(
            self.layout,
            selection.as_deref(),
            self.table_count,
            self.min_chunk_size,
        )
    }

    fn build_chunk(&self, part: TablePart) -> Result<DataChunk> {
        let mut vectors = part.vectors.into_iter();
        let scale = vectors
            .next()
            .flatten()
            .ok_or_else(|| WaveformError::FormatError("chunk has no scale vector".into()))?;
        let time_range = match &scale {
            VectorData::Real(values) => {
                let (Some(first), Some(last)) = (values.first(), values.last()) else {
                    return Err(WaveformError::FormatError(
                        "chunk scale vector is empty".into(),
                    ));
                };
                (*first, *last)
            }
            VectorData::Complex(_) => {
                return Err(WaveformError::FormatError(
                    "chunk scale vector cannot be complex".into(),
                ));
            }
        };

        let mut data = HashMap::with_capacity(self.metadata.names.len() + 1);
        data.insert(self.metadata.scale_name.clone(), scale);
        for (name, vector) in self.metadata.names.iter().zip(vectors) {
            if let Some(vector) = vector {
                data.insert(name.clone(), vector);
            }
        }

        Ok(DataChunk {
            chunk_index: self.current_chunk,
            time_range,
            data,
            sweep_index: part.sweep_index,
            sweep_value: part.sweep_value,
        })
    }

    /// Returns the next non-empty part to emit, reading data as needed.
    fn next_part(&mut self) -> Result<Option<TablePart>> {
        loop {
            if let Some(part) = self.builder.pop_completed() {
                if part.len() > 0 {
                    return Ok(Some(part));
                }
                continue;
            }
            if self.finished {
                let part = self.builder.take_current(0);
                return Ok((part.len() > 0).then_some(part));
            }
            if self.builder.current_len() >= self.min_chunk_size {
                return Ok(Some(self.builder.take_current(self.min_chunk_size)));
            }

            let more = self.cursor.feed(&self.mmap, &mut self.builder)?;
            if self.builder.is_done() {
                self.finished = true;
            } else if !more {
                self.finished = true;
                warn_missing_end_marker(&self.builder, self.table_count);
            }
        }
    }
}

impl Iterator for HspiceStreamReader {
    type Item = Result<DataChunk>;

    fn next(&mut self) -> Option<Self::Item> {
        let part = match self.next_part() {
            Ok(Some(part)) => part,
            Ok(None) => return None,
            Err(error) => {
                self.finished = true;
                self.builder = self.new_builder();
                return Some(Err(error));
            }
        };
        let chunk = match self.build_chunk(part) {
            Ok(chunk) => chunk,
            Err(error) => {
                self.finished = true;
                return Some(Err(error));
            }
        };
        trace!(
            chunk = self.current_chunk,
            sweep = chunk.sweep_index,
            points = chunk.data.values().next().map_or(0, VectorData::len),
            time_start = chunk.time_range.0,
            time_end = chunk.time_range.1,
            "Chunk built"
        );
        self.current_chunk += 1;
        Some(Ok(chunk))
    }
}

/// Opens a file with [`DEFAULT_CHUNK_SIZE`].
///
/// # Errors
///
/// Returns an error when the file cannot be opened, mapped, or parsed.
pub fn read_stream<P: AsRef<Path>>(path: P) -> Result<HspiceStreamReader> {
    HspiceStreamReader::open(path, DEFAULT_CHUNK_SIZE)
}

/// Opens a file with a custom minimum chunk size.
///
/// # Errors
///
/// Returns an error when the file cannot be opened, mapped, or parsed.
pub fn read_stream_chunked<P: AsRef<Path>>(
    path: P,
    chunk_size: usize,
) -> Result<HspiceStreamReader> {
    HspiceStreamReader::open(path, chunk_size)
}

/// Opens a file and restricts returned chunks to selected signals.
///
/// # Errors
///
/// Returns an error when the file cannot be opened, mapped, or parsed.
pub fn read_stream_signals<P: AsRef<Path>>(
    path: P,
    signals: &[&str],
    chunk_size: usize,
) -> Result<HspiceStreamReader> {
    HspiceStreamReader::open(path, chunk_size).map(|reader| {
        reader.with_signals(signals.iter().map(|signal| (*signal).to_owned()).collect())
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::read_stream;

    #[test]
    fn stream_reader_yields_non_empty_chunks() {
        let path = "example/PinToPinSim.tr0";
        if !Path::new(path).exists() {
            return;
        }

        let reader = read_stream(path).expect("test fixture should open");
        let chunks = reader
            .collect::<Result<Vec<_>, _>>()
            .expect("test fixture should decode");

        assert!(chunks.iter().all(|chunk| !chunk.data.is_empty()));
    }
}
