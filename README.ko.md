# hspicetr0parser

[English](README.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [日本語](README.ja.md) | **한국어**

[![Apache 2.0 License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Python 3.12–3.14](https://img.shields.io/badge/Python-3.12%20%7C%203.13%20%7C%203.14-green.svg)](https://www.python.org/)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![C API](https://img.shields.io/badge/C_API-Available-blue.svg)](docs/api/c_cpp.md)
[![Go](https://img.shields.io/badge/Go-CGO-00ADD8.svg)](docs/api/golang.md)
[![Java](https://img.shields.io/badge/Java-JNA-red.svg)](docs/api/java.md)
[![WASM](https://img.shields.io/badge/WASM-Browser-purple.svg)](docs/api/wasm.md)

HSPICE 바이너리 파일과 SPICE3 raw 파일을 읽는 고성능 파서입니다. **Python**, **Rust**, **C/C++**, **Go**, **Java**, **WebAssembly** API와 독립 실행형 **명령줄 도구**를 제공합니다.

## 주요 기능

- 🚀 **고성능**: Rust 기반 메모리 매핑 I/O
- 📦 **다중 언어**: 하나의 코드베이스로 Python, Rust, C/C++, Go, Java, WASM 지원
- 🛠️ **독립 실행형 CLI**: 네이티브 실행 파일 하나로 동작하며 Python 런타임이 필요 없음
- 🔄 **형식 변환**: HSPICE와 SPICE3/ngspice `.raw` 간 양방향 변환
- 📊 **스트리밍**: GB 단위 파일을 최소한의 메모리로 처리
- 📑 **CSV 내보내기**: 후속 분석을 위한 일괄 내보내기
- 🖥️ **크로스 플랫폼**: Linux, macOS, Windows, 브라우저

## 지원 형식

| 형식        | 유형           | 확장자           |
| ----------- | -------------- | ---------------- |
| HSPICE 9601 | 바이너리 float32 | .tr0, .ac0, .sw0 |
| HSPICE 2001 | 바이너리 float64 | .tr0, .ac0, .sw0 |
| HSPICE 2013 | 바이너리 (독립 변수 float64, 신호 float32) | .tr0, .ac0, .sw0 |
| HSPICE ASCII (`POST=2`) | 고정 폭 텍스트 (읽기 전용) | .tr0, .ac0, .sw0 |
| SPICE3 Raw  | 바이너리/ASCII | .raw             |

## API 문서

| 언어       | 문서                                     |
| ---------- | ---------------------------------------- |
| **Python** | [docs/api/python.md](docs/api/python.md) |
| **Rust**   | [docs/api/rust.md](docs/api/rust.md)     |
| **C/C++**  | [docs/api/c_cpp.md](docs/api/c_cpp.md)   |
| **Go**     | [docs/api/golang.md](docs/api/golang.md) |
| **Java**   | [docs/api/java.md](docs/api/java.md)     |
| **WASM**   | [docs/api/wasm.md](docs/api/wasm.md)     |

## 릴리스 다운로드

`v*` 태그를 푸시하면 다음을 포함하는 GitHub Release가 하나 빌드됩니다.

- Python 3.12, 3.13, 3.14와 호환되는 Python `cp312-abi3` wheel(Linux, macOS, Windows) 및 소스 배포판.
- 독립 실행형 CLI 압축 파일: Linux x86_64/aarch64, macOS Intel/Apple Silicon, Windows x86_64.
- 같은 네이티브 플랫폼용 C ABI 정적/동적 라이브러리와 `hspice_tr0_parser.h`. Go에서는 CGO를 통해 사용합니다.
- npm 호환 WASM 패키지, Java/JNA 래퍼 JAR 및 Maven POM.
- 모든 첨부 파일의 `SHA256SUMS`.

저장소 소스 압축 파일은 GitHub에서 자동으로 제공합니다. 산출물 목록과 릴리스 절차는
[docs/RELEASING.md](docs/RELEASING.md)를 참고하세요.

## 명령줄 도구

`hspice-cli`는 Python API를 하위 명령으로 제공하므로 런타임 없이 사용할 수 있습니다.
Linux / macOS / Windows용 사전 빌드 바이너리는 GitHub Releases에 있으며, 소스에서 빌드할 수도 있습니다.

```bash
cargo build -p hspice-cli --release
./target/release/hspice-cli --help
```

| 하위 명령           | 설명                                                                |
| ------------------- | ------------------------------------------------------------------- |
| `info <FILE>`       | 파일 헤더만 출력 (빠름, 데이터를 읽지 않음)                         |
| `read <FILE>`       | HSPICE 파일 읽기. `--json`은 구조화된 출력, `--signal NAME`은 신호 하나 출력 |
| `read-raw <FILE>`   | SPICE3 raw 파일 읽기 (바이너리 / ASCII 자동 감지)                   |
| `convert <IN> <OUT>` | HSPICE ↔ SPICE3 raw 변환. HSPICE 출력 시 `--post-version 9601\|2001\|2013` |
| `stream <FILE>`     | 청크를 JSON Lines로 스트리밍 출력 (`--chunk-size`, `--signal`)      |
| `export <FILE>`     | CSV로 내보내기 (`--output`, `--format auto\|hspice\|raw`, `--signal`, `--delimiter`) |

전역 옵션: `--log-level trace|debug|info|warn|error` (기본값 `warn`).

예시:

```bash
hspice-cli info simulation.tr0
hspice-cli read simulation.tr0 --json | jq .num_points
hspice-cli convert simulation.tr0 simulation.raw
hspice-cli convert simulation.raw simulation.tr0
hspice-cli convert simulation.raw simulation.tr0 --post-version 2001
hspice-cli export simulation.tr0 --signal TIME --signal "v(out" -o out.csv
hspice-cli stream huge.tr0 --chunk-size 50000 | process_each_chunk.py
```

과도 해석 출력에는 `.tr0`, AC에는 `.ac0`, DC에는 `.sw0`을 사용합니다. 기본 버전인 `9601`은 가장
많은 WaveView 버전과 호환됩니다. `2001`은 배정밀도를 유지하고, `2013`은 독립 변수를 배정밀도로, 신호를
단정밀도로 저장합니다. 라이터는 `example/`의 파일과 동일한 고정 폭 헤더와 레코드 구조를 재현하며,
왕복 테스트에서 9601 TR0, 2001 TR0, 9601 AC0, 9601 SW0 참조 파일을 바이트 단위로 재현합니다.

## 프로젝트 구조

```
hspice_tr0_parser/
├── Cargo.toml               # Workspace 정의
├── pyproject.toml           # Python 패키지 설정
├── hspice_tr0_parser.py     # Python 래퍼
├── crates/
│   ├── hspice-core/         # 순수 Rust 라이브러리
│   ├── hspice-python/       # Python 바인딩 (PyO3)
│   ├── hspice-ffi/          # C FFI 바인딩
│   ├── hspice-wasm/         # WebAssembly 바인딩
│   └── hspice-cli/          # 독립 실행형 명령줄 도구
├── include/                  # C 헤더 파일
├── docs/                     # 문서
│   ├── ARCHITECTURE.md
│   └── api/
├── tests/                    # Python 통합 테스트
└── example/                  # HSPICE 예제 파일
```

## 빌드

```bash
# 모든 Rust crate 빌드
cargo build --release

# Python 확장 모듈 빌드
maturin develop --release

# C 정적 라이브러리 빌드
cargo build -p hspice-ffi --release

# 독립 실행형 CLI 빌드
cargo build -p hspice-cli --release

# WASM 빌드 (wasm-pack 필요)
cd crates/hspice-wasm && wasm-pack build --target web

# 테스트 실행
cargo test -p hspice-core
pytest tests/ -v
```

## 아키텍처

다중 crate workspace 설계는 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)를 참고하세요.

## 라이선스

Apache License 2.0. 자세한 내용은 [LICENSE](LICENSE) 파일을 참고하세요.
