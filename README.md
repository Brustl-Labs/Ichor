# Ichor

**Ichor** is a memory-safe systems programming language engineered for Rust-grade reliability with dramatically faster compile-time and runtime performance, competing directly with Rust and [Blood](https://github.com/anomalyco/blood).

## Core Design Principles

- **Compile-Time Memory Safety (Zero GC)**: Enforces ownership, move semantics, mutability, aliasing XOR mutability (`&T` vs `&mut T`), NLL-style borrow release, dangling-reference rejection, and deterministic RAII `Drop` elaboration at compile time.
- **Explicit `unsafe` & Default-Deny Capability Manifests**: Restricts raw pointer dereferencing (`E0401`), `unsafe fn` calls (`E0402`), `extern` FFI calls (`E0403`), `static mut` access (`E0404`), and unchecked pointer/reference casts (`E0405`) to explicit `unsafe` blocks, and enforces default-deny, non-inheriting third-party package capabilities (`ichor.toml` / `ichor.lock`, `E0501`–`E0503`). See [SECURITY.md](SECURITY.md) and [docs/unsafe-and-capabilities.md](docs/unsafe-and-capabilities.md).
- **Multi-Tier Native Backend Architecture**:
  - **`--backend=native` (Direct `x86_64` Linux ELF64)**: Lowers MIR directly to `x86_64` machine code and emits standalone static ELF64 executables on `x86_64` Linux with zero external assembler or linker invocations — achieving **sub-millisecond** compile latency and **>320K LOC/s** throughput.
  - **`--backend=cranelift` (Pure-Rust Cranelift Dev Backend)**: Lowers Ichor MIR directly to native object files in memory via Cranelift `0.116` with zero external LLVM build dependencies — delivering fast sub-second dev compiles (~40ms) with full language support (`Box<T>`, structs, arrays, floats, RAII drops); used by `--dev` / `--backend=auto` at `-O0` whenever `native` is not applicable, and by default for `ichor test --dev`.
  - **`--backend=llvm` / `--release` (Textual LLVM 18 IR Release Backend)**: Translates Ichor MIR into LLVM 18 IR with `noalias`, `noundef`, `dereferenceable`, `inbounds`, and `!llvm.loop` vectorization metadata, compiled via host `clang -O3 -march=native` (with optional `--lto=thin` and PGO) for AVX2 + FMA vectorized native executables.
  - **`--backend=c` (Optimizing C11 Native Backend)**: Lowers MIR to strict, zero-cost C11 (`restrict` hints on `&mut` parameters, unboxed structs/arrays, deterministic `free()` drops) and compiles with `clang`/`cc -O3`; also handles sanitizer instrumentation and C runtime intrinsics.
- **Parallel & Incremental by Design**: Modular 18-crate Rust workspace (17 crates under `crates/` plus `benchmarks/runner`) with a focused external dependency footprint (Cranelift `0.116` in `ichor-codegen`, `serde`/`serde_json` for diagnostics/tooling/LSP, and `flate2`/`tar` in `ichor-manifest`; `ichor-std` and `ichor-bench-runner` have zero dependencies), parallel per-function type/borrow checking and MIR lowering (`std::thread::scope`), demand-driven incremental frontend queries (`ichor-query`), and content-addressed binary caching (`--cache`).

## Quick Start

### Supported Platforms & Architectures

Ichor supports **Linux** and **macOS** on both **`x86_64`** and **`arm64` / `aarch64`**:

| Platform | Architecture | Release Target | `--backend=auto` (dev) | `--release` (`llvm`) | `--backend=c` | `--backend=native` |
| --- | --- | --- | --- | --- | --- | --- |
| Linux | `x86_64` | `x86_64-unknown-linux-gnu` | `native` / `cranelift` | Supported (`-march=native`) | Supported | Supported (ELF64) |
| Linux | `aarch64` / `arm64` | `aarch64-unknown-linux-gnu` | `cranelift` | Supported (`-mcpu=native`) | Supported | `E0400` (`x86_64` Linux only) |
| macOS | `arm64` (Apple Silicon) | `aarch64-apple-darwin` | `cranelift` | Supported (`-mcpu=native`) | Supported | `E0400` (`x86_64` Linux only) |
| macOS | `x86_64` (Intel) | `x86_64-apple-darwin` | `cranelift` | Supported (`-march=native`) | Supported | `E0400` (`x86_64` Linux only) |

### Install Prebuilt Binary (Linux & macOS)
```bash
# Install the latest verified GitHub release (verifies SHA-256 checksum automatically)
curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash

# Install a pinned pre-alpha or stable release version into a custom directory
ICHOR_VERSION=v0.0.1-pre-alpha ICHOR_INSTALL_DIR="$HOME/.local/bin" \
  curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash

# Or verify and install from a manually downloaded archive + SHA256SUMS.txt
./scripts/install.sh --archive ichor-v0.0.1-pre-alpha-x86_64-unknown-linux-gnu.tar.gz --checksums SHA256SUMS.txt
```
See [docs/releasing.md](docs/releasing.md) for manual `SHA256SUMS.txt` verification instructions, archive layout, and the maintainer checklist for cutting and publishing GitHub releases.

### Prerequisites (Building from Source)
- Rust toolchain (`cargo` / `rustc` 1.75+)
- C11 compiler (`clang` or `gcc` on Linux; Xcode Command Line Tools `clang` on macOS) for `--backend=c` and linking `--backend=cranelift` (`clang` is required for `--backend=llvm`; standalone `--backend=native` builds on `x86_64` Linux require no external toolchain)
- Python 3.8+ for running the benchmark suite

### Build
```bash
cargo build --release -p ichor-cli
```

### Bootstrap a New Project & Discover APIs
Ichor source files use the `.ichor` file extension.

```bash
# Scaffold, test, and run a new binary project in one flow
./target/release/ichor new hello && cd hello
../target/release/ichor test
../target/release/ichor run

# Scaffold a library or multi-package workspace
./target/release/ichor new --lib mylib
./target/release/ichor new --workspace myws

# Read offline, version-matched language & CLI guides
./target/release/ichor guide list
./target/release/ichor guide ownership --json

# Inspect live project & standard library APIs via the compiler frontend
./target/release/ichor map --sig --json
./target/release/ichor show vec_new --docs --source --json
```

### Run an Ichor Program

```bash
# Fast Cranelift dev build (~40ms) with full ownership & RAII support
./target/release/ichor run examples/ownership.ichor --backend=cranelift --opt=0 --timings

# Peak-performance LLVM IR release build (-O3 -march=native with AVX2 + FMA)
./target/release/ichor run benchmarks/workloads/vec_fma.ichor --release --timings

# Ultra-fast direct x86_64 native compilation & execution (~0.15ms compile)
./target/release/ichor run examples/hello.ichor --backend=native --opt=0 --timings

# Type & borrow check only
./target/release/ichor check examples/ownership.ichor --timings
```

### CLI Options
```text
ichor new   <path> [--bin|--lib|--workspace] [--name <pkg>] [--force] [--no-agents]
ichor guide [topic|list] [--json]
ichor map   [path|std] [--sig] [--json]
ichor show  <symbol> [--docs] [--source] [--path <dir|file>] [--json]
ichor build [file.ichor | --workspace | --manifest-path <ichor.toml>] [-o <out>] [--release|--dev] [--backend=auto|native|cranelift|llvm|c] [--opt=0|1|2|3] [--lto=none|thin] [--pgo-generate[=<dir>]|--pgo-use=<path>] [--emit=tokens|ast|mir|layout|c|llvm-ir|clif] [--cache] [--timings]
ichor run   [file.ichor | --manifest-path <ichor.toml>] [--release|--dev] [--backend=auto|native|cranelift|llvm|c] [--opt=0|1|2|3] [--timings]
ichor check [file.ichor | --workspace | --manifest-path <ichor.toml>] [--timings]
ichor test  [--workspace | --manifest-path <ichor.toml>] [OPTIONS]
ichor audit [path/to/ichor.toml] [--write-lock]
```

## Running Tests

The test suite includes crate-level unit tests and 30 end-to-end integration tests covering:
- Valid language constructs executed natively on **both** `native` (x86\_64 ELF64) and `c` backends.
- Negative compile-time safety tests verifying rejection of use-after-move (`E0301`), immutable mutation (`E0302`/`E0303`/`E0304`), aliasing mutable borrows (`E0305`/`E0306`), mutation/move while borrowed (`E0307`/`E0308`), dangling reference returns (`E0309`), and type mismatches (`E02xx`).

```bash
cargo test --workspace
```

### Property-Based Testing & Seed Persistence

Ichor includes an in-house host-language property testing harness (`crates/ichor-proptest`, with no external property-testing crate dependencies) that runs automatically as part of `cargo test --workspace`. It provides bounded-depth `.ichor` token, AST, typed-program, ownership/borrow, and standard-library collection generators with automatic shrinking and deterministic seed replay.

- **Run the property suite directly**:
  ```bash
  cargo test -p ichor-proptest
  ```
- **Override iteration counts** (defaults to `64` cases per property from `tests/property_seeds/proptest.toml` for fast local runs; CI runs `256` cases):
  ```bash
  ICHOR_PROPTEST_CASES=500 cargo test -p ichor-proptest
  ```
- **Reproduce any failure locally** using the seed printed in the failure report:
  ```bash
  ICHOR_PROPTEST_SEED=0x5b234765f5a235e8 cargo test -p ichor-proptest prop_parser_ast_pretty_print_roundtrip
  ```
- **Shrink & commit regression seeds**: When a newly generated case fails locally, the harness shrinks it to a minimal counterexample and appends the failing seed to `tests/property_seeds/<test_name>.seeds` (disable with `ICHOR_PROPTEST_PERSIST=0`). Every subsequent test run and CI job automatically replays all committed seeds in `tests/property_seeds/` before generating fresh random cases. After fixing a bug, commit the updated `.seeds` file alongside the fix to prevent regressions.

## Benchmarks

### Latest Verified Results (`main`)

- **General Ichor Benchmark Suite (`ichor-bench-runner` vs `rustc` & `anomalyco/blood` `0.0.30`)**:
  - **`Ichor / Rust`**: **`0.9720x`** (**1.029x faster than Rust**)
  - **`Ichor / Blood 0.0.30`**: **`0.8898x`** (**1.124x faster than Blood 0.0.30**)
  - **Parity**: **13/13** apples-to-apples stdout & checksum parity PASS across `benchmarks/workloads/` (CI regression baseline tracked in [`benchmarks/baseline.json`](benchmarks/baseline.json)).
- **Collections (`std/collections` `HashMap` / `HashSet` vs `rustc -O` `std::collections`)**:
  - **`create_50k`**: **2.02 ms** (**56.8x faster** than prior 114.61 ms via thread-local CSPRNG-seeded SplitMix64 seed generation).
  - **`insert_100k`**: **8.76 ms** vs Rust **7.62 ms** (`1.15x`, **1.83x faster** than prior 16.04 ms).
  - **`lookup_100k`**: **3.14 ms** vs Rust **2.59 ms** (`1.21x`, **2.52x faster** than prior 7.92 ms).
  - **`hashset_100k`**: **11.38 ms** vs Rust **7.61 ms** (`1.50x`, **2.07x faster** than prior 23.53 ms).
- **Real-World Application Benchmark ([`apps/igrep`](apps/igrep/README.md) vs `bgrep 0.1.10` & `ripgrep 14.1.0`)**:
  - **Speedup vs `bgrep 0.1.10`**: **1.21x** geometric mean speedup, winning **7/7** repository search workloads with 100% exact sorted-output & exit-code parity.
  - **Speedup vs `ripgrep 14.1.0`**: **2.0x–3.2x faster** across all 7 workloads.
  - **Binary size**: **204.9 KiB** native binary (**17.5x smaller** than `bgrep 0.1.10`'s `3.50 MiB`).
  - See [`apps/igrep/README.md`](apps/igrep/README.md) for the full 7-workload breakdown, or reproduce locally with:
    ```bash
    python3 benchmarks/bench_igrep.py --samples 35 --warmup 5 --include-rg
    ```

### Rust Runtime Benchmark Runner (Ichor vs Rust & Blood)

Run the self-contained Rust CLI benchmark runner (`benchmarks/runner`) to compile and time paired `.ichor`, Rust (`-C opt-level=3 -C target-cpu=native`), and `anomalyco/blood` workloads under `benchmarks/workloads/`, verify deterministic stdout checksum parity, print a comparison table, and export a versioned JSON report:

```bash
# Build the Ichor compiler in release mode first
cargo build --release -p ichor-cli

# Run paired local comparison (auto-detects ichor, rustc, and optional blood; marks blood skipped if absent)
cargo run --release -p ichor-bench-runner -- \
  --workloads alloc_bench,fib_rec,mem_copy,sieve,sum_loop,vec_fma \
  --warmup 2 \
  --samples 7 \
  --output-json artifacts/runtime-benchmark-report.json

# Compare the current run against the saved baseline with configurable threshold + noise margin
cargo run --release -p ichor-bench-runner -- \
  --workloads alloc_bench,fib_rec,mem_copy,sieve,sum_loop,vec_fma \
  --baseline benchmarks/baseline.json \
  --threshold-pct 10 \
  --noise-margin-pct 5 \
  --fail-on-regression

# Compare two existing JSON reports standalone
cargo run --release -p ichor-bench-runner -- compare \
  --baseline benchmarks/baseline.json \
  --current artifacts/runtime-benchmark-report.json \
  --threshold-pct 10 \
  --noise-margin-pct 5

# Update the saved baseline JSON after intentional performance changes
cargo run --release -p ichor-bench-runner -- \
  --workloads alloc_bench,fib_rec,mem_copy,sieve,sum_loop,vec_fma \
  --warmup 2 \
  --samples 7 \
  --update-baseline benchmarks/baseline.json
```

CI automatically enforces the runtime regression gate on every pull request via `.github/workflows/runtime-benchmark.yml` (supporting `BENCHMARK_RUNNER_LABEL`, `BENCHMARK_THRESHOLD_PCT`, and `BENCHMARK_NOISE_MARGIN_PCT` repository variables).

### Legacy Python & Compile-Speed Benchmark Suites

Run the automated compile-time and runtime benchmark suite comparing Ichor against `rustc -O` and `clang -O3`:

```bash
python3 benchmarks/run_benchmarks.py
# Or quick mode for CI:
python3 benchmarks/run_benchmarks.py --quick
```

Run the CI-integrated dual-language compile-speed suite (`.ichor` vs `.rs`, 10 modules / 200 functions, measuring clean debug, frontend check, single-function incremental rebuild, and clean release with median/p95, phase breakdown, JSON/CSV export, and regression checking):

```bash
python3 benchmarks/compile_speed/runner.py
```

See [docs/compile-speed-benchmarks.md](docs/compile-speed-benchmarks.md) for template configuration, CI regression gating, and adding new `.ichor` workloads.

### Verified Compile-Time Benchmarks (x86\_64 Linux, 4-core DevBox, `rustc 1.100.1`, `clang 18.1.3`)

#### Multi-Module Compile-Speed Suite (`benchmarks/compile_speed/runner.py`, median wall time)
| Workload | Scenario | Ichor Before (ms) | Ichor After (ms) | Speedup | `rustc` (ms) | Ichor vs `rustc` |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 50 modules / 1,000 fns (13,005 LOC) | `clean_release` (`--release`) | 715.34 | **441.37** | **1.62x** | 618.74 | **1.40x faster** |
| 50 modules / 1,000 fns (13,005 LOC) | `clean_debug` (`--dev`) | 94.56 | **80.60** | **1.17x** | 617.24 | **7.66x faster** |
| 50 modules / 1,000 fns (13,005 LOC) | `frontend_check` (`check`) | 59.13 | **53.23** | **1.11x** | 355.92 | **6.69x faster** |
| 50 modules / 1,000 fns (13,005 LOC) | `incremental_single_fn` (`--dev --cache`) | 15.49 | **14.85** | **1.04x** | 303.99 | **20.47x faster** |
| 10 modules / 200 fns (2,605 LOC) | `clean_release` (`--release`) | 210.79 | **154.82** | **1.36x** | 222.58 | **1.44x faster** |
| 10 modules / 200 fns (2,605 LOC) | `clean_debug` (`--dev`) | 21.77 | **20.43** | **1.07x** | 252.29 | **12.35x faster** |
| 10 modules / 200 fns (2,605 LOC) | `frontend_check` (`check`) | 15.59 | 16.29 | ~1.00x | 107.35 | **6.59x faster** |
| 10 modules / 200 fns (2,605 LOC) | `incremental_single_fn` (`--dev --cache`) | 8.00 | **7.98** | ~1.00x | 170.89 | **21.41x faster** |

#### Single-File Compile-Time Throughput (`benchmarks/run_benchmarks.py`, 1,000 functions: Ichor 12,005 LOC | Rust 12,005 LOC | C 12,009 LOC)
| Compiler | Before (ms) | After (ms) | Speedup | After Throughput (LOC/s) |
| --- | ---: | ---: | ---: | ---: |
| **ichor (`native` x86\_64)** | 139.46 | **95.11** | **1.47x** | **126,222** |
| **ichor (`llvm --release`)** | 647.10 | **431.40** | **1.50x** | **27,828** |
| `clang -O3` | 506.92 | 497.26 | — | 24,150 |
| `rustc -O` | 583.02 | 573.84 | — | 20,920 |
| `ichor (c -O3)` | 767.22 | **734.43** | **1.04x** | 16,346 |

#### Workload Compile Latency & Runtime (median of 3 runs)
| Workload | Compiler | Compile (ms) | Runtime (ms) |
| --- | --- | ---: | ---: |
| `fib_rec` (`fib(38)`) | **ichor (`native` x86\_64)** | **3.26** | 938.74 |
| `fib_rec` (`fib(38)`) | **ichor (`c -O3`)** | 186.61 | **153.93** |
| `fib_rec` (`fib(38)`) | `rustc -O` | 146.19 | 163.52 |
| `fib_rec` (`fib(38)`) | `clang -O3` | 136.46 | 181.98 |
| `sieve` (10k × 1,500) | **ichor (`native` x86\_64)** | **3.31** | 283.88 |
| `sieve` (10k × 1,500) | **ichor (`c -O3`)** | 212.74 | 32.09 |
| `sieve` (10k × 1,500) | `rustc -O` | 160.08 | 32.63 |
| `sieve` (10k × 1,500) | `clang -O3` | 158.41 | **31.91** |
| `sum_loop` (50M LCG) | **ichor (`native` x86\_64)** | **2.94** | 720.14 |
| `sum_loop` (50M LCG) | **ichor (`c -O3`)** | 195.85 | 103.70 |
| `sum_loop` (50M LCG) | `rustc -O` | 148.64 | **81.90** |
| `sum_loop` (50M LCG) | `clang -O3` | 136.46 | 102.94 |

## Self-Hosting Compiler & Native Platform Interop

Ichor features a **Blood-inspired staged self-hosting compiler (`compiler/*.ichor`)** built on top of a **pragmatic C ABI / native platform interop layer** (`runtime/ichor_rt.c` + `std/sys/ffi.ichor`, `std/mem.ichor`, `std/io/stdio.ichor`, `std/fs/file.ichor`, `std/env.ichor`, `std/process.ichor`):

- **Stage 0 (`crates/*`)**: Rust seed compiler (`ichor`).
- **Stage 1 (`target/bootstrap/stage1/ichorc`)**: Self-hosted `.ichor` compiler compiled by Stage 0.
- **Stage 2 (`target/bootstrap/stage2/ichorc`)**: Self-hosted `.ichor` compiler self-compiled by Stage 1, with **bit-for-bit deterministic fixed-point verification** (`stage1 --emit=c` == `stage2 --emit=c`).

```bash
# Run the full Stage 0 -> Stage 1 -> Stage 2 fixed-point bootstrap & example verification
make bootstrap
# Or directly:
./scripts/bootstrap.sh

# Run the native C ABI & platform interop example
./target/release/ichor run compiler/examples/ffi_platform.ichor
```

See [docs/self-hosting.md](docs/self-hosting.md) for the full ecosystem layout, bootstrap stages, and native/platform API interop boundary.

## Workspace Layout & Dependencies

The root `Cargo.toml` defines **18 workspace members** (17 crates under `crates/` plus `benchmarks/runner`; `fuzz` and `editors/zed` are excluded from the default workspace):

- **Core compiler pipeline**: `ichor-span`, `ichor-lexer`, `ichor-ast`, `ichor-parser`, `ichor-typeck`, `ichor-borrowck`, `ichor-mir`, `ichor-codegen`, `ichor-query`, `ichor-driver`, `ichor-cli`.
- **Packaging, formatting, linting & IDE tooling**: `ichor-manifest`, `ichor-fmt`, `ichor-lint`, `ichor-lsp`.
- **Test oracle, property testing & benchmarking**: `ichor-std` (internal host-side reference oracle for `ichor-proptest`/Miri/fuzzing; the authoritative Ichor standard library lives in `std/`), `ichor-proptest`, `ichor-bench-runner` (`benchmarks/runner`).

**External dependency footprint**:
- `ichor-codegen` depends on **Cranelift `0.116`** (`cranelift-codegen`, `cranelift-frontend`, `cranelift-module`, `cranelift-object`, `cranelift-native`, and their transitive crates) to power `--backend=cranelift`.
- `ichor-span`, `ichor-fmt`, `ichor-lint`, and `ichor-lsp` depend on **`serde` / `serde_json`** for structured diagnostics, tooling reports, and LSP JSON-RPC (also used as dev-dependencies in `ichor-driver` and `ichor-cli`).
- `ichor-manifest` depends on **`flate2`** and **`tar`** for package archive handling.
- All other compiler/testing crates (`ichor-lexer`, `ichor-ast`, `ichor-parser`, `ichor-typeck`, `ichor-borrowck`, `ichor-mir`, `ichor-query`, `ichor-driver`, `ichor-cli`, `ichor-proptest`) declare only workspace path dependencies as runtime dependencies, while `ichor-std` and `ichor-bench-runner` have **zero dependencies** (neither workspace nor external).

## Architecture & Normative Specifications

- See [docs/self-hosting.md](docs/self-hosting.md) for the self-hosting compiler architecture (`compiler/`), Stage 0 -> Stage 1 -> Stage 2 bootstrap pipeline, and pragmatic C ABI / platform interop layer (`runtime/`, `std/`).

- See [docs/language-spec.md](docs/language-spec.md) for the normative `.ichor` language specification (lexical structure, semicolon-free continuation, lifetime-free ownership modes, typed `fails` errors, algebraic `needs`/`provide` effects, unambiguous header closures, private-by-default visibility, and borrow-by-default collections).
- See [docs/grammar/ichor.ebnf](docs/grammar/ichor.ebnf) for the machine-readable LALR(1) formal grammar (verified zero shift-reduce / zero reduce-reduce conflicts via `python3 tools/spec_check.py` against `tests/conformance/spec/`).
- See [docs/style-guide.md](docs/style-guide.md) for the normative style and ownership-predicting naming specification.
- See [docs/ownership-spec.md](docs/ownership-spec.md) for the lifetime-free ownership and local origin-inference specification (`OWN-01`–`OWN-16`).
- See [docs/architecture.md](docs/architecture.md) for a deep dive into the compiler pipeline, ownership/borrow verification model, MIR drop elaboration, and codegen backends.
- See [docs/layout-and-ir-aliasing.md](docs/layout-and-ir-aliasing.md) for the normative specification covering default ABI-free struct layout, niche packing, `@repr(C)` / `@repr(packed)` / `@align(N)` / `@layout(SoA)`, monomorphization, zero-cost iterators, and Ownership-to-LLVM IR aliasing rules.

## License

MIT License — see [LICENSE](LICENSE).
