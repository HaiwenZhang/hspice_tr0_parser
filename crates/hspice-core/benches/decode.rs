//! Decoding benchmarks on synthetic in-memory files (no disk I/O), so
//! results reflect the decoder alone. For whole-file numbers on real data,
//! use `hspice-bench` (see `scripts/bench.sh`).

use std::num::NonZeroUsize;

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion, Throughput};
use hspice_core::{
    write_hspice_to, Analysis, Column, Metadata, PostVersion, Precision, ReadOptions, Signal,
    StreamOptions, Table, Threads, Waveform, WaveformFile,
};

const ROWS: usize = 200_000;
const SIGNALS: usize = 40;

fn synthetic(version: PostVersion) -> Vec<u8> {
    let mut columns = vec![Signal::new("TIME")];
    columns.extend((0..SIGNALS).map(|index| Signal::new(format!("v(n{index})"))));
    let metadata = Metadata::new("* bench", Analysis::Transient, columns).unwrap();
    let mut data = vec![Column::F64(
        (0..ROWS).map(|row| row as f64 * 1e-12).collect(),
    )];
    data.extend((0..SIGNALS).map(|signal| {
        Column::F64(
            (0..ROWS)
                .map(|row| ((row * (signal + 1)) as f64 * 1e-3).sin())
                .collect(),
        )
    }));
    let waveform = Waveform::new(metadata, vec![Table::new(None, data)]).unwrap();
    let mut bytes = Vec::new();
    write_hspice_to(&waveform, &mut bytes, version).unwrap();
    bytes
}

fn bench(c: &mut Criterion) {
    for version in [PostVersion::V9601, PostVersion::V2001] {
        let bytes = synthetic(version);
        let file = WaveformFile::from_bytes(bytes.clone()).unwrap();
        let mut group = c.benchmark_group(format!("decode-{version}"));
        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.sample_size(20);

        for threads in [1, 4] {
            let options =
                ReadOptions::new().threads(Threads::Fixed(NonZeroUsize::new(threads).unwrap()));
            group.bench_with_input(BenchmarkId::new("read", threads), &options, |b, options| {
                b.iter(|| file.read(options).unwrap());
            });
        }
        let wide = ReadOptions::new()
            .precision(Precision::F64)
            .threads(Threads::Fixed(NonZeroUsize::MIN));
        group.bench_function("read-f64", |b| b.iter(|| file.read(&wide).unwrap()));
        let one = ReadOptions::new().signals(["v(n7)"]);
        group.bench_function("read-one-signal", |b| b.iter(|| file.read(&one).unwrap()));
        let window = ReadOptions::new().scale_range(1e-7..=1.1e-7);
        group.bench_function("read-window", |b| b.iter(|| file.read(&window).unwrap()));
        let stream = StreamOptions::new().chunk_rows(16_384);
        group.bench_function("stream", |b| {
            b.iter(|| {
                let mut reader = file.stream(&stream).unwrap();
                let mut chunk = reader.empty_chunk();
                let mut rows = 0;
                while reader.next_into(&mut chunk).unwrap() {
                    rows += chunk.len();
                }
                assert_eq!(rows, ROWS);
            });
        });
        group.bench_function("open", |b| {
            b.iter_batched(
                || bytes.clone(),
                |bytes| WaveformFile::from_bytes(bytes).unwrap(),
                BatchSize::LargeInput,
            );
        });
        group.finish();
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
