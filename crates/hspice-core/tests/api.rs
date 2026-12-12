//! Behavior of the 2.0 API: errors, selections, windows, truncation,
//! streaming, precision, and conversion.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use hspice_core::{
    convert, read, Analysis, Chunk, Column, ConvertOptions, DType, Error, Format, IoMode,
    OpenOptions, PostVersion, Precision, ReadOptions, SignalId, StreamOptions, Threads, Waveform,
    WaveformFile,
};

type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;
type TestResult = BoxResult<()>;

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../example")
        .join(name)
}

/// A scratch directory removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> std::io::Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("hspice_core_api_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn values(column: &Column) -> Vec<(f64, f64)> {
    (0..column.len()).map_while(|row| column.get(row)).collect()
}

fn column(waveform: &Waveform, table: usize, index: usize) -> BoxResult<Vec<(f64, f64)>> {
    let column = waveform
        .tables()
        .get(table)
        .ok_or("no such table")?
        .column(SignalId::from_index(index))
        .ok_or("no such column")?;
    Ok(values(column))
}

fn assert_same_values(left: &Waveform, right: &Waveform) {
    assert_eq!(left.tables().len(), right.tables().len());
    for (a, b) in left.tables().iter().zip(right.tables()) {
        assert_eq!(a.sweep_value(), b.sweep_value());
        assert_eq!(a.len(), b.len());
        for ((_, x), (_, y)) in a.columns().zip(b.columns()) {
            for ((xr, xi), (yr, yi)) in values(x).into_iter().zip(values(y)) {
                let close =
                    |p: f64, q: f64| (p - q).abs() <= 1e-6 * p.abs().max(q.abs()).max(1e-30);
                assert!(close(xr, yr) && close(xi, yi), "{xr}+{xi}i != {yr}+{yi}i");
            }
        }
    }
}

// =============================================================================
// Opening and errors
// =============================================================================

#[test]
fn metadata_is_available_without_decoding() -> TestResult {
    let file = WaveformFile::open(example("test_9601.tr0"))?;
    let metadata = file.metadata();
    assert_eq!(metadata.title(), "* rccircuit.sp");
    assert_eq!(metadata.analysis(), Analysis::Transient);
    assert_eq!(metadata.scale().name, "TIME");
    assert_eq!(metadata.signals().len(), 4);
    assert_eq!(
        file.format(),
        Format::Hspice {
            version: PostVersion::V9601,
            encoding: hspice_core::Encoding::Binary
        }
    );
    assert_eq!(file.table_count(), 1);
    assert_eq!(file.row_count(0), Some(2605));
    Ok(())
}

#[test]
fn names_resolve_leniently_but_unambiguously() -> TestResult {
    let file = WaveformFile::open(example("test_9601.tr0"))?;
    let exact = file.resolve("v(vo")?;
    assert_eq!(file.resolve("V(VO)")?, exact);
    assert!(matches!(
        file.resolve("v(nope)"),
        Err(Error::SignalNotFound { .. })
    ));
    let error = file
        .read(&ReadOptions::new().signals(["v(missing)"]))
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, Error::SignalNotFound { ref name } if name == "v(missing)"));
    Ok(())
}

#[test]
fn missing_empty_and_foreign_files_are_reported() -> TestResult {
    let scratch = Scratch::new("errors")?;
    let missing = scratch.join("missing.tr0");
    assert!(matches!(
        WaveformFile::open(&missing),
        Err(Error::Io { path: Some(ref path), .. }) if path == &missing
    ));

    std::fs::write(scratch.join("empty.tr0"), b"")?;
    assert!(matches!(
        WaveformFile::open(scratch.join("empty.tr0")),
        Err(Error::InvalidHeader { .. })
    ));
    assert!(matches!(
        WaveformFile::from_bytes(b"\x89PNG\r\n\x1a\n not a waveform".to_vec()),
        Err(Error::UnknownFormat)
    ));
    Ok(())
}

#[test]
fn header_with_too_few_names_is_an_error() -> TestResult {
    let bytes = std::fs::read(example("test_9601.tr0"))?;
    // Drop the last signal name so the header lists 4 names for 5 columns.
    let at = bytes
        .windows(4)
        .position(|window| window == b"i(vs")
        .ok_or("fixture lacks the i(vs name")?;
    let mut broken = bytes;
    broken[at..at + 4].copy_from_slice(b"    ");
    let error = WaveformFile::from_bytes(broken)
        .err()
        .ok_or("expected an error")?;
    assert!(
        matches!(
            error,
            Error::InvalidHeader {
                field: "signal names",
                ..
            }
        ),
        "{error}"
    );
    Ok(())
}

