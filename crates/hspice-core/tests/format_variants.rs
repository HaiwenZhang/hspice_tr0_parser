//! Format-variant tests: POST_VERSION 2013, ASCII post format, third-party
//! writer layouts, and stream behavior across sweeps.

use std::path::PathBuf;

use hspice_core::{
    read, write_hspice, Analysis, Column, Metadata, PostVersion, ReadOptions, Signal, SignalKind,
    StreamOptions, Table, Waveform, WaveformFile,
};

fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../example")
        .join(name)
}

fn real(table: &Table, index: usize) -> Vec<f64> {
    table
        .column(hspice_core::SignalId::from_index(index))
        .and_then(Column::to_f64)
        .expect("real column")
        .into_owned()
}

fn names(waveform: &Waveform) -> Vec<&str> {
    waveform
        .metadata()
        .columns()
        .iter()
        .map(|signal| signal.name.as_str())
        .collect()
}

fn read_bytes(bytes: &[u8]) -> Waveform {
    WaveformFile::from_bytes(bytes.to_vec())
        .unwrap()
        .read(&ReadOptions::new())
        .unwrap()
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
    let result = read(example("test_2013.sw0")).unwrap();
    let metadata = result.metadata();

    assert_eq!(metadata.analysis(), Analysis::Dc);
    assert_eq!(metadata.sweep(), Some("0:vbias"));
    assert_eq!(
        names(&result),
        ["VOLTS", "v(0", "v(bias", "v(in", "i(vbias", "i(vin"]
    );
    assert_eq!(metadata.columns()[4].kind, SignalKind::Current);
    assert_eq!(result.tables().len(), 3);
    let sweep_values: Vec<_> = result.tables().iter().map(Table::sweep_value).collect();
    assert_eq!(sweep_values, [Some(0.0), Some(1.0), Some(2.0)]);

    let scale: Vec<f64> = (0..9).map(|step| f64::from(step) * 0.5).collect();
    for (index, table) in result.tables().iter().enumerate() {
        // 2013 keeps the scale in f64 and signals in f32.
        assert!(table.scale().unwrap().as_f64().is_some());
        assert!(table
            .column(hspice_core::SignalId::from_index(1))
            .unwrap()
            .as_f32()
            .is_some());
        assert_eq!(real(table, 0), scale);
        assert_eq!(real(table, 3), scale);
        assert!(real(table, 2).iter().all(|&v| v == index as f64));
    }
    assert_close(
        &real(&result.tables()[1], 5),
        &[
            -0.001, -0.0015, -0.002, -0.0025, -0.003, -0.0035, -0.004, -0.0045, -0.005,
        ],
    );
}

#[test]
fn ascii_post_file_matches_binary_2013_file() {
    let ascii = read(example("test_ascii_2001.sw0")).unwrap();
    let binary = read(example("test_2013.sw0")).unwrap();

    assert_eq!(names(&ascii), names(&binary));
    assert_eq!(ascii.metadata().sweep(), binary.metadata().sweep());
    assert_eq!(ascii.metadata().analysis(), binary.metadata().analysis());
    assert_eq!(ascii.tables().len(), binary.tables().len());
    for (a, b) in ascii.tables().iter().zip(binary.tables()) {
        assert_eq!(a.sweep_value(), b.sweep_value());
        for index in 0..ascii.metadata().column_count() {
            assert_close(&real(a, index), &real(b, index));
        }
    }
}

#[test]
fn ascii_bytes_parse_from_memory() {
    let result = read_bytes(&std::fs::read(example("test_ascii_2001.sw0")).unwrap());
    assert_eq!(result.tables().len(), 3);
    assert_eq!(result.len(), 9);
}

// =============================================================================
// Streaming
// =============================================================================

