# hspicetr0parser

[English](README.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | **日本語** | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12–3.14](https://img.shields.io/badge/Python-3.12%20%7C%203.13%20%7C%203.14-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

HSPICE バイナリファイルと SPICE3 raw ファイルを読み込む高性能パーサーです。**Python**、**Rust**、**C/C++**、**Go**、**Java**、**WebAssembly** の API と、単体で動く**コマンドラインツール**を提供します。

## 特長

- 🚀 **高性能**：Rust によるメモリマップド I/O
- 📦 **多言語対応**：1 つのコードベースから Python、Rust、C/C++、Go、Java、WASM を提供
- 🛠️ **スタンドアロン CLI**：ネイティブ実行ファイル 1 つで動作し、Python ランタイムは不要
- 🔄 **形式変換**：HSPICE と SPICE3/ngspice `.raw` の双方向変換
- 📊 **ストリーミング**：GB 単位のファイルを最小限のメモリで処理
- 📑 **CSV エクスポート**：後段の解析向けに一括出力
- 🖥️ **クロスプラットフォーム**：Linux、macOS、Windows、ブラウザ

## 対応形式

| 形式        | 種類           | 拡張子           |
| ----------- | -------------- | ---------------- |
| HSPICE 9601 | バイナリ float32 | .tr0, .ac0, .sw0 |
| HSPICE 2001 | バイナリ float64 | .tr0, .ac0, .sw0 |
| HSPICE 2013 | バイナリ（独立変数 float64、信号 float32） | .tr0, .ac0, .sw0 |
| HSPICE ASCII（`POST=2`） | 固定幅テキスト（読み込みのみ） | .tr0, .ac0, .sw0 |
| SPICE3 Raw  | バイナリ/ASCII | .raw             |

## API ドキュメント

| 言語       | ドキュメント                             |
| ---------- | ---------------------------------------- |
| **Python** | [docs/api/python.md](docs/api/python.md) |
| **Rust**   | [docs/api/rust.md](docs/api/rust.md)     |
| **C/C++**  | [docs/api/c_cpp.md](docs/api/c_cpp.md)   |
| **Go**     | [docs/api/golang.md](docs/api/golang.md) |
| **Java**   | [docs/api/java.md](docs/api/java.md)     |
| **WASM**   | [docs/api/wasm.md](docs/api/wasm.md)     |

## リリースのダウンロード

`v*` タグをプッシュすると、次の内容を含む GitHub Release が 1 つビルドされます。

- Python 3.12、3.13、3.14 に対応した Python `cp312-abi3` wheel（Linux、macOS、Windows）とソース配布物。
- スタンドアロン CLI のアーカイブ：Linux x86_64/aarch64、macOS Intel/Apple Silicon、Windows x86_64。
- 同じネイティブ環境向けの C ABI 静的/動的ライブラリと `hspice_tr0_parser.h`。Go からは CGO 経由で利用します。
- npm 互換の WASM パッケージ、Java/JNA ラッパーの JAR と Maven POM。
- すべての添付ファイルの `SHA256SUMS`。

リポジトリのソースアーカイブは GitHub が自動的に提供します。成果物の一覧とリリース手順は
[docs/RELEASING.md](docs/RELEASING.md) を参照してください。

## コマンドラインツール

`hspice-cli` は Python API をサブコマンドとして提供するため、ランタイムなしで利用できます。
Linux / macOS / Windows 向けのビルド済みバイナリは GitHub Releases にあります。ソースからビルドする場合：

```bash
cargo build -p hspice-cli --release
./target/release/hspice-cli --help
```

| サブコマンド        | 説明                                                                |
| ------------------- | ------------------------------------------------------------------- |
| `info <FILE>`       | ファイルヘッダーのみを表示（高速、データは読み込まない）            |
| `read <FILE>`       | HSPICE ファイルを読み込む。`--json` で構造化出力、`--signal NAME` で信号を 1 つ出力 |
| `read-raw <FILE>`   | SPICE3 raw ファイルを読み込む（バイナリ / ASCII を自動判別）        |
| `convert <IN> <OUT>` | HSPICE ↔ SPICE3 raw の変換。HSPICE 出力時は `--post-version 9601\|2001\|2013` |
| `stream <FILE>`     | チャンクを JSON Lines でストリーム出力（`--chunk-size`、`--signal`） |
| `export <FILE>`     | CSV にエクスポート（`--output`、`--format auto\|hspice\|raw`、`--signal`、`--delimiter`） |

グローバルオプション：`--log-level trace|debug|info|warn|error`（既定値 `warn`）。

使用例：

```bash
hspice-cli info simulation.tr0
hspice-cli read simulation.tr0 --json | jq .num_points
hspice-cli convert simulation.tr0 simulation.raw
hspice-cli convert simulation.raw simulation.tr0
hspice-cli convert simulation.raw simulation.tr0 --post-version 2001
hspice-cli export simulation.tr0 --signal TIME --signal "v(out" -o out.csv
hspice-cli stream huge.tr0 --chunk-size 50000 | process_each_chunk.py
```

過渡解析の出力には `.tr0`、AC には `.ac0`、DC には `.sw0` を使います。既定のバージョン `9601`
は最も多くの WaveView バージョンに対応します。`2001` は倍精度を保持し、`2013` は独立変数を倍精度、
信号を単精度で保存します。ライターは `example/` 内のファイルと同じ固定幅ヘッダーとレコード構造を
再現し、往復テストでは 9601 TR0、2001 TR0、9601 AC0、9601 SW0 の参照ファイルをバイト単位で再現します。

## プロジェクト構成

```
hspice_tr0_parser/
├── Cargo.toml               # Workspace 定義
├── pyproject.toml           # Python パッケージ設定
├── hspice_tr0_parser.py     # Python ラッパー
├── crates/
│   ├── hspice-core/         # 純粋な Rust ライブラリ
│   ├── hspice-python/       # Python バインディング（PyO3）
│   ├── hspice-ffi/          # C FFI バインディング
│   ├── hspice-wasm/         # WebAssembly バインディング
│   └── hspice-cli/          # スタンドアロンのコマンドラインツール
├── include/                  # C ヘッダーファイル
├── docs/                     # ドキュメント
│   ├── ARCHITECTURE.md
│   └── api/
├── tests/                    # Python 統合テスト
└── example/                  # HSPICE サンプルファイル
```

## ビルド

```bash
# すべての Rust crate をビルド
cargo build --release

# Python 拡張モジュールをビルド
maturin develop --release

# C 静的ライブラリをビルド
cargo build -p hspice-ffi --release

# スタンドアロン CLI をビルド
cargo build -p hspice-cli --release

# WASM をビルド（wasm-pack が必要）
cd crates/hspice-wasm && wasm-pack build --target web

# テストを実行
cargo test -p hspice-core
pytest tests/ -v
```

## アーキテクチャ

マルチ crate workspace の設計は [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) を参照してください。

## ライセンス

Apache License 2.0。詳細は [LICENSE](LICENSE) ファイルを参照してください。
