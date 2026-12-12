# Command-Line Interface

`hspice-cli` inspects, reads, streams, converts, and exports waveform files without a Python runtime. It accepts HSPICE binary and ASCII (`.trN`, `.acN`, `.swN`) and SPICE3 raw files. The format is detected from the content.

## Download and build

Each `v*` GitHub Release includes archives for Linux x86_64 and aarch64, macOS Intel and Apple Silicon, and Windows x86_64. Verify downloads against `SHA256SUMS`. To build from source:

```bash
cargo build -p hspice-cli --release
./target/release/hspice-cli --help
```

`--log-level trace|debug|info|warn|error` (default `warn`) controls diagnostics. Diagnostics go to stderr, so stdout stays clean for pipes. The exit status is 0 on success and 1 on error.

## Commands

| Command | Purpose |
|---|---|
| `info FILE [--json]` | Header only: format, analysis, sweep, rows (when known without decoding), and columns |
| `read FILE [selection] [--values] [--json] [--threads N] [--f64]` | Decode a selection. Prints a summary, or the values as CSV with `--values` |
| `stream FILE [selection] [--chunk-rows N]` | Stream JSON Lines, one chunk per line |
| `scan FILE [--chunk-rows N]` | Decode everything with bounded memory, then print rows, scale range, checksum, and time |
| `export FILE [selection] [-o OUT] [--delimiter C]` | Stream CSV to a file or stdout |
| `convert IN OUT [--post-version 9601\|2001\|2013]` | Convert HSPICE to and from SPICE3 raw, by streaming |

**Selection options** (for `read`, `stream`, and `export`):

| Option | Meaning |
|---|---|
| `-s, --signal NAME` | Read this signal; repeat for several. The scale is always included. Names match exactly first, then ignoring case and a trailing `)` |
| `--t0 X`, `--t1 Y` | Keep rows whose scale lies in `[X, Y]`. Either may be omitted |
| `--table N` | Only this table (sweep point) |
| `--strict` | Fail on truncated data instead of keeping the complete rows |

## Examples

```bash
hspice-cli info sim.tr0
hspice-cli info sim.tr0 --json | jq '.signals[].name'

hspice-cli read sim.tr0                                   # summary with decode time
hspice-cli read sim.tr0 -s "v(out)" --t0 1e-9 --t1 2e-9 --values > window.csv
hspice-cli read sweep.sw0 --table 2 --json

hspice-cli stream huge.tr0 -s "v(out)" --chunk-rows 50000 | python process.py
hspice-cli scan huge.tr0

hspice-cli export sim.ac0 -o sim.csv                      # complex columns become NAME.re,NAME.im
hspice-cli convert sim.tr0 sim.raw
hspice-cli convert sim.raw sim.tr0 --post-version 2001
```

## Output formats

**`read --json`** prints an object with `file`, `title`, `analysis`, `sweep`, `signals` (`index`, `name`, `kind`, `complex`), `tables` (`index`, `sweep_value`, `rows`, `scale_range`), and `seconds`.

**`stream`** prints one JSON object per line:

```json
{"index":0,"table":0,"sweep_value":null,"first_row":0,"scale_range":[0.0,2.5e-9],"data":{"TIME":[...],"v(out":[...]}}
```

Complex values are `[re, im]` pairs.

**CSV** (`read --values`, `export`) has a header row. When the file has a sweep, the first column is the sweep parameter. Complex columns are split into `NAME.re` and `NAME.im`. Values are written in the shortest form that round-trips at the column's own precision.

## Conversion

The output extension selects the target format. `.raw` writes SPICE3 binary raw. `.trN`, `.acN`, and `.swN` write HSPICE, and the extension must match the analysis: transient → `.trN`, AC → `.acN`, DC → `.swN`. Conversion is streamed, so files larger than memory convert in constant memory. Output goes to `OUT.partial` and is renamed when complete, so a failed conversion leaves nothing behind.

| `--post-version` | Values |
|---|---|
| `9601` (default) | `f32`, the most widely readable |
| `2001` | `f64` |
| `2013` | `f64` scale, `f32` signals |

HSPICE sweeps become one raw plot per sweep point. Raw files carry no sweep parameter, so multi-plot raw files cannot be written back to HSPICE. Operating-point and noise data cannot be written as HSPICE.
