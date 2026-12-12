//! Error type shared by every reader and writer.

use std::io;
use std::path::PathBuf;

/// Errors returned by `hspice-core`.
///
/// The enum is `#[non_exhaustive]`: match the variants you handle and keep a
/// wildcard arm for the rest.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The operating system reported an I/O failure.
    #[error("I/O error{}: {source}", path_suffix(.path.as_ref()))]
    Io {
        /// File involved, when known.
        path: Option<PathBuf>,
        /// Underlying error.
        #[source]
        source: io::Error,
    },

    /// The data is neither HSPICE (binary or ASCII) nor SPICE3 raw.
    #[error("unrecognized waveform format")]
    UnknownFormat,

    /// A header field is missing or malformed.
    #[error("invalid header field `{field}`: {detail}")]
    InvalidHeader {
        /// Name of the offending field.
        field: &'static str,
        /// Human-readable explanation.
        detail: String,
    },

    /// The data ends inside a table. Returned only when
    /// [`ReadOptions::strict`](crate::ReadOptions::strict) is set; otherwise
    /// complete rows are kept and a warning is logged.
    #[error("data ends at byte {offset} inside table {table} after {complete_rows} complete rows")]
    Truncated {
        /// Byte offset where the data ended.
        offset: u64,
        /// Table that was being read.
        table: usize,
        /// Rows of that table that were complete.
        complete_rows: u64,
    },

    /// Record framing or values are inconsistent.
    #[error("corrupt data at byte {offset}: {detail}")]
    Corrupt {
        /// Byte offset of the problem.
        offset: u64,
        /// Human-readable explanation.
        detail: String,
    },

    /// The file uses a feature this library does not implement.
    #[error("unsupported: {feature}")]
    Unsupported {
        /// Description of the feature.
        feature: String,
    },

    /// No signal matches the requested name.
    #[error("signal not found: {name}")]
    SignalNotFound {
        /// Name as requested.
        name: String,
    },

    /// An argument is out of range or contradictory.
    #[error("invalid argument: {detail}")]
    InvalidArgument {
        /// Human-readable explanation.
        detail: String,
    },

    /// A waveform passed to a writer violates its invariants.
    #[error("inconsistent waveform: {detail}")]
    Inconsistent {
        /// Human-readable explanation.
        detail: String,
    },

    /// An internal invariant was broken. This is a bug in `hspice-core`;
    /// please report it with the input file if possible.
    #[error("internal error: {detail} (please report this bug)")]
    Internal {
        /// Which invariant failed.
        detail: &'static str,
    },
}

fn path_suffix(path: Option<&PathBuf>) -> String {
    path.map(|path| format!(" ({})", path.display()))
        .unwrap_or_default()
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::Io { path: None, source }
    }
}

impl Error {
    pub(crate) fn io_at(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }

    pub(crate) fn header(field: &'static str, detail: impl Into<String>) -> Self {
        Self::InvalidHeader {
            field,
            detail: detail.into(),
        }
    }

    pub(crate) fn corrupt(offset: u64, detail: impl Into<String>) -> Self {
        Self::Corrupt {
            offset,
            detail: detail.into(),
        }
    }

    pub(crate) fn argument(detail: impl Into<String>) -> Self {
        Self::InvalidArgument {
            detail: detail.into(),
        }
    }

    pub(crate) fn inconsistent(detail: impl Into<String>) -> Self {
        Self::Inconsistent {
            detail: detail.into(),
        }
    }
}

/// Result type used throughout `hspice-core`.
pub type Result<T, E = Error> = std::result::Result<T, E>;
