//! Decoding benchmarks on synthetic in-memory files (no disk I/O), so
//! results reflect the decoder alone. For whole-file numbers on real data,
//! use `hspice-bench` (see `scripts/bench.sh`).

#![expect(
    missing_docs,
    reason = "criterion_group! generates an undocumented public function"
)]

use std::error::Error;
use std::num::NonZeroUsize;

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion, Throughput};
use hspice_core::{
    write_hspice_to, Analysis, Column, Metadata, PostVersion, Precision, ReadOptions, Signal,
    StreamOptions, Table, Threads, Waveform, WaveformFile,
};

const ROWS: u32 = 200_000;
const SIGNALS: u32 = 40;

fn synthetic(version: PostVersion) -> hspice_core::Result<Vec<u8>> {
    let mut columns = vec![Signal::new("TIME")];
    columns.extend((0..SIGNALS).map(|index| Signal::new(format!("v(n{index})"))));
    let metadata = Metadata::new("* bench", Analysis::Transient, columns)?;
    let mut data = vec![Column::F64(
        (0..ROWS).map(|row| f64::from(row) * 1e-12).collect(),
    )];
    data.extend((0..SIGNALS).map(|signal| {
        Column::F64(
            (0..ROWS)
                .map(|row| (f64::from(row * (signal + 1)) * 1e-3).sin())
                .collect(),
        )
    }));
    let waveform = Waveform::new(metadata, vec![Table::new(None, data)])?;
    let mut bytes = Vec::new();
    write_hspice_to(&waveform, &mut bytes, version)?;
    Ok(bytes)
}

/// Streams the whole file, returning the number of rows seen.
fn stream_rows(file: &WaveformFile, options: &StreamOptions) -> hspice_core::Result<usize> {
    let mut reader = file.stream(options)?;
    let mut chunk = reader.empty_chunk();
    let mut rows = 0;
    while reader.next_into(&mut chunk)? {
        rows += chunk.len();
    }
    Ok(rows)
}

/// Registers every benchmark. Each case runs once up front so a decoding
/// error fails the run instead of being timed.
fn run(c: &mut Criterion) -> Result<(), Box<dyn Error>> {
    let four = NonZeroUsize::new(4).ok_or("thread count is zero")?;
    for version in [PostVersion::V9601, PostVersion::V2001] {
        let bytes = synthetic(version)?;
        let file = WaveformFile::from_bytes(bytes.clone())?;
        let mut group = c.benchmark_group(format!("decode-{version}"));
        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.sample_size(20);

        for threads in [NonZeroUsize::MIN, four] {
            let options = ReadOptions::new().threads(Threads::Fixed(threads));
            file.read(&options)?;
            group.bench_with_input(BenchmarkId::new("read", threads), &options, |b, options| {
                b.iter(|| file.read(options));
            });
        }
        let wide = ReadOptions::new()
            .precision(Precision::F64)
            .threads(Threads::Fixed(NonZeroUsize::MIN));
        let one = ReadOptions::new().signals(["v(n7)"]);
        let window = ReadOptions::new().scale_range(1e-7..=1.1e-7);
        for (name, options) in [
            ("read-f64", &wide),
            ("read-one-signal", &one),
            ("read-window", &window),
        ] {
            file.read(options)?;
            group.bench_function(name, |b| b.iter(|| file.read(options)));
        }
        let stream = StreamOptions::new().chunk_rows(16_384);
        if stream_rows(&file, &stream)? != usize::try_from(ROWS)? {
            return Err("stream returned the wrong number of rows".into());
        }
        group.bench_function("stream", |b| b.iter(|| stream_rows(&file, &stream)));
        group.bench_function("open", |b| {
            b.iter_batched(
                || bytes.clone(),
                WaveformFile::from_bytes,
                BatchSize::LargeInput,
            );
        });
        group.finish();
    }
    Ok(())
}

fn bench(c: &mut Criterion) {
    if let Err(error) = run(c) {
        eprintln!("benchmark setup failed: {error}");
        std::process::exit(1);
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