#[test]
fn stream_yields_every_sweep_without_mixing_tables() {
    for name in ["test_2013.sw0", "test_ascii_2001.sw0"] {
        let file = WaveformFile::open(example(name)).unwrap();
        let chunks: Vec<_> = file
            .stream(&StreamOptions::new().chunk_rows(4))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();

        let mut points = [0_usize; 3];
        for (index, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.index(), index);
            assert_eq!(chunk.sweep_value(), Some(chunk.table() as f64));
            assert_eq!(chunk.first_row(), points[chunk.table()] as u64);
            points[chunk.table()] += chunk.get("VOLTS").unwrap().len();
        }
        // Chunks are exactly 4 rows except the last of each table.
        let lengths: Vec<_> = chunks.iter().map(|chunk| chunk.len()).collect();
        assert_eq!(lengths, [4, 4, 1, 4, 4, 1, 4, 4, 1], "{name}");
        assert_eq!(points, [9, 9, 9], "{name}");
    }
}

#[test]
fn stream_signal_filter_returns_only_selected_signals() {
    let file = WaveformFile::open(example("test_2013.sw0")).unwrap();
    for chunk in file
        .stream(&StreamOptions::new().signals(["v(in"]))
        .unwrap()
    {
        let chunk = chunk.unwrap();
        let names: Vec<_> = chunk
            .columns()
            .map(|(id, _)| chunk.metadata().column(id).unwrap().name.clone())
            .collect();
        assert_eq!(names, ["VOLTS", "v(in"]);
    }
}

#[test]
fn stream_matches_full_read_for_large_file() {
    let file = WaveformFile::open(example("PinToPinSim.tr0")).unwrap();
    let full = file.read(&ReadOptions::new()).unwrap();
    let signal = file.metadata().columns()[7].name.clone();
    let mut streamed = Vec::new();
    for chunk in file
        .stream(
            &StreamOptions::new()
                .signals([signal.as_str()])
                .chunk_rows(777),
        )
        .unwrap()
    {
        let chunk = chunk.unwrap();
        assert!(chunk.len() <= 777);
        streamed.extend_from_slice(chunk.get(&signal).unwrap().as_f32().unwrap());
    }
    assert_eq!(
        streamed.as_slice(),
        full.get(&signal).unwrap().as_f32().unwrap()
    );
}

// =============================================================================
// Writer: POST_VERSION 2013
// =============================================================================

