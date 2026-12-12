# hspice-core 2.0 代码优化与提升计划

> 状态：已实施（2026-12-11），实测结果和与计划的偏差见第 11 节
> 范围：架构、算法、正确性、对外 API，以及读取速度、CPU 占用、内存占用
> 依据：对现有代码的完整 review（第 2 节），以及在 4 个本地真实 tr0 文件（不在仓库中）上的实测基线和 profile（第 3 节）
> 兼容性决策：**2.0.0 尚未发布**（最新的 tag 是 v1.5.0）。所有对外 API（Rust、Python、WASM、C FFI、Java、CLI）都可以重新设计，**不保留与 1.x 的兼容**，只提供迁移指南

---

## 目录

1. 摘要
2. Review 问题清单（架构、算法、正确性）
3. 性能基线与瓶颈分析
4. 指标与目标
5. 目标架构
6. 2.0 对外 API 设计
7. 分阶段实施计划
8. 版本安排
9. 风险与待确认事项
10. 附录：基线复现
11. 实施结果

---

## 1. 摘要

**现在做得好的地方：** 核心解析是分层的单遍 O(N) 流水线（mmap → 记录分帧 → 零拷贝 `RawBlock` → `DataCursor` → `DataTableBuilder` 行转列状态机）。解码器按格式和字节序单态化；跨记录的行和数值通过 `carry` 正确拼接，并且只在行边界识别 end marker。全量读取和流式读取共用同一个 builder，ASCII 和二进制共用同一个状态机。

**主要问题：**

1. **CPU：** 解码内核占 90% 的时间，热缓存吞吐只有 0.9 GB/s。改成按列分块转置后，实验测得单线程快 4.9 倍、8 线程快 9 倍。
2. **I/O：** mmap 冷读只有 0.66 GB/s，而同一块盘的上限是 2.29 GB/s；读 20 GB 文件时进程 RSS 涨到 7.9 GB。
3. **内存：** 9601 格式的 f32 数据被扩成 f64 存储，内存翻倍却不增加任何精度。20 GB 的 `PI.tr0` 全量读取需要 41 GB，在本机读不了；API 也没有按信号或按时间窗读取的能力。
4. **架构：** 有两套不一致的解析栈（HSPICE 和 SPICE3 raw）；统一结果类型的不变量在不同格式之间不一致；错误类型太弱；API 泄漏了内部类型；WASM 每次调用都重新解析整个文件。
5. **正确性：** 存在静默丢数据、名字和数据错位、来自不可信文件头的巨量分配、实际从未运行的测试等问题。

**目标：** 在 2.0.0 一次性确定新的 API 形态（以 `WaveformFile` 句柄为核心，原生精度存储，结构化错误），同时修复所有正确性问题并重写解码内核。I/O 后端、记录索引、并行解码等优化放在 2.x 中逐步加入，它们都不需要再改 API。

| 场景 | 现在 | 目标 |
|---|---|---|
| 1.88 GB 文件全量读取（热缓存） | 2.13 s / 3.77 GB | ≤ 0.4 s / 1.9 GB |
| 1.88 GB 文件流式读取全部信号（热缓存） | 2.04 s | ≤ 0.4 s |
| 20.6 GB `PI.tr0` 流式读取（冷数据） | 46.6 s，RSS 7.9 GB | ≤ 10 s，RSS ≤ 200 MB |
| 20.6 GB `PI.tr0` 读取单个信号的完整波形 | 无法完成（需要 41 GB） | ≤ 10 s，约 0.5 GB |
| 20.6 GB `PI.tr0` 读取某个时间窗 | 无法完成 | 打开 ≤ 50 ms，读取耗时和窗口大小成正比 |

---

## 2. Review 问题清单

编号在后文中引用。严重度分三级：高（错误结果、崩溃或 DoS）、中（错误的设计，或明显的性能和易用性问题）、低（局部改进）。

### 2.1 正确性与健壮性（R）

| ID | 严重度 | 位置 | 问题 | 处理方式 |
|---|---|---|---|---|
| R1 | 高 | `data_builder.rs:264` | `finish_table` 在最后一个 table 结束后仍按 `capacity` 新分配一整份向量。macOS 和 Linux 上大块分配是延迟提交的，问题不明显；但在 **WASM（`memory.grow` 真实提交）和 Windows（commit charge）上峰值内存翻倍** | 最后一个 table 传 0；阶段 3 之后由精确分配取代 |
| R2 | 高 | `parser.rs:145`、`:151` | 只校验 token 数 `>= num_vectors + 1`。名字不足时 `filter_map` 会静默少收，导致 `variables.len()` 小于每个 table 的向量数，名字和数据错位；`stream.rs:192` 的 `zip` 也会静默截断 | **直接报错（已确认）**：要求 token 数 `>= 2 × num_vectors`，有 sweep 时再加 1 |
| R3 | 高 | `raw_parser.rs:202`、`:215` | `Vec::with_capacity(num_points)` 乘以 `num_vars`，两个数都来自不可信的文件头，可能导致 OOM 或 abort（WASM 和服务端场景下是 DoS） | 用文件剩余字节数给容量设上限；raw 读取并入统一管线后由精确分配取代 |
| R4 | 中 | `stream.rs:312` | 测试用相对路径 `"example/..."`，而 cargo test 的工作目录是 `crates/hspice-core/`，文件不存在，测试直接 return，**从来没有真正执行过** | 用 `CARGO_MANIFEST_DIR` 拼路径，文件缺失时测试失败 |
| R5 | 高 | `writer.rs:92`、`raw_parser`、`stream.rs:155` | 三处静默丢数据：`write_spice3_raw` 只写第一个 table（sweep 数据丢失）；raw 文件只读第一个 plot；`with_signals` 遇到未知信号名直接忽略 | 写出多个 plot；读取全部 plot；未知信号名返回 `SignalNotFound` 错误 |
| R6 | 低 | `parser.rs:41` | 每读一个头部块都重新扫描整个累积 buffer 找 `$&%#`，复杂度 O(H²/块大小)。信号非常多时，头部可以有几十 MB | 只扫描新块，加 3 字节重叠 |
| R7 | 中 | `ascii.rs:155` | 字段宽度只根据第一个字段、按两位指数推断。Fortran 的 E 格式遇到三位指数会写成 `0.1000000-100`（省略 `E`），这时会解析失败 | 需要真实样本确认；如果确实如此，在 `parse_field` 中补回 `E`，字段宽度改从带 `E` 的字段推断 |
| R8 | 中 | `parser.rs:362`、`stream.rs:86` | mmap 的 SAFETY 注释只考虑了本进程。如果仿真重跑、把查看器正打开的文件截断，进程会因 SIGBUS 崩溃（纯追加写是安全的） | 大文件顺序读改用 pread 后端（阶段 4）；文档写明这一风险 |
| R9 | 低 | `reader.rs` `read_block_header` | 每个记录都重新检测字节序，一个损坏的块如果"看起来像"另一种字节序，会被静默接受 | 用第一个块确定字节序，之后的块如果不一致就报错 |
| R10 | 低 | `parser.rs:41` | 头部没有结束标记时报的是 "IO error: Unexpected end of file"，难以理解 | 改报 `InvalidHeader { field: "end marker" }` |

### 2.2 架构（A）

