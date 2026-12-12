# Migrating from 1.x to 2.0

2.0 replaces every public API with a single file-handle model:

1. **Open** a file. This parses only the header and works for HSPICE binary, HSPICE ASCII, and SPICE3 raw input.
2. **Read** or **stream** the data, choosing signals, a scale window, rows, tables, precision, and threads.

The 1.x entry points are gone. 1.x compatibility shims are not provided.

## What changed for everyone

| Topic | 1.x | 2.0 |
|---|---|---|
| Format detection | Separate `read` (HSPICE) and `read_raw` (SPICE3) functions | One entry point. The format is detected from the content, not the extension |
| Precision | Every value widened to `f64` (complex to `c64`) | Native precision: 9601 gives `f32`, 2001 gives `f64`, 2013 gives an `f64` scale with `f32` signals. Ask for `F64` / `dtype="float64"` to widen. Memory use halves for 9601 files |
| Scale | Could be complex in SPICE3 AC files | Always real. The real part of a complex raw scale is kept |
| Errors | `None`/`false`/`-1`, or one string error | Typed errors: I/O, format, truncated, signal not found, invalid argument |
| Truncated files | Silently returned partial data | Complete rows are kept with a warning. Strict mode fails with a *truncated* error |
| Too few signal names in a header | Warning; names were made up | Error (`InvalidHeader { field: "signal names" }` / `FormatError`) |
| Unknown signal in a selection | Silently ignored | `SignalNotFound` error |
| Name lookup | Exact match only | Exact match first, then ignoring ASCII case and a trailing `)`, so `V(OUT)` finds HSPICE's `v(out` |
| Stream chunks | At least `chunk_size` rows (often more) | Exactly `chunk_rows` rows, except the last chunk of each table |
| Multi-plot SPICE3 files | Only the first plot was read | Each plot with the same variables is one table |
| Conversion | Whole file loaded into memory | Streamed, so memory use does not depend on file size. Output is written to `<name>.partial` and renamed on success |
| Time windows | Not available | `scale_range` / `t0`, `t1`. Single-table binary files locate the window through a record index instead of scanning |

## Rust (`hspice-core`)

| 1.x | 2.0 |
|---|---|
| `read(path)` | `hspice_core::read(path)` (shorthand), or `WaveformFile::open(path)?.read(&ReadOptions::new())` |
| `read_raw(path)`, `read_bytes`, `read_raw_bytes` | `WaveformFile::open(path)` / `WaveformFile::from_bytes(bytes)`, which detect the format |
| `read_debug`, `read_raw_debug`, `read_and_convert_debug` | Use `tracing` with a subscriber |
| `parse_header_only(&mmap)` | `WaveformFile::open(path)?.metadata()` |
| `read_stream`, `read_stream_chunked`, `read_stream_signals` | `file.stream(&StreamOptions::new().chunk_rows(n).signals([...]))` |
| `read_and_convert(input, output)`, `convert_raw_to_hspice(...)` | `hspice_core::convert(input, output, &ConvertOptions::new().version(v))` |
| `write_hspice(&result, path, version)` | `write_hspice(&waveform, path, version)` |
| `write_spice3_raw(&result, path)` | `write_spice3(&waveform, path)` (one plot per table) |
| `WaveformResult` | `Waveform` |
| `DataTable { sweep_value, vectors }` | `Table`: `sweep_value()`, `column(id)`, `columns()` |
| `VectorData::{Real, Complex}` | `Column::{F32, F64, C32, C64}`. Use `to_f64()` (zero-copy when the data is already `f64`) or `to_c64()` |
| `Variable { name, var_type }` | `Signal { name, kind, complex }`, `SignalKind` |
| `AnalysisType` | `Analysis` |
| `DataChunk { data: HashMap<String, VectorData>, .. }` | `Chunk`: `column(id)`, `get(name)`, `table()`, `first_row()`, `scale_range()` |
| `result.var_index(name)` | `metadata.resolve(name)? -> SignalId` |
| `WaveformError`, `HspiceError` | `Error` (`#[non_exhaustive]`) |
| `COMPLEX_VAR`, `END_MARKER_*`, header position constants | Internal |

```rust
use hspice_core::{Precision, ReadOptions, StreamOptions, WaveformFile};

let file = WaveformFile::open("sim.tr0")?;
let out = file.resolve("v(out)")?;

// 1.x: read(path)?.tables[0].vectors[i].as_real_slice()
let waveform = file.read(&ReadOptions::new().signals(["v(out)"]))?;
let values = waveform.tables()[0].column(out).unwrap().to_f64().unwrap();

// 1.x: read_stream_signals(path, &["v(out)"], 10_000)
let mut chunks = file.stream(&StreamOptions::new().signals(["v(out)"]).chunk_rows(10_000))?;
let mut chunk = chunks.empty_chunk();
while chunks.next_into(&mut chunk)? { /* chunk.column(out) */ }

// Keep 1.x's f64 output:
let wide = file.read(&ReadOptions::new().precision(Precision::F64))?;
```

