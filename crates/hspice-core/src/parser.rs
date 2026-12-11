//! HSPICE waveform file parser (binary records and ASCII post format).

use std::fs::File;
use std::path::Path;

use memmap2::Mmap;
use tracing::{debug, info, instrument, trace};

use crate::ascii;
use crate::data_builder::TableLayout;
use crate::data_source::{collect_tables, DataCursor, DataEncoding};
use crate::reader::MmapReader;
use crate::types::{
    AnalysisType, DataTable, PostVersion, Result, Variable, WaveformError, WaveformResult,
    COMPLEX_VAR, DATE_END_POSITION, DATE_START_POSITION, FREQUENCY_TYPE, NUM_OF_PROBES_POSITION,
    NUM_OF_SWEEPS_END_POSITION, NUM_OF_SWEEPS_POSITION, NUM_OF_VARIABLES_POSITION,
    POST_START_POSITION1, POST_START_POSITION2, POST_STRING11, POST_STRING12, POST_STRING21,
    POST_STRING22, REAL_VAR, SWEEP_SIZE_POSITION1, SWEEP_SIZE_POSITION2, TITLE_START_POSITION,
    VECTOR_DESCRIPTION_START_POSITION,
};

/// Find subsequence in a byte slice
#[inline]
fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Read header blocks until end marker found
fn read_header_blocks(reader: &mut MmapReader) -> Result<Vec<u8>> {
    let mut buffer = Vec::with_capacity(4096);

    loop {
        let header = reader.read_block_header(1)?;
        let block_data = reader.read_bytes(header.byte_count)?;
        reader.read_block_trailer(header.trailer)?;

        buffer.extend_from_slice(block_data);

        if let Some(pos) = find_subsequence(&buffer, b"$&%#") {
            buffer.truncate(pos);
            break;
        }
    }

    Ok(buffer)
}

// ============================================================================
// String extraction utilities
// ============================================================================

#[inline]
fn extract_string(buf: &[u8], start: usize, end: usize) -> String {
    if start >= buf.len() || end > buf.len() || start >= end {
        return String::new();
    }
    let slice = &buf[start..end];
    let end_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end_pos])
        .trim()
        .to_string()
}

#[inline]
fn extract_int(buf: &[u8], start: usize, end: usize, field: &str) -> Result<i32> {
    let value = extract_string(buf, start, end);
    value.trim().parse().map_err(|error| {
        WaveformError::ParseError(format!("invalid {field} value {value:?}: {error}"))
    })
}

// ============================================================================
// Header parsing
// ============================================================================

/// Parsed header metadata
#[derive(Debug, Clone)]
pub struct HeaderMetadata {
    pub title: String,
    pub date: String,
    pub post_version: PostVersion,
    pub num_variables: i32,
    pub num_vectors: usize,
    pub var_type: i32,
    pub scale_name: String,
    pub names: Vec<String>,
    pub sweep_name: Option<String>,
    pub sweep_size: i32,
}

impl HeaderMetadata {
    /// Number of leading signals stored as complex pairs.
    pub(crate) fn complex_signal_count(&self) -> Result<usize> {
        if self.var_type == COMPLEX_VAR {
            usize::try_from(self.num_variables - 1).map_err(|_| {
                WaveformError::FormatError(format!(
                    "invalid complex variable count: {}",
                    self.num_variables
                ))
            })
        } else {
            Ok(0)
        }
    }

    /// Shape of each data table.
    pub(crate) fn table_layout(&self) -> Result<TableLayout> {
        let num_complex_signals = self.complex_signal_count()?;
        if self.num_vectors == 0 || num_complex_signals >= self.num_vectors {
            return Err(WaveformError::FormatError(format!(
                "invalid vector counts: {} vectors, {num_complex_signals} complex",
                self.num_vectors
            )));
        }
        Ok(TableLayout {
            version: self.post_version,
            num_vectors: self.num_vectors,
            num_complex_signals,
            has_sweep: self.sweep_name.is_some(),
        })
    }