// =============================================================================
// Truncated data
// =============================================================================

#[test]
fn truncated_files_keep_complete_rows_unless_strict() -> TestResult {
    let bytes = std::fs::read(example("test_9601.tr0"))?;
    let full = read(example("test_9601.tr0"))?;
    let cut = WaveformFile::from_bytes(bytes[..bytes.len() * 3 / 5].to_vec())?;

    let partial = cut.read(&ReadOptions::new())?;
    let rows = partial.len();
    assert!(rows > 0 && rows < full.len(), "{rows}");
    for index in 0..5 {
        assert_eq!(
            column(&partial, 0, index)?,
            column(&full, 0, index)?[..rows]
        );
    }

    let error = cut
        .read(&ReadOptions::new().strict(true))
        .err()
        .ok_or("expected an error")?;
    assert!(
        matches!(error, Error::Truncated { table: 0, .. }),
        "{error}"
    );

    let streamed: usize = cut
        .stream(&StreamOptions::new().chunk_rows(100))?
        .map(|chunk| chunk.map(|chunk| chunk.len()))
        .sum::<Result<usize, Error>>()?;
    assert_eq!(streamed, rows);
    let mut strict = cut.stream(&StreamOptions::new().strict(true))?;
    assert!(strict.any(|chunk| matches!(chunk, Err(Error::Truncated { .. }))));
    Ok(())
}

// =============================================================================
// Selections and windows
// =============================================================================

#[test]
fn signal_and_id_selection_reads_only_those_columns() -> TestResult {
    let file = WaveformFile::open(example("test_9601.tr0"))?;
    let full = file.read(&ReadOptions::new())?;
    let vo = file.resolve("v(vo")?;
    let selected = file.read(
        &ReadOptions::new()
            .signals(["v(vo"])
            .ids([SignalId::from_index(4)]),
    )?;
    let ids: Vec<_> = selected.tables()[0]
        .columns()
        .map(|(id, _)| id.index())
        .collect();
    assert_eq!(ids, [0, vo.index(), 4]);
    assert_eq!(selected.get("v(vo"), full.get("v(vo"));
    assert!(selected.get("v(vs").is_none());
    Ok(())
}

#[test]
fn row_and_scale_windows_match_a_filtered_full_read() -> TestResult {
    let scratch = Scratch::new("windows")?;
    let raw = scratch.join("tran.raw");
    convert(example("PinToPinSim.tr0"), &raw, &ConvertOptions::new())?;

    for path in [example("PinToPinSim.tr0"), example("test_2001.tr0"), raw] {
        let file = WaveformFile::open(&path)?;
        let full = file.read(&ReadOptions::new())?;
        let total = full.len() as u64;
        assert_eq!(file.row_count(0), Some(total), "{}", path.display());

        let rows = file.read(&ReadOptions::new().rows(total / 3..total / 3 + 50))?;
        assert_eq!(rows.len(), 50);
        let start = (total / 3) as usize;
        assert_eq!(
            column(&rows, 0, 1)?,
            column(&full, 0, 1)?[start..start + 50]
        );

        let scale: Vec<f64> = column(&full, 0, 0)?.into_iter().map(|(re, _)| re).collect();
        let (low, high) = (scale[scale.len() / 4], scale[scale.len() / 2]);
        let window = file.read(&ReadOptions::new().scale_range(low..=high))?;
        let expected: Vec<usize> = (0..scale.len())
            .filter(|&row| scale[row] >= low && scale[row] <= high)
            .collect();
        assert_eq!(window.len(), expected.len(), "{}", path.display());
        let first = expected[0];
        assert_eq!(
            column(&window, 0, 2)?,
            column(&full, 0, 2)?[first..first + expected.len()]
        );

        // Windows also apply to streams.
        let streamed: usize = file
            .stream(
                &StreamOptions::new()
                    .scale_range(low..=high)
                    .chunk_rows(1000),
            )?
            .map(|chunk| chunk.map(|chunk| chunk.len()))
            .sum::<Result<usize, Error>>()?;
        assert_eq!(streamed, expected.len());
    }
    Ok(())
}

#[test]
fn table_selection_and_invalid_ranges() -> TestResult {
    let file = WaveformFile::open(example("test_2013.sw0"))?;
    let second = file.read(&ReadOptions::new().table(1))?;
    assert_eq!(second.tables().len(), 1);
    assert_eq!(second.tables()[0].sweep_value(), Some(1.0));
    let chunks: Vec<_> = file
        .stream(&StreamOptions::new().tables(1..3))?
        .map(|chunk| chunk.map(|chunk| chunk.table()))
        .collect::<Result<_, Error>>()?;
    assert_eq!(chunks, [1, 2]);
    assert!(matches!(
        file.read(&ReadOptions::new().table(3)),
        Err(Error::InvalidArgument { .. })
    ));
    assert!(matches!(
        file.read(&ReadOptions::new().scale_range(2.0..=1.0)),
        Err(Error::InvalidArgument { .. })
    ));
    Ok(())
}

