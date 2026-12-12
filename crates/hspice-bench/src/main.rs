//! Benchmark driver for `hspice-core`.
//!
//! ```text
//! hspice-bench <command> <file> [--threads N] [--io auto|mmap|read] [--f64] [--no-cache]
//!               [--out PATH]
//!
//! commands:
//!   open      parse the header only
//!   read      read every signal
//!   stream    stream every signal in chunks of 100 000 rows
//!   stream1   stream the first signal only
//!   signal    read the first signal only
//!   window    read every signal within the middle 1% of the scale
//!   rows      exact row count from the record index
//!   convert   convert to `--out` (format from its extension)
//! ```
//!
//! Prints one line: command, seconds, throughput, and peak memory.

use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::time::Instant;

use hspice_core::{
    convert, Column, ConvertOptions, IoMode, OpenOptions, Precision, ReadOptions, SignalId,
    StreamOptions, Threads, WaveformFile,
};

struct Args {
    command: String,
    path: String,
    threads: Threads,
    io: IoMode,
    precision: Precision,
    no_cache: bool,
    out: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or("missing command")?;
    let path = args.next().ok_or("missing file")?;
    let mut parsed = Args {
        command,
        path,
        threads: Threads::Auto,
        io: IoMode::Auto,
        precision: Precision::Native,
        no_cache: false,
        out: None,
    };
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--threads" => {
                let count: usize = args
                    .next()
                    .ok_or("--threads needs a value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
                parsed.threads =
                    Threads::Fixed(NonZeroUsize::new(count).ok_or("--threads must be positive")?);
            }
            "--io" => {
                parsed.io = match args.next().as_deref() {
                    Some("auto") => IoMode::Auto,
                    Some("mmap") => IoMode::Mmap,
                    Some("read") => IoMode::Read,
                    other => return Err(format!("unknown --io {other:?}")),
                };
            }
            "--f64" => parsed.precision = Precision::F64,
            "--no-cache" => parsed.no_cache = true,
            "--out" => parsed.out = Some(args.next().ok_or("--out needs a path")?),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(parsed)
}

/// Peak resident memory of this process in MB, where the OS reports it.
#[cfg(unix)]
fn peak_rss() -> String {
    // SAFETY: `rusage` is a plain C struct of integers, for which all-zero
    // bytes are a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer refers to a live, writable `rusage`, which is all
    // getrusage writes to. On failure the struct stays zeroed.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) };
    let max = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    // macOS reports bytes, other Unix systems kilobytes.
    let bytes = if cfg!(target_os = "macos") {
        max
    } else {
        max * 1024
    };
    (bytes >> 20).to_string()
}

#[cfg(not(unix))]
fn peak_rss() -> String {
    "n/a".to_owned()
}

/// `bytes` in GB, for throughput reports.
#[expect(
    clippy::cast_precision_loss,
    reason = "throughput is printed with two decimals; f64 is exact to 2^53 bytes"
)]
fn gigabytes(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

/// Touches a column so the optimizer cannot drop the work.
fn sample(column: &Column) -> f64 {
    (0..column.len())
        .step_by(4096)
        .map(|row| column.get(row).map_or(0.0, |(re, _)| re))
        .sum()
}

fn run(args: &Args) -> hspice_core::Result<String> {
    if args.command == "convert" {
        let out = args
            .out
            .as_deref()
            .ok_or_else(|| hspice_core::Error::Unsupported {
                feature: "convert without --out".into(),
            })?;
        convert(&args.path, out, &ConvertOptions::new())?;
        let bytes = std::fs::metadata(out).map_or(0, |meta| meta.len());
        return Ok(format!("wrote={bytes}"));
    }
    let file = WaveformFile::open_with(&args.path, &OpenOptions::new().io(args.io))?;
    let metadata = file.metadata().clone();
    let first = metadata
        .signals()
        .first()
        .map(|signal| signal.name.clone())
        .unwrap_or_default();
    let read = ReadOptions::new()
        .threads(args.threads)
        .precision(args.precision)
        .no_cache(args.no_cache);
    let stream = StreamOptions::new()
        .precision(args.precision)
        .no_cache(args.no_cache);
    Ok(match args.command.as_str() {
        "open" => format!("columns={}", metadata.column_count()),
        "rows" => format!("rows={:?}", file.row_count(0)),
        "read" | "signal" => {
            let options = if args.command == "signal" {
                read.signals([first])
            } else {
                read
            };
            let waveform = file.read(&options)?;
            let check: f64 = waveform
                .tables()
                .iter()
                .flat_map(|table| table.columns().map(|(_, column)| sample(column)))
                .sum();
            format!("rows={} check={check:e}", waveform.len())
        }
        "window" => {
            let total = file
                .row_count(0)
                .ok_or_else(|| hspice_core::Error::Unsupported {
                    feature: "window benchmark without a record index".into(),
                })?;
            let probe = file.read(
                &ReadOptions::new()
                    .signals(Vec::<String>::new())
                    .rows(total / 2..total / 2 + total / 100 + 1),
            )?;
            let scale = probe
                .tables()
                .first()
                .and_then(|table| table.scale())
                .and_then(Column::to_f64)
                .unwrap_or_default();
            let (Some(&low), Some(&high)) = (scale.first(), scale.last()) else {
                return Err(hspice_core::Error::Unsupported {
                    feature: "window benchmark of an empty file".into(),
                });
            };
            let waveform = file.read(&read.scale_range(low..=high))?;
            format!("rows={} window={low:e}..{high:e}", waveform.len())
        }
        "stream" | "stream1" => {
            let options = if args.command == "stream1" {
                stream.signals([first])
            } else {
                stream
            };
            let mut chunks = file.stream(&options)?;
            let mut chunk = chunks.empty_chunk();
            let (mut rows, mut count, mut check) = (0, 0, 0.0);
            while chunks.next_into(&mut chunk)? {
                rows += chunk.len();
                count += 1;
                check += chunk.column(SignalId::from_index(1)).map_or(0.0, sample);
            }
            format!("rows={rows} chunks={count} check={check:e}")
        }
        other => {
            return Err(hspice_core::Error::Unsupported {
                feature: format!("bench command {other}"),
            })
        }
    })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("error: {error}\nusage: hspice-bench <open|read|stream|stream1|signal|window|rows|convert> <file> [--threads N] [--io auto|mmap|read] [--f64] [--no-cache] [--out PATH]");
            return ExitCode::from(2);
        }
    };
    let started = Instant::now();
    match run(&args) {
        Ok(summary) => {
            let seconds = started.elapsed().as_secs_f64();
            let bytes = std::fs::metadata(&args.path).map_or(0, |m| m.len());
            println!(
                "{} {:.3}s {:.2} GB/s peak_rss={} MB {summary}",
                args.command,
                seconds,
                gigabytes(bytes) / seconds,
                peak_rss()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
