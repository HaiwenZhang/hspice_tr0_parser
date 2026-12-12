# Rust API (`hspice-core`)

```toml
[dependencies]
hspice-core = { git = "https://github.com/HaiwenZhang/hspice_tr0_parser" }
```

## Overview

| Item | Purpose |
|---|---|
| `WaveformFile` | An open file. `open`, `open_with`, and `from_bytes` parse only the header |
| `Metadata` | Title, date, analysis, format, columns (`Signal`), and sweep name |
| `ReadOptions` → `Waveform` | Decode a selection into memory |
| `StreamOptions` → `ChunkReader` | Decode a selection chunk by chunk, with bounded memory |
| `Waveform` → `Table` → `Column` | Decoded data. `Column` is `F32`, `F64`, `C32`, or `C64` |
| `write_hspice`, `write_spice3`, `convert` | Writers and streaming conversion |
| `Error` | Structured, `#[non_exhaustive]` error type |

Column 0 of every file is the **scale** (time, frequency, or the swept variable). It is always real. The signals follow it. `SignalId` indexes the columns, and `SignalId::SCALE` is column 0.

## Opening

```rust
use hspice_core::{IoMode, OpenOptions, WaveformFile};

let file = WaveformFile::open("sim.tr0")?;                 // detects HSPICE binary/ASCII or SPICE3 raw
let file = WaveformFile::open_with("sim.tr0", &OpenOptions::new().io(IoMode::Read))?;
let file = WaveformFile::from_bytes(std::fs::read("sim.raw")?)?;

let metadata = file.metadata();
println!("{} {} {}", metadata.title(), metadata.analysis(), file.format());
for signal in metadata.signals() {
    println!("{} {} complex={}", signal.name, signal.kind, signal.complex);
}
println!("tables={} rows={:?}", file.table_count(), file.row_count(0));
```

`IoMode::Auto` (the default) memory-maps files under 256 MB. Larger files are read sequentially by a background prefetch thread, so the page cache does not inflate the process RSS. `row_count` is exact and needs no decoding for binary SPICE3 plots and for single-table HSPICE binary files. The HSPICE case uses a record index built on first use, which takes about 0.1 s for a 20 GB file. It returns `None` in other cases.

## Names

```rust
let id = file.resolve("v(out)")?;   // exact match, then ignoring case and a trailing ')'
let ids = file.metadata().resolve_all(["v(out)", "i(vdd)"])?;
```

HSPICE writes `v(out)` as `v(out`. Both spellings resolve. An ambiguous lenient match is an error.

## Reading

```rust
use std::num::NonZeroUsize;
use hspice_core::{Precision, ReadOptions, Threads};

let waveform = file.read(&ReadOptions::new())?;            // everything, native precision

let window = file.read(
    &ReadOptions::new()
        .signals(["v(out)", "v(in)"])      // the scale is always included
        .scale_range(1e-9..=2e-9)          // or .rows(a..b)
        .table(0)                          // or .tables(0..3)
        .precision(Precision::F64)         // default Precision::Native
        .threads(Threads::Fixed(NonZeroUsize::new(4).unwrap()))   // default Threads::Auto
        .strict(true),                     // fail on truncated data
)?;

for table in window.tables() {
    let scale = table.scale().unwrap().to_f64().unwrap();   // Cow<[f64]>
    let out = table.column(id).unwrap();
    match out {
        hspice_core::Column::F32(values) => { /* &Vec<f32>, no copy */ }
        hspice_core::Column::F64(values) => { /* &Vec<f64> */ }
        complex => { let values = complex.to_c64(); /* Cow<[Complex64]> */ }
    }
    println!("sweep={:?} rows={}", table.sweep_value(), table.len());
}
let first_table_out = waveform.get("v(out)");
```

- **Native precision.** 9601 data is `f32` and 2001 data is `f64`. In 2013 data the scale is `f64` and the signals are `f32`. ASCII and SPICE3 data are `f64`. AC signals are complex (`C32`/`C64`).
- **Windows.** For single-table binary files with an ascending scale (transient and AC), `scale_range` and `rows` binary-search the record index and decode only the window. Other files are scanned, and decoding stops once the window has passed.
- **Threads.** `Threads::Auto` decodes binary input of 64 MB or more on several threads. It uses up to one thread per two selected columns, at most 8.
- **Truncation.** By default, data that ends inside a table keeps its complete rows and logs a warning. `strict(true)` returns `Error::Truncated` instead.

## Streaming

```rust
use hspice_core::StreamOptions;

let mut chunks = file.stream(&StreamOptions::new().signals(["v(out)"]).chunk_rows(100_000))?;

// Iterator form
for chunk in file.stream(&StreamOptions::new())? {
    let chunk = chunk?;
    println!("table {} rows {}..{}", chunk.table(), chunk.first_row(), chunk.first_row() + chunk.len() as u64);
}

// Buffer-reusing form
let mut chunk = chunks.empty_chunk();
while chunks.next_into(&mut chunk)? {
    let out = chunk.get("v(out)").unwrap();
    let (t0, t1) = chunk.scale_range().unwrap();
}
```

Each chunk holds exactly `chunk_rows` rows, except the last chunk of each table. A chunk never spans two tables. Stream options accept the same selections as read options, except `threads`. See [STREAMING_API.md](../STREAMING_API.md).

## Writing and converting

```rust
use hspice_core::{convert, write_hspice, write_spice3, ConvertOptions, PostVersion};

write_hspice(&waveform, "out.tr0", PostVersion::V9601)?;   // .trN / .acN / .swN must match the analysis
write_spice3(&waveform, "out.raw")?;                       // one plot per table
convert("big.tr0", "big.raw", &ConvertOptions::new())?;    // streams; memory does not depend on file size
convert("in.raw", "out.tr0", &ConvertOptions::new().version(PostVersion::V2001))?;
```

Writers stage output in `<path>.partial` and rename it on success. `write_hspice_to` and `write_spice3_to` accept any `io::Write`. The HSPICE writer reproduces the HSPICE reference files in `example/` byte for byte.

Build waveforms in memory with `Metadata::new(title, analysis, signals)`, then `Table::new(sweep, columns)`, then `Waveform::new(metadata, tables)`. The last step checks the invariants: one column per signal, equal lengths, a real scale, and sweep values when a sweep is named.

## Errors

```rust
use hspice_core::Error;

match file.read(&options) {
    Err(Error::SignalNotFound { name }) => eprintln!("no signal {name}"),
    Err(Error::Truncated { table, complete_rows, .. }) => eprintln!("table {table} ends after {complete_rows} rows"),
    Err(error) => eprintln!("{error}"),
    Ok(waveform) => { /* ... */ }
}
```

| Variant | Meaning |
|---|---|
| `Io { path, source }` | The operating system reported a failure |
| `UnknownFormat` | Neither HSPICE nor SPICE3 |
| `InvalidHeader { field, detail }` | A header field is missing or malformed, including too few signal names |
| `Truncated { offset, table, complete_rows }` | Data ends inside a table (strict mode only) |
| `Corrupt { offset, detail }` | Record framing is inconsistent |
| `Unsupported { feature }` | For example, multi-dimensional sweeps |
| `SignalNotFound { name }` | No column matches |
| `InvalidArgument { detail }` | For example, an out-of-range table or an inverted window |
| `Inconsistent { detail }` | A waveform passed to a writer breaks an invariant |

## Logging

The library logs through `tracing`. Recovered truncation, ignored plots, and record-count mismatches are logged at `warn`. Install a subscriber to see them:

```rust
tracing_subscriber::fmt().with_env_filter("hspice_core=info").init();
```
