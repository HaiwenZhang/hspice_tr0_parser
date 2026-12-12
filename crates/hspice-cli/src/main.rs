//! `hspice-cli`: command-line access to `hspice-core`.

mod commands;
mod float;

use std::num::NonZeroUsize;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use hspice_core::{Precision, ReadOptions, StreamOptions, Threads};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "hspice-cli", version, about = "HSPICE / SPICE3 waveform tool")]
struct Cli {
    /// Log level (trace, debug, info, warn, error).
    #[arg(long, global = true, default_value = "warn")]
    log_level: String,

    #[command(subcommand)]
    command: Command,
}

/// Which part of the data to read.
#[derive(Args, Debug, Clone, Default)]
pub(crate) struct Selection {
    /// Signal to read (repeat for several). Default: all.
    #[arg(long = "signal", short = 's')]
    pub(crate) signals: Vec<String>,
    /// Keep rows whose scale value is at least this.
    #[arg(long)]
    pub(crate) t0: Option<f64>,
    /// Keep rows whose scale value is at most this.
    #[arg(long)]
    pub(crate) t1: Option<f64>,
    /// Only this table (sweep point).
    #[arg(long)]
    pub(crate) table: Option<usize>,
    /// Fail on truncated data instead of keeping complete rows.
    #[arg(long)]
    pub(crate) strict: bool,
}

impl Selection {
    fn scale_range(&self) -> Option<std::ops::RangeInclusive<f64>> {
        match (self.t0, self.t1) {
            (None, None) => None,
            (t0, t1) => Some(t0.unwrap_or(f64::NEG_INFINITY)..=t1.unwrap_or(f64::INFINITY)),
        }
    }

    pub(crate) fn read_options(&self) -> ReadOptions {
        let mut options = ReadOptions::new().strict(self.strict);
        if !self.signals.is_empty() {
            options = options.signals(self.signals.clone());
        }
        if let Some(range) = self.scale_range() {
            options = options.scale_range(range);
        }
        if let Some(table) = self.table {
            options = options.table(table);
        }
        options
    }

    pub(crate) fn stream_options(&self) -> StreamOptions {
        let mut options = StreamOptions::new().strict(self.strict);
        if !self.signals.is_empty() {
            options = options.signals(self.signals.clone());
        }
        if let Some(range) = self.scale_range() {
            options = options.scale_range(range);
        }
        if let Some(table) = self.table {
            options = options.table(table);
        }
        options
    }
}

#[derive(Subcommand)]
enum Command {
    /// Print the header: format, analysis, sweep, rows, and signals.
    Info {
        /// Waveform file (.trN, .acN, .swN, or .raw).
        file: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },

    /// Read data and print a summary, or values with --values.
    Read {
        /// Waveform file.
        file: String,
        #[command(flatten)]
        selection: Selection,
        /// Print the selected values as columns instead of a summary.
        #[arg(long)]
        values: bool,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
        /// Decoding threads (default: automatic).
        #[arg(long)]
        threads: Option<NonZeroUsize>,
        /// Widen values to 64-bit.
        #[arg(long)]
        f64: bool,
    },

    /// Convert between HSPICE and SPICE3 raw; the output extension selects
    /// the format. Streams, so memory use does not grow with file size.
    Convert {
        /// Input waveform file.
        input: String,
        /// Output path: .raw, or .trN/.acN/.swN.
        output: String,
        /// HSPICE output format.
        #[arg(long, value_enum, default_value_t = PostVersionArg::V9601)]
        post_version: PostVersionArg,
    },

    /// Stream data as JSON Lines, one chunk per line.
    Stream {
        /// Waveform file.
        file: String,
        #[command(flatten)]
        selection: Selection,
        /// Rows per chunk.
        #[arg(long, default_value_t = 10_000)]
        chunk_rows: usize,
    },

    /// Decode a whole file with bounded memory and print a checksum.
    Scan {
        /// Waveform file.
        file: String,
        /// Rows per chunk.
        #[arg(long, default_value_t = 100_000)]
        chunk_rows: usize,
    },

    /// Export data as CSV (streamed).
    Export {
        /// Waveform file.
        file: String,
        #[command(flatten)]
        selection: Selection,
        /// Output path (default: stdout).
        #[arg(long, short)]
        output: Option<String>,
        /// Field delimiter.
        #[arg(long, default_value_t = ',')]
        delimiter: char,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum PostVersionArg {
    /// 32-bit values; widest compatibility.
    #[value(name = "9601")]
    V9601,
    /// 64-bit values.
    #[value(name = "2001")]
    V2001,
    /// 64-bit scale, 32-bit signals.
    #[value(name = "2013")]
    V2013,
}

impl From<PostVersionArg> for hspice_core::PostVersion {
    fn from(value: PostVersionArg) -> Self {
        match value {
            PostVersionArg::V9601 => Self::V9601,
            PostVersionArg::V2001 => Self::V2001,
            PostVersionArg::V2013 => Self::V2013,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let filter = EnvFilter::try_new(&cli.log_level).unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    let result = match cli.command {
        Command::Info { file, json } => commands::info(&file, json),
        Command::Read {
            file,
            selection,
            values,
            json,
            threads,
            f64,
        } => {
            let mut options = selection
                .read_options()
                .threads(threads.map_or(Threads::Auto, Threads::Fixed));
            if f64 {
                options = options.precision(Precision::F64);
            }
            commands::read(&file, &options, values, json)
        }
        Command::Convert {
            input,
            output,
            post_version,
        } => commands::convert(&input, &output, post_version.into()),
        Command::Stream {
            file,
            selection,
            chunk_rows,
        } => commands::stream(&file, &selection.stream_options().chunk_rows(chunk_rows)),
        Command::Scan { file, chunk_rows } => commands::scan(&file, chunk_rows),
        Command::Export {
            file,
            selection,
            output,
            delimiter,
        } => commands::export(
            &file,
            &selection.stream_options(),
            output.as_deref(),
            delimiter,
        ),
    };

    match result {
        // A closed pipe (e.g. `| head`) is a normal way to stop reading.
        Ok(()) | Err(commands::CliError::BrokenPipe) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