## Python

The import name is now `hspice_tr0_parser`, a package with a compiled `_core` module. The PyPI distribution name `hspicetr0parser` is unchanged. Remove any copy of the old `hspice_tr0_parser.py` wrapper from your project. `import hspicetr0parser` no longer exists.

| 1.x | 2.0 |
|---|---|
| `read(path, debug=0)`, which returned `None` on error | `hs.read(path, ...)` raises an `HspiceError` subclass |
| `read_raw(path)` | `hs.read(path)` or `hs.open(path)` |
| `convert_to_raw(a, b)`, which returned `bool` | `hs.convert(a, b)` returns `None` and raises on error |
| `convert_raw_to_hspice(a, b, "2001")` | `hs.convert(a, b, post_version=2001)` |
| `stream(path, chunk_size, signals)` yielding dicts | `hs.open(path).stream(signals=..., chunk_rows=...)` yields `Chunk` objects |
| `result.get(name)`, `result.var_names()` | `wf[name]`, `wf.get(name)`, `wf.names` |
| `result.variables[i].var_type` | `hs.open(path).names` / `signal_names` (kinds are available from Rust and C) |
| `result.tables[i].get(name)` | `wf.tables[i][name]` |
| `result.num_sweeps()`, `result.sweep_param` | `len(wf.tables)`, `wf.sweep`, `wf.sweep_values` |
| `chunk["data"][name]`, `chunk["sweep_index"]`, `chunk["time_range"]` | `chunk[name]`, `chunk.table`, `chunk.scale_range` |
| float64 / complex128 arrays | Native `float32` / `complex64` for 9601 files. Pass `dtype="float64"` to widen |
| `debug=` arguments | `hs.init_logging("debug")` |

New in 2.0: `hs.open(path)` reads only the header. It offers `f["v(out)"]`, `f.signal(name, t0=, t1=)`, `f.read(signals=, t0=, t1=, rows=, table=, dtype=, threads=, strict=)`, `f.row_count()`, `hs.from_bytes(data)`, and typed exceptions (`HspiceIOError` is an `OSError`, `SignalNotFoundError` is a `KeyError`, `FormatError` is a `ValueError`). Decoding releases the GIL, and arrays are handed to NumPy without copying.

## C (`hspice-ffi`)

All `waveform_*` functions, `CWaveformResult`, and `CWaveformStream` are removed. The new API uses `hspice_` names and returns a status:

| 1.x | 2.0 |
|---|---|
| `waveform_read(path, debug)` → pointer or NULL | `hspice_open(path, &file)` → `hspice_status`. On failure `hspice_last_error()` explains |
| `waveform_get_var_count`, `waveform_get_var_name` | `hspice_column_count`, `hspice_column(file, id, &name, &kind, &complex)` |
| `waveform_get_point_count` (`int`) | `hspice_row_count(file, table, &rows)` (`uint64_t`) |
| `waveform_get_real_data(result, table, var, buf, len)` | `hspice_read_f64(file, table, id, start, count, buf, capacity, &written)`; also `_f32` and `_c64` |
| `waveform_stream_*` | `hspice_stream_open/next/close`, `hspice_chunk_info_get`, `hspice_chunk_values` |
| `waveform_free` | `hspice_close` |
| — | `hspice_resolve`, `hspice_find_rows`, `hspice_sweep_value`, `hspice_convert`, `hspice_open_bytes` |

Lengths and row numbers are `uint64_t`, and column and table ids are `size_t`. Values are read into caller-owned buffers, and `HSPICE_ERR_BUFFER` reports the size needed. Go (cgo) and Java (JNA) wrap the same functions. See [api/golang.md](api/golang.md) and [api/java.md](api/java.md).

## WebAssembly

`parseHspice`, `parseRaw`, `getSignalNames`, and `getSignalData` re-parsed the whole file on every call. They are replaced by a class:

```js
const file = WaveformFile.fromBytes(bytes);   // parses once
file.names();
file.signal("v(out)", { t0: 1e-9, t1: 2e-9 }); // Float32Array | Float64Array | { re, im }
file.free();
```

## CLI

| 1.x | 2.0 |
|---|---|
| `read-raw FILE` | `read FILE` (detects the format) |
| `read FILE --signal NAME` (dump) | `read FILE --signal NAME --values` (`--signal` may repeat; `--t0`, `--t1`, `--table`, `--threads`, `--f64`) |
| `read FILE --json` | `read FILE --json`, with different fields (see [CLI.md](CLI.md)) |
| `stream --chunk-size N` | `stream --chunk-rows N`. JSON field names follow the `Chunk` API |
| `scan --chunk-size N` | `scan --chunk-rows N` |
| `export --format auto\|hspice\|raw` | Removed: the format is detected. `export` now streams and accepts `--t0`, `--t1`, `--table` |
| `convert` | Same syntax; now streams |
