# Ichor Manifest-Based ABBA Benchmark Suite & Parity Gate

This directory provides a declarative, reproducible benchmark harness for comparing **Ichor** (`.ichor`) against **Rust** (`rustc`) and **Blood** (`anomalyco/blood`) using:

- **Declarative manifest (`bench/manifest.json`)** with strict schema validation (`bench/schema.py`)
- **Offline, fixed-seed deterministic dataset generators (`bench/datasets.py`)** verified by `SHA-256`
- **Warmup rounds + multi-session ABBA alternating execution** (`A, B, B, A` blocks, default `5` warmups and `15` ABBA blocks = `30` samples/target, configurable `--sessions`) to cancel thermal/background drift
- **Linux CPU core pinning (`taskset -c <core>`)** with graceful warning fallback on non-Linux hosts
- **Mandatory `SHA-256` / `CRC-32` output parity gate (`bench/parity.py`)** — any corrupted, mismatched, or missing output invalidates the run and exits non-zero without producing a passing report
- **Apples-to-apples binary metadata & strip normalization (`bench/binary_meta.py`)** — inspects ELF/Mach-O headers, optimization level, strip status, debug info, static/dynamic linking, shared libraries (`ldd`/`otool -L`), and binary size; normalizes symbol stripping by default (`--no-normalize-strip` to disable) and enforces parity with `--strict-binary-parity`
- **Toolchain version locking (`bench/toolchains.json`)** and hardware/kernel metadata embedded in every JSON report
- **Statistical analysis (`bench/stats.py`)**: median, mean, IQR, standard deviation/variance, CV%, p95, deterministic 95% bootstrap confidence intervals, speedup ratio, high-variance & inconclusive flags, statistical winner (`ichor` / competitor / `tie`), and wall-clock regression gate (`max_regression_pct`)

## Core Benchmark Domains

| Domain | Suite ID | Status | Parity | Dataset (Fixed Seed) |
|---|---|---|---|---|
| `data_structures_aggregation` | `hash_agg_1brc` | `ready` | `sha256` (`stdout`) | `stations_1brc_v1` (seed `1001`) |
| `zero_copy_io_streaming` | `stream_log_scan` | `ready` | `crc32` (`stdout`) | `cli_logs_v1` (seed `2002`) |
| `zero_copy_io_streaming` | `json_parse_stream` | `ready` | `sha256` (`stdout`) | `json_events_v1` (seed `5005`) |
| `lightweight_concurrency_async` | `async_work_scheduler` | `pending` *(Rust reference ready)* | `sha256` (`stdout`) | `task_graph_v1` (seed `3003`) |
| `memory_alloc_traversal` | `arena_tree_walk` | `ready` | `sha256` (`stdout`) | `arena_graph_v1` (seed `4004`) |

Suites whose required Ichor compiler/runtime features are not yet complete use `"status": "pending"` or `"status": "skipped"` with an explicit `status_reason` in `bench/manifest.json`.

## Quick Start

```bash
# 1. Build the Ichor compiler in release mode
cargo build --release -p ichor-cli

# 2. Generate all deterministic offline datasets (optional; runner also auto-generates)
python3 bench/datasets.py --all

# 3. Run all ready suites in ABBA order with taskset pinning, binary parity, & output parity gate
python3 bench/runner.py \
  --blocks 15 \
  --warmup 5 \
  --sessions 1 \
  --strict-binary-parity \
  --cpu-core 0 \
  --json-out /tmp/ichor_bench.json \
  --md-out /tmp/ichor_bench.md

# 4. Run against a previous JSON baseline to enforce the 5% wall-clock regression gate
python3 bench/runner.py \
  --blocks 5 \
  --baseline /tmp/ichor_bench_prev.json \
  --json-out /tmp/ichor_bench_curr.json
```

### Blood Toolchain Resolution
By default, `bench/runner.py` resolves and fetches the latest `anomalyco/blood` release from `https://github.com/anomalyco/blood/releases` (verifying `SHA256SUMS.txt` and caching under `~/.blood/v<version>/blood` with a symlink at `~/.blood/bin/blood`). You can override or disable this behavior with:
- `--blood-bin /path/to/blood` (or `BLOOD_BIN`) to use a specific local binary
- `--blood-version <semver>` (or `BLOOD_VERSION`) to pin a specific release version
- `--no-fetch-blood` (or `BLOOD_AUTO_FETCH=0` / `BLOOD_OFFLINE=1`) to skip network resolution and use only locally installed binaries (pass `--require-blood` to fail when Blood is absent).

### Running Tests
```bash
python3 -m unittest -v bench/test_bench.py
```

## Adding a New Benchmark Suite

To add a new benchmark workload without modifying runner code:

1. Create `bench/workloads/<suite_id>/main.ichor` (all Ichor benchmark sources must use the `.ichor` extension), `main.rs`, and `main.blood`.
2. Add a deterministic dataset definition under `datasets` in `bench/manifest.json` (or reuse an existing dataset).
3. Add a suite entry under `suites` in `bench/manifest.json` specifying `id`, `name`, `domain`, `status`, `dataset_id`, `max_regression_pct`, `parity` (`sha256` or `crc32`), and `targets` (`ichor`, `rust`, `blood`).
4. Run `python3 -m unittest -v bench/test_bench.py` and `python3 bench/runner.py --suite <suite_id>`.

## Platform Support
- **Linux**: Full support for `ABBA` interleaving and `taskset -c <core>` CPU affinity pinning.
- **macOS / Windows / Non-Linux**: Emits a warning to `stderr` and records it under `cpu_pinning.warnings` in the JSON report, falling back cleanly without `taskset`.
