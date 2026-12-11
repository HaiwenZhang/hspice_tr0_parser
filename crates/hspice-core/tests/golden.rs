//! Checks decoded values against checksums produced by the 1.x reader.
//!
//! `tests/golden/examples.json` covers the files in `example/`. Larger real
//! files can be checked with the ignored test `real_files`, which reads
//! `$HSPICE_REAL_DIR/golden.json` (same format) and the files beside it.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use hspice_core::{Column, Precision, ReadOptions, StreamOptions, Threads, WaveformFile};
use serde_json::Value;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Running checksums of one file, in the 1.x golden format.
#[derive(Debug, PartialEq)]
struct Digest {
    names: Vec<String>,
    complex: Vec<bool>,
    rows: Vec<u64>,
    sweeps: Vec<Option<f64>>,
    hashes: Vec<u64>,
}

impl Digest {
    fn new(file: &WaveformFile) -> Self {
        let columns = file.metadata().columns();
        Self {
            names: columns.iter().map(|signal| signal.name.clone()).collect(),
            complex: columns.iter().map(|signal| signal.complex).collect(),
            rows: Vec::new(),
            sweeps: Vec::new(),
            hashes: vec![FNV_OFFSET; columns.len()],
        }
    }

    fn add(&mut self, table: usize, sweep: Option<f64>, columns: &[Option<Column>]) {
        if self.rows.len() <= table {
            self.rows.resize(table + 1, 0);
            self.sweeps.resize(table + 1, None);
        }
        self.sweeps[table] = sweep;
        for (index, column) in columns.iter().enumerate() {
            let column = column.as_ref().expect("all columns selected");
            if index == 0 {
                self.rows[table] += column.len() as u64;
            }
            let hash = &mut self.hashes[index];
            for row in 0..column.len() {
                let (re, im) = column.get(row).unwrap();
                fnv(hash, re);
                if column.is_complex() {
                    fnv(hash, im);
                }
            }
        }
    }

    fn expect(golden: &Value) -> Self {
        let columns = golden["columns"].as_array().unwrap();
        Self {
            names: columns
                .iter()
                .map(|c| c["name"].as_str().unwrap().to_owned())
                .collect(),
            complex: columns
                .iter()
                .map(|c| c["complex"].as_bool().unwrap())
                .collect(),
            rows: golden["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.as_u64().unwrap())
                .collect(),
            sweeps: golden["sweep_values"]
                .as_array()
                .unwrap()
                .iter()
                .map(Value::as_f64)
                .collect(),
            hashes: columns
                .iter()
                .map(|c| u64::from_str_radix(c["fnv64"].as_str().unwrap(), 16).unwrap())
                .collect(),
        }
    }
}

fn fnv(hash: &mut u64, value: f64) {
    for byte in value.to_bits().to_le_bytes() {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

fn digest_read(file: &WaveformFile, options: &ReadOptions) -> Digest {
    let waveform = file.read(options).unwrap();
    let mut digest = Digest::new(file);
    for (index, table) in waveform.into_tables().into_iter().enumerate() {
        let sweep = table.sweep_value();
        digest.add(index, sweep, &table.into_columns());
    }
    digest
}

fn digest_stream(file: &WaveformFile, options: &StreamOptions, chunk_rows: usize) -> Digest {
    let mut chunks = file.stream(options).unwrap();
    let mut chunk = chunks.empty_chunk();
    let mut digest = Digest::new(file);
    while chunks.next_into(&mut chunk).unwrap() {
        assert!(chunk.len() <= chunk_rows);
        let columns: Vec<Option<Column>> = (0..digest.names.len())
            .map(|index| {
                chunk
                    .column(hspice_core::SignalId::from_index(index))
                    .cloned()
            })
            .collect();
        digest.add(chunk.table(), chunk.sweep_value(), &columns);
    }
    digest
}

fn golden(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn example_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example")
}

#[test]
fn examples_match_1x_checksums() {
    let golden = golden(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/examples.json"));
    let files = golden.as_object().unwrap();
    assert!(files.len() >= 7);
    for (name, expected) in files {
        let expected = Digest::expect(expected);
        let file = WaveformFile::open(example_dir().join(name)).unwrap();
        let cases = [
            ("read", digest_read(&file, &ReadOptions::new())),
            (
                "read f64",
                digest_read(&file, &ReadOptions::new().precision(Precision::F64)),
            ),
            (
                "read 3 threads",
                digest_read(
                    &file,
                    &ReadOptions::new().threads(Threads::Fixed(NonZeroUsize::new(3).unwrap())),
                ),
            ),
            (
                "stream 1000",
                digest_stream(&file, &StreamOptions::new().chunk_rows(1000), 1000),
            ),
            (
                "stream 7",
                digest_stream(&file, &StreamOptions::new().chunk_rows(7), 7),
            ),
        ];
        for (case, digest) in cases {
            assert_eq!(digest, expected, "{name}: {case}");
        }
        let from_bytes =
            WaveformFile::from_bytes(std::fs::read(example_dir().join(name)).unwrap()).unwrap();
        assert_eq!(
            digest_read(&from_bytes, &ReadOptions::new()),
            expected,
            "{name}: from_bytes"
        );
    }
}

/// Run with `HSPICE_REAL_DIR=/path cargo test --release -- --ignored real_files`.
#[test]
#[ignore = "needs large files outside the repository"]
fn real_files() {
    let Ok(dir) = std::env::var("HSPICE_REAL_DIR") else {
        eprintln!("HSPICE_REAL_DIR is not set");
        return;
    };
    let dir = PathBuf::from(dir);
    let golden = golden(&dir.join("golden.json"));
    for (name, expected) in golden.as_object().unwrap() {
        let path = dir.join(name);
        if !path.exists() {
            eprintln!("skipping {name}: not found");
            continue;
        }
        let expected = Digest::expect(expected);
        let file = WaveformFile::open(&path).unwrap();
        let started = std::time::Instant::now();
        let digest = digest_stream(&file, &StreamOptions::new().chunk_rows(1 << 20), 1 << 20);
        eprintln!("{name}: stream {:?}", started.elapsed());
        assert_eq!(digest, expected, "{name}: stream");
        if std::fs::metadata(&path).unwrap().len() < 4 << 30 {
            let started = std::time::Instant::now();
            let digest = digest_read(&file, &ReadOptions::new());
            eprintln!("{name}: read {:?}", started.elapsed());
            assert_eq!(digest, expected, "{name}: read");
        }
    }
}
