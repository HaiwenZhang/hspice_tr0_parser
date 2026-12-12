//! # hspice-core
//!
//! Fast reader and writer for SPICE waveform files:
//!
//! - HSPICE binary post files (`.trN`, `.acN`, `.swN`) in the 9601, 2001,
//!   and 2013 formats, including sweeps and AC data;
//! - HSPICE ASCII post files (`.OPTION POST=2`);
//! - SPICE3/ngspice raw files, binary and ASCII, with one or more plots.
//!
//! ## Reading
//!
//! ```rust,no_run
//! use hspice_core::{ReadOptions, WaveformFile};
//!
//! # fn main() -> hspice_core::Result<()> {
//! let file = WaveformFile::open("simulation.tr0")?;
//! println!("{} signals", file.metadata().signals().len());
//!
//! // Everything, at the file's own precision.
//! let waveform = file.read(&ReadOptions::new())?;
//! let out = waveform.get("v(out)").and_then(|column| column.to_f64());
//!
//! // Only two signals within a time window.
//! let window = file.read(
//!     &ReadOptions::new()
//!         .signals(["v(out)", "v(in)"])
//!         .scale_range(1e-9..=2e-9),
//! )?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Streaming
//!
//! Streaming keeps memory bounded by the chunk size:
//!
//! ```rust,no_run
//! use hspice_core::{StreamOptions, WaveformFile};
//!
//! # fn main() -> hspice_core::Result<()> {
//! let file = WaveformFile::open("large.tr0")?;
//! let mut chunks = file.stream(&StreamOptions::new().signals(["v(out)"]).chunk_rows(1 << 16))?;
//! let mut chunk = chunks.empty_chunk();
//! while chunks.next_into(&mut chunk)? {
//!     println!("table {} rows {}..", chunk.table(), chunk.first_row());
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Logging
//!
//! Diagnostics (recovered data, ignored plots) are reported through
//! [`tracing`]; install a subscriber to see them.

mod decode;
mod encode;
mod error;
mod file;
mod hspice;
mod model;
mod num;
mod parallel;
mod source;
mod spice3;
mod write;

use std::path::Path;

pub use decode::layout::Precision;
pub use error::{Error, Result};
pub use file::{
    ChunkReader, OpenOptions, ReadOptions, StreamOptions, Threads, WaveformFile, DEFAULT_CHUNK_ROWS,
};
pub use model::{
    Analysis, Chunk, Column, Complex32, Complex64, DType, Encoding, Format, Metadata, PostVersion,
    Signal, SignalId, SignalKind, Table, Waveform,
};
pub use source::IoMode;
pub use write::{
    convert, write_hspice, write_hspice_to, write_spice3, write_spice3_to, ConvertOptions,
};

/// Opens a waveform file; shorthand for [`WaveformFile::open`].
///
/// # Errors
///
/// See [`WaveformFile::open`].
pub fn open(path: impl AsRef<Path>) -> Result<WaveformFile> {
    WaveformFile::open(path)
}

/// Reads a whole waveform file at native precision.
///
/// # Errors
///
/// See [`WaveformFile::open`] and [`WaveformFile::read`].
pub fn read(path: impl AsRef<Path>) -> Result<Waveform> {
    WaveformFile::open(path)?.read(&ReadOptions::new())
}
