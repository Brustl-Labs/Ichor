#!/usr/bin/env python3
"""
Ichor Compile-Time and Runtime Benchmark Suite.

Compares Ichor (direct x86_64 ELF64 `native` backend and optimizing `c -O3` backend)
against Rust (`rustc -O`) and C (`clang -O3`) on representative workloads.
"""

import argparse
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKLOADS_DIR = Path(__file__).resolve().parent / "workloads"


def run_cmd(cmd, cwd=None):
    t0 = time.perf_counter()
    res = subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    dt_ms = (time.perf_counter() - t0) * 1000.0
    if res.returncode != 0:
        raise RuntimeError(f"Command failed: {' '.join(map(str, cmd))}\n{res.stderr}")
    return dt_ms, res.stdout.strip()


def measure_median(fn, repeats):
    times = []
    last_out = None
    for _ in range(repeats):
        dt, out = fn()
        times.append(dt)
        last_out = out
    return statistics.median(times), last_out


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
    args = parser.parse_args()

    repeats = 1 if args.quick else 3
    throughput_fns = 300 if args.quick else 1000

    print("Building Ichor compiler (release)...")
    run_cmd(["cargo", "build", "--release", "-p", "ichor-cli"], cwd=ROOT)
    ichor_bin = ROOT / "target" / "release" / "ichor"
    has_rustc = shutil.which("rustc") is not None
    c_compiler = shutil.which("clang") or shutil.which("gcc") or shutil.which("cc")

    with tempfile.TemporaryDirectory(prefix="ichor_bench_") as tmp:
        tmpdir = Path(tmp)

        # ------------------------------------------------------------------
        # 1. Compile-Time Throughput Benchmark
        # ------------------------------------------------------------------
        print(f"\n=== Compile-Time Throughput ({throughput_fns} functions) ===")
        ich_p, rs_p, c_p, locs = generate_throughput_sources(throughput_fns, tmpdir)
        print(
            f"Generated program size: "
            f"Ichor {locs['ichor']:,} LOC | Rust {locs['rust']:,} LOC | C {locs['c']:,} LOC\n"
        )

        compilers = [
            ("ichor (native x86_64)", [ichor_bin, "build", ich_p, "--backend=native", "--opt=0", "-o", tmpdir / "tp_ich_nat"], tmpdir / "tp_ich_nat", locs["ichor"]),
            ("ichor (cranelift dev)", [ichor_bin, "build", ich_p, "--backend=cranelift", "--opt=0", "-o", tmpdir / "tp_ich_clif"], tmpdir / "tp_ich_clif", locs["ichor"]),
            ("ichor (llvm --release)", [ichor_bin, "build", ich_p, "--release", "-o", tmpdir / "tp_ich_llvm"], tmpdir / "tp_ich_llvm", locs["ichor"]),
            ("ichor (c -O3)", [ichor_bin, "build", ich_p, "--backend=c", "--opt=3", "-o", tmpdir / "tp_ich_c"], tmpdir / "tp_ich_c", locs["ichor"]),
        ]
        if has_rustc:
            compilers.append(("rustc -O", ["rustc", "-O", rs_p, "-o", tmpdir / "tp_rs"], tmpdir / "tp_rs", locs["rust"]))
        if c_compiler:
            compilers.append((f"{Path(c_compiler).name} -O3", [c_compiler, "-O3", c_p, "-o", tmpdir / "tp_c"], tmpdir / "tp_c", locs["c"]))

        expected_tp_out = None
        print(f"| {'Compiler':<22} | {'Compile (ms)':>12} | {'Throughput (LOC/s)':>18} |")
        print(f"|{'-'*24}|{'-'*14}|{'-'*20}|")
        for label, cmd, out_bin, src_loc in compilers:
            dt_ms, _ = measure_median(lambda c=cmd: run_cmd(c), repeats)
            _, run_out = run_cmd([out_bin])
            if expected_tp_out is None:
                expected_tp_out = run_out
            else:
                assert run_out == expected_tp_out, f"Throughput output mismatch for {label}: {run_out} != {expected_tp_out}"
            loc_per_sec = src_loc / (dt_ms / 1000.0)
            print(f"| {label:<22} | {dt_ms:12.2f} | {loc_per_sec:18,.0f} |")

        # ------------------------------------------------------------------
        # 2. Workload Compile-Latency & Runtime Benchmarks
        # ------------------------------------------------------------------
        workloads = ["fib_rec", "sieve", "sum_loop", "vec_fma"]
        print(f"\n=== Workload Benchmarks (median of {repeats} runs) ===")
        print(f"| {'Workload':<10} | {'Compiler':<22} | {'Compile (ms)':>12} | {'Runtime (ms)':>12} | {'Output':>12} |")
        print(f"|{'-'*12}|{'-'*24}|{'-'*14}|{'-'*14}|{'-'*14}|")

        for wl in workloads:
            ich_src = WORKLOADS_DIR / f"{wl}.ichor"
            rs_src = WORKLOADS_DIR / f"{wl}.rs"
            c_src = WORKLOADS_DIR / f"{wl}.c"

            configs = [
                ("ichor (cranelift dev)", [ichor_bin, "build", ich_src, "--backend=cranelift", "--opt=0", "-o", tmpdir / f"{wl}_ich_clif"], tmpdir / f"{wl}_ich_clif"),
                ("ichor (llvm --release)", [ichor_bin, "build", ich_src, "--release", "-o", tmpdir / f"{wl}_ich_llvm"], tmpdir / f"{wl}_ich_llvm"),
                ("ichor (c -O3)", [ichor_bin, "build", ich_src, "--backend=c", "--opt=3", "-o", tmpdir / f"{wl}_ich_c"], tmpdir / f"{wl}_ich_c"),
            ]
            if wl != "vec_fma":
                configs.insert(
                    0,
                    ("ichor (native x86_64)", [ichor_bin, "build", ich_src, "--backend=native", "--opt=0", "-o", tmpdir / f"{wl}_ich_nat"], tmpdir / f"{wl}_ich_nat"),
                )
            if has_rustc:
                configs.append(("rustc -O", ["rustc", "-O", rs_src, "-o", tmpdir / f"{wl}_rs"], tmpdir / f"{wl}_rs"))
            if c_compiler:
                configs.append((f"{Path(c_compiler).name} -O3", [c_compiler, "-O3", c_src, "-o", tmpdir / f"{wl}_c"], tmpdir / f"{wl}_c"))

            expected_out = None
            for label, cmd, out_bin in configs:
                comp_ms, _ = measure_median(lambda c=cmd: run_cmd(c), repeats)
                run_ms, out = measure_median(lambda b=out_bin: run_cmd([b]), repeats)
                if expected_out is None:
                    expected_out = out
                else:
                    assert out == expected_out, f"Output mismatch on {wl} for {label}: {out} != {expected_out}"
                print(f"| {wl:<10} | {label:<22} | {comp_ms:12.2f} | {run_ms:12.2f} | {out:>12} |")

    print("\nAll benchmarks completed and verified successfully.")


if __name__ == "__main__":
    main()