// =============================================================================
// Precision and streaming buffers
// =============================================================================

#[test]
fn precision_controls_output_types() -> TestResult {
    let file = WaveformFile::open(example("test_9601.ac0"))?;
    let native = file.read(&ReadOptions::new())?;
    let widened = file.read(&ReadOptions::new().precision(Precision::F64))?;
    let dtypes = |waveform: &Waveform| -> Vec<DType> {
        waveform.tables()[0]
            .columns()
            .map(|(_, column)| column.dtype())
            .collect()
    };
    assert_eq!(
        dtypes(&native),
        [DType::F32, DType::C32, DType::C32, DType::C32, DType::C32]
    );
    assert_eq!(
        dtypes(&widened),
        [DType::F64, DType::C64, DType::C64, DType::C64, DType::C64]
    );
    assert_same_values(&native, &widened);
    Ok(())
}

#[test]
fn next_into_reuses_buffers_and_matches_iteration() -> TestResult {
    let file = WaveformFile::open(example("PinToPinSim.tr0"))?;
    let options = StreamOptions::new().chunk_rows(4096);
    let iterated = file.stream(&options)?.collect::<Result<Vec<_>, _>>()?;
    let mut reader = file.stream(&options)?;
    let mut chunk = reader.empty_chunk();
    let mut count = 0;
    while reader.next_into(&mut chunk)? {
        let expected = &iterated[count];
        assert_eq!(chunk.index(), expected.index());
        assert_eq!(chunk.first_row(), expected.first_row());
        assert_eq!(chunk.scale(), expected.scale());
        assert_eq!(chunk.scale_range(), expected.scale_range());
        count += 1;
    }
    assert_eq!(count, iterated.len());
    assert!(iterated[..count - 1]
        .iter()
        .all(|chunk| chunk.len() == 4096));
    Ok(())
}

// =============================================================================
// Conversion and SPICE3
// =============================================================================

#[test]
fn conversion_round_trips_every_example() -> TestResult {
    let scratch = Scratch::new("convert")?;
    for (name, back) in [
        ("test_9601.tr0", "back.tr0"),
        ("test_2001.tr0", "back.tr0"),
        ("test_9601.ac0", "back.ac0"),
        ("test_9601.sw0", "back.sw0"),
        ("test_2013.sw0", "back.sw0"),
        ("test_ascii_2001.sw0", "back.sw0"),
    ] {
        let original = read(example(name))?;
        let raw = scratch.join("out.raw");
        convert(example(name), &raw, &ConvertOptions::new().chunk_rows(5))?;
        let file = WaveformFile::open(&raw)?;
        assert_eq!(file.format(), Format::Spice3 { binary: true });
        assert_eq!(file.table_count(), original.tables().len(), "{name}");
        let from_raw = file.read(&ReadOptions::new())?;
        assert_eq!(
            from_raw.metadata().analysis(),
            original.metadata().analysis(),
            "{name}"
        );
        // Raw plots carry no sweep values.
        assert_eq!(from_raw.len(), original.len());
        for (a, b) in original.tables().iter().zip(from_raw.tables()) {
            assert_eq!(a.len(), b.len(), "{name}");
        }

        let hspice = scratch.join(back);
        convert(
            &raw,
            &hspice,
            &ConvertOptions::new().version(PostVersion::V2001),
        )
        .unwrap_or_else(|error| {
            // Raw files have no sweep parameter, so swept data stays raw.
            assert!(original.tables().len() > 1, "{name}: {error}");
        });
        if original.tables().len() == 1 {
            let round = read(&hspice)?;
            assert_eq!(round.len(), original.len(), "{name}");
            for index in 1..original.metadata().column_count() {
                let a = column(&original, 0, index)?;
                let b = column(&round, 0, index)?;
                for ((ar, ai), (br, bi)) in a.into_iter().zip(b) {
                    assert!((ar - br).abs() <= 1e-6 * ar.abs().max(1e-30), "{name}");
                    assert!((ai - bi).abs() <= 1e-6 * ai.abs().max(1e-30), "{name}");
                }
            }
        }
    }
    // Nothing is left behind on failure.
    let bad = scratch.join("bad.tr0");
    assert!(convert(example("test_9601.ac0"), &bad, &ConvertOptions::new()).is_err());
    assert!(!bad.exists());
    assert!(!scratch.join("bad.tr0.partial").exists());
    Ok(())
}

