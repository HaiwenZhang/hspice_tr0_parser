//! Format-variant tests: POST_VERSION 2013, ASCII post format, third-party
//! writer layouts, and stream behavior across sweeps.

use std::path::PathBuf;

use hspice_core::{
    read, read_bytes, read_stream_chunked, read_stream_signals, write_hspice, AnalysisType,
    DataTable, PostVersion, VarType, Variable, VectorData, WaveformResult,
};

fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../example")
        .join(name)
}

fn real(table: &DataTable, index: usize) -> &[f64] {
    table.vectors[index].as_real_slice().expect("real vector")
}

fn assert_close(left: &[f64], right: &[f64]) {
    assert_eq!(left.len(), right.len());
    for (a, b) in left.iter().zip(right) {
        assert!(
            (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1e-3),
            "{a} != {b}"
        );
    }
}

// =============================================================================
// HSPICE-generated fixtures: one DC simulation saved as 2013 binary and ASCII
// =============================================================================

#[test]
fn reads_hspice_2013_binary_sweeps() {
    let result = read(example("test_2013.sw0").to_str().unwrap()).unwrap();

    assert_eq!(result.analysis, AnalysisType::DC);
    assert_eq!(result.sweep_param.as_deref(), Some("0:vbias"));
    assert_eq!(
        result.var_names(),
        ["VOLTS", "v(0", "v(bias", "v(in", "i(vbias", "i(vin"]
    );
    assert_eq!(result.num_sweeps(), 3);
    let sweep_values: Vec<_> = result.tables.iter().map(|t| t.sweep_value).collect();
    assert_eq!(sweep_values, [Some(0.0), Some(1.0), Some(2.0)]);

    let scale: Vec<f64> = (0..9).map(|step| f64::from(step) * 0.5).collect();
    for (index, table) in result.tables.iter().enumerate() {
        assert_eq!(real(table, 0), scale.as_slice());
        assert_eq!(real(table, 3), scale.as_slice());
        assert!(real(table, 2).iter().all(|&v| v == index as f64));
    }
    assert_close(
        real(&result.tables[1], 5),
        &[
            -0.001, -0.0015, -0.002, -0.0025, -0.003, -0.0035, -0.004, -0.0045, -0.005,
        ],
    );
}

#[test]
fn ascii_post_file_matches_binary_2013_file() {
    let ascii = read(example("test_ascii_2001.sw0").to_str().unwrap()).unwrap();
    let binary = read(example("test_2013.sw0").to_str().unwrap()).unwrap();

    assert_eq!(ascii.var_names(), binary.var_names());
    assert_eq!(ascii.sweep_param, binary.sweep_param);
    assert_eq!(ascii.analysis, binary.analysis);
    assert_eq!(ascii.num_sweeps(), binary.num_sweeps());
    for (a, b) in ascii.tables.iter().zip(&binary.tables) {
        assert_eq!(a.sweep_value, b.sweep_value);
        for index in 0..a.vectors.len() {
            assert_close(real(a, index), real(b, index));
        }
    }
}

#[test]
fn ascii_bytes_parse_from_memory() {
    let bytes = std::fs::read(example("test_ascii_2001.sw0")).unwrap();
    let result = read_bytes(&bytes, "memory.sw0").unwrap();
    assert_eq!(result.num_sweeps(), 3);
    assert_eq!(result.len(), 9);
}

// =============================================================================
// Streaming
// =============================================================================

#[test]
fn stream_yields_every_sweep_without_mixing_tables() {
    for name in ["test_2013.sw0", "test_ascii_2001.sw0"] {
        let chunks: Vec<_> = read_stream_chunked(example(name), 4)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();

        let mut points = [0_usize; 3];
        for chunk in &chunks {
            assert_eq!(chunk.sweep_value, Some(chunk.sweep_index as f64));
            points[chunk.sweep_index] += chunk.data["VOLTS"].len();
        }
        assert_eq!(points, [9, 9, 9], "{name}");
    }
}