    /// Number of data tables (sweep points) declared by the header.
    pub(crate) fn table_count(&self) -> Result<usize> {
        usize::try_from(self.sweep_size)
            .map(|count| count.max(1))
            .map_err(|_| {
                WaveformError::FormatError(format!("invalid sweep count: {}", self.sweep_size))
            })
    }
}

/// Parse vector names from header buffer
fn parse_vector_names(buf: &[u8], num_vectors: usize) -> Result<(String, Vec<String>)> {
    if buf.len() < VECTOR_DESCRIPTION_START_POSITION {
        return Err(WaveformError::ParseError("Buffer too short".into()));
    }

    let desc_section = &buf[VECTOR_DESCRIPTION_START_POSITION..];
    let desc_str = String::from_utf8_lossy(desc_section);
    let tokens: Vec<&str> = desc_str.split_whitespace().collect();

    if tokens.len() < num_vectors + 1 {
        return Err(WaveformError::ParseError("Not enough vector names".into()));
    }

    let scale_name = tokens.get(num_vectors).unwrap_or(&"time").to_string();

    let names: Vec<String> = ((num_vectors + 1)..(2 * num_vectors))
        .filter_map(|i| tokens.get(i))
        .map(|name| (*name).to_owned())
        .collect();

    Ok((scale_name, names))
}

/// Get sweep info from header tokens
fn get_sweep_info(
    buf: &[u8],
    tokens: &[&str],
    num_vectors: usize,
    sweep_size_position: usize,
) -> Result<Option<(String, i32)>> {
    let Some(sweep_name) = tokens.get(2 * num_vectors) else {
        return Ok(None);
    };
    let sweep_size = extract_int(
        buf,
        sweep_size_position,
        sweep_size_position + 10,
        "sweep size",
    )?;
    Ok(Some(((*sweep_name).to_owned(), sweep_size)))
}

/// Parse all header metadata from buffer
fn parse_header_metadata(header_buf: &[u8]) -> Result<HeaderMetadata> {
    if header_buf.len() < VECTOR_DESCRIPTION_START_POSITION {
        return Err(WaveformError::FormatError(format!(
            "header has {} bytes; expected at least {VECTOR_DESCRIPTION_START_POSITION}",
            header_buf.len()
        )));
    }

    let post1 = extract_string(header_buf, POST_START_POSITION1, POST_START_POSITION1 + 4);
    let post2 = extract_string(header_buf, POST_START_POSITION2, POST_START_POSITION2 + 4);

    let post_version = if post2 == POST_STRING21 {
        PostVersion::V2001
    } else if post2 == POST_STRING22 {
        PostVersion::V2013
    } else if post1 == POST_STRING11 || post1 == POST_STRING12 {
        PostVersion::V9601
    } else if post1 == POST_STRING21 {
        // Some third-party writers put 2001/2013 at the 9601 position.
        PostVersion::V2001
    } else if post1 == POST_STRING22 {
        PostVersion::V2013
    } else {
        return Err(WaveformError::FormatError(format!(
            "Unknown post format {post1:?}/{post2:?}"
        )));
    };
    // The sweep size follows the version string's position.
    let sweep_size_position = if post2 == POST_STRING21 || post2 == POST_STRING22 {
        SWEEP_SIZE_POSITION2
    } else {
        SWEEP_SIZE_POSITION1
    };

    let date = extract_string(header_buf, DATE_START_POSITION, DATE_END_POSITION);
    let title_end = {
        let mut end = DATE_START_POSITION;
        while end > TITLE_START_POSITION && header_buf.get(end - 1) == Some(&b' ') {
            end -= 1;
        }
        end
    };
    let title = extract_string(header_buf, TITLE_START_POSITION, title_end);

    let num_sweeps = extract_int(
        header_buf,
        NUM_OF_SWEEPS_POSITION,
        NUM_OF_SWEEPS_END_POSITION,
        "number of sweeps",
    )?;
    if !(0..=1).contains(&num_sweeps) {
        return Err(WaveformError::FormatError(
            "Only one-dimensional sweep supported".into(),
        ));
    }

    let num_probes = extract_int(
        header_buf,
        NUM_OF_PROBES_POSITION,
        NUM_OF_SWEEPS_POSITION,
        "number of probes",
    )?;
    let num_variables = extract_int(
        header_buf,
        NUM_OF_VARIABLES_POSITION,
        NUM_OF_PROBES_POSITION,
        "number of variables",
    )?;
    let num_vectors_i32 = num_probes
        .checked_add(num_variables)
        .ok_or_else(|| WaveformError::FormatError("vector count overflow".into()))?;
    let num_vectors = usize::try_from(num_vectors_i32).map_err(|_| {
        WaveformError::FormatError(format!("invalid vector count: {num_vectors_i32}"))
    })?;

    let desc_section = &header_buf[VECTOR_DESCRIPTION_START_POSITION..];
    let desc_str = String::from_utf8_lossy(desc_section);
    let tokens: Vec<&str> = desc_str.split_whitespace().collect();
    let var_type_num = tokens
        .first()
        .ok_or_else(|| WaveformError::ParseError("missing variable type".into()))?
        .parse::<i32>()
        .map_err(|error| WaveformError::ParseError(format!("invalid variable type: {error}")))?;
    let var_type = if var_type_num == FREQUENCY_TYPE {
        COMPLEX_VAR
    } else {
        REAL_VAR
    };

    let (scale_name, names) = parse_vector_names(header_buf, num_vectors)?;

    let (sweep_name, sweep_size) = if num_sweeps == 1 {
        get_sweep_info(header_buf, &tokens, num_vectors, sweep_size_position)?
            .map(|(name, size)| (Some(name), size.max(1)))
            .unwrap_or((None, 1))
    } else {
        (None, 1)
    };

    Ok(HeaderMetadata {
        title,
        date,
        post_version,
        num_variables,
        num_vectors,
        var_type,
        scale_name,
        names,
        sweep_name,
        sweep_size,
    })
}

