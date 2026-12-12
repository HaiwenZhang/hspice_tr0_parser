//! WebAssembly bindings: parse a file once, then query metadata and signals.
//!
//! ```js
//! const file = WaveformFile.fromBytes(new Uint8Array(await blob.arrayBuffer()));
//! file.names();                                // ["TIME", "v(out", ...]
//! const vout = file.signal("v(out)", { t0: 1e-9, t1: 2e-9 });
//! file.free();
//! ```

use hspice_core::{Column, Precision, ReadOptions, WaveformFile as CoreFile};
use js_sys::{Array, Float32Array, Float64Array, Object, Reflect};
use wasm_bindgen::prelude::*;

fn js_error(error: &hspice_core::Error) -> JsValue {
    let kind = match error {
        hspice_core::Error::Io { .. } => "IOError",
        hspice_core::Error::Truncated { .. } => "TruncatedError",
        hspice_core::Error::SignalNotFound { .. } => "SignalNotFoundError",
        hspice_core::Error::InvalidArgument { .. } => "InvalidArgumentError",
        hspice_core::Error::Internal { .. } => "InternalError",
        _ => "FormatError",
    };
    let value = js_sys::Error::new(&error.to_string());
    value.set_name(kind);
    value.into()
}

fn set(target: &Object, key: &str, value: &JsValue) -> Result<(), JsValue> {
    Reflect::set(target, &JsValue::from_str(key), value).map(|_| ())
}

fn column_to_js(column: &Column) -> Result<JsValue, JsValue> {
    Ok(match column {
        Column::F32(values) => Float32Array::from(values.as_slice()).into(),
        Column::F64(values) => Float64Array::from(values.as_slice()).into(),
        Column::C32(values) => {
            let re: Vec<f32> = values.iter().map(|value| value.re).collect();
            let im: Vec<f32> = values.iter().map(|value| value.im).collect();
            let object = Object::new();
            set(&object, "re", &Float32Array::from(re.as_slice()).into())?;
            set(&object, "im", &Float32Array::from(im.as_slice()).into())?;
            object.into()
        }
        Column::C64(values) => {
            let re: Vec<f64> = values.iter().map(|value| value.re).collect();
            let im: Vec<f64> = values.iter().map(|value| value.im).collect();
            let object = Object::new();
            set(&object, "re", &Float64Array::from(re.as_slice()).into())?;
            set(&object, "im", &Float64Array::from(im.as_slice()).into())?;
            object.into()
        }
    })
}

/// `value` as an index, when it is a whole number in `0..=u32::MAX`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a whole number in u32 range first"
)]
fn to_index(value: f64) -> Option<usize> {
    let whole = value >= 0.0 && value <= f64::from(u32::MAX) && value.fract() == 0.0;
    whole.then(|| usize::try_from(value as u32).ok()).flatten()
}

fn option_f64(options: &JsValue, key: &str) -> Result<Option<f64>, JsValue> {
    if options.is_undefined() || options.is_null() {
        return Ok(None);
    }
    let value = Reflect::get(options, &JsValue::from_str(key))?;
    if value.is_undefined() || value.is_null() {
        Ok(None)
    } else {
        value
            .as_f64()
            .map(Some)
            .ok_or_else(|| JsValue::from_str(&format!("option {key} must be a number")))
    }
}

/// A parsed waveform file (HSPICE binary/ASCII or SPICE3 raw).
#[wasm_bindgen]
pub struct WaveformFile {
    file: CoreFile,
}

#[wasm_bindgen]
impl WaveformFile {
    /// Parses the file header. The bytes are copied into WASM memory.
    ///
    /// # Errors
    ///
    /// Throws when the header is invalid or the format is unknown.
    #[wasm_bindgen(js_name = fromBytes)]
    pub fn from_bytes(data: &[u8]) -> Result<WaveformFile, JsValue> {
        CoreFile::from_bytes(data.to_vec())
            .map(|file| Self { file })
            .map_err(|error| js_error(&error))
    }

