# How to Test

## Rust

```bash
cargo test --workspace                 # what CI runs (plus fmt and clippy -D warnings)
cargo test -p hspice-core              # the core alone
```

| Test target | Covers |
|---|---|
| unit tests (`src/**`) | Header parsing, record framing, ASCII fields, layouts, state machines, collectors, index, writers |
| `tests/golden.rs` | Checksums of every column of every file in `example/`, recorded with the 1.x reader. They are compared for sequential, parallel, `F64`, streamed (chunks of 1000 and 7), and in-memory reads |
| `tests/api.rs` | Errors, name lookup, truncation (lenient and strict), selections, row and scale windows (HSPICE and raw), precision, `next_into`, conversion round trips, ASCII and multi-plot raw files |
| `tests/format_variants.rs` | 2013 binary, ASCII post files, third-party writer layouts, the 2013 writer's record shapes, and byte-exact rewriting of the HSPICE files in `example/` |
| `tests/robustness.rs` | 3600 mutated or truncated example files, plus degenerate inputs: no panics, no runaway allocation |

### Large real files

`tests/golden.rs` has an ignored test for files kept outside the repository. Put the files and a `golden.json` (same format as `crates/hspice-core/tests/golden/examples.json`) in a directory, then run:

```bash
HSPICE_REAL_DIR=/path/to/files cargo test --release -p hspice-core --test golden -- --ignored --nocapture
```

Every file is streamed. Files under 4 GB are also read whole.

## Python

```bash
python -m venv .venv && source .venv/bin/activate
pip install maturin numpy pytest
maturin develop --release
python -m pytest tests -v
```

| File | Covers |
|---|---|
| `tests/test_read.py` | Metadata, reading every example, dtypes, name lookup, selections, windows, threads, `from_bytes`, typed exceptions, truncation |
| `tests/test_reference.py` | Values compared with reference data from an independent reader (`example/*.pickle`) |
| `tests/test_stream.py` | Exact chunk sizes, tables, windows, `to_dict`, stream errors |
| `tests/test_convert.py` | Round trips through raw, sweeps as raw plots, failure cleanup |

## C

```bash
cargo build -p hspice-ffi --release
cc -Iinclude my_test.c target/release/libhspicetr0parser.a -o my_test   # add -framework CoreFoundation on macOS
```

The FFI crate also has Rust tests that call the C functions (`cargo test -p hspice-ffi`).

## Benchmarks

```bash
cargo bench -p hspice-core --bench decode          # decoder only, synthetic in-memory files
scripts/bench.sh /path/to/file.tr0 [...]           # whole-file wall time, throughput, peak RSS
```

`scripts/bench.sh` builds `hspice-bench`, which runs `open`, `rows`, `read`, `signal`, `window`, `stream`, and `stream1` in separate processes. For cold-cache numbers, flush the cache first (`sudo purge` on macOS), or use a file larger than RAM.