/// Estimate rows per table so every output vector allocates only once.
/// Record headers make this a small overestimate, which is preferable to
/// reallocating gigabyte-scale vectors.
fn estimate_table_rows(
    data_bytes: usize,
    layout: &TableLayout,
    encoding: DataEncoding,
    tables: usize,
) -> usize {
    let row_bytes = match encoding {
        DataEncoding::Binary => layout.row_bytes(),
        // ASCII fields are at least 11 characters wide.
        DataEncoding::Ascii => layout.values_per_row() * 11,
    };
    data_bytes / tables.max(1) / row_bytes.max(1)
}

// ============================================================================
// Main entry point
// ============================================================================

/// Parse only the header, return metadata and data start position
pub fn parse_header_only(mmap: &Mmap) -> Result<(HeaderMetadata, usize)> {
    parse_header_from_bytes(mmap).map(|(metadata, start, _)| (metadata, start))
}

/// Parses a binary or ASCII header, returning the data offset and encoding.
pub(crate) fn parse_header_from_bytes(
    data: &[u8],
) -> Result<(HeaderMetadata, usize, DataEncoding)> {
    let Some(&first) = data.first() else {
        return Err(WaveformError::FormatError("File is empty".into()));
    };

    if first < b' ' {
        let mut reader = MmapReader::new(data);
        let header_buf = read_header_blocks(&mut reader)?;
        let metadata = parse_header_metadata(&header_buf)?;
        let data_position = data.len() - reader.remaining();
        return Ok((metadata, data_position, DataEncoding::Binary));
    }

    if ascii::looks_like_ascii(data) {
        let (header_buf, data_position) = ascii::split_header(data)?;
        let metadata = parse_header_metadata(&header_buf)?;
        return Ok((metadata, data_position, DataEncoding::Ascii));
    }

    Err(WaveformError::FormatError(
        "not an HSPICE waveform: neither binary records nor ASCII post format".into(),
    ))
}

/// Infer analysis type from filename
fn infer_analysis_type(filename: &str) -> AnalysisType {
    Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(AnalysisType::from_extension)
        .unwrap_or(AnalysisType::Unknown)
}

