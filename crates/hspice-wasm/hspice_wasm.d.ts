/**
 * hspice-wasm 2.0: HSPICE and SPICE3 waveform reader for JavaScript.
 *
 * @example
 * ```ts
 * import init, { WaveformFile } from "hspice-wasm";
 * await init();
 * const file = WaveformFile.fromBytes(new Uint8Array(await blob.arrayBuffer()));
 * console.log(file.analysis, file.names());
 * const time = file.signal("TIME");
 * const vout = file.signal("v(out)", { t0: 1e-9, t1: 2e-9 });
 * file.free();
 * ```
 */

/** Real data at the file's precision. */
export type RealArray = Float32Array | Float64Array;

/** Complex data as separate real and imaginary parts. */
export interface ComplexArray {
  re: RealArray;
  im: RealArray;
}

export interface ColumnInfo {
  name: string;
  /** "time" | "frequency" | "voltage" | "current" | "other" */
  kind: string;
  complex: boolean;
}

export interface SignalOptions {
  /** Keep rows whose scale is at least t0. */
  t0?: number;
  /** Keep rows whose scale is at most t1. */
  t1?: number;
  /** Table (sweep point); default 0. */
  table?: number;
  /** Return 64-bit arrays even for 32-bit data. */
  float64?: boolean;
}

/**
 * A parsed waveform file. Errors are thrown as `Error` objects whose `name`
 * is "FormatError", "TruncatedError", "SignalNotFoundError",
 * "InvalidArgumentError", or "IOError".
 */
export class WaveformFile {
  /** Parses the header; the bytes are copied into WASM memory. */
  static fromBytes(data: Uint8Array): WaveformFile;
  readonly title: string;
  readonly date: string;
  /** "transient" | "ac" | "dc" | "op" | "noise" | "unknown" */
  readonly analysis: string;
  /** For example "hspice-9601-binary" or "spice3-ascii". */
  readonly format: string;
  readonly scaleName: string;
  readonly sweep: string | undefined;
  readonly tableCount: number;
  /** Every column name, scale first. */
  names(): string[];
  columns(): ColumnInfo[];
  /** Exact rows of a table when known without decoding. */
  rowCount(table?: number): number | undefined;
  /** Sweep value of each table (null without a sweep). */
  sweepValues(): (number | null)[];
  /** One signal; names match exactly, then ignoring case and a trailing ")". */
  signal(name: string, options?: SignalOptions): RealArray | ComplexArray;
  /** Releases WASM memory. */
  free(): void;
}

export default function init(input?: RequestInfo | URL | Response | BufferSource | WebAssembly.Module): Promise<void>;
