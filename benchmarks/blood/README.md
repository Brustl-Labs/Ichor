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

## Usage

### 1. Run with Blood auto-detection (graceful CI fallback if unavailable)
`compare_blood.py` locates `blood` in order: `--blood-bin`, `BLOOD_BIN`, `PATH`, `~/.blood/bin/blood`. If `blood` is not installed, it reports Blood as unavailable and still benchmarks Ichor cleanly (pass `--require-blood` to fail instead).

```bash
python3 benchmarks/compare_blood.py
```

### 2. Install Blood and run full head-to-head comparison
```bash
# Option A: automatic setup using Blood's official installer
python3 benchmarks/compare_blood.py --setup-blood --iterations 15

# Option B: point at an existing Blood binary and save Markdown + JSON reports
python3 benchmarks/compare_blood.py \
  --blood-bin ~/.blood/bin/blood \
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
- **Statistical rigor**: Each metric runs `1` warmup iteration followed by `15` measured iterations (configurable via `--iterations`), reporting **median** and **IQR (`Q3 - Q1`)** along with relative speedup ratios (`blood_median / ichor_median`, where `>1.00x` means Ichor is faster / smaller / lower RSS).
- **Peak RSS**: Uses GNU `/usr/bin/time -f %M` when available, falling back to POSIX `os.wait4` `ru_maxrss` (note: when falling back to `os.wait4` from Python on Linux, tiny binaries whose RSS is below the Python runner's own ~15 MB RSS inherit the parent's `hiwater_rss` floor).

## Baseline Measured Results (15 Iterations)

- **OS / Arch**: `Linux-6.18.65-x86_64-with-glibc2.39` (4 CPUs, Clang 18.1.3)
- **Ichor**: `v0.1.0` (`--backend=native`, `--backend=c --opt=3`, `--release` / LLVM)
- **Blood**: `blood 0.0.23 (#304e45c1, store vintage #ce5d0f30)` (`--release`)
- **Iterations**: `15` measured (after `1` warmup)

| Workload | Compiler | Compile (ms) [IQR] | Throughput (LOC/s) | Throughput (KB/s) | Runtime (ms) [IQR] | Binary Size (B) | Compile RSS (KB) | Output |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `compile_throughput_300fn` | ichor (native) | 13.52 [0.81] | 266,603 | 4,330.3 | 0.43 [0.04] | 106,249 | 15,616 [0] | `48232` |
| `compile_throughput_300fn` | ichor (c -O3) | 660.45 [15.48] | 5,457 | 88.6 | 2.16 [0.11] | 44,920 | 60,840 [6] | `48232` |
| `compile_throughput_300fn` | ichor (llvm --release) | 519.96 [10.75] | 6,931 | 112.6 | 2.10 [0.11] | 36,696 | 54,224 [4] | `48232` |
| `compile_throughput_300fn` | blood (--release) | 1859.40 [42.40] | 1,939 | 30.4 | 2.21 [0.20] | 260,360 | 237,220 [1,564] | `48232` |
| `fib_rec` | ichor (native) | 3.11 [0.13] | 3,213 | 44.9 | 931.16 [15.85] | 898 | 15,616 [0] | `39088169` |
| `fib_rec` | ichor (c -O3) | 192.71 [6.11] | 52 | 0.7 | 150.29 [1.90] | 16,088 | 56,064 [0] | `39088169` |
| `fib_rec` | ichor (llvm --release) | 133.12 [2.98] | 75 | 1.1 | 150.34 [1.67] | 16,048 | 50,304 [0] | `39088169` |
| `fib_rec` | blood (--release) | 1494.46 [28.49] | 9 | 0.2 | 231.62 [8.08] | 211,208 | 210,584 [2,816] | `39088169` |
| `sum_loop` | ichor (native) | 3.18 [0.35] | 4,714 | 102.5 | 717.65 [17.88] | 1,068 | 15,616 [0] | `1952672704` |
| `sum_loop` | ichor (c -O3) | 197.88 [4.91] | 76 | 1.6 | 102.72 [1.97] | 16,096 | 56,832 [0] | `1952672704` |
| `sum_loop` | ichor (llvm --release) | 147.66 [2.95] | 102 | 2.2 | 102.59 [1.54] | 16,056 | 50,944 [0] | `1952672704` |
| `sum_loop` | blood (--release) | 1555.72 [63.92] | 12 | 0.3 | 80.03 [1.18] | 211,208 | 210,308 [968] | `1952672704` |
| `collatz` | ichor (native) | 3.02 [0.11] | 7,606 | 130.8 | 502.26 [9.53] | 1,252 | 15,616 [0] | `22938602` |
| `collatz` | ichor (c -O3) | 203.57 [5.28] | 113 | 1.9 | 35.92 [1.75] | 16,096 | 56,704 [0] | `22938602` |
| `collatz` | ichor (llvm --release) | 145.73 [5.10] | 158 | 2.7 | 34.78 [0.70] | 16,056 | 51,072 [0] | `22938602` |
| `collatz` | blood (--release) | 1542.42 [41.69] | 16 | 0.3 | 72.13 [1.12] | 211,208 | 209,692 [1,808] | `22938602` |
| `sieve` | ichor (native) | 3.32 [0.19] | 9,952 | 192.9 | 281.68 [9.27] | 1,688 | 15,616 [0] | `1843500` |
| `sieve` | ichor (c -O3) | 222.47 [6.95] | 148 | 2.9 | 31.64 [0.72] | 16,096 | 58,624 [0] | `1843500` |
| `sieve` | ichor (llvm --release) | 222.32 [3.46] | 148 | 2.9 | 31.81 [0.79] | 20,152 | 54,528 [0] | `1843500` |
| `sieve` | blood (--release) | 1498.52 [70.81] | 23 | 0.5 | 35.70 [0.79] | 219,400 | 211,332 [1,876] | `1843500` |

### Relative Ratios: Ichor vs. `blood (--release)` (`>1.00x` = Ichor faster / smaller / lower RSS)

| Workload | Ichor Target | Compile Speedup | Runtime Speedup | Binary Size Reduction | Compile RSS Reduction |
|---|---|---:|---:|---:|---:|
| `compile_throughput_300fn` | ichor (native) | **137.55x** | **5.12x** | **2.45x** | **15.19x** |
| `compile_throughput_300fn` | ichor (c -O3) | **2.82x** | **1.03x** | **5.80x** | **3.90x** |
| `compile_throughput_300fn` | ichor (llvm --release) | **3.58x** | **1.05x** | **7.10x** | **4.37x** |
| `fib_rec` | ichor (native) | **480.20x** | **0.25x** | **235.20x** | **13.49x** |
| `fib_rec` | ichor (c -O3) | **7.76x** | **1.54x** | **13.13x** | **3.76x** |
| `fib_rec` | ichor (llvm --release) | **11.23x** | **1.54x** | **13.16x** | **4.19x** |
| `sum_loop` | ichor (native) | **488.93x** | **0.11x** | **197.76x** | **13.47x** |
| `sum_loop` | ichor (c -O3) | **7.86x** | **0.78x** | **13.12x** | **3.70x** |
| `sum_loop` | ichor (llvm --release) | **10.54x** | **0.78x** | **13.15x** | **4.13x** |
| `collatz` | ichor (native) | **510.10x** | **0.14x** | **168.70x** | **13.43x** |
| `collatz` | ichor (c -O3) | **7.58x** | **2.01x** | **13.12x** | **3.70x** |
| `collatz` | ichor (llvm --release) | **10.58x** | **2.07x** | **13.15x** | **4.11x** |
| `sieve` | ichor (native) | **451.91x** | **0.13x** | **129.98x** | **13.53x** |
| `sieve` | ichor (c -O3) | **6.74x** | **1.13x** | **13.63x** | **3.60x** |
| `sieve` | ichor (llvm --release) | **6.74x** | **1.12x** | **10.89x** | **3.88x** |
