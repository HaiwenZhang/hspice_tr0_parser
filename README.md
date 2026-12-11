# hspice_tr0_parser

**English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [日本語](README.ja.md) | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12+](https://img.shields.io/badge/Python-3.12%2B-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

A fast reader and writer for HSPICE and SPICE3/ngspice waveform files. It offers **Python**, **Rust**, **C/C++**, **Go**, **Java**, and **WebAssembly** APIs, plus a standalone **command-line tool**.

> **2.0 is a breaking release.** See [docs/MIGRATION_2.md](docs/MIGRATION_2.md).

## Features

- **Fast**: blocked column decoding, multi-threaded reads, and a background read-ahead thread. A 1.9 GB file decodes in 0.2 s from cache, and a 20.6 GB file streams at disk speed.
- **Lean**: values stay at the file's own precision (`float32` for 9601 files), and streaming memory is bounded by the chunk size. Arrays reach NumPy without copying.
- **Selective**: read only some signals, a time window, some rows, or one sweep point. Windows are located through a record index, not by scanning the file.
- **One entry point**: HSPICE binary (9601/2001/2013), HSPICE ASCII (`POST=2`), and SPICE3 raw (binary/ASCII, multi-plot) are detected from the content.
- **Streaming conversion** between HSPICE and SPICE3 raw. The HSPICE writer reproduces HSPICE's own files byte for byte.
- **Strict errors**: typed errors in every language. Truncated data keeps its complete rows, or fails in strict mode.

## Supported formats

| Format | Values | Extensions |
|---|---|---|
| HSPICE 9601 | `f32` | `.trN`, `.acN`, `.swN` |
| HSPICE 2001 | `f64` | `.trN`, `.acN`, `.swN` |
| HSPICE 2013 | `f64` scale, `f32` signals | `.trN`, `.acN`, `.swN` |
| HSPICE ASCII (`POST=2`) | text (read only) | `.trN`, `.acN`, `.swN` |
| SPICE3 / ngspice raw | binary or ASCII, real or complex | `.raw` |

## Quick start

**Python**

```python
import hspice_tr0_parser as hs

f = hs.open("sim.tr0")                          # header only
print(f.analysis, f.signal_names)
vout = f["v(out)"]                              # NumPy array
wf = f.read(signals=["v(out)"], t0=1e-9, t1=2e-9)
for chunk in f.stream(chunk_rows=100_000):      # bounded memory
    chunk.scale, chunk["v(out)"]
hs.convert("sim.tr0", "sim.raw")
```

**Rust**

```rust
use hspice_core::{ReadOptions, WaveformFile};

let file = WaveformFile::open("sim.tr0")?;
let waveform = file.read(&ReadOptions::new().signals(["v(out)"]).scale_range(1e-9..=2e-9))?;
let vout = waveform.get("v(out)").unwrap().to_f64();
```

**CLI**

```bash
hspice-cli info sim.tr0
hspice-cli read sim.tr0 -s "v(out)" --t0 1e-9 --t1 2e-9 --values > vout.csv
hspice-cli convert sim.tr0 sim.raw
```

## Documentation

| Topic | Link |
|---|---|
| Python | [docs/api/python.md](docs/api/python.md) |
| Rust | [docs/api/rust.md](docs/api/rust.md) |
| C / C++ | [docs/api/c_cpp.md](docs/api/c_cpp.md) |
| Go | [docs/api/golang.md](docs/api/golang.md) |
| Java | [docs/api/java.md](docs/api/java.md) |
| WebAssembly | [docs/api/wasm.md](docs/api/wasm.md) |
| Command line | [docs/CLI.md](docs/CLI.md) |
| Streaming | [docs/STREAMING_API.md](docs/STREAMING_API.md) |
| Migrating from 1.x | [docs/MIGRATION_2.md](docs/MIGRATION_2.md) |
| Architecture | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| File formats | [HSPICE](docs/HSPICE_TR0_FORMAT.md), [SPICE3 raw](docs/SPICE3_RAW_FORMAT.md) |
| Performance work | [docs/PERFORMANCE_PLAN.md](docs/PERFORMANCE_PLAN.md) |

## Performance

The machine was an Apple M4 with 16 GB of RAM. All files are HSPICE 9601 transient output. Times are wall time; memory is peak footprint.

| Task | 1.x | 2.0 |
|---|---|---|
| Read all of a 1.9 GB file (cached) | 2.13 s, 3.8 GB | **0.21 s**, 1.9 GB |
| Stream all of a 1.9 GB file (cached) | 2.04 s, 111 MB | **0.31 s**, 90 MB |
| Stream all of a 20.6 GB file (not cached) | 46.6 s, 7.9 GB RSS | **8.7 s**, 78 MB RSS |
| Read one signal of a 20.6 GB file (not cached) | 31.5 s, 7.9 GB RSS | **8.7 s**, 1.0 GB |
| Read a 1 % time window of a 20.6 GB file | full scan | **0.19 s** |

Reproduce these with `scripts/bench.sh FILE`.

## Downloads

Each `v*` GitHub Release contains:

- Python `cp312-abi3` wheels (CPython 3.12 and later) for Linux, macOS, and Windows, plus an sdist.
- `hspice-cli` archives for Linux x86_64 and aarch64, macOS Intel and Apple Silicon, and Windows x86_64.
- C libraries with `hspice_tr0_parser.h` for the same targets (also used by Go and Java).
- An npm-compatible WASM package and the Java/JNA JAR.
- `SHA256SUMS`.

See [docs/RELEASING.md](docs/RELEASING.md).

## Building

```bash
cargo build --release                          # all crates
maturin develop --release                      # Python package into the active venv
cargo build -p hspice-cli --release            # CLI
cargo build -p hspice-ffi --release            # C library
cd crates/hspice-wasm && wasm-pack build --target web --release

cargo test --workspace && python -m pytest tests
```

## Repository layout

```text
crates/hspice-core     Rust library: formats, decoding, I/O, writers
crates/hspice-python   Python bindings (import hspice_tr0_parser)
crates/hspice-ffi      C ABI
crates/hspice-wasm     WebAssembly bindings
crates/hspice-cli      Command-line tool
crates/hspice-bench    Benchmark driver (not published)
python/                Python package sources and type stubs
include/               C header
java/                  Java/JNA wrapper
docs/                  Documentation
tests/                 Python tests
example/               Sample HSPICE files and reference data
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