/// Main HSPICE file reader - returns WaveformResult
#[instrument(skip_all, fields(file = %filename))]
pub fn hspice_read_impl(filename: &str) -> Result<WaveformResult> {
    info!("Reading HSPICE file");

    let file = File::open(filename)?;
    // SAFETY: the returned read-only mapping owns its OS mapping and is not
    // mutated through this process while parsing.
    let mmap = unsafe { Mmap::map(&file)? };
    #[cfg(unix)]
    if let Err(error) = mmap.advise(memmap2::Advice::Sequential) {
        trace!(%error, "Could not set sequential mapping advice");
    }

    let file_size = mmap.len();
    let file_size_mb = file_size as f64 / 1_048_576.0;
    debug!(size_bytes = file_size, size_mb = %format!("{:.2}", file_size_mb), "File mapped");

    parse_hspice_bytes(&mmap, filename)
}

/// Parses HSPICE bytes using a filename only as an analysis-type hint.
pub(crate) fn hspice_read_bytes_impl(data: &[u8], filename_hint: &str) -> Result<WaveformResult> {
    info!("Reading HSPICE data from memory");
    parse_hspice_bytes(data, filename_hint)
}

fn parse_hspice_bytes(data: &[u8], filename_hint: &str) -> Result<WaveformResult> {
    let (meta, data_start, encoding) = parse_header_from_bytes(data)?;

    info!(
        version = ?meta.post_version,
        ?encoding,
        vectors = meta.num_vectors,
        scale = %meta.scale_name,
        "Header parsed"
    );

    if let Some(ref name) = meta.sweep_name {
        info!(sweep_param = %name, sweep_points = meta.sweep_size, "Sweep detected");
    }

    // Infer analysis type
    let analysis = if meta.var_type == COMPLEX_VAR {
        AnalysisType::AC
    } else {
        let from_scale = AnalysisType::from_scale_name(&meta.scale_name);
        if from_scale != AnalysisType::Unknown {
            from_scale
        } else {
            infer_analysis_type(filename_hint)
        }
    };
    debug!(analysis = %analysis, "Analysis type inferred");

    // Build variable list
    let mut variables = Vec::with_capacity(meta.num_vectors);
    variables.push(Variable::new(&meta.scale_name));
    for name in &meta.names {
        variables.push(Variable::new(name));
    }
    trace!(count = variables.len(), "Variables built");

    let layout = meta.table_layout()?;
    let table_count = meta.table_count()?;
    let capacity = estimate_table_rows(data.len() - data_start, &layout, encoding, table_count);
    let cursor = DataCursor::new(encoding, meta.post_version, data_start);
    let tables = collect_tables(data, cursor, layout, table_count, capacity)?;

    info!(
        tables = tables.len(),
        points = tables.first().map_or(0, DataTable::len),
        "Parsing complete"
    );

    Ok(WaveformResult {
        title: meta.title,
        date: meta.date,
        analysis,
        variables,
        sweep_param: meta.sweep_name,
        tables,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{VarType, VectorData, END_MARKER_9601};

    fn append_f32_block(bytes: &mut Vec<u8>, values: &[f32]) {
        let byte_count = (values.len() * 4) as i32;
        let count = values.len() as i32;
        for value in [4_i32, count, 4_i32, byte_count] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for value in values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&byte_count.to_le_bytes());
    }

    fn real_sweep_layout() -> TableLayout {
        TableLayout {
            version: PostVersion::V9601,
            num_vectors: 3,
            num_complex_signals: 0,
            has_sweep: true,
        }
    }

    fn real(table: &DataTable, index: usize) -> &[f64] {
        table.vectors[index].as_real_slice().expect("real vector")
    }

    #[test]
    fn parse_vector_names_preserves_voltage_descriptor_exactly() {
        let mut header = vec![b' '; VECTOR_DESCRIPTION_START_POSITION];
        header.extend_from_slice(b"1 1 TIME V(Out");

        let (_, names) = parse_vector_names(&header, 2).unwrap();

        assert_eq!(names, ["V(Out"]);
    }

    #[test]
    fn parse_vector_names_preserves_current_descriptor_exactly() {
        let mut header = vec![b' '; VECTOR_DESCRIPTION_START_POSITION];
        header.extend_from_slice(b"1 1 TIME i(VDD");

        let (_, names) = parse_vector_names(&header, 2).unwrap();

        assert_eq!(names, ["i(VDD"]);
    }

    #[test]
    fn preserved_voltage_descriptor_infers_voltage_type() {
        let mut header = vec![b' '; VECTOR_DESCRIPTION_START_POSITION];
        header.extend_from_slice(b"1 1 TIME V(Out");
        let (_, names) = parse_vector_names(&header, 2).unwrap();

        let variable = Variable::new(&names[0]);

        assert_eq!(variable.var_type, VarType::Voltage);
    }

    #[test]
    fn short_header_is_rejected_without_panicking() {
        let error = parse_header_metadata(b"00050000000000009601").unwrap_err();
        assert!(error.to_string().contains("header has"));
    }

    #[test]
    fn reads_multiple_sweep_tables_in_separate_records() {
        let mut bytes = Vec::new();
        append_f32_block(
            &mut bytes,
            &[1.0, 0.0, 10.0, 20.0, 1.0, 11.0, 21.0, END_MARKER_9601],
        );
        append_f32_block(
            &mut bytes,
            &[2.0, 2.0, 12.0, 22.0, 3.0, 13.0, 23.0, END_MARKER_9601],
        );

        let cursor = DataCursor::new(DataEncoding::Binary, PostVersion::V9601, 0);
        let tables = collect_tables(&bytes, cursor, real_sweep_layout(), 2, 0).unwrap();

        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0].sweep_value, Some(1.0));
        assert_eq!(tables[1].sweep_value, Some(2.0));
        assert_eq!(real(&tables[0], 0), [0.0, 1.0]);
        assert_eq!(real(&tables[1], 2), [22.0, 23.0]);
    }

    #[test]
    fn reads_sweep_tables_sharing_one_record() {
        let mut bytes = Vec::new();
        append_f32_block(
            &mut bytes,
            &[1.0, 0.0, 10.0, 20.0, END_MARKER_9601, 2.0, 5.0, 12.0, 22.0],
        );
        append_f32_block(&mut bytes, &[END_MARKER_9601]);

        let cursor = DataCursor::new(DataEncoding::Binary, PostVersion::V9601, 0);
        let tables = collect_tables(&bytes, cursor, real_sweep_layout(), 2, 0).unwrap();

        assert_eq!(tables.len(), 2);
        assert_eq!(real(&tables[1], 0), [5.0]);
        assert_eq!(tables[1].sweep_value, Some(2.0));
    }

    #[test]
    fn truncated_data_keeps_complete_rows() {
        let mut bytes = Vec::new();
        append_f32_block(&mut bytes, &[1.0, 0.0, 10.0, 20.0, 1.0, 11.0, 21.0]);
        append_f32_block(&mut bytes, &[2.0, 12.0, 22.0, END_MARKER_9601]);
        bytes.truncate(bytes.len() - 10);

        let cursor = DataCursor::new(DataEncoding::Binary, PostVersion::V9601, 0);
        let tables = collect_tables(&bytes, cursor, real_sweep_layout(), 2, 0).unwrap();

        assert_eq!(tables.len(), 1);
        assert_eq!(real(&tables[0], 1), [10.0, 11.0]);
    }

    #[test]
    fn complex_layout_reads_pairs() {
        let mut bytes = Vec::new();
        append_f32_block(&mut bytes, &[1.0, 2.0, 3.0, 4.0, END_MARKER_9601]);
        let layout = TableLayout {
            version: PostVersion::V9601,
            num_vectors: 3,
            num_complex_signals: 1,
            has_sweep: false,
        };

        let cursor = DataCursor::new(DataEncoding::Binary, PostVersion::V9601, 0);
        let tables = collect_tables(&bytes, cursor, layout, 1, 0).unwrap();

        let VectorData::Complex(values) = &tables[0].vectors[1] else {
            panic!("expected complex signal");
        };
        assert_eq!(values[0].re, 2.0);
        assert_eq!(values[0].im, 3.0);
        assert_eq!(real(&tables[0], 2), [4.0]);
    }
}
