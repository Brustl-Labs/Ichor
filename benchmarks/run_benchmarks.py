#!/usr/bin/env python3
"""
Ichor Compile-Time and Runtime Benchmark Suite.

Compares Ichor (direct x86_64 ELF64 `native` backend, Cranelift dev backend,
LLVM IR release backend, and optimizing C11 backend) against Rust
(`rustc -C opt-level=3`) and C (`clang -O3`) across 8 workload categories
plus SIMD f64 FMA, with median and IQR (interquartile range) reporting.
"""

import argparse
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKLOADS_DIR = Path(__file__).resolve().parent / "workloads"

WORKLOAD_CATALOG = [
    ("sum_loop", "Integer arithmetic", True),
    ("branch_heavy", "Branch-heavy", True),
    ("mem_copy", "Memory copy", True),
    ("sieve", "Array iteration", True),
    ("func_calls", "Function calls", True),
    ("fib_rec", "Recursive functions", True),
    ("string_proc", "String processing", True),
    ("alloc_bench", "Allocation", True),
    ("vec_fma", "Vector FMA (f64)", False),
    ("hash_sort", "Collections (hash+sort)", False),
    ("json_parse", "Structured parsing", False),
    ("async_io_sim", "Async/IO scheduler", False),
]


def run_cmd(cmd, cwd=None):
    t0 = time.perf_counter()
    res = subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    dt_ms = (time.perf_counter() - t0) * 1000.0
    if res.returncode != 0:
        raise RuntimeError(f"Command failed: {' '.join(map(str, cmd))}\n{res.stderr}")
    return dt_ms, res.stdout.strip()