#[test]
fn stream_signal_filter_returns_only_selected_signals() {
    let reader = read_stream_signals(example("test_2013.sw0"), &["v(in"], 100).unwrap();
    for chunk in reader {
        let chunk = chunk.unwrap();
        let mut keys: Vec<_> = chunk.data.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["VOLTS", "v(in"]);
    }
}

#[test]
fn stream_matches_full_read_for_large_file() {
    let path = example("PinToPinSim.tr0");
    let full = read(path.to_str().unwrap()).unwrap();
    let signal = full.variables[7].name.clone();
    let streamed: Vec<f64> = read_stream_signals(&path, &[signal.as_str()], 777)
        .unwrap()
        .flat_map(|chunk| {
            let chunk = chunk.unwrap();
            chunk.data[&signal].as_real().unwrap().clone()
        })
        .collect();
    assert_eq!(
        streamed.as_slice(),
        full.tables[0].vectors[7].as_real_slice().unwrap()
    );
}

// =============================================================================
// Writer: POST_VERSION 2013
// =============================================================================

fn swept_result(points: usize) -> WaveformResult {
    let table = |sweep: f64| DataTable {
        sweep_value: Some(sweep),
        vectors: vec![
            VectorData::Real((0..points).map(|i| i as f64 * 1e-12 + 1.0).collect()),
            VectorData::Real((0..points).map(|i| i as f64 * 0.25 + sweep).collect()),
            VectorData::Real((0..points).map(|i| -(i as f64)).collect()),
        ],
    };
    WaveformResult {
        title: "* 2013 writer test".into(),
        date: "12/11/2026      22:00:00".into(),
        analysis: AnalysisType::Transient,
        variables: vec![
            Variable::with_type("TIME", VarType::Time),
            Variable::with_type("v(out)", VarType::Voltage),
            Variable::with_type("i(vdd)", VarType::Current),
        ],
        sweep_param: Some("temper".into()),
        tables: vec![table(25.0), table(85.0)],
    }
}

fn records(bytes: &[u8]) -> Vec<(i32, Vec<u8>)> {
    let word = |at: usize| i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let size = word(at + 12) as usize;
        out.push((word(at + 4), bytes[at + 16..at + 16 + size].to_vec()));
        assert_eq!(word(at + 16 + size) as usize, size);
        at += 20 + size;
    }
    out
}

#[test]
fn writer_2013_round_trip_keeps_f64_scale_precision() {
    let result = swept_result(3_000);
    let path = std::env::temp_dir().join("hspice_core_writer_2013.tr0");
    write_hspice(&result, path.to_str().unwrap(), PostVersion::V2013).unwrap();
    let decoded = read(path.to_str().unwrap()).unwrap();

    assert_eq!(decoded.num_sweeps(), 2);
    for (written, read_back) in result.tables.iter().zip(&decoded.tables) {
        assert_eq!(read_back.sweep_value, written.sweep_value);
        // The scale keeps f64 precision; 1 + 1e-12 steps are lost in f32.
        assert_eq!(real(read_back, 0), real(written, 0));
        assert_close(real(read_back, 1), real(written, 1));
    }

    let bytes = std::fs::read(&path).unwrap();
    let records = records(&bytes);
    assert_eq!(&records[0].1[16..24], b"00002013");
    let row_bytes = 8 + 2 * 4;
    for (count, payload) in &records[1..] {
        assert_eq!(*count as usize, payload.len() / 4);
        if payload.len() == 8 {
            assert_eq!(f64::from_le_bytes(payload[..].try_into().unwrap()), 1e30);
        } else {
            // Whole rows, plus the leading f32 sweep value in a table's first record.
            assert!(payload.len() % row_bytes == 0 || payload.len() % row_bytes == 4);
        }
    }
    std::fs::remove_file(path).ok();
}

// =============================================================================
// Third-party writer layouts (hspice-rea WaveformWriter, opened by WaveView)
// =============================================================================

fn pad(text: &str, width: usize) -> String {
    format!("{:<width$}", &text[..text.len().min(width)])
}

fn record(out: &mut Vec<u8>, payload: &[u8], count: u32) {
    let size = payload.len() as u32;
    for word in [4, count, 4, size] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(payload);
    out.extend_from_slice(&size.to_le_bytes());
}

