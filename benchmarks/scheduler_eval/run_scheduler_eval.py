#!/usr/bin/env python3
"""
Reproducible Scheduler Evaluation Benchmark Runner (w1-w8 core + w9-w16 robustness).

Compares Ichor's stackless async/await + M:N work-stealing executor against Rust
(and anomalyco/blood when available), verifying zero deadlocks, zero w5 fixed-pool
starvation, and active work-stealing across cores.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Dict, List

ROOT = Path(__file__).resolve().parent.parent.parent
EVAL_DIR = Path(__file__).resolve().parent
ICHOR_BENCH = EVAL_DIR / "scheduler_eval.ichor"
RUST_REF = EVAL_DIR / "rust_ref.rs"
BLOOD_REF = EVAL_DIR / "blood_ref.blood"

WORKLOAD_NAMES = [
    ("w1", "Task spawn & join throughput (4,000 tasks)"),
    ("w2", "Parallel fork-join tree (depth 8, worker-assisted join)"),
    ("w3", "Unbalanced work-stealing (256 compute leaves)"),
    ("w4", "Bounded channel ping-pong latency (2,000 RTTs)"),
    ("w5", "Blocking servers (spawn_blocking) + 500 short tasks (no starvation)"),
    ("w6", "MPMC bounded channel pipeline (8,000 msgs)"),
    ("w7", "CachePadded + Atomic contention (80,000 ops)"),
    ("w8", "Barrier + Latch phased sync (4 workers x 25 phases)"),
    ("w9", "Robustness: Scope error cancellation cascade"),
    ("w10", "Robustness: Race dual-source query & loser cancel"),
    ("w11", "Robustness: Timeout deadline enforcement"),
    ("w12", "Robustness: Cooperative yield fairness"),
    ("w13", "Robustness: 10,000 stackless pollable async tasks"),
    ("w14", "Robustness: Semaphore-throttled concurrency pool"),
    ("w15", "Robustness: Unbounded channel burst & drain (4,000 msgs)"),
    ("w16", "Robustness: Mixed async/await + Scope + Channel"),
]


def find_ichor_bin() -> Path:
    rel = ROOT / "target" / "release" / "ichor"
    if rel.is_file():
        return rel
    dbg = ROOT / "target" / "debug" / "ichor"
    if dbg.is_file():
        return dbg
    subprocess.run(
        ["cargo", "build", "--release", "-p", "ichor-cli"],
        cwd=ROOT,
        check=True,
    )
    return rel


def run_ichor_eval(ichor_bin: Path, runs: int) -> Dict[str, object]:
    with tempfile.TemporaryDirectory(prefix="ichor_sched_eval_") as tmp:
        out_bin = Path(tmp) / "scheduler_eval_ichor"
        subprocess.run(
            [str(ichor_bin), "build", str(ICHOR_BENCH), "-o", str(out_bin), "--opt=2"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        )
        samples: Dict[str, List[int]] = {w: [] for w, _ in WORKLOAD_NAMES}
        steals: List[int] = []
        for _ in range(runs):
            proc = subprocess.run(
                [str(out_bin)],
                check=True,
                capture_output=True,
                text=True,
                timeout=30,
            )
            lines = [ln.strip() for ln in proc.stdout.strip().splitlines() if ln.strip()]
            if len(lines) != 18:
                raise RuntimeError(f"Expected 18 output lines from scheduler_eval.ichor, got {len(lines)}: {lines}")
            vals = [int(x) for x in lines]
            if vals[17] != 0:
                raise RuntimeError(f"scheduler_eval.ichor failed on workload w{vals[17]}")
            for idx, (wid, _) in enumerate(WORKLOAD_NAMES):
                samples[wid].append(vals[idx])
            steals.append(vals[16])

    medians = {wid: int(statistics.median(vs)) for wid, vs in samples.items()}
    return {
        "medians_ns": medians,
        "w3_steal_count_median": int(statistics.median(steals)),
        "w1_tasks_per_sec": round(4000.0 / (medians["w1"] / 1e9), 1) if medians["w1"] > 0 else 0.0,
        "w4_rtt_ns": round(medians["w4"] / 2000.0, 1),
        "w6_msgs_per_sec": round(8000.0 / (medians["w6"] / 1e9), 1) if medians["w6"] > 0 else 0.0,
        "w13_stackless_tasks_per_sec": round(10000.0 / (medians["w13"] / 1e9), 1) if medians["w13"] > 0 else 0.0,
        "all_16_passed": True,
    }


def run_rust_ref(runs: int) -> Dict[str, int] | None:
    rustc = shutil.which("rustc")
    if not rustc:
        return None
    with tempfile.TemporaryDirectory(prefix="rust_sched_eval_") as tmp:
        out_bin = Path(tmp) / "rust_ref"
        subprocess.run(
            [rustc, "-O", str(RUST_REF), "-o", str(out_bin)],
            check=True,
            capture_output=True,
            text=True,
        )
        keys = ["w1", "w4", "w6", "w7", "w8"]
        samples: Dict[str, List[int]] = {k: [] for k in keys}
        for _ in range(runs):
            proc = subprocess.run([str(out_bin)], check=True, capture_output=True, text=True, timeout=30)
            vals = [int(ln.strip()) for ln in proc.stdout.strip().splitlines() if ln.strip()]
            for k, v in zip(keys, vals):
                samples[k].append(v)
        return {k: int(statistics.median(vs)) for k, vs in samples.items()}


def run_blood_ref(runs: int) -> tuple[Dict[str, int] | None, str]:
    blood = shutil.which("blood")
    if not blood:
        return None, "blood compiler not installed (capability: single-threaded fallback in blood_ref.blood)"
    if not BLOOD_REF.is_file():
        return None, f"missing {BLOOD_REF.name}"
    with tempfile.TemporaryDirectory(prefix="blood_sched_eval_") as tmp:
        out_bin = Path(tmp) / "blood_ref"
        build = subprocess.run(
            [blood, "build", "--release", str(BLOOD_REF), "-o", str(out_bin)],
            capture_output=True,
            text=True,
        )
        if build.returncode != 0 or not out_bin.is_file():
            reason = (build.stderr or build.stdout).strip() or f"exit code {build.returncode}"
            return None, f"blood build failed: {reason}"
        keys = ["w1", "w4", "w6", "w7", "w8"]
        samples: Dict[str, List[int]] = {k: [] for k in keys}
        for _ in range(runs):
            proc = subprocess.run([str(out_bin)], check=True, capture_output=True, text=True, timeout=30)
            vals = [int(ln.strip()) for ln in proc.stdout.strip().splitlines() if ln.strip()]
            if len(vals) != 5 or any(v < 0 for v in vals):
                return None, f"unexpected blood_ref output: {vals}"
            for k, v in zip(keys, vals):
                samples[k].append(v)
        return (
            {k: int(statistics.median(vs)) for k, vs in samples.items()},
            "ok (capability note: Blood v0.0.23/v0.0.30 lacks OS thread pool/MPMC channels/barriers; sequential fallback)",
        )


def format_markdown(
    ichor_res: Dict[str, object],
    rust_res: Dict[str, int] | None,
    blood_res: Dict[str, int] | None = None,
    blood_status: str = "",
) -> str:
    medians: Dict[str, int] = ichor_res["medians_ns"]  # type: ignore[assignment]
    lines = [
        "# Ichor Scheduler Evaluation Report (`w1-w8` Core + `w9-w16` Robustness)",
        "",
        "| Workload | Description | Ichor (ms) | Rust Ref (ms) | Blood Ref (ms) | Status |",
        "| --- | --- | ---: | ---: | ---: | --- |",
    ]
    for wid, desc in WORKLOAD_NAMES:
        i_ms = medians[wid] / 1e6
        r_str = f"{rust_res[wid] / 1e6:.3f}" if (rust_res and wid in rust_res) else "—"
        b_str = f"{blood_res[wid] / 1e6:.3f}" if (blood_res and wid in blood_res) else "—"
        lines.append(f"| `{wid}` | {desc} | {i_ms:.3f} | {r_str} | {b_str} | PASS |")
    lines.extend([
        "",
        "## Key Throughput & Latency Metrics",
        f"- **Task spawn & join (`w1`, 4,000 tasks)**: `{ichor_res['w1_tasks_per_sec']:,.1f}` tasks/sec",
        f"- **Stackless pollable futures (`w13`, 10,000 tasks, 0 OS stack)**: `{ichor_res['w13_stackless_tasks_per_sec']:,.1f}` tasks/sec",
        f"- **Bounded channel ping-pong (`w4`)**: `{ichor_res['w4_rtt_ns']:,.1f}` ns/round-trip",
        f"- **MPMC bounded channel pipeline (`w6`, 8,000 msgs)**: `{ichor_res['w6_msgs_per_sec']:,.1f}` msgs/sec",
        f"- **Work-stealing transfers (`w3`)**: `{ichor_res['w3_steal_count_median']}` steals",
        "- **`w5` fixed-pool starvation check (`spawn_blocking`)**: **PASS** (0 starvation, 0 deadlocks)",
        f"- **Blood parity target (`blood_ref.blood`)**: `{blood_status or 'unavailable'}`",
    ])
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description="Run Ichor 16-workload scheduler_eval suite.")
    parser.add_argument("--runs", type=int, default=3, help="Number of timed runs (median reported)")
    parser.add_argument("--json-out", type=Path, default=None, help="Optional JSON output path")
    parser.add_argument("--md-out", type=Path, default=None, help="Optional Markdown output path")
    args = parser.parse_args()

    ichor_bin = find_ichor_bin()
    ichor_res = run_ichor_eval(ichor_bin, args.runs)
    rust_res = run_rust_ref(args.runs)
    blood_res, blood_status = run_blood_ref(args.runs)
    md = format_markdown(ichor_res, rust_res, blood_res, blood_status)
    print(md)

    report = {
        "ichor": ichor_res,
        "rust_ref_ns": rust_res,
        "blood_ref_ns": blood_res,
        "blood_detected": shutil.which("blood") is not None,
        "blood_status": blood_status,
    }
    if args.json_out:
        args.json_out.write_text(json.dumps(report, indent=2) + "\n")
    if args.md_out:
        args.md_out.write_text(md)
    return 0


if __name__ == "__main__":
    sys.exit(main())
