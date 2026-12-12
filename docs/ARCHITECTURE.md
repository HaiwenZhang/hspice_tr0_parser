# Architecture

## 1. Crates

```mermaid
graph TB
    Core["hspice-core<br/>formats, decoding, I/O, writers"]
    Python["hspice-python<br/>PyO3 + NumPy (hspice_tr0_parser._core)"] --> Core
    FFI["hspice-ffi<br/>C ABI (hspice_*)"] --> Core
    WASM["hspice-wasm<br/>wasm-bindgen"] --> Core
    CLI["hspice-cli"] --> Core
    Bench["hspice-bench<br/>(not published)"] --> Core
    FFI --> Native["C, C++, Go (cgo), Java (JNA)"]
```

| Crate | Public surface |
|---|---|
| `hspice-core` | `WaveformFile` (`open`, `from_bytes`, `read`, `stream`), `Metadata`, `Waveform`/`Table`/`Column`/`Chunk`, `write_hspice`, `write_spice3`, `convert`, `Error` |
| `hspice-python` | `open`, `from_bytes`, `read`, `convert`, `WaveformFile`, `Waveform`, `Table`, `Chunk`, exception classes |
| `hspice-ffi` | `hspice_open`, `hspice_read_f64/f32/c64`, `hspice_stream_*`, `hspice_find_rows`, `hspice_convert`, … ([header](../include/hspice_tr0_parser.h)) |
| `hspice-wasm` | `WaveformFile.fromBytes`, `signal`, `names`, … |
| `hspice-cli` | `info`, `read`, `stream`, `scan`, `export`, `convert` |
| `hspice-bench` | Benchmark driver used by `scripts/bench.sh` |

## 2. Core modules

```text
hspice-core/src/
├── lib.rs            public exports, read(), open()
├── error.rs          Error
├── model.rs          Metadata, Signal, SignalId, Column, Table, Waveform, Chunk, enums
├── source.rs         Source (mmap | bytes | file), IoMode, SeqReader, Prefetcher
├── file.rs           WaveformFile, ReadOptions, StreamOptions, ChunkReader, feeders
├── hspice/
│   ├── header.rs     HSPICE header (binary records or ASCII), type codes, sweep
│   ├── records.rs    Fortran record framing, byte-order lock, RecordScanner
│   ├── ascii.rs      POST=2 fixed-width values
│   └── index.rs      RecordIndex: logical byte offset → file position
├── spice3.rs         raw header and plots (binary and ASCII)
├── decode/
│   ├── layout.rs     RowLayout (field offsets and types), ColumnPlan, column kernels
│   ├── machine.rs    table state machines (binary bytes, or ASCII values)
│   └── collect.rs    Collector (blocked decode), ParallelCollector (column groups)
└── write.rs          HSPICE and SPICE3 writers, streaming convert
```

## 3. Reading pipeline

```mermaid
flowchart LR
    Open["open()<br/>sniff format, parse header"] --> Plan["ColumnPlan<br/>selected columns × precision"]
    Plan --> Window["window planning<br/>RecordIndex binary search"]
    Window --> Feed["feeder<br/>records / raw bytes / ASCII values"]
    Feed --> SM["state machine<br/>sweep, rows, end markers, filters"]
    SM --> Sink{"sink"}
    Sink --> Col["Collector → Waveform / Chunk"]
    Sink --> Par["ParallelCollector → Waveform"]
```

1. **Open.** The format is sniffed from the first bytes. HSPICE headers are parsed from their records (or text). Type codes give the analysis and the signal kinds. A header with fewer names than vectors is an error. SPICE3 plots are listed, and later plots with the same variables become tables. Nothing else is read.
2. **Row layout.** A `RowLayout` describes one row: byte offsets, `f32` or `f64` per field, complex pairs, the leading sweep value, and the end marker. Every format reduces to a layout. 9601 is all `f32`, 2001 is all `f64`, 2013 has an `f64` scale with `f32` signals, and raw is `f64` or complex `f64` (the scale's imaginary part is dropped).
3. **Column plan.** The selected columns and the output types. `Precision::Native` keeps each field's stored type, and `F64` widens. Columns that are not selected are never decoded.
4. **Window planning.** For single-table binary data, `RecordIndex` maps logical data offsets to file positions in O(log segments). HSPICE writes 8192-byte payloads with about ten irregular records per file, so the index is a few dozen segments, built by galloping over records and verified by sampling. A row window, or a scale window on an ascending scale, is found by binary search on the scale, and the scan starts at the first row's record.
5. **Feeding.** The record scanner checks each record's framing and passes payloads on without copying. Raw binary data is fed in 1 MB runs. ASCII data is parsed to values.
6. **State machine.** Splits the data stream into tables (sweep value, rows, end marker), carries rows that span records, applies row and scale filters, and stops as soon as the selection is complete.
7. **Collecting.** Rows are staged into a block of about 256 KB and decoded column by column with tight `chunks_exact` loops. This is 5–7× faster than scattering each value into its own vector. `ParallelCollector` gives each worker thread a group of columns and shares staged blocks through `Arc`, so output order is preserved without merging rows.

## 4. I/O

| Mode | When | How |
|---|---|---|
| `Mmap` | `IoMode::Auto` for files under 256 MB, and explicit `Mmap` | Zero-copy slices. Sequential reads call `madvise(WILLNEED)` 32 MB ahead |
| `Read` | `Auto` for larger files | A background thread `pread`s 8 MB blocks two ahead of the decoder. Pages are not mapped into the process, so RSS stays at the working set. `no_cache` sets `F_NOCACHE` (macOS) or `POSIX_FADV_DONTNEED` (Linux) |
| `Bytes` | `from_bytes`, ASCII inputs | In memory |

## 5. Data model invariants

- Column 0 is the scale and is always real.
- Every table has one entry per metadata column (`None` when the column was not selected). All selected columns of a table have the same length.
- The header names exactly as many columns as the data has.
- When the metadata names a sweep, every table has a sweep value.

`Waveform::new` checks these invariants for waveforms built by users before they are written.

## 6. Writing

`write_hspice` reproduces HSPICE's layout: fixed-width header fields, type codes, names starting on an 8-byte boundary in 16-byte slots, and 8192-byte records for 9601 and 2001. 2013 data uses whole-row records with a separate end-marker record. The output matches the HSPICE files in `example/` byte for byte. `write_spice3` writes one binary plot per table. `convert` streams `ChunkReader` output into either writer and patches the raw point count when the stream ends. All writers write to `<path>.partial` and rename the file on success.

## 7. Testing

See [HOWTOTEST.md](HOWTOTEST.md). The central check is a set of golden checksums: per-column FNV-1a hashes of every decoded value, produced by the 1.x reader. They are compared for every read mode (sequential, parallel, `F64`, streamed at several chunk sizes, and from bytes).