| ID | 严重度 | 问题 | 处理方式 |
|---|---|---|---|
| A1 | 高 | **两套不一致的解析栈。** HSPICE 路径用 mmap、支持流式、能容忍截断、会估算容量；SPICE3 raw 路径用 `BufReader` 逐个 `read_f64`，不能流式，截断就整体失败，二进制固定按小端读 | 统一成 "`ByteSource` → 格式解析器 → `ColumnSink`" 管线；raw 二进制没有记录帧，可以直接复用转置内核（阶段 7） |
| A2 | 高 | **统一结果类型的不变量不一致。** HSPICE AC 的 scale 是 `Real`，raw AC 的 scale 是 `Complex`（往返测试就是这样断言的）；流式路径遇到复数 scale 会直接报错 | 规定 scale 永远是实数列，raw 读取时转换 |
| A3 | 中 | **错误类型太弱。** `ParseError(String)` 和 `FormatError(String)` 调用方无法匹配；截断靠伪造 `io::Error(UnexpectedEof)` 再用 `is_truncation` 反查来识别，耦合隐晦 | 结构化的 `#[non_exhaustive] enum Error`（见第 6.1 节） |
| A4 | 中 | **API 泄漏内部类型且不一致。** `parse_header_only(&Mmap)` 暴露了 memmap2 类型；`HeaderMetadata` 公开了原始的 `var_type: i32` 和 `num_variables: i32`；`read(&str)` 用字符串而 `read_stream(AsRef<Path>)` 用 Path；还有 deprecated 函数、`HspiceError` 和 `HspiceResult` 别名、头部字段位置常量被公开导出 | 按第 6 节重新设计，全部清理 |
| A5 | 中 | **入口分散。** `read`、`read_bytes`、`read_raw`、`read_raw_bytes`、`read_stream`、`read_stream_chunked`、`read_stream_signals`、`parse_header_only`，一共 8 个入口，按格式和读取方式两两组合 | 收敛到一个 `WaveformFile::open`，内部自动识别格式，读取方式由 options 指定 |
| A6 | 中 | **WASM 每次调用都重新解析整个文件。** `getSignalNames(data)` 和 `getSignalData(data, name)` 每次都从头解析，取 N 个信号就要解析 N 遍 | 改成句柄类 `WaveformFile.fromBytes()`，只解析一次 |
| A7 | 中 | **Python 的 `read` 出错时返回 `None`。** 错误只通过 tracing 记录，而 Python 侧默认看不到 tracing 输出 | 抛出分层的异常类型 |
| A8 | 中 | **FFI 用 `c_int` 表示长度和下标**，超过 2³¹ 个点就会溢出；新旧两套前缀并存（`waveform_*` 和 `hspice_*`）；没有获取错误详情的接口 | 改用 `size_t` 或 `uint64_t`；统一使用 `hspice_` 前缀；提供状态码，并用线程局部变量保存最近一次的错误信息 |
| A9 | 中 | **`DataChunk.data: HashMap<String, VectorData>`** 每个 chunk 都克隆所有名字字符串，而且丢失了信号顺序 | 改为按 `SignalId` 索引的 `Vec`，名字表放在共享的 `Arc<Metadata>` 里 |
| A10 | 低 | **HSPICE 头部的类型码被忽略。** `tokens[0..num_vectors]` 给出了每个信号的类型，而 `VarType` 现在是从名字前缀猜的 | 优先使用类型码，未知时再根据名字推断 |
| A11 | 低 | **名字查找对用户不友好。** HSPICE 保存的名字是 `v(out`（缺右括号），查找要求大小写和括号完全一致 | 新增 `SignalId` 解析：先精确匹配，再做规范化匹配（忽略大小写，补全括号） |
| A12 | 低 | **raw 的分析类型靠子串匹配推断**（`raw_parser.rs:369`，`contains("op")`、`contains("ac")`），比较脆弱 | 匹配 ngspice 固定的 plotname，匹配不上时才退回子串匹配 |

### 2.3 算法与性能（P）

| ID | 严重度 | 位置 | 问题 | 处理方式 |
|---|---|---|---|---|
| P1 | 高 | `data_builder.rs:376` | **逐行把值分发到各列**，每个值约 4 ns，占 90% 的 CPU（实测见第 3 节） | 先剥帧、暂存，再按列分块转置（阶段 3） |
| P2 | 中 | `data_builder.rs:389` | 未选中的列仍然要逐行遍历并做 `Skipped` 分支判断，开销是 O(行数 × 总列数) | 预先算出 ColumnPlan，只遍历选中的列 |
| P3 | 高 | 全局 | **9601 和 2013 的信号扩成 f64 存储**，内存翻倍但不增加精度 | 原生精度的 `Column` 类型（阶段 3） |
| P4 | 高 | `parser.rs`、`stream.rs` | **mmap 冷读受缺页限制**（0.66 GB/s），RSS 被文件页撑大 | `ByteSource` 加 pread 预读后端（阶段 4） |
| P5 | 高 | API | **没有按需访问的能力**：只想要一个信号或一个时间窗，也得扫描并解码整个文件 | `RecordIndex` 加按列或时间窗读取（阶段 5） |
| P6 | 中 | `parser.rs:711` | 容量按上限估算，没有精确值；sweep 文件假设各 table 大小相同 | 用索引算出精确行数，一次分配 |
| P7 | 中 | `stream.rs` | 每个 chunk 都重新分配向量，会引起缺页（1.88 GB 文件流式读取有 12 万次 page reclaim） | 新增 `next_into` 以复用缓冲区 |
| P8 | 中 | `types.rs` `get`、Python `get` | 名字查找是线性扫描，信号很多时反复 `get` 退化为 O(n²) | 在 `Metadata` 里建立名字到 id 的 `HashMap` |
| P9 | 中 | Python `vector_to_numpy` | 每次 `get` 都克隆整个向量；解析期间持有 GIL | move 进 numpy（零拷贝），并用 `py.detach` 释放 GIL |
| P10 | 中 | `writer.rs` 和 `convert` | 转换必须先把整个文件读进内存，`PI.tr0` 因此无法转换；raw writer 逐个值调用 `write_all` | 流式转换，按行批量写出 |
| P11 | 低 | `parser.rs` | 头部描述区被分词两次（`parse_vector_names` 和 `parse_header_metadata` 各一次） | 只分词一次 |
| P12 | 低 | 全局 | 没有并行，多核闲置 | 按行区间或列分组并行，可配置（阶段 6） |

---

## 3. 性能基线与瓶颈分析

### 3.1 环境

- Apple M4，10 核，16 GB 内存，16 KB 页，内置 SSD（APFS）
- release 构建，`main`（22391fa）
- 计时用 `/usr/bin/time -l`（wall、user、sys、peak memory footprint、RSS）；profile 用 macOS `sample`

### 3.2 样本文件

| 文件 | 大小 | 格式 | 向量数（含 scale） | 行数 | 数据记录 |
|---|---|---|---|---|---|
| `ddr-byte0.tr0` | 11 MB | 9601 / real / 无 sweep | 56 | 50,001 | 1,375 |
| `PinToPinSim.tr0` | 816 MB | 9601 / real / 无 sweep | 12 | 16,951,618 | 99,333 |
| `PinToPinSim_FastFit_1GB.tr0` | 1.88 GB | 9601 / real / 无 sweep | 45 | 10,446,456 | 229,541 |
| `PI.tr0` | 20.6 GB | 9601 / real / 无 sweep | 41 | 125,472,265 | 约 251 万（推算） |

仓库 `example/` 目录下的小样本覆盖了上面这些大文件缺少的格式，用于正确性测试和格式覆盖（不用于吞吐测量）：

| 文件 | 大小 | 格式 | 向量数 | 行数和 table 数 | 数据记录 |
|---|---|---|---|---|---|
| `PinToPinSim.tr0` | 3.3 MB | 9601 / real（和本地大样本中的同名文件不是同一个） | 45 | 18,023 行 | 401 条：390 条 8192 字节，另有 4 条不规则 |
| `test_9601.tr0` | 53 KB | 9601 / real | 5 | 2,605 行 | 7 条：8192 × 6，最后一条 2952 |
| `test_2001.tr0` | 105 KB | **2001** / real | 5 | 2,605 行 | 13 条：8192 × 12，最后一条 5904 |
| `test_9601.ac0` | 1.9 KB | 9601 / **complex（AC）** | 5 | 41 行 | 1 条 |
| `test_9601.sw0` | 0.6 KB | 9601 / DC（scale 为 `r1`） | 5 | 10 行 | 1 条 |
| `test_2013.sw0` | 1.4 KB | **2013** / **sweep**（vbias，3 个 table） | 6 | 3 个 table | 6 条：**每个 table 一条 256 字节的数据记录，加一条 8 字节的 end marker 记录** |
| `test_ascii_2001.sw0` | 2.7 KB | **ASCII（POST=2）** / 2001 / sweep | 6 | 3 个 table | —（文本） |
| `*.pickle` | — | 原始 Python 实现输出的参考结果（`tests/test_reference.py` 使用） | — | — | — |

**记录结构的关键发现：**
- 2001 格式同样使用 8192 字节的 payload（1024 个 f64），所以规则记录的索引也适用于 2001。
- 2013 的 sweep 文件每个 table 单独占一条数据记录，后面再跟一条 end marker 记录。索引可以直接按记录定位 table 的边界。
- 头部只有 1 个块，数据从文件开头约 0.4–2.5 KB 处开始。
- 99.99% 的数据记录 payload 是固定的 **8192 字节**（2048 个 f32），每条记录总长 8212 字节。
- 每个文件只有约 10 条不规则记录，大致均匀分布在文件 10%、20%、…… 的位置（应该是 HSPICE 的阶段性 flush），最后一条是 4 字节的 end marker。
- 推论：数据区可以划分成约 10 段，段内的记录完全规则，任意一行的字节偏移都能 O(1) 算出来。

### 3.3 基线测量

热缓存，除非另有说明：

