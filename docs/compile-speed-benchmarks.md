# Dual-Language Compile-Speed Benchmark Suite (`.ichor` vs `.rs`)

Ichor includes an offline, deterministic compile-speed benchmark suite in `benchmarks/compile_speed/` that measures `.ichor` compilation latency side-by-side against `rustc` on equivalent multi-module projects and gates Pull Requests against compile-time regressions.

## Quick Start (Single Command)

Run the full 10-module, 200-function benchmark suite locally with a single command:

```bash
python3 benchmarks/compile_speed/runner.py
```

By default, this command:
1. Builds `target/release/ichor` if it does not already exist.
2. Deterministically generates equivalent 10-module, 200-function `.ichor` and `.rs` projects (`synthetic_10m_200f`) in a temporary workspace (zero external network access).
3. Verifies exact stdout and exit-code parity between compiled `.ichor` and `.rs` binaries.
4. Runs **2 warmup rounds + 5 measured rounds** for each of the four core compile profiles and reports **median**, **p95**, `.ichor / rustc` ratio, speedup, and Ichor per-phase timings (`lex`, `parse`, `typeck`, `borrowck`, `mir`, `codegen`).

### Save JSON, Time-Series CSV, and Check Against Baseline

```bash
python3 benchmarks/compile_speed/runner.py \
  --baseline benchmarks/compile_speed/baseline.json \
  --output-json /tmp/compile_speed.json \
  --append-csv /tmp/compile_speed_history.csv \
  --markdown-summary /tmp/compile_speed_summary.md
```

## Measured Compile Profiles

| Profile | Description | Default Ichor Command | Default `rustc` Command | `rustc 1.100.1` Reference |
| --- | --- | --- | --- | ---: |
| `clean_debug` | Clean debug build from scratch | `ichor build {entry} --dev -o {out} --timings` | `rustc -C opt-level=0 {entry} -o {out}` | 432 ms |
| `frontend_check` | Lex, parse, typecheck, borrowcheck only | `ichor check {entry} --timings` | `rustc --emit=metadata {entry} -o {meta_out}` | 240 ms |
| `incremental_single_fn` | Rebuild after mutating a single function body | `ichor build {entry} --dev --cache -o {out} --timings` | `rustc -C opt-level=0 -C incremental={incremental_dir} {entry} -o {out}` | 231 ms |
| `clean_release` | Clean optimized release build | `ichor build {entry} --release -o {out} --timings` | `rustc -C opt-level=3 {entry} -o {out}` | 386 ms |

## Customizing Compiler Command Templates

Because Ichor compiler CLI flags and backends evolve rapidly, all compiler invocations are template-driven via `benchmarks/compile_speed/config.json` and can be overridden on the command line without modifying code.

Available template placeholders: `{ichor}`, `{rustc}`, `{entry}`, `{out}`, `{meta_out}`, `{cache_dir}`, `{incremental_dir}`.

Example: benchmark Ichor's direct x86\_64 `--backend=native` for `clean_debug` and `incremental_single_fn`:

```bash
python3 benchmarks/compile_speed/runner.py \
  --override-cmd "ichor.clean_debug={ichor} build {entry} --backend=native --opt=0 -o {out} --timings" \
  --override-cmd "ichor.incremental_single_fn={ichor} build {entry} --backend=native --opt=0 --cache -o {out} --timings"
```

Or pass a custom config file with `--config path/to/custom_config.json`.

## Noise-Resistant CI Regression Detection

The GitHub Actions workflow (`.github/workflows/compile-speed-benchmark.yml`) runs automatically on every `pull_request` and `push` to `main`:

- **Same-Runner Base vs. PR Comparison**: On `pull_request` runs, the workflow builds and benchmarks the PR's base (`main`) commit on the same runner (`artifacts/baseline-main.json`) and compares the PR head against it. This eliminates cross-hardware and `rustc`-version drift across runners.
- **Median + Re-Verification Rule**: To avoid flaky failures from transient spikes on shared CI runners, the runner compares median durations (or normalized `ichor / rustc` ratios via `--compare-metric ratio`). Whenever a profile exceeds the warning threshold (`+10%` by default), the runner **automatically re-runs that profile** for a confirmation pass:
  - If the confirmation pass returns within threshold, it is reported as `TRANSIENT_SPIKE_CLEARED`.
  - If both passes exceed the warning threshold, it emits a `WARN` (`::warning::` annotation).
  - If both passes exceed the failure threshold (`+25%` by default), it emits a `FAIL` (`::error::` annotation) and exits with code `2` when `--fail-on-regression` is set.
- **Artifacts**: Every CI run uploads `compile-speed-report.json`, `compile-speed-history.csv`, and `compile-speed-summary.md` and posts the summary table to the GitHub Actions job summary.

## Adding a New `.ichor` Benchmark Workload

All Ichor benchmark source files **must** use the `.ichor` extension. To add a custom paired workload named `my_workload`:

1. Create the directory structure under `benchmarks/compile_speed/workloads/my_workload/`:
   ```text
   benchmarks/compile_speed/workloads/my_workload/
   ├── workload.json          # Optional metadata
   ├── ichor/
   │   ├── main.ichor         # Entry point (imports local modules)
   │   └── mod_0.ichor        # Module containing mutation target line
   └── rust/
       ├── main.rs            # Equivalent Rust entry point
       └── mod_0.rs           # Equivalent Rust module
   ```
2. Include the marker comment `// ICHOR_BENCH_MUTATE_LINE` on a single `let mut acc = x + <N>;` line inside `mod_0.ichor` and `mod_0.rs` so the `incremental_single_fn` profile can deterministically mutate one function body while preserving output parity.
3. Optionally add `workload.json`:
   ```json
   {
     "num_modules": 4,
     "num_functions": 40,
     "ichor_entry": "main.ichor",
     "rust_entry": "main.rs",
     "mutation_ichor_file": "mod_0.ichor",
     "mutation_rust_file": "mod_0.rs",
     "mutation_marker": "ICHOR_BENCH_MUTATE_LINE"
   }
   ```
4. Verify discovery and run the new workload:
   ```bash
   python3 benchmarks/compile_speed/runner.py --list-workloads
   python3 benchmarks/compile_speed/runner.py --workload my_workload
   ```

## Running the Harness Unit Tests

```bash
python3 -m unittest -v benchmarks/compile_speed/test_compile_speed.py
```
