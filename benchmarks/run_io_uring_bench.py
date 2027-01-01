#!/usr/bin/env python3
"""Run and compare benchmarks/io_uring_bench across Ichor, Rust, and Blood."""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Dict, List, Optional

ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = Path(__file__).resolve().parent
ICHOR_SRC = BENCH_DIR / "io_uring_bench.ichor"
RUST_SRC = BENCH_DIR / "io_uring_bench.rs"
BLOOD_SRC = BENCH_DIR / "io_uring_bench.blood"

METRIC_NAMES = [
    "active_uring_supported",
    "uring_file_io_ns",
    "poll_file_io_ns",
    "socket_pingpong_ns",
    "splice_4mb_ns",
    "mmap_scan_4mb_ns",
]


def find_ichor_bin() -> Path:
    for cand in (ROOT / "target" / "release" / "ichor", ROOT / "target" / "debug" / "ichor"):
        if cand.is_file():
            return cand
    subprocess.run(["cargo", "build", "--release", "-p", "ichor-cli"], cwd=ROOT, check=True)
    return ROOT / "target" / "release" / "ichor"


def parse_6_metrics(stdout: str, label: str) -> Dict[str, int]:
    lines = [ln.strip() for ln in stdout.strip().splitlines() if ln.strip()]
    if len(lines) != 6:
        raise RuntimeError(f"Expected 6 output lines from {label}, got {len(lines)}: {lines}")
    vals = [int(x) for x in lines]
    if vals[0] not in (0, 1):
        raise RuntimeError(f"{label} active_uring_supported must be 0 or 1, got {vals[0]}")
    for name, v in zip(METRIC_NAMES, vals):
        if v < 0:
            raise RuntimeError(f"{label} metric {name} must be non-negative, got {v}")
    return dict(zip(METRIC_NAMES, vals))


def run_binary(bin_path: Path, runs: int, label: str) -> Dict[str, int]:
    samples: Dict[str, List[int]] = {k: [] for k in METRIC_NAMES}
    for _ in range(runs):
        proc = subprocess.run([str(bin_path)], check=True, capture_output=True, text=True, timeout=30)
        parsed = parse_6_metrics(proc.stdout, label)
        for k, v in parsed.items():
            samples[k].append(v)
    return {k: int(statistics.median(vs)) for k, vs in samples.items()}


def run_all(runs: int) -> Dict[str, object]:
    ichor_bin = find_ichor_bin()
    report: Dict[str, object] = {
        "runs": runs,
        "ichor": None,
        "rust": None,
        "blood": None,
        "blood_capabilities": {
            "io_uring": "unsupported_in_blood_v0_0_23",
            "socketpair": "unsupported_in_blood_v0_0_23",
            "splice": "unsupported_in_blood_v0_0_23",
            "mmap": "unsupported_in_blood_v0_0_23",
        },
    }

    with tempfile.TemporaryDirectory(prefix="io_uring_bench_") as tmp:
        tmp_path = Path(tmp)

        ichor_out = tmp_path / "io_uring_bench_ichor"
        subprocess.run(
            [str(ichor_bin), "build", str(ICHOR_SRC), "--release", "-o", str(ichor_out)],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        )
        report["ichor"] = run_binary(ichor_out, runs, "io_uring_bench.ichor")

        rustc = shutil.which("rustc")
        if rustc:
            rust_out = tmp_path / "io_uring_bench_rs"
            subprocess.run(
                [rustc, "-C", "opt-level=3", str(RUST_SRC), "-o", str(rust_out)],
                cwd=ROOT,
                check=True,
                capture_output=True,
                text=True,
            )
            report["rust"] = run_binary(rust_out, runs, "io_uring_bench.rs")

        blood = shutil.which("blood")
        if blood:
            blood_out = tmp_path / "io_uring_bench_blood"
            proc = subprocess.run(
                [blood, "build", "--release", str(BLOOD_SRC), "-o", str(blood_out)],
                cwd=ROOT,
                capture_output=True,
                text=True,
            )
            if proc.returncode == 0 and blood_out.is_file():
                report["blood"] = run_binary(blood_out, runs, "io_uring_bench.blood")
            else:
                report["blood_error"] = proc.stderr.strip() or f"exit code {proc.returncode}"
        else:
            report["blood_status"] = "blood compiler not installed; io_uring/socketpair/splice unsupported in Blood v0.0.23"

    return report


def format_markdown(report: Dict[str, object]) -> str:
    ichor = report.get("ichor") or {}
    rust = report.get("rust") or {}
    blood = report.get("blood") or {}
    lines = [
        "# Zero-Copy I/O Benchmark (`io_uring` vs `poll`, `socketpair`, `splice`, `mmap`)",
        "",
        "| Metric | Ichor | Rust | Blood |",
        "| --- | ---: | ---: | ---: |",
    ]
    for name in METRIC_NAMES:
        i_val = str(ichor[name]) if name in ichor else "—"
        r_val = str(rust[name]) if name in rust else "—"
        b_val = str(blood[name]) if name in blood else "— (unsupported/unavailable)"
        lines.append(f"| `{name}` | {i_val} | {r_val} | {b_val} |")
    return "\n".join(lines) + "\n"


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Run io_uring_bench across Ichor, Rust, and Blood.")
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--json-out", type=Path, default=None)
    args = parser.parse_args(argv)

    report = run_all(args.runs)
    print(format_markdown(report))
    if args.json_out:
        args.json_out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