| 文件 | 操作 | wall | user + sys | 峰值占用（footprint） | RSS | 吞吐 |
|---|---|---|---|---|---|---|
| 1.88 GB | `read()` 冷缓存 | 5.75 s | 2.01 + 0.84 s | 3.77 GB | 3.97 GB | 0.33 GB/s |
| 1.88 GB | `read()` | 2.13 s | 1.93 + 0.20 s | 3.77 GB | — | 0.89 GB/s |
| 1.88 GB | 流式读取全部信号 | 2.04 s | 1.96 + 0.07 s | 111 MB | 2.0 GB | 0.92 GB/s |
| 1.88 GB | 流式读取 1 个信号 | 0.25 s | 0.18 + 0.05 s | 10 MB | 1.9 GB | 7.7 GB/s |
| 816 MB | `read()` | 1.53 s | 0.51 + 0.18 s | 1.63 GB | 2.4 GB | 0.54 GB/s |
| 816 MB | 流式读取全部信号 | 0.51 s | 0.48 + 0.02 s | 34 MB | 850 MB | 1.6 GB/s |
| 20.6 GB | 流式读取 1 个信号（冷） | 31.5 s | 2.60 + 2.27 s | 19 MB | **7.9 GB** | 0.66 GB/s |
| 20.6 GB | 流式读取全部信号（冷） | 46.6 s | 19.8 + 2.6 s | 112 MB | **7.9 GB** | 0.44 GB/s |
| 20.6 GB | `read()` | 未执行：需要 41 GB | | | | |
| 20.6 GB | `dd bs=16m`（读前 4 GB） | 1.88 s | 0.40 s sys | — | — | **2.29 GB/s**（I/O 上限参考） |

### 3.4 瓶颈分析

**(1) 解码内核受 CPU 限制（P1）。** 对 1.88 GB 文件流式读取全部信号做采样：

```
push_encoded_row<F32Little>   1152 样本  (~90%)
_platform_memmove               59
read_block_trailer              55
decode_units                    24
```

平均每个值约 4 ns。流式读取 1 个信号时 CPU 只用 0.18 s，说明分帧和遍历都很便宜，贵的是"每个值 push 到不同的 `Vec`"：每次 push 都要重新加载对应 `Vec` 的 ptr、len、cap，做容量检查，写回 len，还要过一层 enum match。

**(2) 转置策略的对比实验。** 用合成数据，规模和 1.88 GB 文件相同（10.4M 行 × 45 列 f32，数据已在内存，不含 I/O）：

| 方案 | 耗时 | 相对现状 |
|---|---|---|
| A. 逐行分发到各列，输出 f64（**现状**） | 1.80 s | 1.0× |
| B. 每块 4096 行，按列 `extend`，输出 f64 | 0.37 s | **4.9×** |
| C. 同 B，输出 f32 | 0.27 s | **6.7×** |
| D. 同 B，8 线程按列分组 | 0.20 s | **9.0×** |

A 的耗时和实测的 1.93 s user time 吻合，说明实验能代表真实情况。

**(3) 冷数据 I/O 受 mmap 缺页限制（P4）。** `PI.tr0` 流式读取 1 个信号时 CPU 只用了 4.9 s，wall 却是 31.5 s，期间发生 126 万次缺页。缺页是逐页同步的，`MADV_SEQUENTIAL` 的预读不够，只达到 `dd` 上限的 29%。

**(4) RSS 被文件页撑大。** 20 GB 文件流式读取时 RSS 到了 7.9 GB；这些页虽然可回收，但会把其他应用的页挤出内存。

**(5) 输出内存翻倍（P3）。**

| 文件 | f64（现状） | f32（原生精度） | 单个信号 f64 / f32 |
|---|---|---|---|
| 1.88 GB | 3.76 GB | 1.88 GB | 84 MB / 42 MB |
| 816 MB | 1.63 GB | 0.81 GB | 136 MB / 68 MB |
| 20.6 GB | 41.2 GB | 20.6 GB | 1.0 GB / 0.5 GB |

`PI.tr0` 即使改成 f32 也有 20.6 GB，仍然超过本机内存，**按需读取（P5）才是根本解法。**

---

## 4. 指标与目标

| 指标 | 定义 | 测量方式 |
|---|---|---|
| 吞吐 | 文件字节数 / wall | bench 程序自己报告 |
| CPU 时间 | user + sys | `/usr/bin/time -l` |
| 峰值占用 | peak memory footprint（不含文件页） | `/usr/bin/time -l` |
| RSS | maximum resident set size（含文件页） | `/usr/bin/time -l` |
| 冷和热 | 冷数据：`sudo purge` 之后测，或者用大于内存的文件；热数据：连续跑 3 次取中位数 | bench 脚本 |

| 场景 | 目标 wall | 目标 CPU | 目标内存 |
|---|---|---|---|
| 1.88 GB 全量读取（热，单线程） | ≤ 0.5 s | ≤ 0.5 s | 峰值 ≤ 1.9 GB（原生精度） |
| 1.88 GB 全量读取（热，多线程） | ≤ 0.3 s | 不限 | 同上 |
| 1.88 GB 流式读取全部信号（热） | ≤ 0.4 s | ≤ 0.4 s | 峰值 ≤ 120 MB |
| 20.6 GB 流式读取全部信号（冷） | ≤ 10 s | ≤ 6 s | RSS ≤ 200 MB |
| 20.6 GB 读取单个信号完整波形（冷） | ≤ 10 s | ≤ 3 s | 峰值约 0.5 GB |
| 20.6 GB 打开文件并读取时间窗 | 打开 ≤ 50 ms，读取耗时和窗口大小成正比 | — | 和窗口大小成正比 |
| 小文件（11 MB）全量读取 | 不得比现状慢 | — | — |

---

## 5. 目标架构

```
  WaveformFile::open(path | bytes)          ← 唯一入口，按内容自动识别格式（A1, A5）
        │
  ByteSource ─┬─ MmapSource      （随机访问、小文件）
              ├─ PreadSource     （大文件顺序读：大块 + 预读线程，RSS 可控）（P4）
              └─ SliceSource     （read_bytes / WASM）
        │
  FormatReader（trait）─┬─ HspiceBinary（9601 / 2001 / 2013，大端和小端）
                        ├─ HspiceAscii （POST=2）
                        └─ Spice3Raw   （binary / ASCII，多 plot）      （A1, R5）
        │  产出：Metadata（强类型）+ RecordIndex（可选）+ 逻辑值流
        │
  RecordIndex：分段的规则记录索引，打开时用二分探测建立；行号 ⇄ 字节偏移（P5, P6）
        │
  Stager：剥去记录帧，把行对齐的数据放进连续暂存区（每块 4K 行）（P1）
        │
  ColumnPlan + 分块按列转置内核（单态化，可选并行）（P1, P2, P12）
        │
  ColumnSink ─┬─ 预分配的整列（read，精确行数）
              ├─ 可复用的 chunk 缓冲区（stream）（P7）
              └─ 写出器（流式转换）（P10）
```

模块划分（`hspice-core/src/`）：

| 模块 | 职责 | 由现有模块演变而来 |
|---|---|---|
| `io/`（`source.rs`、`mmap.rs`、`pread.rs`） | `ByteSource` 及其实现 | `reader.rs` 的一部分 |
| `format/hspice/`（`header.rs`、`records.rs`、`ascii.rs`、`index.rs`） | HSPICE 头部解析、记录分帧、ASCII、索引 | `parser.rs`、`reader.rs`、`block_reader.rs`、`ascii.rs` |
| `format/spice3/`（`header.rs`、`binary.rs`、`ascii.rs`） | raw 读取 | `raw_parser.rs` |
| `decode/`（`plan.rs`、`kernel.rs`、`stager.rs`、`builder.rs`） | 列计划、转置内核、暂存、状态机 | `data_builder.rs`、`data_source.rs` |
| `model/`（`metadata.rs`、`column.rs`、`waveform.rs`、`error.rs`） | 对外数据类型 | `types.rs` |
| `file.rs` | `WaveformFile`（读取、流式、窗口） | `lib.rs`、`stream.rs` |
| `write/`（`hspice.rs`、`spice3.rs`、`convert.rs`） | 写出器和流式转换 | `hspice_writer.rs`、`writer.rs` |

---

## 6. 2.0 对外 API 设计

原则：只有一个入口；所有读取方式都通过 options 配置，options 是 `#[non_exhaustive]` 加 builder，以后加字段不破坏 API；原生精度存储；结构化错误；路径一律用 `impl AsRef<Path>`；不公开格式内部细节。

### 6.1 Rust（`hspice-core`）

