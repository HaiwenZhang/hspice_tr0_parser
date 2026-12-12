# hspice_tr0_parser

[English](README.md) | [简体中文](README.zh-CN.md) | **繁體中文** | [日本語](README.ja.md) | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12+](https://img.shields.io/badge/Python-3.12%2B-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

高效能的 HSPICE 與 SPICE3/ngspice 波形檔讀寫函式庫。提供 **Python**、**Rust**、**C/C++**、**Go**、**Java**、**WebAssembly** 介面，以及獨立的**命令列工具**。

> **2.0 是不相容的升級。**遷移方式請見 [docs/MIGRATION_2.md](docs/MIGRATION_2.md)。

## 特色

- **快**：按欄分塊解碼，支援多執行緒，背景執行緒預讀。1.9 GB 的檔案在快取中只要 0.2 秒讀完，20.6 GB 的檔案可以跑滿磁碟頻寬串流讀取。
- **省記憶體**：維持檔案原本的精度（9601 檔案為 `float32`）；串流讀取的記憶體只取決於區塊大小；陣列交給 NumPy 時不複製。
- **按需讀取**：可以只讀部分訊號、一段時間窗、部分列或一個 sweep 點。時間窗透過記錄索引直接定位，不掃描整個檔案。
- **單一入口**：依檔案內容自動辨識 HSPICE 二進位（9601/2001/2013）、HSPICE ASCII（`POST=2`）和 SPICE3 raw（二進位/ASCII，可含多個 plot）。
- **串流格式轉換**：HSPICE 與 SPICE3 raw 雙向轉換；HSPICE 寫出結果和 HSPICE 本身的輸出逐位元組一致。
- **明確的錯誤**：各語言都有分類錯誤。資料被截斷時預設保留完整的列，嚴格模式下直接回報錯誤。

## 支援的格式

| 格式 | 數值 | 副檔名 |
|---|---|---|
| HSPICE 9601 | `f32` | `.trN`、`.acN`、`.swN` |
| HSPICE 2001 | `f64` | `.trN`、`.acN`、`.swN` |
| HSPICE 2013 | 自變數 `f64`，訊號 `f32` | `.trN`、`.acN`、`.swN` |
| HSPICE ASCII（`POST=2`） | 文字（唯讀） | `.trN`、`.acN`、`.swN` |
| SPICE3 / ngspice raw | 二進位或 ASCII，實數或複數 | `.raw` |

## 快速上手

**Python**

```python
import hspice_tr0_parser as hs

f = hs.open("sim.tr0")                          # 只讀標頭
print(f.analysis, f.signal_names)
vout = f["v(out)"]                              # NumPy 陣列
wf = f.read(signals=["v(out)"], t0=1e-9, t1=2e-9)
for chunk in f.stream(chunk_rows=100_000):      # 記憶體用量固定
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

**命令列**

```bash
hspice-cli info sim.tr0
hspice-cli read sim.tr0 -s "v(out)" --t0 1e-9 --t1 2e-9 --values > vout.csv
hspice-cli convert sim.tr0 sim.raw
```

## 文件

| 主題 | 連結 |
|---|---|
| Python | [docs/api/python.md](docs/api/python.md) |
| Rust | [docs/api/rust.md](docs/api/rust.md) |
| C / C++ | [docs/api/c_cpp.md](docs/api/c_cpp.md) |
| Go | [docs/api/golang.md](docs/api/golang.md) |
| Java | [docs/api/java.md](docs/api/java.md) |
| WebAssembly | [docs/api/wasm.md](docs/api/wasm.md) |
| 命令列 | [docs/CLI.md](docs/CLI.md) |
| 串流讀取 | [docs/STREAMING_API.md](docs/STREAMING_API.md) |
| 從 1.x 遷移 | [docs/MIGRATION_2.md](docs/MIGRATION_2.md) |
| 架構 | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| 檔案格式 | [HSPICE](docs/HSPICE_TR0_FORMAT.md)、[SPICE3 raw](docs/SPICE3_RAW_FORMAT.md) |
| 效能最佳化 | [docs/PERFORMANCE_PLAN.md](docs/PERFORMANCE_PLAN.md) |

## 效能

測試機器為 Apple M4、16 GB 記憶體，檔案皆為 HSPICE 9601 暫態分析結果。時間為實際經過時間，記憶體為峰值用量。

| 工作 | 1.x | 2.0 |
|---|---|---|
| 讀取 1.9 GB 檔案全部資料（已快取） | 2.13 s，3.8 GB | **0.21 s**，1.9 GB |
| 串流讀取 1.9 GB 檔案全部資料（已快取） | 2.04 s，111 MB | **0.31 s**，90 MB |
| 串流讀取 20.6 GB 檔案全部資料（未快取） | 46.6 s，RSS 7.9 GB | **8.7 s**，RSS 78 MB |
| 讀取 20.6 GB 檔案中的一個訊號（未快取） | 31.5 s，RSS 7.9 GB | **8.7 s**，1.0 GB |
| 讀取 20.6 GB 檔案中 1% 的時間窗 | 掃描整個檔案 | **0.19 s** |

可用 `scripts/bench.sh FILE` 重現。

## 下載

每個 `v*` GitHub Release 包含：

- Python `cp312-abi3` wheel（CPython 3.12 以上），涵蓋 Linux、macOS、Windows，另有 sdist。
- `hspice-cli` 壓縮檔：Linux x86_64/aarch64、macOS Intel/Apple Silicon、Windows x86_64。
- 相同平台的 C 函式庫和 `hspice_tr0_parser.h`（Go 和 Java 也使用它們）。
- 相容 npm 的 WASM 套件，以及 Java/JNA JAR。
- `SHA256SUMS`。

詳見 [docs/RELEASING.md](docs/RELEASING.md)。

## 建置

```bash
cargo build --release                          # 所有 crate
maturin develop --release                      # 把 Python 套件安裝到目前的虛擬環境
cargo build -p hspice-cli --release            # 命令列工具
cargo build -p hspice-ffi --release            # C 函式庫
cd crates/hspice-wasm && wasm-pack build --target web --release

cargo test --workspace && python -m pytest tests
```

## 目錄結構

```text
crates/hspice-core     Rust 核心函式庫：格式、解碼、I/O、寫出
crates/hspice-python   Python 繫結（import hspice_tr0_parser）
crates/hspice-ffi      C ABI
crates/hspice-wasm     WebAssembly 繫結
crates/hspice-cli      命令列工具
crates/hspice-bench    效能測試程式（不發布）
python/                Python 套件原始碼和型別存根
include/               C 標頭檔
java/                  Java/JNA 封裝
docs/                  文件
tests/                 Python 測試
example/               HSPICE 範例檔案和參考資料
```

## 授權

Apache License 2.0，見 [LICENSE](LICENSE)。
