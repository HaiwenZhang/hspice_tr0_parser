# WebAssembly (`hspice-wasm`)

```bash
cd crates/hspice-wasm
wasm-pack build --target web --release
```

Release builds also attach an npm-compatible package.

## Usage

```js
import init, { WaveformFile } from "hspice-wasm";

await init();
const bytes = new Uint8Array(await fileInput.files[0].arrayBuffer());
const file = WaveformFile.fromBytes(bytes);   // parses the header once

console.log(file.format, file.analysis, file.scaleName, file.tableCount);
console.log(file.names());                     // scale first
console.log(file.columns());                   // [{ name, kind, complex }, ...]

const time = file.signal("TIME");              // Float32Array (9601) or Float64Array
const vout = file.signal("v(out)", { t0: 1e-9, t1: 2e-9 });
const gain = file.signal("v(out)", { table: 0, float64: true });   // AC: { re, im }

file.free();                                   // release WASM memory
```

## `WaveformFile`

| Member | Description |
|---|---|
| `WaveformFile.fromBytes(data)` | Parse HSPICE (binary or ASCII) or SPICE3 raw data. The bytes are copied into WASM memory |
| `title`, `date`, `analysis`, `format`, `scaleName`, `sweep`, `tableCount` | Metadata |
| `names()`, `columns()` | Columns |
| `rowCount(table?)` | Exact rows when known without decoding, otherwise `undefined` |
| `sweepValues()` | One value per table (`null` without a sweep) |
| `signal(name, { t0?, t1?, table?, float64? })` | One signal at native precision, or 64-bit with `float64: true`. Complex signals return `{ re, im }` |
| `free()` | Release the object |

Errors are thrown as `Error` objects. Their `name` is `"FormatError"`, `"TruncatedError"`, `"SignalNotFoundError"`, `"InvalidArgumentError"`, or `"IOError"`. Names are matched exactly first, then ignoring case and a trailing `)`.

WASM decodes on a single thread. Files are parsed from memory, so the browser must be able to hold the whole file.
