# SPICE3 Raw File Format

This document describes the SPICE3/ngspice raw subset read and written by this
repository. Both binary and ASCII (`Values:`) input are accepted; generated raw
files are binary.

## File Structure

A raw file starts with a line-oriented text header and ends with either binary
or ASCII waveform values:

```text
Title: <simulation title>
Date: <date string>
Plotname: <analysis type>
Flags: real | complex
No. Variables: <count>
No. Points: <count>
Variables:
    <index>    <name>    <type>
    ...
Binary:
<little-endian binary values>
```

For ASCII data, `Values:` replaces `Binary:` and the samples follow as text.

## Header Fields

| Field | Used by the parser | Description |
| ----- | ------------------ | ----------- |
| `Title` | Yes | Simulation title |
| `Date` | Yes | Date/time text |
| `Plotname` | Yes | Used to infer the analysis |
| `Flags` | Yes | A `complex` token selects complex decoding; otherwise values are real |
| `No. Variables` | Yes | Number of vectors including the scale |
| `No. Points` | Yes | Number of points per vector |
| `Variables` | Yes | Indexed name/type definitions |
| `Command`, `Option`, and other fields | Ignored | May be present in third-party files |

Recognized plot names include transient, AC, DC, operating-point, and noise
variants. Variable types recognized by the shared model are `time`,
`frequency`, `voltage`, and `current`; other values become `unknown`.

The first variable is the scale vector, normally `time`, `frequency`, or a DC
sweep parameter.

## Binary Data

The parser expects little-endian IEEE 754 `f64` values interleaved by point.

For `Flags: real`:

```text
point 0: var0, var1, ... varN
point 1: var0, var1, ... varN
...
```

Each scalar occupies 8 bytes, so the data section size is:

```text
number_of_points × number_of_variables × 8
```

For `Flags: complex`, every variable—including the scale—is stored as a pair:

```text
real(var0), imag(var0), real(var1), imag(var1), ...
```

Each complex value occupies 16 bytes. When the library writes a complex raw
file from a real scale vector, the scale's imaginary component is `0.0`.

## ASCII Data

The parser recognizes a `Values:` section and accepts indexed SPICE3-style
rows. Real values are parsed as `f64`. Complex values can use `real,imag`,
`(real,imag)`, or a single real value (which implies a zero imaginary part).

The library does not currently write ASCII raw files.

## Library APIs

Raw files open through the same entry point as HSPICE files. The format is detected from the content:

```rust
let file = hspice_core::WaveformFile::open("simulation.raw")?;
let waveform = file.read(&hspice_core::ReadOptions::new())?;
```

```python
import hspice_tr0_parser as hs
wf = hs.read("simulation.raw")
```

```bash
hspice-cli read simulation.raw --json
```

Each plot whose variables, complexity, and encoding match the first plot becomes one table. Plots that do not match are skipped with a warning. The scale is always real: for a complex raw file the real part of the scale is kept.

### Write or convert to raw

```rust
use hspice_core::{convert, write_spice3, ConvertOptions};

convert("simulation.tr0", "simulation.raw", &ConvertOptions::new())?;   // streams

let waveform = hspice_core::read("simulation.ac0")?;
write_spice3(&waveform, "simulation.raw")?;
```

The writer keeps the real and imaginary parts of complex data. If any vector is complex, the plot uses `Flags: complex` and real vectors get a zero imaginary part. Each table becomes its own plot, so every point of an HSPICE sweep is kept.

### Convert raw to HSPICE

```rust
use hspice_core::{convert, ConvertOptions, PostVersion};

convert("simulation.raw", "simulation.tr0", &ConvertOptions::new().version(PostVersion::V9601))?;
```

```python
hs.convert("simulation.raw", "simulation.tr0", post_version=9601)
```

```bash
hspice-cli convert simulation.raw simulation.tr0
hspice-cli convert simulation.raw simulation.tr0 --post-version 2001
```

The raw plot analysis and HSPICE output extension must agree:

| Raw analysis | HSPICE extension |
| ------------ | ---------------- |
| Transient | `.trN` (commonly `.tr0`) |
| AC | `.acN` (commonly `.ac0`) |
| DC | `.swN` (commonly `.sw0`) |

Operating-point, noise, and unknown analyses cannot be written as HSPICE. Raw files carry no sweep parameter, so a multi-plot raw file cannot be written as HSPICE. HSPICE output also requires finite values and names that can be normalized to non-empty ASCII without whitespace. See [HSPICE_TR0_FORMAT.md](HSPICE_TR0_FORMAT.md) for the record layout and writer constraints.

## Generated Raw Compatibility

Files produced by this repository have these properties:

- `Binary:` data section
- little-endian `f64` storage
- `Flags: real` or `Flags: complex`, based on the table vectors
- one plot per table
- standard variable index, name, and type lines

These choices match the subset consumed by this repository's parser and the
SPICE3/ngspice interchange workflow covered by the round-trip tests.
