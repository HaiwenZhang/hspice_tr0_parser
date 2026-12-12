# hspice_tr0_parser

[English](README.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [日本語](README.ja.md) | **한국어**

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12+](https://img.shields.io/badge/Python-3.12%2B-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

HSPICE와 SPICE3/ngspice 파형 파일을 빠르게 읽고 쓰는 라이브러리입니다. **Python**, **Rust**, **C/C++**, **Go**, **Java**, **WebAssembly** API와 독립 실행형 **명령줄 도구**를 제공합니다.

> **2.0은 호환되지 않는 변경을 포함합니다.** 마이그레이션 방법은 [docs/MIGRATION_2.md](docs/MIGRATION_2.md)를 참고하세요.

## 특징

- **빠름**: 열 단위 블록 디코딩, 멀티스레드 읽기, 백그라운드 미리 읽기 스레드. 캐시에 있는 1.9 GB 파일을 0.2초에 읽고, 20.6 GB 파일은 디스크 대역폭 그대로 스트리밍합니다.
- **적은 메모리**: 파일 본래의 정밀도를 유지합니다(9601 파일은 `float32`). 스트리밍 메모리는 청크 크기로만 정해지고, NumPy에는 복사 없이 넘깁니다.
- **필요한 부분만 읽기**: 일부 신호, 시간 구간, 행 범위, sweep 지점 하나만 읽을 수 있습니다. 시간 구간은 파일을 훑지 않고 레코드 인덱스로 바로 찾습니다.
- **하나의 진입점**: HSPICE 바이너리(9601/2001/2013), HSPICE ASCII(`POST=2`), SPICE3 raw(바이너리/ASCII, 여러 plot)를 내용으로 자동 판별합니다.
- **스트리밍 형식 변환**: HSPICE와 SPICE3 raw를 양방향으로 변환합니다. HSPICE 출력은 HSPICE 자체 출력과 바이트 단위로 같습니다.
- **명확한 오류**: 모든 언어에서 유형이 구분된 오류를 반환합니다. 잘린 데이터는 완전한 행만 남기고, strict 모드에서는 오류로 처리합니다.

## 지원 형식

| 형식 | 값 | 확장자 |
|---|---|---|
| HSPICE 9601 | `f32` | `.trN`, `.acN`, `.swN` |
| HSPICE 2001 | `f64` | `.trN`, `.acN`, `.swN` |
| HSPICE 2013 | 스케일 `f64`, 신호 `f32` | `.trN`, `.acN`, `.swN` |
| HSPICE ASCII(`POST=2`) | 텍스트(읽기 전용) | `.trN`, `.acN`, `.swN` |
| SPICE3 / ngspice raw | 바이너리 또는 ASCII, 실수 또는 복소수 | `.raw` |

## 빠른 시작

**Python**

```python
import hspice_tr0_parser as hs

f = hs.open("sim.tr0")                          # 헤더만 읽음
print(f.analysis, f.signal_names)
vout = f["v(out)"]                              # NumPy 배열
wf = f.read(signals=["v(out)"], t0=1e-9, t1=2e-9)
for chunk in f.stream(chunk_rows=100_000):      # 메모리 사용량 일정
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

**명령줄**

```bash
hspice-cli info sim.tr0
hspice-cli read sim.tr0 -s "v(out)" --t0 1e-9 --t1 2e-9 --values > vout.csv
hspice-cli convert sim.tr0 sim.raw
```

## 문서

| 주제 | 링크 |
|---|---|
| Python | [docs/api/python.md](docs/api/python.md) |
| Rust | [docs/api/rust.md](docs/api/rust.md) |
| C / C++ | [docs/api/c_cpp.md](docs/api/c_cpp.md) |
| Go | [docs/api/golang.md](docs/api/golang.md) |
| Java | [docs/api/java.md](docs/api/java.md) |
| WebAssembly | [docs/api/wasm.md](docs/api/wasm.md) |
| 명령줄 | [docs/CLI.md](docs/CLI.md) |
| 스트리밍 | [docs/STREAMING_API.md](docs/STREAMING_API.md) |
| 1.x에서 마이그레이션 | [docs/MIGRATION_2.md](docs/MIGRATION_2.md) |
| 아키텍처 | [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) |
| 파일 형식 | [HSPICE](docs/HSPICE_TR0_FORMAT.md), [SPICE3 raw](docs/SPICE3_RAW_FORMAT.md) |
| 성능 개선 | [docs/PERFORMANCE_PLAN.md](docs/PERFORMANCE_PLAN.md) |

## 성능

측정 환경은 Apple M4, 메모리 16 GB입니다. 파일은 모두 HSPICE 9601 과도 해석 결과입니다. 시간은 실제 경과 시간, 메모리는 최대 사용량입니다.

| 작업 | 1.x | 2.0 |
|---|---|---|
| 1.9 GB 파일 전체 읽기(캐시됨) | 2.13 s, 3.8 GB | **0.21 s**, 1.9 GB |
| 1.9 GB 파일 전체 스트리밍(캐시됨) | 2.04 s, 111 MB | **0.31 s**, 90 MB |
| 20.6 GB 파일 전체 스트리밍(캐시 안 됨) | 46.6 s, RSS 7.9 GB | **8.7 s**, RSS 78 MB |
| 20.6 GB 파일에서 신호 하나 읽기(캐시 안 됨) | 31.5 s, RSS 7.9 GB | **8.7 s**, 1.0 GB |
| 20.6 GB 파일에서 1% 시간 구간 읽기 | 전체 스캔 | **0.19 s** |

`scripts/bench.sh FILE`로 재현할 수 있습니다.

## 다운로드

각 `v*` GitHub Release에는 다음이 포함됩니다.

- Python `cp312-abi3` wheel(CPython 3.12 이상). Linux, macOS, Windows용과 sdist.
- `hspice-cli` 압축 파일. Linux x86_64/aarch64, macOS Intel/Apple Silicon, Windows x86_64.
- 같은 플랫폼용 C 라이브러리와 `hspice_tr0_parser.h`(Go와 Java도 사용).
- npm 호환 WASM 패키지와 Java/JNA JAR.
- `SHA256SUMS`.

자세한 내용은 [docs/RELEASING.md](docs/RELEASING.md)를 참고하세요.

## 빌드

```bash
cargo build --release                          # 모든 crate
maturin develop --release                      # Python 패키지를 현재 venv에 설치
cargo build -p hspice-cli --release            # 명령줄 도구
cargo build -p hspice-ffi --release            # C 라이브러리
cd crates/hspice-wasm && wasm-pack build --target web --release

cargo test --workspace && python -m pytest tests
```

## 디렉터리 구조

```text
crates/hspice-core     Rust 핵심 라이브러리: 형식, 디코딩, I/O, 쓰기
crates/hspice-python   Python 바인딩(import hspice_tr0_parser)
crates/hspice-ffi      C ABI
crates/hspice-wasm     WebAssembly 바인딩
crates/hspice-cli      명령줄 도구
crates/hspice-bench    벤치마크 프로그램(배포하지 않음)
python/                Python 패키지 소스와 타입 스텁
include/               C 헤더
java/                  Java/JNA 래퍼
docs/                  문서
tests/                 Python 테스트
example/               HSPICE 예제 파일과 참조 데이터
```

## 라이선스

Apache License 2.0. [LICENSE](LICENSE)를 참고하세요.