def compute_summary_stats(samples):
    """Returns (median, iqr, mean, stddev) using exact lower/upper half medians."""
    xs = sorted(samples)
    n = len(xs)
    med = statistics.median(xs)
    mean = statistics.fmean(xs)
    if n < 2:
        return med, 0.0, mean, 0.0
    lower = xs[: n // 2]
    upper = xs[(n + 1) // 2 :]
    q1 = statistics.median(lower)
    q3 = statistics.median(upper)
    stddev = statistics.stdev(xs)
    return med, q3 - q1, mean, stddev


def measure_stats(fn, repeats):
    times = []
    expected_out = None
    for _ in range(repeats):
        dt, out = fn()
        times.append(dt)
        if expected_out is None:
            expected_out = out
        elif out != expected_out:
            raise RuntimeError(f"Non-deterministic output across runs: {out!r} != {expected_out!r}")
    med, iqr, mean, stddev = compute_summary_stats(times)
    return med, iqr, mean, stddev, expected_out


def generate_throughput_sources(num_fns: int, tmpdir: Path):
    """Generates equivalent multi-function programs (~10 LOC/fn) in Ichor, Rust, and C."""
    ich_lines = []
    rs_lines = []
    c_lines = ["#include <stdint.h>", "#include <stdio.h>", ""]

    for i in range(num_fns):
        a = (i % 17) + 1
        b = (i % 13) + 3
        ich_lines.append(
            f"fn calc_{i}(x: i64) -> i64 {{\n"
            f"    let mut acc = x + {a};\n"
            f"    let y = acc * {b};\n"
            f"    if y > 100 {{\n"
            f"        acc = y - {a};\n"
            f"    }} else {{\n"
            f"        acc = y + {b};\n"
            f"    }}\n"
            f"    return acc;\n"
            f"}}\n"
        )
        rs_lines.append(
            f"fn calc_{i}(x: i64) -> i64 {{\n"
            f"    let mut acc = x + {a};\n"
            f"    let y = acc * {b};\n"
            f"    if y > 100 {{\n"
            f"        acc = y - {a};\n"
            f"    }} else {{\n"
            f"        acc = y + {b};\n"
            f"    }}\n"
            f"    return acc;\n"
            f"}}\n"
        )
        c_lines.append(
            f"static int64_t calc_{i}(int64_t x) {{\n"
            f"    int64_t acc = x + {a};\n"
            f"    int64_t y = acc * {b};\n"
            f"    if (y > 100) {{\n"
            f"        acc = y - {a};\n"
            f"    }} else {{\n"
            f"        acc = y + {b};\n"
            f"    }}\n"
            f"    return acc;\n"
            f"}}\n"
        )

    ich_calls = "\n".join(f"    total += calc_{i}({i % 20});" for i in range(num_fns))
    ich_lines.append(f"fn main() {{\n    let mut total = 0;\n{ich_calls}\n    println_i64(total);\n}}\n")

    rs_calls = "\n".join(f"    total += calc_{i}({i % 20});" for i in range(num_fns))
    rs_lines.append(f"fn main() {{\n    let mut total = 0i64;\n{rs_calls}\n    println!(\"{{}}\", total);\n}}\n")

    c_calls = "\n".join(f"    total += calc_{i}({i % 20});" for i in range(num_fns))
    c_lines.append(f"int main(void) {{\n    int64_t total = 0;\n{c_calls}\n    printf(\"%lld\\n\", (long long)total);\n    return 0;\n}}\n")

    ich_path = tmpdir / "throughput.ichor"
    rs_path = tmpdir / "throughput.rs"
    c_path = tmpdir / "throughput.c"

    ich_text = "\n".join(ich_lines)
    rs_text = "\n".join(rs_lines)
    c_text = "\n".join(c_lines)
    ich_path.write_text(ich_text)
    rs_path.write_text(rs_text)
    c_path.write_text(c_text)
    locs = {
        "ichor": ich_text.count("\n") + 1,
        "rust": rs_text.count("\n") + 1,
        "c": c_text.count("\n") + 1,
    }
    assert locs["ichor"] == locs["rust"], (
        f"Throughput LOC mismatch between Ichor ({locs['ichor']}) and Rust ({locs['rust']})"
    )
    return ich_path, rs_path, c_path, locs


def main():
    parser = argparse.ArgumentParser(description="Run Ichor compile-time and runtime benchmarks.")
    parser.add_argument("--quick", action="store_true", help="Run fewer iterations for CI smoke test")
    parser.add_argument(
        "--runs",
        type=int,
        default=None,
        help="Number of timed runtime iterations per benchmark (default: 30, or 3 with --quick)",
    )
    parser.add_argument(
        "--compile-runs",
        type=int,
        default=None,
        help="Number of timed compile iterations per benchmark (default: 5, or 1 with --quick)",
    )
    parser.add_argument(
        "--workloads",
        type=str,
        default=None,
        help="Comma-separated subset of workload names to run (default: all)",
    )
    args = parser.parse_args()

    runtime_runs = args.runs if args.runs is not None else (3 if args.quick else 30)
    compile_runs = args.compile_runs if args.compile_runs is not None else (1 if args.quick else 5)
    throughput_fns = 300 if args.quick else 1000

    selected = WORKLOAD_CATALOG
    if args.workloads:
        wanted = {w.strip() for w in args.workloads.split(",") if w.strip()}
        selected = [entry for entry in WORKLOAD_CATALOG if entry[0] in wanted]
        if not selected:
            raise SystemExit(f"No matching workloads for --workloads={args.workloads}")

    print("Building Ichor compiler (release)...")
    run_cmd(["cargo", "build", "--release", "-p", "ichor-cli"], cwd=ROOT)
    ichor_bin = ROOT / "target" / "release" / "ichor"
    has_rustc = shutil.which("rustc") is not None
    c_compiler = shutil.which("clang") or shutil.which("gcc") or shutil.which("cc")
    c_label = f"{Path(c_compiler).name} -O3" if c_compiler else None

    with tempfile.TemporaryDirectory(prefix="ichor_bench_") as tmp:
        tmpdir = Path(tmp)

        # ------------------------------------------------------------------
        # 1. Compile-Time Throughput Benchmark
        # ------------------------------------------------------------------
        print(f"\n=== Compile-Time Throughput ({throughput_fns} functions, {compile_runs} runs) ===")
        ich_p, rs_p, c_p, locs = generate_throughput_sources(throughput_fns, tmpdir)
        print(
            f"Generated program size: "
            f"Ichor {locs['ichor']:,} LOC | Rust {locs['rust']:,} LOC | C {locs['c']:,} LOC\n"
        )

        compilers = [
            ("ichor (native x86_64)", [ichor_bin, "build", ich_p, "--backend=native", "--opt=3", "-o", tmpdir / "tp_ich_nat"], tmpdir / "tp_ich_nat", locs["ichor"]),
            ("ichor (cranelift dev)", [ichor_bin, "build", ich_p, "--backend=cranelift", "--opt=0", "-o", tmpdir / "tp_ich_clif"], tmpdir / "tp_ich_clif", locs["ichor"]),
            ("ichor (llvm --release)", [ichor_bin, "build", ich_p, "--release", "-o", tmpdir / "tp_ich_llvm"], tmpdir / "tp_ich_llvm", locs["ichor"]),
            ("ichor (c -O3)", [ichor_bin, "build", ich_p, "--backend=c", "--opt=3", "-o", tmpdir / "tp_ich_c"], tmpdir / "tp_ich_c", locs["ichor"]),
        ]
        if has_rustc:
            compilers.append(("rustc -C opt-level=3", ["rustc", "-C", "opt-level=3", rs_p, "-o", tmpdir / "tp_rs"], tmpdir / "tp_rs", locs["rust"]))
        if c_compiler:
            compilers.append((c_label, [c_compiler, "-O3", c_p, "-o", tmpdir / "tp_c"], tmpdir / "tp_c", locs["c"]))

        expected_tp_out = None
        print(f"| {'Compiler':<22} | {'Compile Med (ms)':>16} | {'Compile IQR (ms)':>16} | {'Throughput (LOC/s)':>18} |")
        print(f"|{'-'*24}|{'-'*18}|{'-'*18}|{'-'*20}|")
        for label, cmd, out_bin, src_loc in compilers:
            med_ms, iqr_ms, _, _, _ = measure_stats(lambda c=cmd: run_cmd(c), compile_runs)
            _, run_out = run_cmd([out_bin])
            if expected_tp_out is None:
                expected_tp_out = run_out
            else:
                assert run_out == expected_tp_out, f"Throughput output mismatch for {label}: {run_out} != {expected_tp_out}"
            loc_per_sec = src_loc / (med_ms / 1000.0)
            print(f"| {label:<22} | {med_ms:16.2f} | {iqr_ms:16.2f} | {loc_per_sec:18,.0f} |")

        # ------------------------------------------------------------------
        # 2. Workload Compile-Latency & Runtime Benchmarks
        # ------------------------------------------------------------------
        print(
            f"\n=== Multi-Category Workload Benchmarks "
            f"(runtime: median/mean±sd/IQR of {runtime_runs} runs; compile: {compile_runs} runs) ==="
        )
        print(
            f"| {'Workload':<12} | {'Category':<23} | {'Compiler':<22} | "
            f"{'Comp Med':>8} | {'Run Med':>9} | {'Run Mean':>9} | {'Run SD':>8} | {'Run IQR':>8} | {'vs C -O3':>8} | {'Output':>12} |"
        )
        print(
            f"|{'-'*14}|{'-'*25}|{'-'*24}|"
            f"{'-'*10}|{'-'*11}|{'-'*11}|{'-'*10}|{'-'*10}|{'-'*10}|{'-'*14}|"
        )

        native_summary = []

        for wl, category, supports_native in selected:
            ich_src = WORKLOADS_DIR / f"{wl}.ichor"
            rs_src = WORKLOADS_DIR / f"{wl}.rs"
            c_src = WORKLOADS_DIR / f"{wl}.c"

            configs = []
            if supports_native:
                configs.append(
                    ("ichor (native x86_64)", [ichor_bin, "build", ich_src, "--backend=native", "--opt=3", "-o", tmpdir / f"{wl}_ich_nat"], tmpdir / f"{wl}_ich_nat")
                )
            configs.extend([
                ("ichor (cranelift dev)", [ichor_bin, "build", ich_src, "--backend=cranelift", "--opt=0", "-o", tmpdir / f"{wl}_ich_clif"], tmpdir / f"{wl}_ich_clif"),
                ("ichor (llvm --release)", [ichor_bin, "build", ich_src, "--release", "-o", tmpdir / f"{wl}_ich_llvm"], tmpdir / f"{wl}_ich_llvm"),
                ("ichor (c -O3)", [ichor_bin, "build", ich_src, "--backend=c", "--opt=3", "-o", tmpdir / f"{wl}_ich_c"], tmpdir / f"{wl}_ich_c"),
            ])
            if has_rustc:
                configs.append(("rustc -C opt-level=3", ["rustc", "-C", "opt-level=3", rs_src, "-o", tmpdir / f"{wl}_rs"], tmpdir / f"{wl}_rs"))
            if c_compiler:
                configs.append((c_label, [c_compiler, "-O3", c_src, "-o", tmpdir / f"{wl}_c"], tmpdir / f"{wl}_c"))

            expected_out = None
            wl_results = []
            c_ref_run = None
            rs_ref_run = None
            nat_row = None

            for label, cmd, out_bin in configs:
                comp_med, comp_iqr, _, _, _ = measure_stats(lambda c=cmd: run_cmd(c), compile_runs)
                # Warmup run before timed runtime measurements
                _, warm_out = run_cmd([out_bin])
                run_med, run_iqr, run_mean, run_sd, out = measure_stats(lambda b=out_bin: run_cmd([b]), runtime_runs)
                assert out == warm_out, f"Warmup output mismatch on {wl} for {label}: {out} != {warm_out}"
                if expected_out is None:
                    expected_out = out
                else:
                    assert out == expected_out, f"Output mismatch on {wl} for {label}: {out} != {expected_out}"
                wl_results.append((label, comp_med, comp_iqr, run_med, run_mean, run_sd, run_iqr, out))
                if label == c_label:
                    c_ref_run = run_med
                elif label == "rustc -C opt-level=3":
                    rs_ref_run = run_med
                elif label == "ichor (native x86_64)":
                    nat_row = (comp_med, comp_iqr, run_med, run_iqr)

            for label, comp_med, _comp_iqr, run_med, run_mean, run_sd, run_iqr, out in wl_results:
                ratio_str = f"{run_med / c_ref_run:7.2f}x" if (c_ref_run and c_ref_run > 0) else "     n/a"
                print(
                    f"| {wl:<12} | {category:<23} | {label:<22} | "
                    f"{comp_med:8.2f} | {run_med:9.2f} | {run_mean:9.2f} | {run_sd:8.2f} | {run_iqr:8.2f} | {ratio_str:>8} | {out:>12} |"
                )

            if nat_row is not None:
                native_summary.append((wl, category, nat_row, c_ref_run, rs_ref_run))

        if native_summary:
            print(f"\n=== Native x86_64 Summary (median / IQR of {runtime_runs} runs) ===")
            print(
                f"| {'Workload':<12} | {'Category':<20} | {'Native Med (ms)':>15} | {'Native IQR (ms)':>15} | "
                f"{'C -O3 Med (ms)':>14} | {'Rust -O3 Med':>12} | {'Native/C':>8} | {'Native/Rust':>11} |"
            )
            print(f"|{'-'*14}|{'-'*22}|{'-'*17}|{'-'*17}|{'-'*16}|{'-'*14}|{'-'*10}|{'-'*13}|")
            for wl, category, (_, _, nat_med, nat_iqr), c_med, rs_med in native_summary:
                c_str = f"{c_med:14.2f}" if c_med is not None else "           n/a"
                rs_str = f"{rs_med:12.2f}" if rs_med is not None else "         n/a"
                nc_str = f"{nat_med / c_med:7.2f}x" if (c_med and c_med > 0) else "     n/a"
                nr_str = f"{nat_med / rs_med:10.2f}x" if (rs_med and rs_med > 0) else "        n/a"
                print(
                    f"| {wl:<12} | {category:<20} | {nat_med:15.2f} | {nat_iqr:15.2f} | "
                    f"{c_str} | {rs_str} | {nc_str:>8} | {nr_str:>11} |"
                )

    print("\nAll benchmarks completed and verified successfully.")


if __name__ == "__main__":
    main()