fn swept_waveform(points: usize) -> Waveform {
    let table = |sweep: f64| {
        Table::new(
            Some(sweep),
            vec![
                Column::F64((0..points).map(|i| i as f64 * 1e-12 + 1.0).collect()),
                Column::F64((0..points).map(|i| i as f64 * 0.25 + sweep).collect()),
                Column::F64((0..points).map(|i| -(i as f64)).collect()),
            ],
        )
    };
    let metadata = Metadata::new(
        "* 2013 writer test",
        Analysis::Transient,
        vec![
            Signal::new("TIME").with_kind(SignalKind::Time),
            Signal::new("v(out)").with_kind(SignalKind::Voltage),
            Signal::new("i(vdd)").with_kind(SignalKind::Current),
        ],
    )
    .unwrap()
    .with_date("12/11/2026      22:00:00")
    .with_sweep("temper");
    Waveform::new(metadata, vec![table(25.0), table(85.0)]).unwrap()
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
    let written = swept_waveform(3_000);
    let dir = std::env::temp_dir().join(format!("hspice_core_writer_2013_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.tr0");
    write_hspice(&written, &path, PostVersion::V2013).unwrap();
    let decoded = read(&path).unwrap();

    assert_eq!(decoded.tables().len(), 2);
    for (written, read_back) in written.tables().iter().zip(decoded.tables()) {
        assert_eq!(read_back.sweep_value(), written.sweep_value());
        // The scale keeps f64 precision; 1 + 1e-12 steps are lost in f32.
        assert_eq!(real(read_back, 0), real(written, 0));
        assert_close(&real(read_back, 1), &real(written, 1));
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
    std::fs::remove_dir_all(dir).ok();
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
        let result = read_bytes(&bytes);

        assert_eq!(names(&result), ["TIME", "v(a)", "i(vdd)"]);
        assert_eq!(result.metadata().analysis(), Analysis::Transient);
        assert_close(&real(&result.tables()[0], 0), &time);
        assert_close(&real(&result.tables()[0], 1), &signals[0].1);
        assert_close(&real(&result.tables()[0], 2), &signals[1].1);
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

    let result = read_bytes(text.as_bytes());
    assert_eq!(result.metadata().title(), "* HSPICE-REA ASCII Waveform");
    assert_eq!(names(&result), ["TIME", "v(a)", "i(vdd)"]);
    assert_close(&real(&result.tables()[0], 0), &[0.0, 1e-9, 2e-9]);
    assert_close(&real(&result.tables()[0], 2), &[1e-3, 2e-3, 3e-3]);
}

/// Formats like C `%.4E` (two-digit exponent).
fn format_e(value: f64) -> String {
    let text = format!("{value:.4E}");
    let (mantissa, exponent) = text.split_once('E').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}E{sign}{:02}", exponent.abs())
}

// =============================================================================
// Writer: byte-exact reproduction of HSPICE output
// =============================================================================

#[test]
fn writer_reproduces_hspice_files_byte_for_byte() {
    for (name, version) in [
        ("test_9601.tr0", PostVersion::V9601),
        ("test_2001.tr0", PostVersion::V2001),
        ("test_9601.ac0", PostVersion::V9601),
        ("test_9601.sw0", PostVersion::V9601),
        ("test_2013.sw0", PostVersion::V2013),
    ] {
        let original = std::fs::read(example(name)).unwrap();
        let waveform = read(example(name)).unwrap();
        let mut written = Vec::new();
        hspice_core::write_hspice_to(&waveform, &mut written, version).unwrap();
        let first_difference = original
            .iter()
            .zip(&written)
            .position(|(a, b)| a != b)
            .unwrap_or(original.len().min(written.len()));
        assert!(
            original == written,
            "{name}: lengths {} vs {}, first difference at byte {first_difference}",
            original.len(),
            written.len()
        );
    }
}

/// Rewrites a little-endian HSPICE binary file as big-endian: record headers
/// and trailers swap as `i32`, data payloads swap per value, header text stays.
fn to_big_endian(bytes: &[u8], value_size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut position = 0;
    let mut in_header = true;
    while position + 16 <= bytes.len() {
        for word in bytes[position..position + 16].as_chunks::<4>().0 {
            let value = i32::from_le_bytes(*word);
            out.extend_from_slice(&value.to_be_bytes());
        }
        let size = i32::from_le_bytes(bytes[position + 12..position + 16].try_into().unwrap());
        let payload = &bytes[position + 16..position + 16 + size as usize];
        if in_header {
            out.extend_from_slice(payload);
            in_header = !payload.windows(4).any(|window| window == b"$&%#");
        } else {
            for value in payload.chunks_exact(value_size) {
                out.extend(value.iter().rev());
            }
        }
        let trailer = position + 16 + size as usize;
        let value = i32::from_le_bytes(bytes[trailer..trailer + 4].try_into().unwrap());
        out.extend_from_slice(&value.to_be_bytes());
        position = trailer + 4;
    }
    assert_eq!(position, bytes.len(), "fixture is not plain records");
    out
}

#[test]
fn reads_big_endian_files() {
    for (name, value_size) in [("test_9601.tr0", 4), ("test_2001.tr0", 8)] {
        let little = std::fs::read(example(name)).unwrap();
        let expected = read_bytes(&little);
        let big = to_big_endian(&little, value_size);
        assert_ne!(big, little);
        let file = WaveformFile::from_bytes(big).unwrap();
        let actual = file.read(&ReadOptions::new()).unwrap();
        assert_eq!(names(&actual), names(&expected), "{name}");
        assert_eq!(actual.tables(), expected.tables(), "{name}");

        let mut streamed = 0;
        for chunk in file.stream(&StreamOptions::new().chunk_rows(1000)).unwrap() {
            streamed += chunk.unwrap().len();
        }
        assert_eq!(streamed, expected.tables()[0].len(), "{name}");
    }
}