```rust
// ---- 打开：只解析头部（建立索引是可选的），不解码数据 ----
let file = WaveformFile::open("sim.tr0")?;                       // 按内容自动识别格式
let file = WaveformFile::open_with("sim.tr0", OpenOptions::new().io(IoMode::Auto))?;
let file = WaveformFile::from_bytes(bytes, Some("sim.ac0"))?;    // WASM 和内存数据；文件名只作为分析类型的提示

// ---- 元数据（强类型，不暴露原始 i32 字段） ----
let meta: &Metadata = file.metadata();
meta.title; meta.date; meta.analysis;                  // AnalysisType
meta.format;                                           // Format::Hspice { version: PostVersion, encoding: Encoding } | Format::Spice3 { binary: bool }
meta.scale();                                          // &Signal（id、名字、类型、是否复数）
meta.signals();                                        // &[Signal]，不含 scale
meta.sweep;                                            // Option<Sweep { name, values: Vec<f64> }>
meta.table_count(); meta.row_count(table);             // 行数从索引得到，没有索引时返回 None
let id: SignalId = file.resolve("v(out)")?;            // 先精确匹配，再做规范化匹配；找不到时返回 Error::SignalNotFound（A11, P8）

// ---- 读取（全量或按需） ----
let wf: Waveform = file.read(
    ReadOptions::new()
        .signals(["v(out", "i(vdd"])                   // 默认读取全部
        .scale_range(1e-9..2e-9)                       // 也可以用 .rows(a..b) 或 .table(i)
        .precision(Precision::Native)                  // 默认 Native；需要时设为 F64
        .threads(Threads::Auto),                       // 或 Threads::Fixed(1)
)?;
let col: &Column = wf.table(0).column(id)?;            // Column::{F32, F64, C32, C64}
let v: Cow<[f64]> = col.to_f64();                      // 原生就是 f64 时零拷贝

// ---- 流式读取（内存占用固定） ----
let mut chunks = file.stream(StreamOptions::new().signals([...]).chunk_rows(100_000))?;
while let Some(chunk) = chunks.next_chunk()? {...}     // 同时实现了 Iterator
chunks.next_into(&mut reusable_chunk)?;                // 复用缓冲区（P7）

// ---- 写出和转换 ----
hspice_core::write::hspice(&wf, "out.tr0", HspiceWriteOptions::new().version(PostVersion::V9601))?;
hspice_core::write::spice3(&wf, "out.raw", Spice3WriteOptions::new())?;      // 多个 table 写成多个 plot（R5）
hspice_core::convert("in.tr0", "out.raw", ConvertOptions::new())?;           // 流式转换，内存占用和文件大小无关（P10）

// ---- 便捷函数 ----
let wf = hspice_core::read("sim.tr0")?;                // 等价于 open 之后用默认选项 read

// ---- 错误类型 ----
#[non_exhaustive]
pub enum Error {
    Io { path: Option<PathBuf>, source: io::Error },
    UnknownFormat,
    InvalidHeader { field: &'static str, detail: String },
    Truncated { offset: u64, complete_rows: u64 },        // 只在严格模式下返回；默认保留已完整的行并给出警告
    Corrupt { offset: u64, detail: String },              // 记录头和记录尾不一致、字节序在中途改变等（R9）
    Unsupported { feature: &'static str },                // 多维 sweep 等
    SignalNotFound { name: String },
    Inconsistent { detail: String },                      // 写出时向量长度不一致等
}
```

**删除的内容（不保留兼容）：**
- 函数：`read_debug`、`read_and_convert_debug`、`read_raw_debug`、`read_bytes`、`read_raw`、`read_raw_bytes`、`read_stream`、`read_stream_chunked`、`read_stream_signals`、`parse_header_only`、`read_and_convert`、`convert_raw_to_hspice`
- 类型和别名：`HspiceError`、`HspiceResult`、`HeaderMetadata`、`WaveformResult`（改名为 `Waveform`）、`VectorData`（被 `Column` 取代）、`DataTable`（改名为 `Table`）、`DataChunk`（改名为 `Chunk`，按 id 索引）
- 公开常量：`COMPLEX_VAR`、`REAL_VAR`、`FREQUENCY_TYPE`、`END_MARKER_*`、头部字段位置常量（全部改为 `pub(crate)`）

**不变量（写进文档并用测试保证）：**
- scale 永远是实数列（A2）。
- 同一个 table 内所有列的长度相同。
- 名字表和列的数量完全一致（R2）。

### 6.2 Python（`hspice_tr0_parser`）

```python
import hspice_tr0_parser as hs

f = hs.open("sim.tr0")                 # 出错时抛出 hs.HspiceError 的子类（A7）
f.title, f.analysis, f.scale_name, f.signal_names, f.num_rows, f.sweep
v = f["v(out"]                         # 返回 ndarray，原生 dtype（float32 或 complex64）；零拷贝（P9）
v = f.signal("v(out", t0=1e-9, t1=2e-9, table=0, dtype=None)
wf = f.read(signals=None, t0=None, t1=None, dtype=None, threads=None)   # 读取期间释放 GIL
for chunk in f.stream(signals=["v(out"], chunk_rows=100_000):
    chunk.scale, chunk["v(out"], chunk.table_index
hs.convert("in.tr0", "out.raw")        # 流式转换
```

- 异常层次：`HspiceError` → `FormatError`、`TruncatedError`、`SignalNotFoundError`（同时继承 `KeyError`）、`HspiceIOError`（同时继承 `OSError`）。
- 删除：`read(filename, debug=0)` 返回 `None` 的旧行为、`convert_to_raw` 返回 bool 的接口、`init_logging` 以外的 debug 参数。
- 名字查找用 `HashMap`；数组只创建一次并缓存。

### 6.3 WASM（`hspice-wasm`）

```ts
const f = WaveformFile.fromBytes(u8, "sim.tr0");   // 只解析一次（A6）
f.metadata;                                        // { title, analysis, scale, signals, sweep, rows }
f.signal("v(out", { t0, t1, table }) → Float32Array | Float64Array   // 复数时返回 { re, im }
f.free();
```

删除：`parseHspice`、`getSignalNames`、`getSignalData`、`parseRaw`，它们每次调用都要重新解析整个文件。不启用 `parallel` feature。

### 6.4 C FFI（`hspice-ffi`）、Java、Go

```c
typedef struct hspice_file hspice_file;
typedef enum { HSPICE_OK = 0, HSPICE_ERR_IO, HSPICE_ERR_FORMAT, HSPICE_ERR_TRUNCATED,
               HSPICE_ERR_NOT_FOUND, HSPICE_ERR_ARG, HSPICE_ERR_BUFFER } hspice_status;

hspice_status hspice_open(const char* path, hspice_file** out);
const char*   hspice_last_error(void);                                  // 线程局部
size_t        hspice_signal_count(const hspice_file*);
hspice_status hspice_signal_name(const hspice_file*, size_t id, const char** out);
hspice_status hspice_resolve(const hspice_file*, const char* name, size_t* id);
hspice_status hspice_row_count(const hspice_file*, size_t table, uint64_t* out);
hspice_status hspice_find_rows(const hspice_file*, size_t table, double t0, double t1,
                               uint64_t* start, uint64_t* count);
hspice_status hspice_read_f64(const hspice_file*, size_t table, size_t id, uint64_t start,
                              uint64_t count, double* out, uint64_t cap, uint64_t* written);
hspice_status hspice_read_f32(...);  hspice_status hspice_read_c64(...);
hspice_status hspice_stream_open(...); hspice_status hspice_stream_next(...); void hspice_stream_close(...);
void          hspice_close(hspice_file*);
```

- 长度和下标改用 `uint64_t` 或 `size_t`（A8）；统一用 `hspice_` 前缀，删除所有 `waveform_*` 函数以及 `hspice_read` 和 `hspice_result_free`。
- 调用方传入缓冲区，FFI 层不需要先读出整份数据再复制。
- 同步更新 `include/hspice_tr0_parser.h`、`java/`（JNA 映射和 `HspiceParser`）、`docs/api/golang.md` 中的 cgo 示例。

### 6.5 CLI（`hspice-cli`）

- `info`：增加行数、记录段数、格式和编码。
- `read`：支持 `--signal`（可重复）、`--t0`、`--t1`、`--threads`、`--precision`。
- `convert`：改为流式实现，大文件也能转换。
- `stream`、`scan`、`export`：改用新 API；`export` 支持时间窗。
- 新增 `bench` 子命令（或独立的 `hspice-bench` crate），用来复现第 3 节的表格。

---

## 7. 分阶段实施计划

工作量估计：S 约 0.5–1 天，M 约 2–4 天，L 约 1–2 周。每个阶段完成后都必须通过黄金校验和比对（0.3）。

### 阶段 0：测量基础设施与正确性护栏（前置）

| # | 内容 | 工作量 |
|---|---|---|
| 0.1 | `crates/hspice-bench`（不发布）：子命令 `read`、`stream`、`stream1`、`signal`、`window`；配套 `scripts/bench.sh`，调用 `/usr/bin/time -l` 并汇总成 Markdown 表格 | S |
| 0.2 | criterion 微基准：用写出器生成合成文件，覆盖 9601、2001、2013、复数、sweep、10 列、100 列、1000 列等组合 | M |
| 0.3 | **黄金校验和**，分两层。第一层：用当前实现对 `example/` 下全部 7 个波形文件逐列计算校验和（f64 位模式的 xxhash，加上行数和 table 数），保存到 `tests/golden/examples.json`，作为普通测试在 CI 中运行，覆盖 9601、2001、2013、AC、sweep、ASCII。第二层：对 4 个本地大文件计算同样的校验和，保存在仓库之外（`$HSPICE_REAL_DIR/golden.json`，因为含私有信号名），用 `#[ignore]` 测试加环境变量 `HSPICE_REAL_DIR` 在本地运行。`*.pickle` 参考结果（`tests/test_reference.py`）继续作为独立来源的交叉验证。注意新实现返回原生 f32 时，需要先扩成 f64 再比较 | S |
| 0.4 | CI 性能回归检查（合成基准退化超过 15% 时警告）；cargo-fuzz 覆盖 HSPICE 二进制、ASCII、raw 三个入口，CI 中定期短时间运行 | M |

