# Python API (`hspice_tr0_parser`)

```python
import hspice_tr0_parser as hs
```

The PyPI distribution is named `hspicetr0parser`; the import name is `hspice_tr0_parser`. Type stubs are included.

## Installation

Download the `cp312-abi3` wheel for your platform from a GitHub Release. The same wheel works with CPython 3.12 and later.

```bash
python -m pip install ./hspicetr0parser-2.0.0-cp312-abi3-<platform>.whl
```

From source:

```bash
pip install maturin numpy
maturin develop --release
```

## Quick start

```python
f = hs.open("sim.tr0")                 # reads only the header
f.analysis, f.format, f.scale_name     # 'transient', 'hspice-9601-binary', 'TIME'
f.signal_names                         # ['v(out', 'v(in', 'i(vdd', ...]
f.row_count()                          # exact rows when known without decoding, else None

vout = f["v(out)"]                     # NumPy array (float32 for 9601 files)
win = f.signal("v(out)", t0=1e-9, t1=2e-9)

wf = f.read(signals=["v(out)", "v(in)"], t0=1e-9, t1=2e-9)
wf["TIME"], wf["v(out)"]

for chunk in f.stream(chunk_rows=100_000):
    process(chunk.scale, chunk["v(out)"])

hs.convert("sim.tr0", "sim.raw")
```

## Module functions

| Function | Returns | Notes |
|---|---|---|
| `open(path, io="auto")` | `WaveformFile` | Detects HSPICE binary/ASCII or SPICE3 raw. `io` is `"auto"`, `"mmap"`, or `"read"` |
| `from_bytes(data)` | `WaveformFile` | Parses data held in memory |
| `read(path, **options)` | `Waveform` | Same as `open(path).read(**options)` |
| `convert(input, output, post_version=None)` | `None` | The output extension selects the format (`.raw` or `.trN`/`.acN`/`.swN`). `post_version` is 9601 (default), 2001, or 2013. Data is streamed, and nothing is left at `output` on failure |
| `init_logging(level="warn")` | `None` | Sends library diagnostics to stderr |
| `__version__` | `str` | |

## `WaveformFile`

| Member | Description |
|---|---|
| `path`, `title`, `date` | |
| `analysis` | `"transient"`, `"ac"`, `"dc"`, `"op"`, `"noise"`, or `"unknown"` |
| `format` | For example `"hspice-9601-binary"`, `"hspice-2001-ascii"`, or `"spice3-binary"` |
| `scale_name`, `names`, `signal_names` | `names` lists the scale first. `signal_names` leaves it out |
| `sweep`, `table_count` | Sweep parameter name (or `None`), and the number of tables (sweep points or raw plots) |
| `row_count(table=0)` | Exact rows when known without decoding, else `None` |
| `f[name]`, `name in f` | One signal of table 0 |
| `signal(name, t0=None, t1=None, table=0, dtype=None)` | One signal, optionally windowed |
| `read(signals=None, t0=None, t1=None, rows=None, table=None, dtype=None, threads=None, strict=False)` | Returns a `Waveform` |
| `stream(signals=None, chunk_rows=100_000, t0=None, t1=None, rows=None, table=None, dtype=None, strict=False)` | Returns an iterator of `Chunk` |

The file can be used as a context manager.

### Options

- **`signals`**: names to read. The scale is always read. Names match exactly first, then ignoring case and a trailing `)`, so `"V(OUT)"` finds HSPICE's `v(out`.
- **`t0`, `t1`**: keep rows whose scale value lies in `[t0, t1]`. Either may be omitted. For single-table binary files the window is located through a record index, so the cost depends on the window size, not the file size.
- **`rows`**: `(start, end)` row numbers within each table.
- **`table`**: read only this table.
- **`dtype`**: `None` keeps native precision: `float32`/`complex64` for 9601 data, `float64` for 2001, ASCII, and raw data, and an `f64` scale with `f32` signals for 2013 data. `"float64"` or `np.float64` widens everything.
- **`threads`**: decoding threads. `None` or `0` chooses automatically: one thread for small files, several for large binary files.
- **`strict`**: raise `TruncatedError` when the data ends inside a table. Otherwise complete rows are kept and a warning is logged.

Decoding releases the GIL. Arrays are moved into NumPy without copying.

## `Waveform` and `Table`

```python
wf = f.read()
wf.names, wf.analysis, wf.scale_name, wf.sweep
wf.sweep_values            # [None] or one value per table
len(wf)                    # rows of the first table
wf["v(out)"]               # column of the first table
for table in wf.tables:
    table.sweep_value, len(table), table.scale, table["v(out)"], table.keys(), table.to_dict()
```

`get(name, default=None)` works on `Waveform`, `Table`, and `Chunk`.

## `Chunk`

| Attribute | Description |
|---|---|
| `index` | Position in the stream |
| `table`, `sweep_value` | Table the rows belong to |
| `first_row` | Row number of the first row within its table |
| `scale_range` | `(first, last)` scale value |
| `scale`, `chunk[name]`, `keys()`, `to_dict()`, `len(chunk)` | Data |

Each chunk has exactly `chunk_rows` rows, except the last chunk of each table. A chunk never mixes tables.

## Exceptions

```text
HspiceError
├── HspiceIOError          (also OSError)
├── FormatError            (also ValueError)
│   └── TruncatedError
├── SignalNotFoundError    (also KeyError)
└── InvalidArgumentError   (also ValueError)
```

```python
try:
    wf = hs.read("sim.tr0", signals=["v(nope)"])
except hs.SignalNotFoundError as error:
    print(error)
```
