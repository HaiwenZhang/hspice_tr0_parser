//! # Waveform File Reader - Core Library
//!
//! A high-performance library for reading SPICE waveform files.
//!
//! ## Supported Formats
//!
//! - HSPICE binary (.tr0, .ac0, .sw0)
//! - HSPICE ASCII post format (`.OPTION POST=2`)
//! - SPICE3/ngspice raw (binary and ASCII)
//!
//! ## Features
//!
//! - Memory-mapped file I/O for efficient large file handling
//! - Support for 9601 (float32), 2001 (float64), and 2013 (mixed precision)
//!   formats
//! - Streaming reader for processing very large files
//! - Bidirectional conversion between HSPICE and SPICE3 raw formats
//! - Structured logging via `tracing` for diagnostics
//!
//! ## Quick Start
//!
//! ```rust,no_run
//! use hspice_core::{read, VectorData};
//!
//! let result = read("simulation.tr0").unwrap();
//! println!("Title: {}", result.title);
//! println!("Analysis: {:?}", result.analysis);
//!
//! // Access by name
//! if let Some(time) = result.get("TIME") {
//!     println!("Time points: {}", time.len());
//! }
//!
//! // Access by index (faster)
//! for (i, var) in result.variables.iter().enumerate() {
//!     println!("{}: {:?}", var.name, var.var_type);
//! }
//! ```
//!
//! ## Streaming for Large Files
//!
//! ```rust,no_run
//! use hspice_core::read_stream;
//!
//! let reader = read_stream("large_file.tr0").unwrap();
//! for chunk in reader {
//!     let chunk = chunk.unwrap();
//!     println!("Chunk {}: {:?}", chunk.chunk_index, chunk.time_range);
//! }
//! ```
//!
//! ## Enabling Logging
//!
//! This library uses `tracing` for structured logging. To see log output,
//! initialize a tracing subscriber in your application:
//!
//! ```rust,ignore
//! // Add tracing-subscriber to your Cargo.toml
//! tracing_subscriber::fmt::init();
//!
//! // Now library logs will be visible
//! let result = hspice_core::read("simulation.tr0").unwrap();
//! ```

mod ascii;
mod block_reader;
mod data_builder;
mod data_source;
mod hspice_writer;
mod parser;
mod raw_parser;
mod reader;
mod stream;
mod types;
mod writer;

// Re-export public types
pub use types::{
    // Core result types
    AnalysisType,
    DataTable,
    // Endianness
    Endian,
    // Aliases for compatibility
    HspiceError,
    HspiceResult,
    PostVersion,
    // Error types
    Result,
    VarType,
    Variable,
    VectorData,
    WaveformError,
    WaveformResult,
    // Constants
    COMPLEX_VAR,
    END_MARKER_2001,
    END_MARKER_9601,
    FREQUENCY_TYPE,
    REAL_VAR,
};

// Re-export streaming types
pub use stream::{
    read_stream, read_stream_chunked, read_stream_signals, DataChunk, HspiceStreamReader,
    StreamMetadata, DEFAULT_CHUNK_SIZE,
};

// Re-export writers
pub use hspice_writer::write_hspice;
pub use writer::write_spice3_raw;

// ============================================================================
// Public API Functions
// ============================================================================

/// Read a waveform file.
///
/// # Arguments
/// * `filename` - Path to the waveform file (.tr0, .ac0, .sw0)
///
/// # Returns
/// * `Ok(WaveformResult)` - Parsed simulation data
/// * `Err(WaveformError)` - If file cannot be read or parsed
///
/// # Example
/// ```rust,no_run
/// let result = hspice_core::read("simulation.tr0").unwrap();
/// println!("Title: {}", result.title);
/// println!("Scale: {}", result.scale_name());
///
/// // Access signal by name
/// if let Some(vout) = result.get("v(out") {
///     println!("v(out: {} points", vout.len());
/// }
/// ```
pub fn read(filename: &str) -> Result<WaveformResult> {
    parser::hspice_read_impl(filename)
}

/// Reads an HSPICE waveform from an in-memory byte slice.
///
/// `filename_hint` is used only to infer the analysis type when the scale name
/// is not conclusive.
///
/// # Errors
///
/// Returns [`WaveformError`] when the bytes do not contain a supported HSPICE
/// binary waveform.
pub fn read_bytes(data: &[u8], filename_hint: &str) -> Result<WaveformResult> {
    parser::hspice_read_bytes_impl(data, filename_hint)
}

/// Read a waveform file with debug output.
///
/// # Deprecated
/// This function is deprecated. Use `read()` with a tracing subscriber instead.
///
/// # Arguments
/// * `filename` - Path to the waveform file
/// * `debug` - Debug level (ignored, use tracing levels instead)
#[deprecated(since = "1.4.0", note = "Use read() with tracing subscriber instead")]
pub fn read_debug(filename: &str, _debug: i32) -> Result<WaveformResult> {
    parser::hspice_read_impl(filename)
}

/// Convert an HSPICE binary file to SPICE3 raw format.
///
/// # Arguments
/// * `input_path` - Path to the input HSPICE file
/// * `output_path` - Path for the output SPICE3 .raw file
///
/// # Returns
/// * `Ok(())` - Conversion successful
/// * `Err(WaveformError)` - If conversion fails
pub fn read_and_convert(input_path: &str, output_path: &str) -> Result<()> {
    writer::hspice_to_raw_impl(input_path, output_path)
}

/// Converts a SPICE3/ngspice raw file to HSPICE binary format.
///
/// `V9601` is the most broadly compatible output format. Use `V2001` when
/// preserving `f64` precision is more important than compatibility with older
/// tools.
///
/// # Errors
///
/// Returns an error if the raw file is malformed, its analysis cannot be
/// represented by HSPICE, or the output cannot be written.
pub fn convert_raw_to_hspice(
    input_path: &str,
    output_path: &str,
    post_version: PostVersion,
) -> Result<()> {
    let result = read_raw(input_path)?;
    write_hspice(&result, output_path, post_version)
}

/// Convert an HSPICE binary file to SPICE3 raw format with debug output.
///
/// # Deprecated
/// This function is deprecated. Use `read_and_convert()` with a tracing subscriber instead.
#[deprecated(
    since = "1.4.0",
    note = "Use read_and_convert() with tracing subscriber instead"
)]
pub fn read_and_convert_debug(input_path: &str, output_path: &str, _debug: i32) -> Result<()> {
    writer::hspice_to_raw_impl(input_path, output_path)
}

// Re-export header parsing for advanced use
pub use parser::{parse_header_only, HeaderMetadata};

// Re-export SPICE3 raw file reader.
#[expect(
    deprecated,
    reason = "the deprecated symbol remains exported for source compatibility"
)]
pub use raw_parser::read_raw_debug;
pub use raw_parser::{read_raw, read_raw_bytes};