### 阶段 1：正确性修复（R1–R7、R9、R10、A12）

在现有代码上直接修复，每项一个 commit，并附回归测试：

| # | 对应问题 | 要点 | 工作量 |
|---|---|---|---|
| 1.1 | R1 | 最后一个 table 传 0 容量 | S |
| 1.2 | R2 | 名字不足时直接报错，报出期望个数和实际个数 | S |
| 1.3 | R3 | raw 的容量上限设为剩余字节数除以每行字节数 | S |
| 1.4 | R4 | 修正测试路径，文件缺失时测试失败 | S |
| 1.5 | R6、R10 | 头部结束标记只扫描新块；缺少标记时给出明确的错误 | S |
| 1.6 | R7 | 先拿到真实样本，再决定是否修复 | S–M |
| 1.7 | R9 | 字节序锁定为第一个块的结果 | S |
| 1.8 | A12 | raw 的 plotname 精确匹配 | S |

R5（静默丢数据）在阶段 2 和阶段 7 中随新 API 一起解决。

### 阶段 2：API 重构与模块重组（A2–A11、R5 的 API 部分）

**目标：** 按第 5 节和第 6 节落地新的模块结构和对外 API。内部仍然先使用现有的解码内核，保证行为一致。

| # | 内容 | 工作量 |
|---|---|---|
| 2.1 | 按第 5 节的目录结构重组模块（纯移动和改名，不改逻辑），黄金校验和不变 | M |
| 2.2 | `model/`：`Metadata`、`Signal`、`SignalId`、`Column`、`Table`、`Waveform`、`Chunk`、`Error`；`Column` 暂时只有 F64 和 C64 两种（原生精度在阶段 3 加入） | M |
| 2.3 | `WaveformFile`：`open`、`open_with`、`from_bytes`、`metadata`、`resolve`、`read`、`stream`；格式自动识别（HSPICE 二进制、HSPICE ASCII、SPICE3）；`ReadOptions` 和 `StreamOptions` 的选列先用 ColumnPlan 实现（P2），时间窗先用"顺序扫描、过了窗口就提前停止"实现 | L |
| 2.4 | 结构化错误（A3）：去掉伪造的 `io::Error`，截断改用内部状态传递 | M |
| 2.5 | 名字解析（A11、P8）：`HashMap` 精确匹配，加上规范化匹配；未知名字返回 `SignalNotFound`（R5） | S |
| 2.6 | 使用 HSPICE 类型码（A10）；scale 统一为实数（A2） | S |
| 2.7 | 删除第 6.1 节列出的旧 API，更新 CLI | M |
| 2.8 | 绑定层：Python（6.2，包括 GIL 释放、零拷贝、异常层次）、WASM（6.3）、FFI、Java、Go（6.4） | L |
| 2.9 | 文档：5 种语言的 README、`docs/api/*`、`ARCHITECTURE.md`、`STREAMING_API.md`、`CLI.md`；新增 `docs/MIGRATION_2.md`，说明 1.5 到 2.0 的迁移 | M |

**验收标准：** 所有现有测试改写到新 API 后全部通过；黄金校验和一致；新增不变量测试（scale 为实数、同一 table 内列长度相同、名字和列一一对应）。

### 阶段 3：解码内核重写与原生精度（P1、P2、P3、P6）

| # | 内容 | 要点 | 工作量 |
|---|---|---|---|
| 3.1 | ColumnPlan | 预先算出选中列的 `(值序号, 输出槽, 类型)`，热循环里没有 enum 分支 | S |
| 3.2 | Stager | 记录中完整的行直接用零拷贝切片；跨记录的部分拼进可复用的暂存区（每块最多 4096 行）；`carry` 只处理不足一行的残留 | M |
| 3.3 | 分块按列转置内核 | 先解码 scale 列，并向量化地找到第一个 end marker 的位置 k；然后对每个选中列做 `extend(rows[..k])`。保持"end marker 只在行边界识别"的语义 | M |
| 3.4 | 原生精度 | `Column` 增加 F32 和 C32；9601 和 2013 的信号保留 f32，scale 和 2001 用 f64；默认 `Precision::Native` | M |
| 3.5 | 写入预分配的内存 | 行数已知时直接写入 `spare_capacity_mut()`；unsafe 只集中在这里，并配上 debug 断言和 Miri 测试 | S |
| 3.6 | 流式缓冲区复用 | `next_into` | S |
| 3.7 | （可选）NEON 和 SSE 的 4×4、8×8 块转置 | 只在 profile 显示还有必要时才做 | L |

**验收标准：**
- 1.88 GB 文件热缓存全量读取的 CPU 时间不超过 0.5 s（现状 1.93 s），峰值内存不超过 1.9 GB（现状 3.77 GB）。
- 流式读取全部信号的 CPU 时间不超过 0.4 s，流式读取 1 个信号不慢于现状。
- 现有的跨记录、3 字节切分、sweep 共用一条记录等测试全部通过。

### 阶段 4：I/O 后端（P4、R8）

| # | 内容 | 要点 | 工作量 |
|---|---|---|---|
| 4.1 | `ByteSource` 抽象 | 提供 `MmapSource`、`SliceSource`、`PreadSource` 三种实现 | M |
| 4.2 | `PreadSource` 加预读线程 | 用 8–16 MB 的块循环填充 2–3 个缓冲区，后台线程预读，和解码重叠进行；RSS 只有缓冲区大小；文件被截断时只会读到 EOF，不会 SIGBUS | M |
| 4.3 | 不污染页缓存的选项 | macOS 用 `F_NOCACHE`，Linux 用 `posix_fadvise(DONTNEED)`；默认关闭，`scan` 和 `convert` 可以打开 | S |
| 4.4 | mmap 路径改进 | 对前方窗口调用 `madvise(WILLNEED)`，对已处理过的窗口调用 `madvise(DONTNEED)` | S |
| 4.5 | `IoMode::Auto` 策略 | 小于 256 MB（阈值由实测确定）用 mmap；大文件顺序读用 pread；随机访问用 mmap 或 pread 按需读取 | S |

**验收标准：** `PI.tr0` 冷数据流式读取 1 个信号的 wall 不超过 10 s（现状 31.5 s），RSS 不超过 200 MB（现状 7.9 GB）；热缓存下 1.88 GB 文件的性能不劣于 mmap。

### 阶段 5：记录索引与按需访问（P5、P6）

| # | 内容 | 要点 | 工作量 |
|---|---|---|---|
| 5.1 | `RecordIndex` | 先假设下一条记录位于 `o + k × 8212`，检查该处的记录头（`4, n, 4, size`）和记录尾；用二分找出每段的断点。`PI.tr0` 估计约 11 段 × 20 次 ≈ 200 次页读取；探测失败时退回线性扫描 | M |
| 5.2 | 行号和字节偏移互相映射 | 段内用算术计算，跨段用二分查找 | S |
| 5.3 | 精确行数 | `Metadata::row_count` 直接可用；输出向量一次分配（P6） | S |
| 5.4 | 时间窗的快速路径 | scale 单调递增，在 scale 列上二分查找（每次探测读 1 个值），只读取对应的行区间；替换阶段 2.3 中的顺序扫描实现 | M |
| 5.5 | 鲁棒性 | 非 8192 字节的记录、大端字节序、2001 和 2013、截断的文件都要能退回顺序路径；property test 保证索引路径和顺序路径的结果一致 | M |
| 5.6 | （可选）持久化索引 `.tr0.idx` | 内含文件 mtime 和大小用于校验；优先级低 | S |

**验收标准：** `PI.tr0` 打开耗时不超过 50 ms；读取 1 ms 时间窗的耗时和窗口大小成正比；单个信号完整读取的冷数据 wall 不超过 10 s，峰值约 0.5 GB；在 4 个真实文件上索引路径和顺序路径的结果逐位相同。

### 阶段 6：并行解码（P12）

| # | 内容 | 要点 | 工作量 |
|---|---|---|---|
| 6.1 | 按行区间切分任务 | 依靠索引把行区间切成 N 段，每段独立完成"剥帧、暂存、转置"，用 `split_at_mut` 写入互不重叠的输出切片 | M |
| 6.2 | 按列分组的备选方案 | 用于 sweep 或没有索引的情况：单线程剥帧，多线程按列分组转置 | S |
| 6.3 | 线程配置 | 使用 `std::thread::scope`，不引入新依赖；`Threads::Auto = min(核数, 文件大小 / 64 MB)`；feature `parallel` 在 wasm32 上默认关闭 | S |
| 6.4 | CPU 占用说明 | 并行缩短 wall，但会提高瞬时 CPU 占用。想压低 CPU 占用就设 `Threads::Fixed(1)`；单线程的 CPU 时间已经由阶段 3 大幅降低 | — |

**验收标准：** 1.88 GB 文件热缓存全量读取的 wall 不超过 0.3 s；`threads = 1` 时 CPU 时间不超过阶段 3 的结果；小文件不退化。

