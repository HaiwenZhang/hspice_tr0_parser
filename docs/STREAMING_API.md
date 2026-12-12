# Streaming

Streaming decodes a selection chunk by chunk. Memory use is set by the chunk size, not the file size. It works for every input format: HSPICE binary (9601, 2001, 2013) and ASCII, and SPICE3 raw binary and ASCII. It covers real and complex data and every table of a sweep or multi-plot raw file.

## Guarantees

- Every chunk has exactly `chunk_rows` rows, except the last chunk of each table.
- A chunk never spans two tables. `table()` and `sweep_value()` identify the table, and `first_row()` gives the row number of the chunk's first row within that table.
- Values come in the file's native precision unless `Precision::F64` is requested.
- The scale is always included. `signals`/`ids` select the other columns.
- `scale_range` and `rows` limit the rows. For single-table binary files the stream starts at the first row of the window, which is found through the record index without scanning.
- Data that ends inside a table yields its complete rows and logs a warning. With `strict(true)` the stream yields `Error::Truncated` instead. After an error the stream is finished.

## How it works

```mermaid
flowchart LR
    Source["Source<br/>mmap, or pread + prefetch thread"] --> Framing["Record scanner<br/>(HSPICE) or byte runs (raw)"]
    Framing --> Machine["Table state machine<br/>sweep value, rows, end marker"]
    Machine --> Collector["Collector<br/>blocked column decode"]
    Collector --> Chunk["Chunk (exact size)"]
```

- **Source.** Files under 256 MB are memory-mapped. Larger files are read sequentially in 8 MB blocks by a background thread, so I/O overlaps decoding and file pages do not count toward the process RSS. `no_cache(true)` asks the OS not to keep those pages at all.
- **Record scanner.** Checks every Fortran record header and trailer, keeps one byte order for the whole file, and hands the payloads on without copying.
- **State machine.** Tracks sweep values, row boundaries that cross records, and end markers. It stops early once the selected tables or the window have passed.
- **Collector.** Stages complete rows into a cache-sized block and decodes them column by column, appending to the chunk's column vectors. Chunks are cut at exactly `chunk_rows`. `next_into` hands the previous chunk's buffers back, so steady-state streaming does not allocate.

## Rust

```rust
use hspice_core::{StreamOptions, WaveformFile};

let file = WaveformFile::open("huge.tr0")?;
let out = file.resolve("v(out)")?;
let mut chunks = file.stream(
    &StreamOptions::new()
        .ids([out])
        .scale_range(1e-6..=2e-6)
        .chunk_rows(1 << 16),
)?;
let mut chunk = chunks.empty_chunk();
while chunks.next_into(&mut chunk)? {
    let values = chunk.column(out).unwrap().to_f64().unwrap();
    // ...
}
```

`ChunkReader` also implements `Iterator<Item = Result<Chunk>>`.

## Python

```python
for chunk in hs.open("huge.tr0").stream(signals=["v(out)"], chunk_rows=65536, t0=1e-6, t1=2e-6):
    chunk.table, chunk.first_row, chunk.scale_range
    chunk.scale, chunk["v(out)"]          # NumPy arrays, native precision
```

## C

Call `hspice_stream_open`, then `hspice_stream_next` in a loop, then `hspice_stream_close`. Inside the loop, read the current chunk with `hspice_chunk_info_get` and `hspice_chunk_values`. See [api/c_cpp.md](api/c_cpp.md).

## CLI

```bash
hspice-cli stream huge.tr0 --signal "v(out)" --chunk-rows 50000 | jq '.first_row'
hspice-cli scan huge.tr0        # decode everything, print a checksum
```

## Memory

Peak memory is about **2 × chunk_rows × selected columns × value size**: the chunk being filled plus the one returned. Add up to 32 MB of read-ahead for files read through the prefetch thread. For example, streaming all 45 columns of a 1.9 GB 9601 file in chunks of 100 000 rows peaks at 90 MB. Streaming all 41 columns of a 20.6 GB file peaks at 78 MB RSS.