#[test]
fn hspice_sweeps_convert_back_with_sweep_values() -> TestResult {
    let scratch = Scratch::new("sweeps")?;
    let out = scratch.join("copy.sw0");
    convert(
        example("test_2013.sw0"),
        &out,
        &ConvertOptions::new().version(PostVersion::V2013),
    )?;
    assert_same_values(&read(example("test_2013.sw0"))?, &read(&out)?);
    Ok(())
}

const ASCII_RAW: &str = "Title: ascii raw
Date: Thu Dec 11 2026
Plotname: AC Analysis
Flags: complex
No. Variables: 2
No. Points: 3
Variables:
\t0\tfrequency\tfrequency
\t1\tv(out)\tvoltage
Values:
 0\t1.0,0.0
\t0.5,-0.5

 1\t10.0,0.0
\t0.25,-0.75
 2\t100.0,0.0
\t0.125,-1e-3
";

#[test]
fn ascii_raw_complex_data_is_read() -> TestResult {
    let waveform =
        WaveformFile::from_bytes(ASCII_RAW.as_bytes().to_vec())?.read(&ReadOptions::new())?;
    assert_eq!(waveform.metadata().analysis(), Analysis::Ac);
    assert_eq!(
        waveform.metadata().format(),
        Some(Format::Spice3 { binary: false })
    );
    // The complex scale is stored as its real part.
    assert_eq!(
        waveform.tables()[0]
            .scale()
            .ok_or("no scale column")?
            .dtype(),
        DType::F64
    );
    assert_eq!(
        column(&waveform, 0, 0)?,
        [(1.0, 0.0), (10.0, 0.0), (100.0, 0.0)]
    );
    assert_eq!(
        column(&waveform, 0, 1)?,
        [(0.5, -0.5), (0.25, -0.75), (0.125, -1e-3)]
    );
    Ok(())
}

#[test]
fn multi_plot_raw_files_become_tables() -> TestResult {
    let text = format!(
        "{ASCII_RAW}{}",
        ASCII_RAW
            .replace("No. Points: 3", "No. Points: 1")
            .split("Values:")
            .next()
            .ok_or("split yields no first part")?
            .to_owned()
            + "Values:\n 0\t5.0,0.0\n\t1.0,1.0\n"
    );
    let file = WaveformFile::from_bytes(text.into_bytes())?;
    assert_eq!(file.table_count(), 2);
    let waveform = file.read(&ReadOptions::new())?;
    assert_eq!(waveform.tables()[0].len(), 3);
    assert_eq!(column(&waveform, 1, 1)?, [(1.0, 1.0)]);
    Ok(())
}

// =============================================================================
// Direct (row-range parallel) decoding
// =============================================================================

fn threads(count: usize) -> BoxResult<Threads> {
    Ok(Threads::Fixed(
        NonZeroUsize::new(count).ok_or("zero threads")?,
    ))
}

/// Every way of opening `path` that the direct path treats differently.
fn openings(path: &Path) -> BoxResult<Vec<(&'static str, WaveformFile)>> {
    Ok(vec![
        ("bytes", WaveformFile::from_bytes(std::fs::read(path)?)?),
        (
            "mmap",
            WaveformFile::open_with(path, &OpenOptions::new().io(IoMode::Mmap))?,
        ),
        (
            "pread",
            WaveformFile::open_with(path, &OpenOptions::new().io(IoMode::Read))?,
        ),
        ("auto", WaveformFile::open(path)?),
    ])
}

fn same_chunks(left: &[Chunk], right: &[Chunk], what: &str) {
    assert_eq!(left.len(), right.len(), "{what}: chunk count");
    for (a, b) in left.iter().zip(right) {
        assert_eq!(a.index(), b.index(), "{what}");
        assert_eq!(a.first_row(), b.first_row(), "{what}");
        assert_eq!(a.len(), b.len(), "{what}");
        for ((ida, x), (idb, y)) in a.columns().zip(b.columns()) {
            assert_eq!(ida, idb, "{what}");
            assert_eq!(x, y, "{what}: column {ida:?} of chunk {}", a.index());
        }
    }
}

/// Single-table binary files: the HSPICE examples, and one converted to a
/// binary SPICE3 raw file (contiguous rows).
fn direct_files(scratch: &Scratch) -> BoxResult<Vec<PathBuf>> {
    let raw = scratch.join("direct.raw");
    convert(example("test_2001.tr0"), &raw, &ConvertOptions::new())?;
    Ok(vec![
        example("PinToPinSim.tr0"),
        example("test_2001.tr0"),
        example("test_9601.tr0"),
        raw,
    ])
}