/// Port of hspice-rea `WaveformWriter::write_hspice_binary`.
fn hspice_rea_binary(post_version: u32, time: &[f64], signals: &[(&str, Vec<f64>)]) -> Vec<u8> {
    let is_9601 = post_version == 9601;
    let n_tot = 1 + signals.len();
    let mut header = format!("{n_tot:04}000000000000{post_version:04}    ");
    header += &pad("* HSPICE-REA Simulation", 64);
    header += &pad("11/19/2026", 16);
    header += &pad("11:36:00", 8);
    header += &pad(" HSPICE-REA Waveform Output", 72);
    header += &pad("   0", 80);
    header += &"  1     ".repeat(n_tot);
    for name in std::iter::once("TIME").chain(signals.iter().map(|(name, _)| *name)) {
        header += &pad(name, (name.len() + 1).div_ceil(16) * 16);
    }
    header += "$&%#    ";

    let mut out = Vec::new();
    record(&mut out, header.as_bytes(), header.len() as u32 / 8);
    let mut chunk = Vec::new();
    for (row, &t) in time.iter().enumerate() {
        if is_9601 {
            chunk.extend_from_slice(&(t as f32).to_le_bytes());
        } else {
            chunk.extend_from_slice(&t.to_le_bytes());
        }
        for (_, values) in signals {
            chunk.extend_from_slice(&(values[row] as f32).to_le_bytes());
        }
    }
    record(&mut out, &chunk, chunk.len() as u32 / 4);
    if is_9601 {
        record(&mut out, &1e30_f32.to_le_bytes(), 1);
    } else {
        record(&mut out, &1e30_f64.to_le_bytes(), 2);
    }
    out
}

#[test]
fn reads_hspice_rea_binary_layouts() {
    let time = [0.0, 1e-9, 2e-9];
    let signals = [
        ("v(a)", vec![0.0, 0.5, 1.0]),
        ("i(vdd)", vec![1e-3, 2e-3, 3e-3]),
    ];
    for post_version in [9601, 2013] {
        let bytes = hspice_rea_binary(post_version, &time, &signals);
        let result = read_bytes(&bytes, "rea.tr0").unwrap();

        assert_eq!(result.var_names(), ["TIME", "v(a)", "i(vdd)"]);
        assert_eq!(result.analysis, AnalysisType::Transient);
        assert_close(real(&result.tables[0], 0), &time);
        assert_close(real(&result.tables[0], 1), &signals[0].1);
        assert_close(real(&result.tables[0], 2), &signals[1].1);
    }
}

#[test]
fn reads_hspice_rea_ascii_layout() {
    // Port of hspice-rea `WaveformWriter::write_hspice_ascii`.
    let mut text = String::from("   3   0   0   09601\n* HSPICE-REA ASCII Waveform\n");
    text += "11/19/2026 11:36:00 HSPICE-REA\n 1 1 1\nTIME v(a) i(vdd) $&%#\n";
    let values = [0.0, 0.0, 1e-3, 1e-9, 0.5, 2e-3, 2e-9, 1.0, 3e-3, 1e30];
    for (index, value) in values.iter().enumerate() {
        text += &format!("{:>11}", format_e(*value));
        if index % 6 == 5 {
            text.push('\n');
        }
    }
    text.push('\n');

    let result = read_bytes(text.as_bytes(), "rea.tr0").unwrap();
    assert_eq!(result.title, "* HSPICE-REA ASCII Waveform");
    assert_eq!(result.var_names(), ["TIME", "v(a)", "i(vdd)"]);
    assert_close(real(&result.tables[0], 0), &[0.0, 1e-9, 2e-9]);
    assert_close(real(&result.tables[0], 2), &[1e-3, 2e-3, 3e-3]);
}

/// Formats like C `%.4E` (two-digit exponent).
fn format_e(value: f64) -> String {
    let text = format!("{value:.4E}");
    let (mantissa, exponent) = text.split_once('E').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}E{sign}{:02}", exponent.abs())
}