### 阶段 7：统一 raw 管线与流式转换（A1、R5、P10）

| # | 内容 | 要点 | 工作量 |
|---|---|---|---|
| 7.1 | raw 读取接入统一管线 | 二进制 raw 每行大小固定、没有记录帧，可以直接复用转置内核和并行；ASCII raw 走值级状态机；支持截断容错和大端字节序 | L |
| 7.2 | 多 plot | reader 读取所有 plot，每个 plot 生成一个 table；writer 为每个 table 写一个 plot（R5） | M |
| 7.3 | 流式转换 | HSPICE → raw：`No. Points` 可以从索引得到；raw → HSPICE：边读边写 | M |
| 7.4 | 写出路径批量化 | 按行拼好缓冲区后再一次性 `write_all` | S |

**验收标准：** `PI.tr0` 能转换成 raw，峰值内存不超过 200 MB；多 plot 往返测试通过。

---

## 8. 版本安排

2.0.0 还没有发布，所以 **2.0.0 一次性完成所有破坏性改动**，之后的 2.x 只做内部优化，不再改 API。

| 版本 | 内容 | 说明 |
|---|---|---|
| **2.0.0** | 阶段 0、阶段 1、阶段 2、阶段 3 | API 形态在此定型（包括 `ReadOptions` 中的 `threads`、`io`、`scale_range` 字段，即使当时的实现还比较朴素）；原生精度存储；解码内核重写；附迁移指南 |
| **2.1** | 阶段 4、阶段 5 | I/O 后端和索引；时间窗读取变快；API 不变 |
| **2.2** | 阶段 6、阶段 7 | 并行，raw 统一，流式转换；API 不变（`convert` 的签名在 2.0 已经确定） |

推进顺序：0 → 1 → 2 → 3 → 发布 2.0.0 → 4 → 5 → 6 → 7。

如果希望 2.0.0 更早发布，可以把阶段 3 推迟到 2.1。代价是 2.0.0 仍然用 f64 存储，而原生精度是行为变化（返回的 dtype 会变），会再次影响用户。**因此建议阶段 3 留在 2.0.0。**

---

## 9. 风险与待确认事项

1. **记录规则性的普适程度。** 已验证：3 个 9601 大文件、`example/` 下的 9601 和 2001 瞬态文件（都是 8192 字节的 payload），以及 2013 sweep 文件（每个 table 一条记录）。还需要验证：`PI.tr0`、大端字节序、不同 HSPICE 版本输出的文件。索引在任何情况下都必须能退回顺序扫描。
2. **f32 原生精度对下游的影响。** 9601 用 f32 存储不损失精度，但下游代码（numpy 运算、JS 绘图）可能假设拿到的是 f64。迁移指南要说明，并提供 `dtype` 和 `Precision::F64` 两个选项。
3. **Python 包名和模块名。** 已按建议实施：PyPI 发行名保持 `hspicetr0parser`；导入名为 `hspice_tr0_parser`，是一个包（`python/hspice_tr0_parser/`），扩展模块改为私有的 `hspice_tr0_parser._core`；原来根目录的 `hspice_tr0_parser.py` 已删除。
4. **冷缓存测量的波动。** 需要固定流程：`sudo purge`、等待几秒、连续测 3 次取中位数。
5. **并行和内存带宽。** 在 M4 上 8 线程已经接近内存带宽上限，其他平台上的 `Auto` 策略需要实测后再调。
6. **unsafe 的范围。** 只在转置内核、`ByteSource` 和 FFI 中集中使用，配合 Miri 和 fuzz。
7. **sweep 和 AC 大文件的样本。** 这两条路径的正确性已有 `example/` 中的小样本覆盖（`test_9601.ac0`、`test_2013.sw0`、`test_ascii_2001.sw0`）；但大文件都是不含 sweep 的瞬态分析，sweep 和复数路径的**性能**只能用合成大文件验证，如果有真实大样本更好。
8. **ASCII 三位指数（R7）。** 需要一个包含 `|指数| ≥ 100` 的 POST=2 样本。

---

## 10. 附录：基线复现

基线是用一次性的测量程序得到的（阶段 0.1 会把它正式化为 `crates/hspice-bench`）：

```rust
// read：全量读取，再抽样求和，防止计算被优化掉
let r = hspice_core::read(path)?;
// stream / stream1：chunk_size = 100_000；stream1 用 with_signals 只保留第 1 个信号
let mut rd = hspice_core::read_stream_chunked(path, 100_000)?;
```

```sh
/usr/bin/time -l bench read    PinToPinSim_FastFit_1GB.tr0
/usr/bin/time -l bench stream  PI.tr0
/usr/bin/time -l bench stream1 PI.tr0
dd if=PI.tr0 of=/dev/null bs=16m count=256    # I/O 上限参考
sample <pid> 3                                # CPU profile
```

转置实验（第 3.4 节的方案 A–D）：10,446,456 行 × 45 列 f32 的合成数据，每块 4096 行，`Vec::with_capacity` 预分配，D 方案按列分成 8 组，用 `std::thread::scope` 并行。

记录结构扫描：逐条读取 16 字节记录头，统计 payload 大小的分布和不规则记录的位置（Python 脚本，用 `-I` 运行）。

---

## 11. 实施结果

全部 7 个阶段都已在分支 `perf/v2-plan` 上实现，作为 2.0.0 一次发布（没有拆分到 2.1、2.2，因为 API 在 2.0 已经定型，后续阶段只增加实现）。

### 11.1 性能实测

测量环境同第 3.1 节；冷数据指 `PI.tr0`（20.6 GB，大于内存），热数据取 3 次中位数。工具：`scripts/bench.sh`（`hspice-bench` + `/usr/bin/time -l`）。

| 场景 | 1.x 基线 | 目标 | 2.0 实测 | 结论 |
|---|---|---|---|---|
| 1.88 GB 全量读取（热，单线程） | 2.13 s / 3.77 GB | ≤ 0.5 s，峰值 ≤ 1.9 GB | 0.40 s（CPU 0.32 + 0.23 s），1.92 GB | 达标 |
| 1.88 GB 全量读取（热，多线程） | — | ≤ 0.3 s | 0.21 s | 达标 |
| 1.88 GB 全量读取 `Precision::F64` | — | — | 0.30 s，3.6 GB | — |
| 1.88 GB 流式读取全部信号（热） | 2.04 s | ≤ 0.4 s，峰值 ≤ 120 MB | 0.31–0.34 s，90 MB | 达标 |
| 1.88 GB 流式读取单个信号（热） | 0.25 s | — | 0.14 s，32 MB | — |
| 1.88 GB 读取单个信号 / 时间窗 / 行数 | — | — | 0.14 s / 8 ms / 1 ms | — |
| 816 MB 全量读取 / 流式 | 1.53 s / 0.51 s | — | 0.14–0.26 s / 0.14 s | — |
| 20.6 GB 流式读取全部信号（冷） | 46.6 s，RSS 7.9 GB | ≤ 10 s，CPU ≤ 6 s，RSS ≤ 200 MB | 8.7 s，CPU 3.6 + 2.1 s，RSS 78 MB | 达标 |
| 20.6 GB 流式读取单个信号（冷） | 31.5 s | — | 8.4 s，31 MB | — |
| 20.6 GB 读取单个信号完整波形（冷） | 无法完成 | ≤ 10 s，CPU ≤ 3 s，约 0.5 GB | 8.7 s，CPU 0.74 + 2.0 s，峰值 1.03 GB | 时间和 CPU 达标；内存超出，见 11.3 |
| 20.6 GB 打开 / 建索引 / 时间窗 | 无法完成 | 打开 ≤ 50 ms | 0 ms / 94 ms / 0.13–0.19 s | 达标 |
| 11 MB 全量读取 | — | 不慢于现状 | 11 ms | 达标 |

criterion 微基准（合成 200k 行 × 40 列 9601 文件，内存中）：单线程全量 5.1 ms（5.9 GiB/s），4 线程 2.3 ms，单信号 1.09 ms，时间窗 254 µs，流式 4.8 ms。

### 11.2 正确性

- **Golden 校验：** 用 1.x 读取器对 `example/` 的全部文件生成逐列 FNV-1a 校验和（`crates/hspice-core/tests/golden/examples.json`）。2.0 的顺序、并行、F64、流式（chunk 1000 和 7）、内存读取全部一致。4 个真实大文件的校验和保存在仓库之外（含私有信号名），用 `HSPICE_REAL_DIR` 运行被忽略的测试，全部一致。
- **R1–R10、A1–A12、P1–P12** 全部处理。R7 按 Fortran 规则实现（省略 `E` 的三位指数），没有真实样本，用构造的样本测试。
- **写出器：** 修正了 1.x 遗留的问题：名字列表应从 8 字节边界开始（1.x 按 16 字节补齐）。现在 `example/` 中 5 个 HSPICE 文件重写后逐字节一致。真实大文件重写后数值一致，但字节不完全一致：HSPICE 版本不同导致版权字符串不同，HSPICE 还会不规则地刷出短记录。
- **健壮性：** 对 6 个示例文件做 3600 次确定性的变异和截断测试，加上退化输入，无 panic、无失控分配（发现并修复了 raw 文件 `No. Points` 过大导致的容量溢出）。

