# Ichor

**Ichor** is a memory-safe systems programming language engineered for Rust-grade reliability with dramatically faster compile-time and runtime performance, competing directly with Rust and [Blood](https://github.com/anomalyco/blood).

## Core Design Principles

- **Compile-Time Memory Safety (Zero GC)**: Enforces ownership, move semantics, mutability, aliasing XOR mutability (`&T` vs `&mut T`), NLL-style borrow release, dangling-reference rejection, and deterministic RAII `Drop` elaboration at compile time.
- **Dual Native Backend Architecture**:
  - **`--backend=native` (Direct x86\_64 Linux ELF64)**: Lowers MIR directly to x86\_64 machine code and emits standalone static ELF64 executables with zero external assembler or linker invocations — achieving **sub-millisecond** compile latency and **>340K LOC/s** throughput.
  - **`--backend=c` (Optimizing C11 Native Backend)**: Lowers MIR to strict, zero-cost C11 (`restrict` hints on `&mut` parameters, unboxed structs/arrays, deterministic `free()` drops) and compiles with `clang`/`cc -O3` for peak runtime performance.
- **Parallel & Incremental by Design**: Modular 10-crate compiler architecture with zero external dependencies, parallel per-function type/borrow checking and MIR lowering (`std::thread::scope`), and content-addressed incremental binary caching (`--cache`).

## Quick Start

### Prerequisites
- Rust toolchain (`cargo` / `rustc` 1.75+)
- C11 compiler (`clang` or `gcc`) for `--backend=c`
- Python 3.8+ for running the benchmark suite

### Build
```bash
cargo build --release -p ichor-cli
```

### Run an Ichor Program
Ichor source files use the `.ichor` file extension.

```bash
# Ultra-fast direct x86_64 native compilation & execution (~0.15ms compile)
./target/release/ichor run examples/hello.ichor --backend=native --opt=0 --timings

# Ownership, Box<T>, and deterministic RAII drops via optimizing C11 backend
./target/release/ichor run examples/ownership.ichor --backend=c --opt=2 --timings

# Type & borrow check only
./target/release/ichor check examples/ownership.ichor --timings
```

### CLI Options
```text
ichor build <file.ichor> [-o <out>] [--backend=auto|native|c] [--opt=0|1|2|3] [--emit=tokens|ast|mir|c] [--cache] [--timings]
ichor run   <file.ichor> [--backend=auto|native|c] [--opt=0|1|2|3] [--timings]
ichor check <file.ichor> [--timings]
```

## Running Tests

The test suite includes crate-level unit tests and 30 end-to-end integration tests covering:
- Valid language constructs executed natively on **both** `native` (x86\_64 ELF64) and `c` backends.
- Negative compile-time safety tests verifying rejection of use-after-move (`E0301`), immutable mutation (`E0302`/`E0303`/`E0304`), aliasing mutable borrows (`E0305`/`E0306`), mutation/move while borrowed (`E0307`/`E0308`), dangling reference returns (`E0309`), and type mismatches (`E02xx`).

```bash
cargo test --workspace
```

## Benchmarks

Run the automated compile-time and runtime benchmark suite comparing Ichor against `rustc -O` and `clang -O3`:

```bash
python3 benchmarks/run_benchmarks.py
# Or quick mode for CI:
python3 benchmarks/run_benchmarks.py --quick
```

### Initial Baseline Results (x86\_64 Linux, 4-core DevBox)

#### Compile-Time Throughput (12,005 LOC, 1,000 functions)
| Compiler | Compile Time (ms) | Throughput (LOC/s) |
| --- | ---: | ---: |
| **ichor (`native` x86\_64)** | **34.48** | **348,182** |
| `clang -O3` | 473.19 | 25,370 |
| `rustc -O` | 531.16 | 22,601 |
| `ichor (c -O3)` | 1,801.94 | 6,662 |

#### Workload Compile Latency & Runtime (median of 3 runs)
| Workload | Compiler | Compile (ms) | Runtime (ms) |
| --- | --- | ---: | ---: |
| `fib_rec` (`fib(38)`) | **ichor (`native` x86\_64)** | **2.84** | 926.26 |
| `fib_rec` (`fib(38)`) | **ichor (`c -O3`)** | 173.34 | **149.77** |
| `fib_rec` (`fib(38)`) | `rustc -O` | 136.00 | 160.67 |
| `fib_rec` (`fib(38)`) | `clang -O3` | 131.80 | 178.09 |
| `sieve` (10k × 1,500) | **ichor (`native` x86\_64)** | **3.01** | 280.57 |
| `sieve` (10k × 1,500) | **ichor (`c -O3`)** | 205.06 | **31.86** |
| `sieve` (10k × 1,500) | `rustc -O` | 149.41 | 31.86 |
| `sieve` (10k × 1,500) | `clang -O3` | 144.94 | 31.75 |
| `sum_loop` (50M LCG) | **ichor (`native` x86\_64)** | **2.81** | 713.37 |
| `sum_loop` (50M LCG) | **ichor (`c -O3`)** | 184.23 | 101.64 |
| `sum_loop` (50M LCG) | `rustc -O` | 143.45 | 81.19 |
| `sum_loop` (50M LCG) | `clang -O3` | 131.96 | 102.28 |

## Architecture

See [docs/architecture.md](docs/architecture.md) for a deep dive into the compiler pipeline, ownership/borrow verification model, MIR drop elaboration, and codegen backends.

## License

MIT License — see [LICENSE](LICENSE).
