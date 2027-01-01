# Ichor vs. Blood Head-to-Head Benchmark Suite

This directory contains paired, algorithmically identical `.ichor` and `.blood` workloads and documentation for benchmarking [Ichor](https://github.com/Brustl-Labs/Ichor) head-to-head against [Blood](https://github.com/anomalyco/blood) via `benchmarks/compare_blood.py`.

## Workloads (Strict Cross-Language Parity)

Every workload implements the exact same algorithm, `i64` arithmetic, loop bounds, and printed output in `.ichor` and `.blood`. Before any timing is recorded, `benchmarks/compare_blood.py` compiles every target and asserts exact `stdout` and exit-code parity (failing loudly with `ParityError` on any mismatch):

| Workload | Files | Algorithm / Focus | Expected Output |
|---|---|---|---|
| `compile_throughput_300fn` | *(generated)* | 300 identical functions (~3,600 LOC) — cold compile throughput (LOC/s & KB/s) | `48232` |
| `fib_rec` | `fib_rec.ichor`, `fib_rec.blood` | Naive recursive `fib(38)` — function call & recursion overhead | `39088169` |
| `sum_loop` | `sum_loop.ichor`, `sum_loop.blood` | 50,000,000-iteration LCG checksum — tight integer ALU loop | `1952672704` |
| `collatz` | `collatz.ichor`, `collatz.blood` | Total Collatz steps for `n = 1..=200000` — branch-heavy integer control flow | `22938602` |
| `sieve` | `sieve.ichor`, `sieve.blood` | Sieve of Eratosthenes (`10,000` × `1,500` iterations) — array memory iteration & mutation | `1843500` |
| `log_metrics` | `log_metrics.ichor`, `log_metrics.blood` | Structured log metrics aggregation — loop + branching + checksum | `1645175` |

## Usage

### 1. Run with automatic latest Blood release resolution (default)
By default, `compare_blood.py` resolves and fetches the latest `anomalyco/blood` release from `https://github.com/anomalyco/blood/releases` (verifying `SHA256SUMS.txt` and caching under `~/.blood/v<version>/blood` with a symlink at `~/.blood/bin/blood`). If offline or unable to reach GitHub, it falls back to any locally installed `blood` (`BLOOD_BIN`, `PATH`, or `~/.blood/bin/blood`) or benchmarks Ichor cleanly (pass `--require-blood` to fail instead).

```bash
python3 benchmarks/compare_blood.py
```

### 2. Override version, disable auto-fetch, or save reports
```bash
# Explicitly fetch latest Blood release and run 15 measured iterations
python3 benchmarks/compare_blood.py --setup-blood --iterations 15

# Pin a specific release version
python3 benchmarks/compare_blood.py --blood-version 0.0.30 --iterations 15

# Use an existing local Blood binary without network fetch and save Markdown + JSON reports
python3 benchmarks/compare_blood.py \
  --blood-bin ~/.blood/bin/blood \
  --no-fetch-blood \
  --blood-modes release \
  --iterations 15 \
  --warmup 1 \
  --md-out /tmp/ichor_vs_blood.md \
  --json-out /tmp/ichor_vs_blood.json
```

Pass `--blood-modes release,dev` to also include Blood's `--dev` build tier, or `--ichor-backends native,c,llvm,cranelift` to customize Ichor backends.

### 3. Run harness tests
```bash
python3 -m unittest -v benchmarks/test_compare_blood.py
```

## Methodology

- **Cold compilation isolation**: Ichor compiles without `--cache` to a fresh output path. Blood stages each workload in a fresh temporary package (`package.blood` + `main.blood`) with a brand-new `--db` store directory, fresh `BLOOD_CACHE_DIR`, and `BLOOD_TOOLCHAIN_AUTO=0` on every compile iteration so no prior verdicts or object caches are reused.
- **Statistical rigor**: Each metric runs `3` warmup iterations followed by `30` measured iterations per session (configurable via `--iterations`, `--warmup`, and `--sessions`), executing runtime targets in interleaved alternating order to cancel thermal/scheduling drift. Reports **median**, **mean**, **IQR (`Q3 - Q1`)**, **variance/standard deviation**, **CV%**, **95% bootstrap CI**, high-variance flags, and relative speedup ratios (`blood_median / ichor_median`, where `>1.00x` means Ichor is faster / smaller / lower RSS).
- **Binary metadata & strip normalization**: Compiled binaries are strip-normalized by default (`--no-normalize-strip` to disable) and inspected for binary format (ELF/Mach-O), optimization level, linking mode, shared libraries, symbol stripping, debug info, and binary size, with a Binary Metadata table included in Markdown and JSON reports.
- **Peak RSS**: Uses GNU `/usr/bin/time -f %M` when available, falling back to POSIX `os.wait4` `ru_maxrss` (note: when falling back to `os.wait4` from Python on Linux, tiny binaries whose RSS is below the Python runner's own ~24 MB RSS inherit the parent's `hiwater_rss` floor).

## Baseline Measured Results (15 Iterations)

- **OS / Arch**: `Linux-6.18.65-x86_64-with-glibc2.39` (4 CPUs, Clang 18.1.3)
- **Ichor**: `v0.1.0` (`--backend=native`, `--backend=c --opt=3`, `--release` / LLVM)
- **Blood**: `blood 0.0.30 (#b47e811c, store vintage #0a10e4f8)` (`--release`)
- **Iterations**: `15` measured (after `1` warmup)

| Workload | Compiler | Compile (ms) [IQR] | Throughput (LOC/s) | Throughput (KB/s) | Runtime (ms) [IQR] | Binary Size (B) | Compile RSS (KB) | Output |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `compile_throughput_300fn` | ichor (native) | 35.36 [0.82] | 101,912 | 1,655.3 | 0.44 [0.08] | 44,837 | 24,832 [0] | `48232` |
| `compile_throughput_300fn` | ichor (c -O3) | 323.43 [19.86] | 11,143 | 181.0 | 2.50 [0.11] | 49,224 | 59,208 [10] | `48232` |
| `compile_throughput_300fn` | ichor (llvm --release) | 269.04 [15.94] | 13,396 | 217.6 | 2.61 [0.43] | 41,000 | 52,764 [10] | `48232` |
| `compile_throughput_300fn` | blood (--release) | 1734.67 [30.72] | 2,079 | 32.6 | 2.30 [0.11] | 166,304 | 200,212 [4,498] | `48232` |
| `fib_rec` | ichor (native) | 3.73 [0.10] | 2,678 | 37.4 | 310.14 [14.03] | 1,400 | 24,832 [0] | `39088169` |
| `fib_rec` | ichor (c -O3) | 132.88 [9.58] | 75 | 1.1 | 151.02 [1.57] | 7,968 | 57,600 [0] | `39088169` |
| `fib_rec` | ichor (llvm --release) | 103.40 [3.66] | 97 | 1.4 | 153.94 [2.08] | 7,928 | 51,072 [0] | `39088169` |
| `fib_rec` | blood (--release) | 1355.86 [29.31] | 10 | 0.2 | 257.51 [4.49] | 137,632 | 171,472 [1,666] | `39088169` |
| `sum_loop` | ichor (native) | 4.18 [0.43] | 3,590 | 78.1 | 160.92 [13.99] | 1,416 | 24,832 [0] | `1952672704` |
| `sum_loop` | ichor (c -O3) | 136.28 [1.97] | 110 | 2.4 | 103.98 [1.73] | 7,976 | 58,368 [0] | `1952672704` |
| `sum_loop` | ichor (llvm --release) | 117.31 [2.12] | 128 | 2.8 | 102.31 [0.90] | 7,936 | 51,712 [0] | `1952672704` |
| `sum_loop` | blood (--release) | 1387.69 [56.77] | 13 | 0.3 | 82.42 [4.58] | 137,632 | 170,428 [1,226] | `1952672704` |
| `collatz` | ichor (native) | 4.05 [0.22] | 5,684 | 97.8 | 346.84 [3.71] | 1,559 | 24,832 [0] | `22938602` |
| `collatz` | ichor (c -O3) | 147.84 [7.74] | 156 | 2.7 | 36.52 [1.29] | 7,976 | 58,240 [0] | `22938602` |
| `collatz` | ichor (llvm --release) | 120.88 [6.64] | 190 | 3.3 | 35.50 [0.63] | 7,936 | 51,840 [0] | `22938602` |
| `collatz` | blood (--release) | 1364.47 [44.08] | 18 | 0.3 | 74.08 [1.46] | 137,632 | 170,120 [988] | `22938602` |
| `sieve` | ichor (native) | 4.29 [0.16] | 7,701 | 149.3 | 89.99 [7.50] | 1,761 | 24,832 [0] | `1843500` |
| `sieve` | ichor (c -O3) | 167.45 [6.61] | 197 | 3.8 | 33.33 [1.15] | 7,976 | 60,032 [0] | `1843500` |
| `sieve` | ichor (llvm --release) | 150.67 [6.64] | 219 | 4.2 | 30.16 [0.74] | 12,032 | 53,888 [0] | `1843500` |
| `sieve` | blood (--release) | 1387.65 [41.20] | 25 | 0.5 | 32.36 [1.13] | 149,920 | 170,588 [1,834] | `1843500` |
| `log_metrics` | ichor (native) | 4.65 [0.24] | 12,258 | 378.9 | 45.60 [0.77] | 3,571 | 24,832 [0] | `1645175` |
| `log_metrics` | ichor (c -O3) | 158.05 [4.06] | 361 | 11.2 | 3.47 [0.08] | 8,024 | 60,288 [0] | `1645175` |
| `log_metrics` | ichor (llvm --release) | 138.34 [7.60] | 412 | 12.7 | 3.73 [0.27] | 7,984 | 54,656 [0] | `1645175` |
| `log_metrics` | blood (--release) | 1365.80 [34.95] | 42 | 1.2 | 10.28 [0.30] | 149,920 | 171,212 [1,306] | `1645175` |

### Relative Ratios: Ichor vs. `blood (--release)` (`>1.00x` = Ichor faster / smaller / lower RSS)

| Workload | Ichor Target | Compile Speedup | Runtime Speedup | Binary Size Reduction | Compile RSS Reduction |
|---|---|---:|---:|---:|---:|
| `compile_throughput_300fn` | ichor (native) | **49.05x** | **5.23x** | **3.71x** | **8.06x** |
| `compile_throughput_300fn` | ichor (c -O3) | **5.36x** | **0.92x** | **3.38x** | **3.38x** |
| `compile_throughput_300fn` | ichor (llvm --release) | **6.45x** | **0.88x** | **4.06x** | **3.79x** |
| `fib_rec` | ichor (native) | **363.06x** | **0.83x** | **98.31x** | **6.91x** |
| `fib_rec` | ichor (c -O3) | **10.20x** | **1.71x** | **17.27x** | **2.98x** |
| `fib_rec` | ichor (llvm --release) | **13.11x** | **1.67x** | **17.36x** | **3.36x** |
| `sum_loop` | ichor (native) | **332.16x** | **0.51x** | **97.20x** | **6.86x** |
| `sum_loop` | ichor (c -O3) | **10.18x** | **0.79x** | **17.26x** | **2.92x** |
| `sum_loop` | ichor (llvm --release) | **11.83x** | **0.81x** | **17.34x** | **3.30x** |
| `collatz` | ichor (native) | **337.22x** | **0.21x** | **88.28x** | **6.85x** |
| `collatz` | ichor (c -O3) | **9.23x** | **2.03x** | **17.26x** | **2.92x** |
| `collatz` | ichor (llvm --release) | **11.29x** | **2.09x** | **17.34x** | **3.28x** |
| `sieve` | ichor (native) | **323.83x** | **0.36x** | **85.13x** | **6.87x** |
| `sieve` | ichor (c -O3) | **8.29x** | **0.97x** | **18.80x** | **2.84x** |
| `sieve` | ichor (llvm --release) | **9.21x** | **1.07x** | **12.46x** | **3.17x** |
| `log_metrics` | ichor (native) | **293.72x** | **0.23x** | **41.98x** | **6.89x** |
| `log_metrics` | ichor (c -O3) | **8.64x** | **2.96x** | **18.68x** | **2.84x** |
| `log_metrics` | ichor (llvm --release) | **9.87x** | **2.76x** | **18.78x** | **3.13x** |
