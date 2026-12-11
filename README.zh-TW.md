# hspicetr0parser

[English](README.md) | [简体中文](README.zh-CN.md) | **繁體中文** | [日本語](README.ja.md) | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12–3.14](https://img.shields.io/badge/Python-3.12%20%7C%203.13%20%7C%203.14-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

高效能的 HSPICE 二進位檔案與 SPICE3 raw 檔案解析器，提供 **Python**、**Rust**、**C/C++**、**Go**、**Java**、**WebAssembly** API，以及獨立的**命令列工具**。

## 功能特色

- 🚀 **高效能**：以 Rust 實作的記憶體映射 I/O
- 📦 **多語言**：同一套程式碼提供 Python、Rust、C/C++、Go、Java 與 WASM 介面
- 🛠️ **獨立 CLI**：單一原生執行檔，不需要 Python 執行環境
- 🔄 **格式轉換**：HSPICE 與 SPICE3/ngspice `.raw` 之間雙向轉換
- 📊 **串流讀取**：以極低記憶體處理 GB 等級的檔案
- 📑 **CSV 匯出**：一次匯出，方便後續分析
- 🖥️ **跨平台**：Linux、macOS、Windows、瀏覽器

## 支援的格式

| 格式        | 類型           | 副檔名           |
| ----------- | -------------- | ---------------- |
| HSPICE 9601 | 二進位 float32 | .tr0, .ac0, .sw0 |
| HSPICE 2001 | 二進位 float64 | .tr0, .ac0, .sw0 |
| HSPICE 2013 | 二進位，自變數 float64、訊號 float32 | .tr0, .ac0, .sw0 |
| HSPICE ASCII（`POST=2`） | 固定寬度文字（唯讀） | .tr0, .ac0, .sw0 |
| SPICE3 Raw  | 二進位/ASCII   | .raw             |

## API 文件

| 語言       | 文件                                     |
| ---------- | ---------------------------------------- |
| **Python** | [docs/api/python.md](docs/api/python.md) |
| **Rust**   | [docs/api/rust.md](docs/api/rust.md)     |
| **C/C++**  | [docs/api/c_cpp.md](docs/api/c_cpp.md)   |
| **Go**     | [docs/api/golang.md](docs/api/golang.md) |
| **Java**   | [docs/api/java.md](docs/api/java.md)     |
| **WASM**   | [docs/api/wasm.md](docs/api/wasm.md)     |

## 發行下載

推送 `v*` 標籤會建置一個 GitHub Release，內容包括：

- 相容 Python 3.12、3.13、3.14 的 Python `cp312-abi3` wheel（Linux、macOS、Windows），以及原始碼套件。
- 獨立 CLI 壓縮檔：Linux x86_64/aarch64、macOS Intel/Apple Silicon、Windows x86_64。
- 上述原生平台的 C ABI 靜態/動態函式庫與 `hspice_tr0_parser.h`。Go 透過 CGO 使用這些函式庫。
- 相容 npm 的 WASM 套件，以及 Java/JNA 封裝 JAR 與 Maven POM。
- 所有附件的 `SHA256SUMS`。

GitHub 也會自動提供儲存庫原始碼壓縮檔。產出物矩陣與發行流程請見
[docs/RELEASING.md](docs/RELEASING.md)。

## 命令列工具

`hspice-cli` 以子命令對應 Python API，不需任何執行環境即可使用。GitHub Releases
提供 Linux / macOS / Windows 預先編譯的執行檔；也可以從原始碼建置：

```bash
cargo build -p hspice-cli --release
./target/release/hspice-cli --help
```

| 子命令              | 說明                                                                |
| ------------------- | ------------------------------------------------------------------- |
| `info <FILE>`       | 只輸出檔案標頭（速度快，不讀取資料）                                |
| `read <FILE>`       | 讀取 HSPICE 檔案；`--json` 輸出結構化資料，`--signal NAME` 匯出單一訊號 |
| `read-raw <FILE>`   | 讀取 SPICE3 raw 檔案（自動辨識二進位 / ASCII）                      |
| `convert <IN> <OUT>` | HSPICE ↔ SPICE3 raw 互轉；輸出 HSPICE 時使用 `--post-version 9601\|2001\|2013` |
| `stream <FILE>`     | 以 JSON Lines 串流輸出資料區塊（`--chunk-size`、`--signal`）        |
| `export <FILE>`     | 匯出為 CSV（`--output`、`--format auto\|hspice\|raw`、`--signal`、`--delimiter`） |

全域選項：`--log-level trace|debug|info|warn|error`（預設 `warn`）。

範例：

```bash
hspice-cli info simulation.tr0
hspice-cli read simulation.tr0 --json | jq .num_points
hspice-cli convert simulation.tr0 simulation.raw
hspice-cli convert simulation.raw simulation.tr0
hspice-cli convert simulation.raw simulation.tr0 --post-version 2001
hspice-cli export simulation.tr0 --signal TIME --signal "v(out" -o out.csv
hspice-cli stream huge.tr0 --chunk-size 50000 | process_each_chunk.py
```

暫態分析輸出使用 `.tr0`，AC 使用 `.ac0`，DC 使用 `.sw0`。預設版本為 `9601`，因為它相容的
WaveView 版本最廣；`2001` 保留雙精度；`2013` 自變數使用雙精度、訊號使用單精度。寫入器重現了
`example/` 中檔案的固定寬度標頭與記錄結構；往返測試可逐位元組還原 9601 TR0、2001 TR0、
9601 AC0 與 9601 SW0 參考檔案。

## 專案結構

```
hspice_tr0_parser/
├── Cargo.toml               # Workspace 定義
├── pyproject.toml           # Python 套件設定
├── hspice_tr0_parser.py     # Python 封裝
├── crates/
│   ├── hspice-core/         # 純 Rust 函式庫
│   ├── hspice-python/       # Python 繫結（PyO3）
│   ├── hspice-ffi/          # C FFI 繫結
│   ├── hspice-wasm/         # WebAssembly 繫結
│   └── hspice-cli/          # 獨立命令列工具
├── include/                  # C 標頭檔
├── docs/                     # 文件
│   ├── ARCHITECTURE.md
│   └── api/
├── tests/                    # Python 整合測試
└── example/                  # HSPICE 範例檔案
```

## 建置

```bash
# 建置所有 Rust crate
cargo build --release

# 建置 Python 擴充模組
maturin develop --release

# 建置 C 靜態函式庫
cargo build -p hspice-ffi --release

# 建置獨立 CLI
cargo build -p hspice-cli --release

# 建置 WASM（需要 wasm-pack）
cd crates/hspice-wasm && wasm-pack build --target web

# 執行測試
cargo test -p hspice-core
pytest tests/ -v
```

## 架構

多 crate workspace 的設計請見 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

## 授權

Apache License 2.0，詳見 [LICENSE](LICENSE) 檔案。