### 11.3 与计划的偏差

| 计划 | 实际 | 原因 |
|---|---|---|
| 阶段 6：按行区间并行 | 先实现按列分组并行（`ParallelCollector`）。后来又为热数据加了按行区间并行（第 11.4 节）；冷数据和不能定位行的数据仍按列分组 | 按列分组不需要合并结果，冷数据下已达磁盘上限；按行区间在数据已在内存或页缓存时更快 |
| 单信号完整波形峰值约 0.5 GB | 1.03 GB | scale 列总是一起读出（`PI.tr0` 的 scale 是 f64，0.5 GB），和信号列合计约 1 GB。这是 API 约定（每个 table 都带 scale） |
| 校验和用 xxhash | FNV-1a | 不引入新依赖，速度对测试足够 |
| cargo-fuzz 目标 | 确定性的变异测试（`tests/robustness.rs`） | 可以在 CI 中稳定运行；fuzz 目标可以以后再加 |
| Miri | 未运行 | `hspice-core` 的 `unsafe` 只有 7 处，都在 `source.rs`：mmap 映射（整文件 / 按窗口）、`madvise`/`fcntl`、`sysconf`/`mincore`。每处都有 `SAFETY` 注释，都不涉及指针运算 |
| 1.88 GB 冷读取测量 | 未测 | 需要 `sudo purge`；冷数据路径由 `PI.tr0` 覆盖 |
| Java 绑定 | 已重写，但本机没有 JDK，未编译 | C ABI 已用 C 程序和 Rust 测试验证 |
| WASM 绑定 | 已编译到 `wasm32-unknown-unknown`，未在 JS 运行时中运行 | 本机没有 wasm-pack |
| 大端字节序、其他 HSPICE 版本的索引验证（9.1） | 索引建立时抽样校验记录位置，不符时退回逐条遍历；大端读取用字节交换后的 `example/` 文件测试（`reads_big_endian_files`） | 没有真实大端样本 |

## 12. 2.0 后续优化：Rust 规范与热数据性能

在第 11 节的基础上（提交 `1a3cf31`）做了两件事：代码全面按 Rust 惯例整改，并继续优化数据已在内存或页缓存时的读取。

### 12.1 Rust 规范

- **workspace 统一 lint：**
  - `clippy::all` + `clippy::pedantic` 设为 warn，CI 用 `-D warnings`。
  - 设为 deny：`unwrap_used`、`expect_used`、`panic`、`todo`、`unimplemented`、`unreachable`、`dbg_macro`、`allow_attributes`、`allow_attributes_without_reason`、`undocumented_unsafe_blocks`。
  - 同时开启 `missing_docs`、`unreachable_pub`，`unsafe_op_in_unsafe_fn` 设为 deny。
  - 6 个 crate 都继承这套设置。
- **全仓库（含测试）没有 `unwrap`/`expect`/`panic!`/`unreachable!`/`#[allow]`：**
  - 测试返回 `Result`，失败用 `?`。
  - 确需放宽的 lint 用 `#[expect(..., reason = "...")]`，原因写明。
- **内部不变量破坏时不再 panic：** 返回 `Error::Internal`。对应映射为 FFI 的 `HSPICE_ERR_INTERNAL`、Python 的 `HspiceError`、WASM 的 `InternalError`。
- **数值转换走检查过的辅助函数：** `num::to_usize`、`num::clamp_to_usize`，没有静默截断的 `as`。
- **线程创建失败不会 panic：**
  - 读取：由调用线程自己处理剩余任务。
  - 流式：退回顺序解码。
- **每处 `unsafe` 都有 `SAFETY` 注释。**
- **检查范围：** clippy 在 macOS、Linux（x86_64/aarch64）、Windows、wasm32 上都是 0 警告。

### 12.2 热数据按行区间直读

条件：单个 table、无 sweep，行可以直接定位，且数据已在内存中或页缓存命中。行的定位方式有两种：HSPICE 二进制用记录索引，SPICE3 二进制按行连续存放。满足条件时：

- **`read`：**
  - 每列一次性分配最终大小的输出，再切成按行区间的任务。
  - 每个线程把自己那段行直接解码到输出的对应位置：不搬运，不合并。
  - 输入和输出的缺页由所有线程分摊；热数据下，大部分时间都花在缺页上。
- **`stream`：**
  - 新增 `StreamOptions::threads`，默认 `Auto`。
  - 后台线程提前解码后面的块，按顺序交付。
  - 同时在途的块数等于线程数，块缓冲循环复用，所以内存仍有上界。
- **页缓存判断：** 用 `mincore` 抽样 64 页（约 45 µs）。命中率不到 90% 时走原来的顺序路径：冷数据下一个顺序读者配合预读最快，多线程随机缺页反而慢 2–3 倍。
- **按窗口映射：** 以 `pread` 打开的大文件（`IoMode::Auto`），每个线程每次只映射 4 MB 窗口，所以映射的页不会把 RSS 推高。
- **自动回退：** 数据和索引不符（中途出现结束标记、数据提前结束）时，自动回退到顺序解码，所以截断和 `strict` 的行为不变。

### 12.3 实测（Apple M4，热数据取 5 次最好成绩，与 `1a3cf31` 同机对比）

| 场景 | `1a3cf31` | 现在 | 提升 |
|---|---|---|---|
| 1.88 GB 流式读取全部信号 | 0.313 s，87 MB | 0.100 s，197 MB | 3.1× |
| 1.88 GB 流式读取单个信号 | 0.137 s，28 MB | 0.044 s，49 MB | 3.1× |
| 1.88 GB 读取单个信号完整波形 | 0.138 s，106 MB | 0.043 s，120 MB | 3.2× |
| 1.88 GB 全量读取 | 0.224 s，1.83 GB | 0.135 s，1.80 GB | 1.7× |
| 816 MB 流式读取全部信号 | 0.122 s | 0.036 s | 3.4× |
| 816 MB 流式读取单个信号 | 0.058 s | 0.022 s | 2.6× |
| 816 MB 读取单个信号 | 0.060 s | 0.023 s | 2.6× |
| 816 MB 全量读取 | 0.089 s | 0.051 s | 1.7× |
| 20.6 GB 流式读取单个信号（冷） | 8.93 s | 9.02 s | 持平（磁盘上限 2.3 GB/s） |

criterion（合成 200k 行 × 40 列，内存中）：

| 场景 | `1a3cf31` | 现在 | 提升 |
|---|---|---|---|
| 9601 流式 | 4.92 ms | 1.34 ms | 3.7× |
| 9601 单信号 | 1.12 ms | 0.40 ms | 2.8× |
| 9601 全量 4 线程 | 2.29 ms | 1.66 ms | 1.4× |
| 2001 流式 | 6.28 ms | 2.30 ms | 2.7× |
| 2001 单信号 | 2.03 ms | 0.70 ms | 2.9× |

单线程（`Threads::Fixed(1)`）读取以 `pread` 打开的文件时，仍走顺序路径：它的读取由预取线程并行完成，比单线程直读快。

全量读取只有 1.7×，是因为瓶颈在输出内存：1.88 GB 的输出要先缺页清零（16 KB 页，约 11.5 万次缺页），这部分无法通过并行消除；目前实际达到约 14 GB/s。流式读取多出的约 110 MB RSS，是在途的块缓冲（线程数 × 块大小）；需要更低内存时可以设 `threads(Threads::Fixed(1))`。冷数据受磁盘带宽限制，两版相同。

### 12.4 写出与格式转换

**原来的问题：** 编码器逐个值处理：`column.get(row)` 每个值都要按类型分派，再做 `check_value`，再 `extend_from_slice` 一小段，全部在一个线程上。

**改为按列成块编码（`encode.rs`）：**
- 每批最多 16 MB 行：一次处理一列，在 256 KB 的块内写入各行对应位置。
- 写入时校验每个值能否存储：不分支的折叠判断可以向量化，只有出错时才回头找出具体的值。
- 大批量按行区间分给多个线程。
- 9601/2001 格式的整条 8192 字节记录直接从块写出，不再经过逐行缓冲。
- `convert` 复用块缓冲，并新增 `ConvertOptions::threads`。

**结果：** 输出与改动前逐字节一致。已验证真实文件转 9601、2001、2013 和 raw，以及文本转二进制。

| 场景（1.88 GB 输入） | `1a3cf31` | 现在 |
|---|---|---|
| 转 HSPICE 9601（写 1.88 GB） | 1.71–1.84 s | 1.03 s |
| 转 SPICE3 raw（写 3.76 GB） | 2.02 s | 2.0 s |