    /// Title line of the simulation.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn title(&self) -> String {
        self.file.metadata().title().to_owned()
    }

    /// Date and time the simulator wrote the file.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn date(&self) -> String {
        self.file.metadata().date().to_owned()
    }

    /// "transient", "ac", "dc", "op", "noise", or "unknown".
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn analysis(&self) -> String {
        self.file.metadata().analysis().to_string()
    }

    /// For example "hspice-9601-binary" or "spice3-ascii".
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn format(&self) -> String {
        self.file.format().to_string()
    }

    /// Name of the scale (first) column, such as "TIME".
    #[wasm_bindgen(getter, js_name = scaleName)]
    #[must_use]
    pub fn scale_name(&self) -> String {
        self.file.metadata().scale().name.clone()
    }

    /// Sweep parameter name, if any.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn sweep(&self) -> Option<String> {
        self.file.metadata().sweep().map(str::to_owned)
    }

    /// Number of tables (sweep points); 1 without a sweep.
    #[wasm_bindgen(getter, js_name = tableCount)]
    #[must_use]
    pub fn table_count(&self) -> usize {
        self.file.table_count()
    }

    /// Every column name, scale first.
    #[must_use]
    pub fn names(&self) -> Array {
        self.file
            .metadata()
            .columns()
            .iter()
            .map(|signal| JsValue::from_str(&signal.name))
            .collect()
    }

    /// Column descriptions: `{ name, kind, complex }`.
    ///
    /// # Errors
    ///
    /// Throws if a JavaScript object cannot be built.
    pub fn columns(&self) -> Result<Array, JsValue> {
        let array = Array::new();
        for signal in self.file.metadata().columns() {
            let object = Object::new();
            set(&object, "name", &JsValue::from_str(&signal.name))?;
            set(
                &object,
                "kind",
                &JsValue::from_str(&signal.kind.to_string()),
            )?;
            set(&object, "complex", &JsValue::from_bool(signal.complex))?;
            array.push(&object);
        }
        Ok(array)
    }

    /// Exact rows of a table when known without decoding.
    #[wasm_bindgen(js_name = rowCount)]
    #[must_use]
    pub fn row_count(&self, table: Option<usize>) -> Option<f64> {
        // WASM memory holds under 4 GiB, so any row count fits in u32.
        self.file
            .row_count(table.unwrap_or(0))
            .and_then(|rows| u32::try_from(rows).ok())
            .map(f64::from)
    }

    /// Sweep value of each table (`null` without a sweep).
    ///
    /// # Errors
    ///
    /// Throws if the first row of a table cannot be decoded.
    #[wasm_bindgen(js_name = sweepValues)]
    pub fn sweep_values(&self) -> Result<Array, JsValue> {
        let waveform = self
            .file
            .read(&ReadOptions::new().ids([]).rows(0..1))
            .map_err(|error| js_error(&error))?;
        Ok(waveform
            .tables()
            .iter()
            .map(|table| table.sweep_value().map_or(JsValue::NULL, JsValue::from_f64))
            .collect())
    }

    /// One signal at native precision: a `Float32Array` or `Float64Array`,
    /// or `{ re, im }` for complex data.
    ///
    /// `options`: `{ t0, t1, table, float64 }`, all optional.
    ///
    /// # Errors
    ///
    /// Throws for unknown signals, invalid options, or undecodable data.
    pub fn signal(&self, name: &str, options: &JsValue) -> Result<JsValue, JsValue> {
        let id = self.file.resolve(name).map_err(|error| js_error(&error))?;
        let mut read = ReadOptions::new().ids([id]);
        let (t0, t1) = (option_f64(options, "t0")?, option_f64(options, "t1")?);
        if t0.is_some() || t1.is_some() {
            read = read.scale_range(t0.unwrap_or(f64::NEG_INFINITY)..=t1.unwrap_or(f64::INFINITY));
        }
        let table = match option_f64(options, "table")? {
            None => 0,
            Some(table) => to_index(table).ok_or_else(|| {
                js_error(&hspice_core::Error::InvalidArgument {
                    detail: format!("table must be a non-negative integer; got {table}"),
                })
            })?,
        };
        read = read.table(table);
        let wide = !options.is_undefined()
            && !options.is_null()
            && Reflect::get(options, &JsValue::from_str("float64"))?.is_truthy();
        if wide {
            read = read.precision(Precision::F64);
        }
        let waveform = self.file.read(&read).map_err(|error| js_error(&error))?;
        let column = waveform
            .tables()
            .first()
            .and_then(|table| table.column(id))
            .ok_or_else(|| JsValue::from_str("selected column is missing"))?;
        column_to_js(column)
    }
}