#[test]
fn parallel_reads_match_sequential_decoding() -> TestResult {
    let scratch = Scratch::new("direct_read")?;
    for path in direct_files(&scratch)? {
        let name = path.display().to_string();
        let file = WaveformFile::open(&path)?;
        let rows = file.row_count(0).ok_or("no row count")?;
        let selections = [
            ReadOptions::new(),
            ReadOptions::new().precision(Precision::F64),
            ReadOptions::new().ids([SignalId::from_index(2)]),
            ReadOptions::new().rows(rows / 3..rows / 3 + rows / 4 + 1),
        ];
        for options in selections {
            // no_cache keeps decoding on the sequential state machine.
            let expected = file.read(&options.clone().no_cache(true))?;
            for (how, file) in openings(&path)? {
                for count in [1, 3, 8] {
                    let got = file.read(&options.clone().threads(threads(count)?))?;
                    assert_eq!(
                        got.tables(),
                        expected.tables(),
                        "{name}, {how}, {count} threads"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn parallel_streams_match_sequential_decoding() -> TestResult {
    let scratch = Scratch::new("direct_stream")?;
    for path in direct_files(&scratch)? {
        let name = path.display().to_string();
        let file = WaveformFile::open(&path)?;
        let rows = file.row_count(0).ok_or("no row count")?;
        for options in [
            StreamOptions::new().chunk_rows(97),
            StreamOptions::new()
                .chunk_rows(1000)
                .rows(rows / 5..rows / 2)
                .ids([SignalId::from_index(1)]),
        ] {
            let expected = file
                .stream(&options.clone().no_cache(true))?
                .collect::<Result<Vec<_>, _>>()?;
            for (how, file) in openings(&path)? {
                let options = options.clone().threads(threads(4)?);
                let got = file.stream(&options)?.collect::<Result<Vec<_>, _>>()?;
                same_chunks(&got, &expected, &format!("{name}, {how}"));

                // Recycled buffers give the same chunks.
                let mut reader = file.stream(&options)?;
                let mut chunk = reader.empty_chunk();
                let mut recycled = Vec::new();
                while reader.next_into(&mut chunk)? {
                    recycled.push(chunk.clone());
                }
                same_chunks(&recycled, &expected, &format!("{name}, {how}, reused"));
            }
        }
    }
    Ok(())
}

#[test]
fn parallel_decoding_falls_back_on_truncated_data() -> TestResult {
    let bytes = std::fs::read(example("test_9601.tr0"))?;
    let cut = WaveformFile::from_bytes(bytes[..bytes.len() * 3 / 5].to_vec())?;
    let expected = cut.read(&ReadOptions::new().no_cache(true))?;
    for count in [1, 4] {
        let got = cut.read(&ReadOptions::new().threads(threads(count)?))?;
        assert_eq!(got.tables(), expected.tables(), "{count} threads");
    }
    let options = StreamOptions::new().chunk_rows(50);
    let expected = cut
        .stream(&options.clone().no_cache(true))?
        .collect::<Result<Vec<_>, _>>()?;
    let got = cut
        .stream(&options.clone().threads(threads(4)?))?
        .collect::<Result<Vec<_>, _>>()?;
    same_chunks(&got, &expected, "truncated stream");

    let mut strict = cut.stream(&options.strict(true).threads(threads(4)?))?;
    assert!(strict.any(|chunk| matches!(chunk, Err(Error::Truncated { .. }))));
    Ok(())
}

#[test]
fn truncated_raw_files_are_reported_when_strict() -> TestResult {
    let scratch = Scratch::new("direct_raw_cut")?;
    let raw = scratch.join("cut.raw");
    convert(example("test_2001.tr0"), &raw, &ConvertOptions::new())?;
    let bytes = std::fs::read(&raw)?;
    let cut = WaveformFile::from_bytes(bytes[..bytes.len() - 100].to_vec())?;
    let strict = ReadOptions::new().strict(true);
    for count in [1, 4] {
        let error = cut
            .read(&strict.clone().threads(threads(count)?))
            .err()
            .ok_or("expected an error")?;
        assert!(matches!(error, Error::Truncated { .. }), "{error}");
    }
    let mut stream = cut.stream(&StreamOptions::new().strict(true).threads(threads(4)?))?;
    assert!(stream.any(|chunk| matches!(chunk, Err(Error::Truncated { .. }))));
    Ok(())
}
