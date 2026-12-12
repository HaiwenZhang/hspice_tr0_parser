# hspice_tr0_parser

[English](README.md) | **简体中文** | [繁體中文](README.zh-TW.md) | [日本語](README.ja.md) | [한국어](README.ko.md)

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12+](https://img.shields.io/badge/Python-3.12%2B-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

高性能的 HSPICE 与 SPICE3/ngspice 波形文件读写库。提供 **Python**、**Rust**、**C/C++**、**Go**、**Java**、**WebAssembly** 接口，以及独立的**命令行工具**。

> **2.0 是不兼容升级。**迁移方法见 [docs/MIGRATION_2.md](docs/MIGRATION_2.md)。

## 特性

- **快**：按列分块解码，支持多线程，后台线程预读。1.9 GB 的文件在缓存中只要 0.2 秒读完，20.6 GB 的文件可以跑满磁盘带宽流式读取。
- **省内存**：保持文件原有精度（9601 文件为 `float32`）；流式读取的内存只取决于块大小；数组交给 NumPy 时不复制。
- **按需读取**：可以只读部分信号、一个时间窗、部分行或一个 sweep 点。时间窗通过记录索引直接定位，不扫描整个文件。
- **统一入口**：根据文件内容自动识别 HSPICE 二进制（9601/2001/2013）、HSPICE ASCII（`POST=2`）和 SPICE3 raw（二进制/ASCII，可含多个 plot）。
- **流式格式转换**：HSPICE 与 SPICE3 raw 之间双向转换；HSPICE 写出结果和 HSPICE 自身输出逐字节一致。
- **明确的错误**：各语言都有分类错误。数据被截断时默认保留完整的行，严格模式下直接报错。

## 支持的格式

| 格式 | 数值 | 扩展名 |
|---|---|---|
| HSPICE 9601 | `f32` | `.trN`、`.acN`、`.swN` |
| HSPICE 2001 | `f64` | `.trN`、`.acN`、`.swN` |
| HSPICE 2013 | 自变量 `f64`，信号 `f32` | `.trN`、`.acN`、`.swN` |
| HSPICE ASCII（`POST=2`） | 文本（只读） | `.trN`、`.acN`、`.swN` |
| SPICE3 / ngspice raw | 二进制或 ASCII，实数或复数 | `.raw` |

## 快速上手

**Python**

```python
import hspice_tr0_parser as hs

f = hs.open("sim.tr0")                          # 只读头部
print(f.analysis, f.signal_names)
vout = f["v(out)"]                              # NumPy 数组
wf = f.read(signals=["v(out)"], t0=1e-9, t1=2e-9)
for chunk in f.stream(chunk_rows=100_000):      # 内存占用固定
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

**命令行**

```bash
hspice-cli info sim.tr0
hspice-cli read sim.tr0 -s "v(out)" --t0 1e-9 --t1 2e-9 --values > vout.csv
hspice-cli convert sim.tr0 sim.raw
```

## 文档

| 主题 | 链接 |
|---|---|
| Python | [docs/api/python.md](docs/api/python.md) |
| Rust | [docs/api/rust.md](docs/api/rust.md) |
| C / C++ | [docs/api/c_cpp.md](docs/api/c_cpp.md) |
| Go | [docs/api/golang.md](docs/api/golang.md) |
| Java | [docs/api/java.md](docs/api/java.md) |
| WebAssembly | [docs/api/wasm.md](docs/api/wasm.md) |
| 命令行 | [docs/CLI.md](docs/CLI.md) |
| 流式读取 | [docs/STREAMING_API.md](docs/STREAMING_API.md) |
| 从 1.x 迁移 | [docs/MIGRATION_2.md](docs/MIGRATION_2.md) |
| 架构 | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| 文件格式 | [HSPICE](docs/HSPICE_TR0_FORMAT.md)、[SPICE3 raw](docs/SPICE3_RAW_FORMAT.md) |
| 性能优化 | [docs/PERFORMANCE_PLAN.md](docs/PERFORMANCE_PLAN.md) |

## 性能

测试机器为 Apple M4、16 GB 内存，文件均为 HSPICE 9601 瞬态分析结果。时间为墙钟时间，内存为峰值占用。

| 任务 | 1.x | 2.0 |
|---|---|---|
| 读取 1.9 GB 文件全部数据（已缓存） | 2.13 s，3.8 GB | **0.21 s**，1.9 GB |
| 流式读取 1.9 GB 文件全部数据（已缓存） | 2.04 s，111 MB | **0.31 s**，90 MB |
| 流式读取 20.6 GB 文件全部数据（未缓存） | 46.6 s，RSS 7.9 GB | **8.7 s**，RSS 78 MB |
| 读取 20.6 GB 文件中的一个信号（未缓存） | 31.5 s，RSS 7.9 GB | **8.7 s**，1.0 GB |
| 读取 20.6 GB 文件中 1% 的时间窗 | 全文件扫描 | **0.19 s** |

可用 `scripts/bench.sh FILE` 复现。

## 下载

每个 `v*` GitHub Release 包含：

- Python `cp312-abi3` wheel（CPython 3.12 及以上），覆盖 Linux、macOS、Windows，另有 sdist。
- `hspice-cli` 压缩包：Linux x86_64/aarch64、macOS Intel/Apple Silicon、Windows x86_64。
- 相同平台的 C 库和 `hspice_tr0_parser.h`（Go 和 Java 也使用它们）。
- 兼容 npm 的 WASM 包，以及 Java/JNA JAR。
- `SHA256SUMS`。

详见 [docs/RELEASING.md](docs/RELEASING.md)。

## 构建

```bash
cargo build --release                          # 所有 crate
maturin develop --release                      # 把 Python 包安装到当前虚拟环境
cargo build -p hspice-cli --release            # 命令行工具
cargo build -p hspice-ffi --release            # C 库
cd crates/hspice-wasm && wasm-pack build --target web --release

cargo test --workspace && python -m pytest tests
```

## 目录结构

```text
crates/hspice-core     Rust 核心库：格式、解码、I/O、写出
crates/hspice-python   Python 绑定（import hspice_tr0_parser）
crates/hspice-ffi      C ABI
crates/hspice-wasm     WebAssembly 绑定
crates/hspice-cli      命令行工具
crates/hspice-bench    基准测试程序（不发布）
python/                Python 包源码和类型存根
include/               C 头文件
java/                  Java/JNA 封装
docs/                  文档
tests/                 Python 测试
example/               HSPICE 示例文件和参考数据
```

## 许可证

Apache License 2.0，见 [LICENSE](LICENSE)。
