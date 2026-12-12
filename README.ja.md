# hspice_tr0_parser

[English](README.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | **日本語** | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12+](https://img.shields.io/badge/Python-3.12%2B-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

HSPICE と SPICE3/ngspice の波形ファイルを高速に読み書きするライブラリです。**Python**、**Rust**、**C/C++**、**Go**、**Java**、**WebAssembly** の API と、単体で動く**コマンドラインツール**を提供します。

> **2.0 は互換性のない変更を含みます。** 移行方法は [docs/MIGRATION_2.md](docs/MIGRATION_2.md) を参照してください。

## 特長

- **高速**：列単位のブロックデコード、マルチスレッド読み込み、バックグラウンドの先読みスレッド。1.9 GB のファイルはキャッシュ上なら 0.2 秒で読み込め、20.6 GB のファイルもディスク帯域いっぱいでストリーミングできます。
- **省メモリ**：ファイル本来の精度のまま保持します（9601 ファイルは `float32`）。ストリーミング時のメモリはチャンクサイズだけで決まり、NumPy へはコピーせずに渡します。
- **必要な部分だけ読む**：一部の信号、時間範囲、行範囲、sweep 点の 1 つだけを読めます。時間範囲はファイルを走査せず、レコードインデックスで直接位置を求めます。
- **入口は 1 つ**：HSPICE バイナリ（9601/2001/2013）、HSPICE ASCII（`POST=2`）、SPICE3 raw（バイナリ/ASCII、複数 plot）を内容から自動判別します。
- **ストリーミング形式変換**：HSPICE と SPICE3 raw を双方向に変換します。HSPICE 形式の出力は HSPICE 自身の出力とバイト単位で一致します。
- **明確なエラー**：どの言語でも型付きのエラーを返します。途中で切れたデータは完全な行だけを残し、strict モードではエラーにします。

## 対応フォーマット

| フォーマット | 値 | 拡張子 |
|---|---|---|
| HSPICE 9601 | `f32` | `.trN`、`.acN`、`.swN` |
| HSPICE 2001 | `f64` | `.trN`、`.acN`、`.swN` |
| HSPICE 2013 | スケール `f64`、信号 `f32` | `.trN`、`.acN`、`.swN` |
| HSPICE ASCII（`POST=2`） | テキスト（読み込みのみ） | `.trN`、`.acN`、`.swN` |
| SPICE3 / ngspice raw | バイナリまたは ASCII、実数または複素数 | `.raw` |

## クイックスタート

**Python**

```python
import hspice_tr0_parser as hs

f = hs.open("sim.tr0")                          # ヘッダーだけを読む
print(f.analysis, f.signal_names)
vout = f["v(out)"]                              # NumPy 配列
wf = f.read(signals=["v(out)"], t0=1e-9, t1=2e-9)
for chunk in f.stream(chunk_rows=100_000):      # メモリ使用量は一定
    chunk.scale, chunk["v(out)"]
hs.convert("sim.tr0", "sim.raw")
```

**Rust**

```rust
use hspice_core::{ReadOptions, WaveformFile};

let file = WaveformFile::open("sim.tr0")?;
let waveform = file.read(&ReadOptions::new().signals(["v(out)"]).scale_range(1e-9..=2e-9))?;
let vout = waveform.get("v(out)").unwrap().to_f64();
```

**コマンドライン**

```bash
hspice-cli info sim.tr0
hspice-cli read sim.tr0 -s "v(out)" --t0 1e-9 --t1 2e-9 --values > vout.csv
hspice-cli convert sim.tr0 sim.raw
```

## ドキュメント

| 項目 | リンク |
|---|---|
| Python | [docs/api/python.md](docs/api/python.md) |
| Rust | [docs/api/rust.md](docs/api/rust.md) |
| C / C++ | [docs/api/c_cpp.md](docs/api/c_cpp.md) |
| Go | [docs/api/golang.md](docs/api/golang.md) |
| Java | [docs/api/java.md](docs/api/java.md) |
| WebAssembly | [docs/api/wasm.md](docs/api/wasm.md) |
| コマンドライン | [docs/CLI.md](docs/CLI.md) |
| ストリーミング | [docs/STREAMING_API.md](docs/STREAMING_API.md) |
| 1.x からの移行 | [docs/MIGRATION_2.md](docs/MIGRATION_2.md) |
| アーキテクチャ | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| ファイル形式 | [HSPICE](docs/HSPICE_TR0_FORMAT.md)、[SPICE3 raw](docs/SPICE3_RAW_FORMAT.md) |
| 性能改善 | [docs/PERFORMANCE_PLAN.md](docs/PERFORMANCE_PLAN.md) |

## 性能

測定環境は Apple M4、メモリ 16 GB です。ファイルはすべて HSPICE 9601 の過渡解析結果です。時間は実時間、メモリはピーク使用量です。

| 処理 | 1.x | 2.0 |
|---|---|---|
| 1.9 GB ファイルを全部読む（キャッシュ済み） | 2.13 s、3.8 GB | **0.21 s**、1.9 GB |
| 1.9 GB ファイルを全部ストリーミング（キャッシュ済み） | 2.04 s、111 MB | **0.31 s**、90 MB |
| 20.6 GB ファイルを全部ストリーミング（未キャッシュ） | 46.6 s、RSS 7.9 GB | **8.7 s**、RSS 78 MB |
| 20.6 GB ファイルから信号を 1 つ読む（未キャッシュ） | 31.5 s、RSS 7.9 GB | **8.7 s**、1.0 GB |
| 20.6 GB ファイルの 1% の時間範囲を読む | 全体を走査 | **0.19 s** |

`scripts/bench.sh FILE` で再現できます。

## ダウンロード

各 `v*` GitHub Release には次のものが含まれます。

- Python `cp312-abi3` wheel（CPython 3.12 以降）。Linux、macOS、Windows 向けと sdist。
- `hspice-cli` のアーカイブ。Linux x86_64/aarch64、macOS Intel/Apple Silicon、Windows x86_64。
- 同じプラットフォーム向けの C ライブラリと `hspice_tr0_parser.h`（Go と Java も使用）。
- npm 互換の WASM パッケージと Java/JNA の JAR。
- `SHA256SUMS`。

詳しくは [docs/RELEASING.md](docs/RELEASING.md) を参照してください。

## ビルド

```bash
cargo build --release                          # すべての crate
maturin develop --release                      # Python パッケージを現在の venv にインストール
cargo build -p hspice-cli --release            # コマンドラインツール
cargo build -p hspice-ffi --release            # C ライブラリ
cd crates/hspice-wasm && wasm-pack build --target web --release

cargo test --workspace && python -m pytest tests
```

## ディレクトリ構成

```text
crates/hspice-core     Rust コアライブラリ：形式、デコード、I/O、書き出し
crates/hspice-python   Python バインディング（import hspice_tr0_parser）
crates/hspice-ffi      C ABI
crates/hspice-wasm     WebAssembly バインディング
crates/hspice-cli      コマンドラインツール
crates/hspice-bench    ベンチマーク用プログラム（非公開）
python/                Python パッケージのソースと型スタブ
include/               C ヘッダー
java/                  Java/JNA ラッパー
docs/                  ドキュメント
tests/                 Python テスト
example/               HSPICE のサンプルファイルと参照データ
```

## ライセンス

Apache License 2.0。[LICENSE](LICENSE) を参照してください。
