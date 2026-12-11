# hspice-wasm

WebAssembly bindings for reading HSPICE (binary and ASCII) and SPICE3/ngspice raw waveform files in the browser.

## Usage

```typescript
import init, { WaveformFile } from "hspice-wasm";

await init();
const bytes = new Uint8Array(await file.arrayBuffer());
const wf = WaveformFile.fromBytes(bytes);        // parses the header once

console.log(wf.title, wf.analysis, wf.format, wf.tableCount);
console.log(wf.names());                         // ["TIME", "v(out", ...]

const time = wf.signal("TIME");                  // Float32Array (9601) or Float64Array
const vout = wf.signal("v(out)", { t0: 1e-9, t1: 2e-9 });
const ac = wf.signal("v(out)", { float64: true });   // complex signals: { re, im }

wf.free();
```

See [docs/api/wasm.md](../../docs/api/wasm.md) for the full API, and `hspice_wasm.d.ts` for the TypeScript types.

## Building

```bash
cargo install wasm-pack
cd crates/hspice-wasm
wasm-pack build --target web --release
```

## License

Apache-2.0