**瓶颈已经转到磁盘写入：**
- 本机顺序写约 2.2 GB/s。
- 提交时 `sync_all` 在 macOS 上是 `F_FULLFSYNC`，会刷写磁盘缓存，480 MB 输出约需 0.4 s。它保证原子替换后数据真正落盘，所以保留。

### 12.5 文本格式解析

**快速数值解析（`num.rs`）：**
- `parse_e13` 处理 HSPICE 固定的 `E13.7` 字段：用一个 `u64` 一次解析 8 位数字，没有数据相关的分支。
- `parse_decimal` 处理一般的十进制文本，连续 8 位数字也一次解析。
- 两者都只在"不超过 2^53 的整数乘或除以 10^±22 以内"时直接计算。这时一次运算就是正确舍入，结果与 `str::parse` 逐位相同，其余情况交给标准解析。
- 测试覆盖：全部 256 个字节值和数十万个随机尾数，与 `str::parse` 逐位比对。
- 单字段耗时约 3.2 ns，原来约 10 ns，`str::parse` 约 16.5 ns。

**并行按行解析（`decode/text.rs`）：**
- 每批文本按行边界切开，多个线程解析成值缓冲，再按顺序送入状态机。
- 某行解析出错时，只有在它之前的值确实被用到后才报告，所以末尾垃圾等情况的行为与原来一致。
- SPICE3 ASCII 改为按字节解析行，去掉了 `from_utf8_lossy` 和 Unicode 空白判断。

**线程：** `ReadOptions`/`StreamOptions` 的 `threads` 同样作用于文本格式。

| 场景（合成数据，热） | `1a3cf31` | 现在 | 提升 |
|---|---|---|---|
| HSPICE ASCII 198 MB 读取 / 流式 | 0.410 / 0.405 s | 0.109 / 0.100 s | 3.8× / 4.1× |
| HSPICE ASCII 790 MB 读取 / 流式 | 1.70 / 1.67 s | 0.485 / 0.458 s | 3.5× / 3.6× |
| SPICE3 ASCII 194 MB 读取 / 流式 | 0.442 / 0.442 s | 0.139 / 0.141 s | 3.2× / 3.1× |
| SPICE3 ASCII 780 MB 读取 / 流式 | 1.84 / 1.83 s | 0.615 / 0.612 s | 3.0× |

**正确性：** 文本转二进制的输出与旧版逐字节一致。

### 12.6 其他整改

- **公共并行工具 `parallel::map`/`map_with`：**
  - 任务队列，调用线程也参与，线程创建失败时自动减少线程数。
  - 每个线程有自己的状态，用来复用缓冲。
  - 直读、编码、文本解析共用这一份实现，原来是三份重复代码。
- **热路径中提前构造的错误值：** 改为只在返回时才构造。例如每个值都会执行的 `planned()`，原来用 `ok_or(Error::…)`。
- **可能 panic 的下标访问：** 改为 `get`/`first`。涉及 `push_value_row`、`ValueMachine::push`、Python/FFI 中的 `tables[0]`、`plots[0]`。
- **`hspice-bench`：** 新增 `convert` 命令，`window` 命令不再有可能 panic 的下标访问。

### 12.7 CLI 文本输出（CSV / JSON Lines）

- **原来的问题：** `export`、`read --values`、`stream` 都在单线程上逐值格式化，`stream` 还为每个块先构造 `serde_json::Value` 树。
- **改法：**
  - 按行批次（CSV）或按块（JSON）在多个线程上格式化，再按顺序写出。每批的任务数是线程数的 4 倍，用来平衡快慢核。
  - 新增 `hspice-cli/src/float.rs`：用 `ryu` 求最短数字，再按 `Display` 的方式排版。`ryu` 遇到恰好一半的情况取偶数，`Display` 向上取，所以先用精确的整数判断找出这种情况，再把末位加一。
  - JSON 直接写字节，不再构造 `Value`。键的顺序、紧凑格式、非有限值写 `null` 的规则都与原来相同。
- **正确性：**
  - f32 全部 2^32 个值、约 43 亿个短尾数 f64 和 5 亿个随机 f64，与 `Display` 结果逐个相同。
  - 真实文件的 CSV 和 JSON 输出与旧版逐字节一致。
  - 单元测试与旧实现对比，并做过变异验证。

| 场景 | `1a3cf31` | 现在 | 提升 |
|---|---|---|---|
| `export` CSV，816 MB 输入 | 9.51 s | 1.84 s | 5.2× |
| `export` CSV，1.88 GB 输入 | 21.26 s | 4.78 s | 4.4× |
| `read --values`，816 MB 输入 | 9.89 s | 1.77 s | 5.6× |
| `read --values`，1.88 GB 输入 | 24.77 s | 4.34 s | 5.7× |
| `stream` JSON，816 MB 输入 | 5.86 s | 1.41 s | 4.2× |
| `stream` JSON，1.88 GB 输入 | 11.76 s | 2.61 s | 4.5× |

测量方法：标准输出直接重定向到 `/dev/null`。zsh 默认开启 MULTIOS，`cmd 2>&1 >/dev/null | grep` 会把标准输出同时送进管道，测到的是管道速度，之前用这种写法得到的数字已作废。

### 12.8 记录内直接解码

**原来的问题：** 9601/2001 格式的数据分在 8192 字节的记录里。直读路径原来把每一步的行都先拷贝到暂存缓冲，拼成连续数据再解码。

**改法：**
- `RowSource::visit_rows` 按记录边界切分：完整落在一条记录里的行（至少 8 行）直接从映射内存解码，只有跨记录的那一行和它前面零星几行才拷贝。
- 新增 `RecordIndex::contiguous`，返回某个逻辑偏移在当前记录内还有多少连续字节。

**正确性：** 真实文件 golden 校验通过；把借用位置故意偏移 4 字节，有 5 个测试失败。

**合并解码相邻的 f32 字段：** 直读路径上，每 4 个相邻的单精度字段一趟解完（`decode_views`、`decode_f32_quad`）。原来是每列各扫一遍所有行，现在每行的 16 字节只读一次。
- 单线程微基准：6.8 GB/s 提到 11.5 GB/s。
- 4×4 分块转置只再快 6%，此时已受内存带宽限制，没有采用。
- 流式路径要追加到 `Vec`，必须先填零再覆盖，反而变慢（0.084 s 变成 0.100 s），所以只用在直读路径。

同一时间、同一台机器上三个版本对比（数据已在页缓存中，取 7 次中最好的一次）：

| 场景 | `1a3cf31` | `312f063` | 现在 | 提升 |
|---|---|---|---|---|
| 1.88 GB 全量读取 | 0.220 s | 0.132 s | 0.121 s | 1.8× |
| 1.88 GB 流式读取 | 0.307 s | 0.100 s | 0.084 s | 3.7× |
| 816 MB 全量读取 | 0.089 s | 0.051 s | 0.048 s | 1.85× |
| 816 MB 流式读取 | 0.123 s | 0.036 s | 0.033 s | 3.7× |

**1.88 GB 全量读取的下限：** 在本机上单独测量，10 个线程：
- 映射输入并触发缺页：约 30 ms；
- 新分配的输出内存清零缺页：约 25 ms；
- 解码计算：约 40 ms。

三项合计约 95 ms，现在是 121 ms。
- 内核态约 0.41 s CPU，几乎都是约 23 万次缺页（输入和输出各约 11.5 万页，每页 16 KB）。
- `MADV_SEQUENTIAL`、`MADV_WILLNEED`、更大的映射窗口都试过：要么没有效果，要么只快约 3 ms 但内存峰值上升。
- 解码已接近内存带宽，剩下的空间很小。

### 12.9 全量读取的库内耗时与 f64 输出

**合并解码扩展到 f64 输出：** `f32_quad_dtype` 也接受"f32 字段解码到 f64 列"，`decode_f32_quad` 改为对输出类型泛型（`T: From<f32>`）。

**测量方法的修正：** `hspice-bench read` 的计时还包括它自己的校验和，约 15–20 ms：每 4096 行取一个值，每次落在不同页上，主要花在 TLB 缺失。这会掩盖库本身的提升。下表用一个只计时 `WaveformFile::read` 的小程序测量，每次一个新进程，取 7 次中最好的一次，两个版本用同一个程序。

| 场景 | `1a3cf31` | 现在 | 提升 |
|---|---|---|---|
| 1.88 GB 全量读取，f32 | 0.207 s | 0.105 s | 1.97× |
| 816 MB 全量读取，f32 | 0.074–0.081 s | 0.038–0.040 s | 约 2.0× |
| 1.88 GB 全量读取，f64 | 0.232 s | 0.160 s | 1.45× |
| 816 MB 全量读取，f64 | 0.087 s | 0.058 s | 1.5× |

**f64 输出的限制：** 输出有 3.76 GB 新内存，约 23 万次清零缺页，加上输入约 11.5 万次缺页，内核处理缺页的时间占了大头。

**其他尝试过、没有效果的：** 增加每线程任务数（4/8/16/32）、全量读取单独用 16 MB 映射窗口，都在测量误差以内，没有保留。
