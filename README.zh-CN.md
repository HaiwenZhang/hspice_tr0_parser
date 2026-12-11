# hspicetr0parser

[English](README.md) | **简体中文** | [繁體中文](README.zh-TW.md) | [日本語](README.ja.md) | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12–3.14](https://img.shields.io/badge/Python-3.12%20%7C%203.13%20%7C%203.14-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

高性能的 HSPICE 二进制文件与 SPICE3 raw 文件解析器，提供 **Python**、**Rust**、**C/C++**、**Go**、**Java**、**WebAssembly** API，以及独立的**命令行工具**。

## 功能特性

- 🚀 **高性能**：基于 Rust 的内存映射 I/O
- 📦 **多语言**：同一套代码提供 Python、Rust、C/C++、Go、Java 和 WASM 接口
- 🛠️ **独立 CLI**：单个原生可执行文件，无需 Python 运行时
- 🔄 **格式转换**：HSPICE 与 SPICE3/ngspice `.raw` 之间双向转换
- 📊 **流式读取**：以极低内存处理 GB 级文件
- 📑 **CSV 导出**：一次性导出，便于后续分析
- 🖥️ **跨平台**：Linux、macOS、Windows、浏览器

## 支持的格式

| 格式        | 类型           | 扩展名           |
| ----------- | -------------- | ---------------- |
| HSPICE 9601 | 二进制 float32 | .tr0, .ac0, .sw0 |
| HSPICE 2001 | 二进制 float64 | .tr0, .ac0, .sw0 |
| HSPICE 2013 | 二进制，自变量 float64、信号 float32 | .tr0, .ac0, .sw0 |
| HSPICE ASCII（`POST=2`） | 定宽文本（只读） | .tr0, .ac0, .sw0 |
| SPICE3 Raw  | 二进制/ASCII   | .raw             |

## API 文档

| 语言       | 文档                                     |
| ---------- | ---------------------------------------- |
| **Python** | [docs/api/python.md](docs/api/python.md) |
| **Rust**   | [docs/api/rust.md](docs/api/rust.md)     |
| **C/C++**  | [docs/api/c_cpp.md](docs/api/c_cpp.md)   |
| **Go**     | [docs/api/golang.md](docs/api/golang.md) |
| **Java**   | [docs/api/java.md](docs/api/java.md)     |
| **WASM**   | [docs/api/wasm.md](docs/api/wasm.md)     |

## 发布下载

推送 `v*` 标签会构建一个 GitHub Release，包含：

- 兼容 Python 3.12、3.13、3.14 的 Python `cp312-abi3` wheel（Linux、macOS、Windows），以及源码包。
- 独立 CLI 压缩包：Linux x86_64/aarch64、macOS Intel/Apple Silicon、Windows x86_64。
- 上述原生平台的 C ABI 静态/动态库及 `hspice_tr0_parser.h`。Go 通过 CGO 使用这些库。
- 兼容 npm 的 WASM 包，以及 Java/JNA 封装 JAR 和 Maven POM。
- 所有附件的 `SHA256SUMS`。

GitHub 还会自动提供仓库源码压缩包。产物矩阵与发布流程见
[docs/RELEASING.md](docs/RELEASING.md)。

## 命令行工具

`hspice-cli` 以子命令形式对应 Python API，无需任何运行时即可使用。GitHub Releases
提供 Linux / macOS / Windows 预编译程序；也可以从源码构建：

```bash
cargo build -p hspice-cli --release
./target/release/hspice-cli --help
```

| 子命令              | 说明                                                                |
| ------------------- | ------------------------------------------------------------------- |
| `info <FILE>`       | 只打印文件头（速度快，不读取数据）                                  |
| `read <FILE>`       | 读取 HSPICE 文件；`--json` 输出结构化数据，`--signal NAME` 导出单个信号 |
| `read-raw <FILE>`   | 读取 SPICE3 raw 文件（自动识别二进制 / ASCII）                      |
| `convert <IN> <OUT>` | HSPICE ↔ SPICE3 raw 互转；输出 HSPICE 时用 `--post-version 9601\|2001\|2013` |
| `stream <FILE>`     | 以 JSON Lines 流式输出数据块（`--chunk-size`、`--signal`）          |
| `export <FILE>`     | 导出为 CSV（`--output`、`--format auto\|hspice\|raw`、`--signal`、`--delimiter`） |

全局选项：`--log-level trace|debug|info|warn|error`（默认 `warn`）。

示例：

```bash
hspice-cli info simulation.tr0
hspice-cli read simulation.tr0 --json | jq .num_points
hspice-cli convert simulation.tr0 simulation.raw
hspice-cli convert simulation.raw simulation.tr0
hspice-cli convert simulation.raw simulation.tr0 --post-version 2001
hspice-cli export simulation.tr0 --signal TIME --signal "v(out" -o out.csv
hspice-cli stream huge.tr0 --chunk-size 50000 | process_each_chunk.py
```

瞬态分析输出用 `.tr0`，AC 用 `.ac0`，DC 用 `.sw0`。默认版本为 `9601`，因为它兼容的
WaveView 版本最广；`2001` 保留双精度；`2013` 自变量用双精度、信号用单精度。写入器复现了
`example/` 中文件的定宽文件头与记录结构；往返测试可逐字节还原 9601 TR0、2001 TR0、
9601 AC0 和 9601 SW0 参考文件。

## 项目结构

```
hspice_tr0_parser/
├── Cargo.toml               # Workspace 定义
├── pyproject.toml           # Python 包配置
├── hspice_tr0_parser.py     # Python 封装
├── crates/
│   ├── hspice-core/         # 纯 Rust 库
│   ├── hspice-python/       # Python 绑定（PyO3）
│   ├── hspice-ffi/          # C FFI 绑定
│   ├── hspice-wasm/         # WebAssembly 绑定
│   └── hspice-cli/          # 独立命令行工具
├── include/                  # C 头文件
├── docs/                     # 文档
│   ├── ARCHITECTURE.md
│   └── api/
├── tests/                    # Python 集成测试
└── example/                  # HSPICE 示例文件
```

## 构建

```bash
# 构建所有 Rust crate
cargo build --release

# 构建 Python 扩展
maturin develop --release

# 构建 C 静态库
cargo build -p hspice-ffi --release

# 构建独立 CLI
cargo build -p hspice-cli --release

# 构建 WASM（需要 wasm-pack）
cd crates/hspice-wasm && wasm-pack build --target web

# 运行测试
cargo test -p hspice-core
pytest tests/ -v
```

## 架构

多 crate workspace 的设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

## 许可证

Apache License 2.0，详见 [LICENSE](LICENSE) 文件。
