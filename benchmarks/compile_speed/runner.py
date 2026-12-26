#!/usr/bin/env python3
"""
CI-Integrated Dual-Language (.ichor vs .rs) Compile-Speed Benchmark Runner.

Measures clean debug, frontend check, single-function incremental rebuild, and
clean release compile times for equivalent multi-module `.ichor` and `.rs`
workloads with warmup rounds, >= 5 timed rounds (median + p95), Ichor per-phase
timings, configurable compiler command templates, JSON + time-series CSV
reporting, and noise-resistant regression checks with confirmation re-runs.

Single-command local usage:
    python3 benchmarks/compile_speed/runner.py
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import json
import math
import os
import platform
import re
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
DEFAULT_CONFIG_PATH = SCRIPT_DIR / "config.json"

if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from benchmarks.compile_speed.workloads import (  # noqa: E402
    DEFAULT_FUNCTIONS_PER_MODULE,
    DEFAULT_NUM_MODULES,
    DEFAULT_WORKLOAD_NAME,
    MaterializedWorkload,
    discover_custom_workloads,
    materialize_workload,
)

PROFILE_ORDER = [
    "clean_debug",
    "frontend_check",
    "incremental_single_fn",
    "clean_release",
]

TIMINGS_FULL_RE = re.compile(
    r"timings:\s*"
    r"lex=(?P<lex>[0-9.]+)ms\s+"
    r"parse=(?P<parse>[0-9.]+)ms\s+"
    r"typeck=(?P<typeck>[0-9.]+)ms\s+"
    r"borrowck=(?P<borrowck>[0-9.]+)ms\s+"
    r"mir=(?P<mir>[0-9.]+)ms\s+"
    r"codegen=(?P<codegen>[0-9.]+)ms\s+"
    r"(?:link=(?P<link>[0-9.]+)ms(?:\s+\(linker=(?P<linker>[^)]+)\))?\s+)?"
    r"total=(?P<total>[0-9.]+)ms"
    r"(?:\s+\(modules:\s*cached=(?P<modules_cached>\d+)\s+recompiled=(?P<modules_recompiled>\d+)\))?"
)
TIMINGS_CACHE_HIT_RE = re.compile(
    r"timings:\s*total=(?P<total>[0-9.]+)ms\s*\(incremental cache hit\)"
)

CSV_COLUMNS = [
    "timestamp_utc",
    "commit_sha",
    "branch",
    "workload",
    "profile",
    "ichor_version",
    "rustc_version",
    "cpu_model",
    "cpu_count",
    "warmup_runs",
    "measured_runs",
    "ichor_median_ms",
    "ichor_p95_ms",
    "rustc_median_ms",
    "rustc_p95_ms",
    "ichor_to_rustc_ratio",
    "speedup_vs_rustc",
    "rustc_reference_ms",
    "phase_lex_ms",
    "phase_parse_ms",
    "phase_typeck_ms",
    "phase_borrowck_ms",
    "phase_mir_ms",
    "phase_codegen_ms",
    "phase_total_ms",
    "cache_hits",
    "modules_cached",
    "modules_recompiled",
    "regression_status",
    "regression_delta_pct",
]


@dataclass
class TimingStats:
    n: int
    median_ms: float
    p95_ms: float
    min_ms: float
    max_ms: float
    iqr_ms: float
    samples_ms: List[float]

    def to_dict(self) -> Dict[str, Any]:
        return {
            "n": self.n,
            "median_ms": round(self.median_ms, 3),
            "p95_ms": round(self.p95_ms, 3),
            "min_ms": round(self.min_ms, 3),
            "max_ms": round(self.max_ms, 3),
            "iqr_ms": round(self.iqr_ms, 3),
            "samples_ms": [round(x, 3) for x in self.samples_ms],
        }


@dataclass
class RegressionFinding:
    profile: str
    metric: str
    baseline_value: float
    current_value: float
    delta_pct: float
    status: str  # OK | TRANSIENT_SPIKE_CLEARED | WARN | FAIL
    confirmed: bool = False
    confirmation_value: Optional[float] = None
    confirmation_delta_pct: Optional[float] = None
    ratio_baseline: Optional[float] = None
    ratio_current: Optional[float] = None
    ratio_delta_pct: Optional[float] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "profile": self.profile,
            "metric": self.metric,
            "baseline_value": round(self.baseline_value, 4),
            "current_value": round(self.current_value, 4),
            "delta_pct": round(self.delta_pct, 2),
            "status": self.status,
            "confirmed": self.confirmed,
            "confirmation_value": (
                round(self.confirmation_value, 4)
                if self.confirmation_value is not None
                else None
            ),
            "confirmation_delta_pct": (
                round(self.confirmation_delta_pct, 2)
                if self.confirmation_delta_pct is not None
                else None
            ),
            "ratio_baseline": (
                round(self.ratio_baseline, 4) if self.ratio_baseline is not None else None
            ),
            "ratio_current": (
                round(self.ratio_current, 4) if self.ratio_current is not None else None
            ),
            "ratio_delta_pct": (
                round(self.ratio_delta_pct, 2) if self.ratio_delta_pct is not None else None
            ),
        }


def percentile(samples: Sequence[float], pct: float) -> float:
    """Computes linear-interpolated percentile (0..100) on a non-empty sequence."""
    if not samples:
        raise ValueError("Cannot compute percentile of empty sample list")
    xs = sorted(samples)
    if len(xs) == 1:
        return float(xs[0])
    idx = (len(xs) - 1) * (pct / 100.0)
    lo = math.floor(idx)
    hi = math.ceil(idx)
    if lo == hi:
        return float(xs[lo])
    weight = idx - lo
    return float(xs[lo] * (1.0 - weight) + xs[hi] * weight)


def compute_stats(samples: Sequence[float]) -> TimingStats:
    if not samples:
        raise ValueError("Cannot compute statistics of empty sample list")
    xs = sorted(float(s) for s in samples)
    med = float(statistics.median(xs))
    p95 = percentile(xs, 95.0)
    q1 = percentile(xs, 25.0)
    q3 = percentile(xs, 75.0)
    return TimingStats(
        n=len(xs),
        median_ms=med,
        p95_ms=p95,
        min_ms=xs[0],
        max_ms=xs[-1],
        iqr_ms=q3 - q1,
        samples_ms=[float(s) for s in samples],
    )


def parse_ichor_timings(stderr_text: str) -> Optional[Dict[str, Any]]:
    """Parses Ichor `--timings` stderr output into a dictionary of phase ms."""
    m = TIMINGS_FULL_RE.search(stderr_text)
    if m:
        out: Dict[str, Any] = {
            "lex_ms": float(m.group("lex")),
            "parse_ms": float(m.group("parse")),
            "typeck_ms": float(m.group("typeck")),
            "borrowck_ms": float(m.group("borrowck")),
            "mir_ms": float(m.group("mir")),
            "codegen_ms": float(m.group("codegen")),
            "total_ms": float(m.group("total")),
            "cache_hit": False,
        }
        if m.group("link") is not None:
            out["link_ms"] = float(m.group("link"))
        if m.group("linker") is not None:
            out["linker"] = m.group("linker")
        if m.group("modules_cached") is not None:
            mc = int(m.group("modules_cached"))
            mr = int(m.group("modules_recompiled"))
            out["modules_cached"] = mc
            out["modules_recompiled"] = mr
            out["cache_hit"] = mc > 0
        return out
    m_hit = TIMINGS_CACHE_HIT_RE.search(stderr_text)
    if m_hit:
        return {
            "lex_ms": 0.0,
            "parse_ms": 0.0,
            "typeck_ms": 0.0,
            "borrowck_ms": 0.0,
            "mir_ms": 0.0,
            "codegen_ms": 0.0,
            "total_ms": float(m_hit.group("total")),
            "cache_hit": True,
        }
    return None


def aggregate_phase_timings(records: Sequence[Dict[str, Any]]) -> Optional[Dict[str, Any]]:
    """Computes per-phase medians across measured runs."""
    if not records:
        return None
    keys = [
        "lex_ms",
        "parse_ms",
        "typeck_ms",
        "borrowck_ms",
        "mir_ms",
        "codegen_ms",
        "link_ms",
        "total_ms",
    ]
    out: Dict[str, Any] = {}
    for k in keys:
        vals = [float(r[k]) for r in records if k in r]
        out[k] = round(float(statistics.median(vals)), 3) if vals else None
    out["cache_hits"] = sum(1 for r in records if r.get("cache_hit"))
    mc_vals = [int(r["modules_cached"]) for r in records if "modules_cached" in r]
    mr_vals = [int(r["modules_recompiled"]) for r in records if "modules_recompiled" in r]
    if mc_vals:
        out["modules_cached"] = int(round(float(statistics.median(mc_vals))))
    if mr_vals:
        out["modules_recompiled"] = int(round(float(statistics.median(mr_vals))))
    return out


def render_command_template(
    template: Sequence[str],
    variables: Dict[str, str],
) -> List[str]:
    """Renders a configurable CLI command template with placeholder substitution."""
    try:
        return [token.format(**variables) for token in template]
    except KeyError as exc:
        raise ValueError(
            f"Unknown placeholder {exc} in command template {template!r}. "
            f"Available placeholders: {sorted(variables.keys())}"
        ) from exc


def run_timed_cmd(cmd: Sequence[str], cwd: Optional[Path] = None) -> Tuple[float, str, str]:
    """Executes a command and returns (wall_ms, stdout, stderr)."""
    t0 = time.perf_counter()
    res = subprocess.run(
        list(cmd),
        cwd=str(cwd) if cwd else None,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    dt_ms = (time.perf_counter() - t0) * 1000.0
    if res.returncode != 0:
        raise RuntimeError(
            f"Command failed (exit {res.returncode}): {' '.join(cmd)}\n"
            f"--- stdout ---\n{res.stdout}\n--- stderr ---\n{res.stderr}"
        )
    return dt_ms, res.stdout, res.stderr


def _safe_cmd_output(cmd: Sequence[str], cwd: Optional[Path] = None) -> str:
    try:
        res = subprocess.run(
            list(cmd),
            cwd=str(cwd) if cwd else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=10,
        )
        if res.returncode == 0:
            return res.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return "unknown"


def collect_git_metadata(repo_root: Path = REPO_ROOT) -> Dict[str, Any]:
    sha = _safe_cmd_output(["git", "rev-parse", "HEAD"], cwd=repo_root)
    branch = _safe_cmd_output(["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=repo_root)
    status = _safe_cmd_output(["git", "status", "--porcelain"], cwd=repo_root)
    return {
        "commit_sha": sha,
        "branch": branch,
        "dirty": bool(status and status != "unknown"),
    }


def collect_hardware_summary() -> Dict[str, Any]:
    cpu_model = platform.processor() or "unknown"
    if platform.system() == "Linux":
        cpuinfo = Path("/proc/cpuinfo")
        if cpuinfo.is_file():
            for line in cpuinfo.read_text(encoding="utf-8", errors="ignore").splitlines():
                if line.lower().startswith("model name"):
                    parts = line.split(":", 1)
                    if len(parts) == 2 and parts[1].strip():
                        cpu_model = parts[1].strip()
                        break
    mem_mb: Optional[int] = None
    if platform.system() == "Linux":
        meminfo = Path("/proc/meminfo")
        if meminfo.is_file():
            for line in meminfo.read_text(encoding="utf-8", errors="ignore").splitlines():
                if line.startswith("MemTotal:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        mem_mb = int(parts[1]) // 1024
                    break
    return {
        "os": platform.system(),
        "os_release": platform.release(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count() or 1,
        "memory_mb": mem_mb,
    }


def load_config(
    config_path: Path,
    cmd_overrides: Optional[Sequence[str]] = None,
) -> Dict[str, Any]:
    """Loads benchmark config JSON and applies optional `--override-cmd` flags."""
    cfg = json.loads(config_path.read_text(encoding="utf-8"))
    if cmd_overrides:
        for spec in cmd_overrides:
            if "=" not in spec:
                raise ValueError(
                    f"Invalid --override-cmd {spec!r}; expected `<ichor|rustc>.<profile>=<command>`"
                )
            lhs, rhs = spec.split("=", 1)
            if "." not in lhs:
                raise ValueError(
                    f"Invalid --override-cmd target {lhs!r}; expected `<ichor|rustc>.<profile>`"
                )
            lang, prof = lhs.split(".", 1)
            if lang not in ("ichor", "rustc"):
                raise ValueError(f"Unsupported compiler {lang!r} in --override-cmd")
            if prof not in cfg["profiles"]:
                raise ValueError(
                    f"Unknown profile {prof!r} in --override-cmd; "
                    f"expected one of {list(cfg['profiles'].keys())}"
                )
            tokens = shlex.split(rhs)
            if not tokens:
                raise ValueError(f"Empty command template for {lhs!r}")
            cfg["profiles"][prof][f"{lang}_cmd"] = tokens
    return cfg


def ensure_ichor_binary(ichor_bin: Optional[Path], repo_root: Path = REPO_ROOT) -> Path:
    if ichor_bin is not None:
        resolved = ichor_bin.resolve()
        if not resolved.is_file():
            raise FileNotFoundError(f"Specified ichor binary not found: {ichor_bin}")
        return resolved
    default_bin = (repo_root / "target" / "release" / "ichor").resolve()
    if not default_bin.is_file():
        print("Building Ichor compiler (release)...", file=sys.stderr)
        run_timed_cmd(["cargo", "build", "--release", "-p", "ichor-cli"], cwd=repo_root)
    if not default_bin.is_file():
        raise FileNotFoundError(f"Failed to locate built ichor binary at {default_bin}")
    return default_bin


def measure_profile(
    profile_name: str,
    profile_cfg: Dict[str, Any],
    workload: MaterializedWorkload,
    ichor_bin: Path,
    rustc_bin: str,
    warmup_runs: int,
    measured_runs: int,
    work_root: Path,
    rustc_reference_ms: Optional[float] = None,
) -> Dict[str, Any]:
    """Runs warmup + measured iterations for a single profile across Ichor and Rust."""
    is_incremental = bool(profile_cfg.get("incremental", False))
    verify_parity = bool(profile_cfg.get("verify_parity", False))
    ichor_tmpl = profile_cfg["ichor_cmd"]
    rustc_tmpl = profile_cfg["rustc_cmd"]

    prof_dir = work_root / f"run_{profile_name}_{time.time_ns()}"
    ichor_run_dir = prof_dir / "ichor_work"
    rustc_run_dir = prof_dir / "rustc_work"
    ichor_run_dir.mkdir(parents=True, exist_ok=True)
    rustc_run_dir.mkdir(parents=True, exist_ok=True)

    ichor_out = ichor_run_dir / f"{workload.name}_{profile_name}_ichor"
    rustc_out = rustc_run_dir / f"{workload.name}_{profile_name}_rustc"
    ichor_meta = ichor_run_dir / f"{workload.name}.imeta"
    rustc_meta = rustc_run_dir / f"{workload.name}.rmeta"
    ichor_cache = ichor_run_dir / ".ichor-cache"
    rustc_inc = rustc_run_dir / "rustc_incremental"

    ichor_vars = {
        "ichor": str(ichor_bin),
        "rustc": rustc_bin,
        "entry": str(workload.ichor_entry),
        "out": str(ichor_out),
        "meta_out": str(ichor_meta),
        "cache_dir": str(ichor_cache),
        "incremental_dir": str(ichor_cache),
    }
    rustc_vars = {
        "ichor": str(ichor_bin),
        "rustc": rustc_bin,
        "entry": str(workload.rust_entry),
        "out": str(rustc_out),
        "meta_out": str(rustc_meta),
        "cache_dir": str(rustc_inc),
        "incremental_dir": str(rustc_inc),
    }

    ichor_cmd = render_command_template(ichor_tmpl, ichor_vars)
    rustc_cmd = render_command_template(rustc_tmpl, rustc_vars)

    def clean_artifacts() -> None:
        for p in (ichor_out, rustc_out, ichor_meta, rustc_meta):
            if p.exists():
                p.unlink()
        if not is_incremental:
            for d in (ichor_cache, rustc_inc):
                if d.exists():
                    shutil.rmtree(d)

    # Prime incremental caches once before warmup rounds
    if is_incremental:
        rustc_inc.mkdir(parents=True, exist_ok=True)
        run_timed_cmd(ichor_cmd, cwd=ichor_run_dir)
        run_timed_cmd(rustc_cmd, cwd=rustc_run_dir)

    ichor_samples: List[float] = []
    rustc_samples: List[float] = []
    ichor_phases: List[Dict[str, Any]] = []
    verified_stdout: Optional[str] = None

    total_iters = warmup_runs + measured_runs
    for i in range(total_iters):
        if is_incremental:
            # Apply a fresh single-function body mutation before each rebuild
            workload.apply_single_fn_mutation(revision=i)
        else:
            clean_artifacts()

        ich_ms, _, ich_stderr = run_timed_cmd(ichor_cmd, cwd=ichor_run_dir)
        rs_ms, _, _ = run_timed_cmd(rustc_cmd, cwd=rustc_run_dir)

        if verify_parity and i == 0:
            _, ich_stdout, _ = run_timed_cmd([str(ichor_out)])
            _, rs_stdout, _ = run_timed_cmd([str(rustc_out)])
            if ich_stdout.strip() != rs_stdout.strip():
                raise RuntimeError(
                    f"Output parity mismatch on `{workload.name}` ({profile_name}): "
                    f"ichor={ich_stdout.strip()!r} != rustc={rs_stdout.strip()!r}"
                )
            verified_stdout = ich_stdout.strip()

        if i >= warmup_runs:
            ichor_samples.append(ich_ms)
            rustc_samples.append(rs_ms)
            parsed = parse_ichor_timings(ich_stderr)
            if parsed is not None:
                ichor_phases.append(parsed)

    ichor_stats = compute_stats(ichor_samples)
    rustc_stats = compute_stats(rustc_samples)
    ratio = ichor_stats.median_ms / rustc_stats.median_ms if rustc_stats.median_ms > 0 else 0.0
    speedup = rustc_stats.median_ms / ichor_stats.median_ms if ichor_stats.median_ms > 0 else 0.0

    return {
        "profile": profile_name,
        "description": profile_cfg.get("description", ""),
        "incremental": is_incremental,
        "ichor_cmd": ichor_cmd,
        "rustc_cmd": rustc_cmd,
        "ichor": ichor_stats.to_dict(),
        "rustc": rustc_stats.to_dict(),
        "ichor_phases_ms": aggregate_phase_timings(ichor_phases),
        "ichor_to_rustc_ratio": round(ratio, 4),
        "speedup_vs_rustc": round(speedup, 3),
        "rustc_reference_ms": rustc_reference_ms,
        "verified_stdout": verified_stdout,
    }


def _extract_metric(profile_result: Dict[str, Any], metric: str) -> float:
    if metric == "ratio":
        return float(profile_result["ichor_to_rustc_ratio"])
    return float(profile_result["ichor"]["median_ms"])


def evaluate_regressions(
    current_results: Dict[str, Dict[str, Any]],
    baseline_report: Dict[str, Any],
    warn_threshold_pct: float,
    fail_threshold_pct: float,
    compare_metric: str = "ichor_ms",
    confirm_on_regression: bool = True,
    confirm_runner: Optional[Callable[[str], Dict[str, Any]]] = None,
) -> List[RegressionFinding]:
    """
    Compares current profile results against a baseline JSON report.

    To reduce noise on shared CI runners, if a profile exceeds
    `warn_threshold_pct` on the initial pass and `confirm_on_regression` is
    enabled with a `confirm_runner`, the runner re-measures that profile and
    only flags WARN/FAIL when BOTH passes exceed the threshold.
    """
    baseline_results = baseline_report.get("results", {})
    findings: List[RegressionFinding] = []

    for profile_name, cur in current_results.items():
        is_incremental = bool(cur.get("incremental", False)) or profile_name.startswith(
            "incremental"
        )
        phases = cur.get("ichor_phases_ms")
        zero_cache_hits = is_incremental and (
            phases is None or int(phases.get("cache_hits", 0)) == 0
        )

        base = baseline_results.get(profile_name)
        if base is None:
            if zero_cache_hits:
                findings.append(
                    RegressionFinding(
                        profile=profile_name,
                        metric="cache_hits",
                        baseline_value=1.0,
                        current_value=0.0,
                        delta_pct=-100.0,
                        status="FAIL",
                        confirmed=True,
                    )
                )
            continue

        base_val = _extract_metric(base, compare_metric)
        cur_val = _extract_metric(cur, compare_metric)
        if base_val <= 0:
            if zero_cache_hits:
                findings.append(
                    RegressionFinding(
                        profile=profile_name,
                        metric="cache_hits",
                        baseline_value=1.0,
                        current_value=0.0,
                        delta_pct=-100.0,
                        status="FAIL",
                        confirmed=True,
                    )
                )
            continue

        delta_pct = ((cur_val - base_val) / base_val) * 100.0

        base_ratio = float(base.get("ichor_to_rustc_ratio", 0.0))
        cur_ratio = float(cur.get("ichor_to_rustc_ratio", 0.0))
        ratio_delta_pct = (
            ((cur_ratio - base_ratio) / base_ratio) * 100.0 if base_ratio > 0 else None
        )

        if zero_cache_hits:
            findings.append(
                RegressionFinding(
                    profile=profile_name,
                    metric=compare_metric,
                    baseline_value=base_val,
                    current_value=cur_val,
                    delta_pct=delta_pct,
                    status="FAIL",
                    confirmed=True,
                    ratio_baseline=base_ratio if base_ratio > 0 else None,
                    ratio_current=cur_ratio if cur_ratio > 0 else None,
                    ratio_delta_pct=ratio_delta_pct,
                )
            )
            continue

        if delta_pct <= warn_threshold_pct:
            findings.append(
                RegressionFinding(
                    profile=profile_name,
                    metric=compare_metric,
                    baseline_value=base_val,
                    current_value=cur_val,
                    delta_pct=delta_pct,
                    status="OK",
                    confirmed=False,
                    ratio_baseline=base_ratio if base_ratio > 0 else None,
                    ratio_current=cur_ratio if cur_ratio > 0 else None,
                    ratio_delta_pct=ratio_delta_pct,
                )
            )
            continue

        # Initial pass exceeded warn threshold — apply re-verification rule if enabled
        conf_val: Optional[float] = None
        conf_delta_pct: Optional[float] = None
        confirmed = False

        if confirm_on_regression and confirm_runner is not None:
            conf_result = confirm_runner(profile_name)
            conf_val = _extract_metric(conf_result, compare_metric)
            conf_delta_pct = ((conf_val - base_val) / base_val) * 100.0

            if conf_delta_pct <= warn_threshold_pct:
                status = "TRANSIENT_SPIKE_CLEARED"
                confirmed = False
            elif delta_pct > fail_threshold_pct and conf_delta_pct > fail_threshold_pct:
                status = "FAIL"
                confirmed = True
            else:
                status = "WARN"
                confirmed = True
        else:
            confirmed = True
            status = "FAIL" if delta_pct > fail_threshold_pct else "WARN"

        findings.append(
            RegressionFinding(
                profile=profile_name,
                metric=compare_metric,
                baseline_value=base_val,
                current_value=cur_val,
                delta_pct=delta_pct,
                status=status,
                confirmed=confirmed,
                confirmation_value=conf_val,
                confirmation_delta_pct=conf_delta_pct,
                ratio_baseline=base_ratio if base_ratio > 0 else None,
                ratio_current=cur_ratio if cur_ratio > 0 else None,
                ratio_delta_pct=ratio_delta_pct,
            )
        )

    return findings


def write_csv_report(
    report: Dict[str, Any],
    csv_path: Path,
    append: bool = False,
) -> None:
    """Writes or appends per-profile time-series rows to a CSV file."""
    csv_path.parent.mkdir(parents=True, exist_ok=True)
    write_header = (not append) or (not csv_path.exists()) or (csv_path.stat().st_size == 0)
    mode = "a" if append else "w"

    reg_by_profile: Dict[str, Dict[str, Any]] = {}
    for item in report.get("regression", {}).get("findings", []):
        reg_by_profile[item["profile"]] = item

    with csv_path.open(mode, newline="", encoding="utf-8") as fh:
        writer = csv.DictWriter(fh, fieldnames=CSV_COLUMNS)
        if write_header:
            writer.writeheader()

        for profile_name, res in report["results"].items():
            phases = res.get("ichor_phases_ms") or {}
            reg = reg_by_profile.get(profile_name, {})
            writer.writerow(
                {
                    "timestamp_utc": report["timestamp_utc"],
                    "commit_sha": report["git"]["commit_sha"],
                    "branch": report["git"]["branch"],
                    "workload": report["workload"]["name"],
                    "profile": profile_name,
                    "ichor_version": report["compilers"]["ichor_version"],
                    "rustc_version": report["compilers"]["rustc_version"],
                    "cpu_model": report["hardware"]["cpu_model"],
                    "cpu_count": report["hardware"]["cpu_count"],
                    "warmup_runs": report["run_config"]["warmup_runs"],
                    "measured_runs": report["run_config"]["measured_runs"],
                    "ichor_median_ms": res["ichor"]["median_ms"],
                    "ichor_p95_ms": res["ichor"]["p95_ms"],
                    "rustc_median_ms": res["rustc"]["median_ms"],
                    "rustc_p95_ms": res["rustc"]["p95_ms"],
                    "ichor_to_rustc_ratio": res["ichor_to_rustc_ratio"],
                    "speedup_vs_rustc": res["speedup_vs_rustc"],
                    "rustc_reference_ms": (
                        res["rustc_reference_ms"]
                        if res["rustc_reference_ms"] is not None
                        else ""
                    ),
                    "phase_lex_ms": phases.get("lex_ms", ""),
                    "phase_parse_ms": phases.get("parse_ms", ""),
                    "phase_typeck_ms": phases.get("typeck_ms", ""),
                    "phase_borrowck_ms": phases.get("borrowck_ms", ""),
                    "phase_mir_ms": phases.get("mir_ms", ""),
                    "phase_codegen_ms": phases.get("codegen_ms", ""),
                    "phase_total_ms": phases.get("total_ms", ""),
                    "cache_hits": phases.get("cache_hits", ""),
                    "modules_cached": phases.get("modules_cached", ""),
                    "modules_recompiled": phases.get("modules_recompiled", ""),
                    "regression_status": reg.get("status", ""),
                    "regression_delta_pct": (
                        reg["delta_pct"] if "delta_pct" in reg else ""
                    ),
                }
            )


def format_markdown_summary(report: Dict[str, Any]) -> str:
    """Renders a GitHub-flavored Markdown summary table of compile-speed results."""
    wl = report["workload"]
    hw = report["hardware"]
    comp = report["compilers"]
    git = report["git"]
    rc = report["run_config"]

    lines: List[str] = [
        f"## Compile-Speed Benchmark Summary (`{wl['name']}`)",
        "",
        f"- **Commit**: `{git['commit_sha'][:12]}` (`{git['branch']}`)",
        f"- **Compilers**: `{comp['ichor_version']}` vs `{comp['rustc_version']}`",
        f"- **Workload**: {wl['num_modules']} modules, {wl['num_functions']} functions "
        f"(Ichor {wl['ichor_loc']} LOC | Rust {wl['rust_loc']} LOC)",
        f"- **Sampling**: {rc['warmup_runs']} warmup + {rc['measured_runs']} measured runs",
        f"- **Hardware**: {hw['os']} {hw['arch']}, {hw['cpu_count']} cores ({hw['cpu_model']})",
        "",
        "| Profile | Ichor Med (ms) | Ichor p95 (ms) | Rustc Med (ms) | Rustc p95 (ms) | Ichor/Rustc | Speedup | Rustc 1.100.1 Ref (ms) |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]

    for prof, res in report["results"].items():
        ref_str = (
            f"{res['rustc_reference_ms']:.1f}"
            if res.get("rustc_reference_ms") is not None
            else "-"
        )
        lines.append(
            f"| `{prof}` | {res['ichor']['median_ms']:.2f} | {res['ichor']['p95_ms']:.2f} | "
            f"{res['rustc']['median_ms']:.2f} | {res['rustc']['p95_ms']:.2f} | "
            f"{res['ichor_to_rustc_ratio']:.3f}x | {res['speedup_vs_rustc']:.2f}x | {ref_str} |"
        )

    lines.extend(
        [
            "",
            "### Ichor Phase Breakdown (Median ms)",
            "",
            "| Profile | Lex | Parse | Typeck | Borrowck | MIR | Codegen | Total | Cache Hits |",
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ]
    )
    for prof, res in report["results"].items():
        p = res.get("ichor_phases_ms")
        if p:
            cache_hits = p.get("cache_hits", 0)
            if "modules_cached" in p:
                mc = int(p["modules_cached"])
                mr = int(p.get("modules_recompiled", 0))
                cache_str = f"{cache_hits} ({mc}/{mc + mr} mod)"
            else:
                cache_str = str(cache_hits)
            lines.append(
                f"| `{prof}` | {p['lex_ms']:.3f} | {p['parse_ms']:.3f} | "
                f"{p['typeck_ms']:.3f} | {p['borrowck_ms']:.3f} | "
                f"{p['mir_ms']:.3f} | {p['codegen_ms']:.3f} | {p['total_ms']:.3f} | {cache_str} |"
            )
        else:
            lines.append(f"| `{prof}` | - | - | - | - | - | - | - | - |")

    reg = report.get("regression")
    if reg and reg.get("findings"):
        lines.extend(
            [
                "",
                f"### Regression Check (metric: `{reg['compare_metric']}`, "
                f"warn > +{reg['warn_threshold_pct']}%, fail > +{reg['fail_threshold_pct']}%, "
                f"confirm_on_regression={reg['confirm_on_regression']})",
                "",
            ]
        )
        mismatches = reg.get("environment_mismatches") or []
        if mismatches:
            lines.append(
                f"> **Note**: Baseline was recorded on a different environment ({', '.join(mismatches)}). "
                "Cross-environment comparisons can exhibit systematic hardware/compiler drift."
            )
            lines.append("")
        lines.extend(
            [
                "| Profile | Baseline | Current | Delta | Confirm Delta | Status |",
                "| --- | ---: | ---: | ---: | ---: | --- |",
            ]
        )
        for f in reg["findings"]:
            conf_str = (
                f"{f['confirmation_delta_pct']:+.2f}%"
                if f["confirmation_delta_pct"] is not None
                else "-"
            )
            lines.append(
                f"| `{f['profile']}` | {f['baseline_value']:.3f} | {f['current_value']:.3f} | "
                f"{f['delta_pct']:+.2f}% | {conf_str} | **{f['status']}** |"
            )

    lines.append("")
    return "\n".join(lines)


def emit_github_annotations(findings: Sequence[RegressionFinding]) -> None:
    for f in findings:
        msg = (
            f"Compile-speed regression on profile `{f.profile}` ({f.metric}): "
            f"baseline={f.baseline_value:.3f}, current={f.current_value:.3f} "
            f"({f.delta_pct:+.2f}%)"
        )
        if f.confirmation_delta_pct is not None:
            msg += f", confirmation={f.confirmation_delta_pct:+.2f}%"
        if f.status == "FAIL":
            print(f"::error title=Compile-Speed Regression ({f.profile})::{msg}")
        elif f.status == "WARN":
            print(f"::warning title=Compile-Speed Regression Warning ({f.profile})::{msg}")


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Run dual-language (.ichor vs .rs) compile-speed benchmarks."
    )
    parser.add_argument(
        "--config",
        type=Path,
        default=DEFAULT_CONFIG_PATH,
        help=f"Path to benchmark config JSON (default: {DEFAULT_CONFIG_PATH})",
    )
    parser.add_argument(
        "--workload",
        type=str,
        default=DEFAULT_WORKLOAD_NAME,
        help=f"Workload name (default: {DEFAULT_WORKLOAD_NAME}, or custom workload under workloads/)",
    )
    parser.add_argument(
        "--list-workloads",
        action="store_true",
        help="List available workloads and exit",
    )
    parser.add_argument(
        "--modules",
        type=int,
        default=DEFAULT_NUM_MODULES,
        help=f"Module count for synthetic workload (default: {DEFAULT_NUM_MODULES})",
    )
    parser.add_argument(
        "--functions-per-module",
        type=int,
        default=DEFAULT_FUNCTIONS_PER_MODULE,
        help=f"Functions per module for synthetic workload (default: {DEFAULT_FUNCTIONS_PER_MODULE})",
    )
    parser.add_argument(
        "--profiles",
        type=str,
        default=None,
        help="Comma-separated subset of profiles to run (default: all 4)",
    )
    parser.add_argument(
        "--warmup",
        type=int,
        default=None,
        help="Warmup iterations per profile (default from config.json)",
    )
    parser.add_argument(
        "--runs",
        type=int,
        default=None,
        help="Measured iterations per profile (minimum 5 unless --allow-short-runs)",
    )
    parser.add_argument(
        "--allow-short-runs",
        action="store_true",
        help="Allow --runs < 5 (intended for unit/smoke tests only)",
    )
    parser.add_argument(
        "--ichor-bin",
        type=Path,
        default=None,
        help="Path to ichor compiler binary (default: target/release/ichor)",
    )
    parser.add_argument(
        "--rustc-bin",
        type=str,
        default="rustc",
        help="Path or command name for rustc (default: rustc)",
    )
    parser.add_argument(
        "--override-cmd",
        action="append",
        default=[],
        help="Override a command template: `<ichor|rustc>.<profile>=<cmd>` (repeatable)",
    )
    parser.add_argument(
        "--output-json",
        type=Path,
        default=None,
        help="Write machine-readable JSON report to this path",
    )
    parser.add_argument(
        "--output-csv",
        type=Path,
        default=None,
        help="Write CSV report to this path (overwrites existing file)",
    )
    parser.add_argument(
        "--append-csv",
        type=Path,
        default=None,
        help="Append time-series rows to this CSV file (creates with header if missing)",
    )
    parser.add_argument(
        "--markdown-summary",
        type=Path,
        default=None,
        help="Write Markdown summary report to this path",
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Path to baseline JSON report for regression comparison",
    )
    parser.add_argument(
        "--warn-threshold-pct",
        type=float,
        default=None,
        help="Regression warning threshold percent (default from config.json)",
    )
    parser.add_argument(
        "--fail-threshold-pct",
        type=float,
        default=None,
        help="Regression failure threshold percent (default from config.json)",
    )
    parser.add_argument(
        "--compare-metric",
        choices=["ichor_ms", "ratio"],
        default=None,
        help="Metric to compare against baseline: `ichor_ms` or `ratio` (ichor/rustc)",
    )
    parser.add_argument(
        "--no-confirm",
        action="store_true",
        help="Disable confirmation re-run when a regression threshold is exceeded",
    )
    parser.add_argument(
        "--fail-on-regression",
        action="store_true",
        help="Exit with non-zero status (2) if any confirmed FAIL regression is detected",
    )
    parser.add_argument(
        "--github-annotations",
        action="store_true",
        help="Emit GitHub Actions ::warning:: and ::error:: annotations on regressions",
    )
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.list_workloads:
        available = [DEFAULT_WORKLOAD_NAME] + discover_custom_workloads()
        for name in available:
            print(name)
        return 0

    cfg = load_config(args.config, cmd_overrides=args.override_cmd)

    warmup_runs = args.warmup if args.warmup is not None else int(cfg["warmup_runs"])
    measured_runs = args.runs if args.runs is not None else int(cfg["measured_runs"])
    if warmup_runs < 0:
        parser.error("--warmup must be >= 0")
    if measured_runs < 1:
        parser.error("--runs must be >= 1")
    if measured_runs < 5 and not args.allow_short_runs:
        parser.error("--runs must be >= 5 (pass --allow-short-runs to override for tests)")

    selected_profiles = PROFILE_ORDER
    if args.profiles:
        requested = [p.strip() for p in args.profiles.split(",") if p.strip()]
        unknown = [p for p in requested if p not in cfg["profiles"]]
        if unknown:
            parser.error(f"Unknown profile(s): {unknown}. Available: {list(cfg['profiles'].keys())}")
        selected_profiles = requested

    ichor_bin = ensure_ichor_binary(args.ichor_bin, repo_root=REPO_ROOT)
    rustc_path = shutil.which(args.rustc_bin)
    if rustc_path is None:
        raise FileNotFoundError(f"Could not find rustc executable: {args.rustc_bin!r}")

    ichor_version = _safe_cmd_output([str(ichor_bin), "--version"])
    rustc_version = _safe_cmd_output([rustc_path, "--version"])
    git_meta = collect_git_metadata(REPO_ROOT)
    hw_meta = collect_hardware_summary()
    rustc_ref_map = cfg.get("rustc_reference", {}).get("median_ms", {})

    with tempfile.TemporaryDirectory(prefix="ichor_compile_speed_") as tmp:
        tmp_path = Path(tmp)
        workload = materialize_workload(
            name=args.workload,
            dest_root=tmp_path / "workloads",
            num_modules=args.modules,
            functions_per_module=args.functions_per_module,
        )

        results: Dict[str, Dict[str, Any]] = {}
        for prof in selected_profiles:
            results[prof] = measure_profile(
                profile_name=prof,
                profile_cfg=cfg["profiles"][prof],
                workload=workload,
                ichor_bin=ichor_bin,
                rustc_bin=rustc_path,
                warmup_runs=warmup_runs,
                measured_runs=measured_runs,
                work_root=tmp_path / "runs",
                rustc_reference_ms=rustc_ref_map.get(prof),
            )

        regression_section: Optional[Dict[str, Any]] = None
        findings: List[RegressionFinding] = []
        if args.baseline is not None:
            baseline_data = json.loads(args.baseline.read_text(encoding="utf-8"))
            reg_cfg = cfg.get("regression", {})
            warn_pct = (
                args.warn_threshold_pct
                if args.warn_threshold_pct is not None
                else float(reg_cfg.get("warn_threshold_pct", 10.0))
            )
            fail_pct = (
                args.fail_threshold_pct
                if args.fail_threshold_pct is not None
                else float(reg_cfg.get("fail_threshold_pct", 25.0))
            )
            compare_metric = args.compare_metric or str(reg_cfg.get("compare_metric", "ichor_ms"))
            confirm_enabled = (not args.no_confirm) and bool(
                reg_cfg.get("confirm_on_regression", True)
            )

            def _confirm_profile(prof_name: str) -> Dict[str, Any]:
                print(
                    f"[confirm] Re-running `{prof_name}` to verify potential regression...",
                    file=sys.stderr,
                )
                return measure_profile(
                    profile_name=prof_name,
                    profile_cfg=cfg["profiles"][prof_name],
                    workload=workload,
                    ichor_bin=ichor_bin,
                    rustc_bin=rustc_path,
                    warmup_runs=warmup_runs,
                    measured_runs=measured_runs,
                    work_root=tmp_path / "confirm_runs",
                    rustc_reference_ms=rustc_ref_map.get(prof_name),
                )

            findings = evaluate_regressions(
                current_results=results,
                baseline_report=baseline_data,
                warn_threshold_pct=warn_pct,
                fail_threshold_pct=fail_pct,
                compare_metric=compare_metric,
                confirm_on_regression=confirm_enabled,
                confirm_runner=_confirm_profile,
            )
            baseline_hw = baseline_data.get("hardware", {})
            baseline_comp = baseline_data.get("compilers", {})
            env_mismatches: List[str] = []
            if (
                baseline_hw.get("cpu_model")
                and hw_meta.get("cpu_model")
                and baseline_hw.get("cpu_model") != hw_meta.get("cpu_model")
            ):
                env_mismatches.append(
                    f"cpu_model ({baseline_hw['cpu_model']} vs {hw_meta['cpu_model']})"
                )
            if (
                baseline_comp.get("rustc_version")
                and rustc_version
                and baseline_comp.get("rustc_version") != rustc_version
            ):
                env_mismatches.append(
                    f"rustc_version ({baseline_comp['rustc_version']} vs {rustc_version})"
                )

            regression_section = {
                "baseline_path": str(args.baseline),
                "baseline_commit_sha": baseline_data.get("git", {}).get("commit_sha", "unknown"),
                "compare_metric": compare_metric,
                "warn_threshold_pct": warn_pct,
                "fail_threshold_pct": fail_pct,
                "confirm_on_regression": confirm_enabled,
                "environment_mismatches": env_mismatches,
                "has_warnings": any(f.status == "WARN" for f in findings),
                "has_failures": any(f.status == "FAIL" for f in findings),
                "findings": [f.to_dict() for f in findings],
            }

    report: Dict[str, Any] = {
        "schema_version": int(cfg.get("schema_version", 1)),
        "timestamp_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git": git_meta,
        "compilers": {
            "ichor_version": ichor_version,
            "rustc_version": rustc_version,
        },
        "hardware": hw_meta,
        "run_config": {
            "config_path": str(args.config),
            "warmup_runs": warmup_runs,
            "measured_runs": measured_runs,
            "profiles": selected_profiles,
            "templates": {
                prof: {
                    "ichor_cmd": cfg["profiles"][prof]["ichor_cmd"],
                    "rustc_cmd": cfg["profiles"][prof]["rustc_cmd"],
                }
                for prof in selected_profiles
            },
        },
        "rustc_reference": cfg.get("rustc_reference", {}),
        "workload": {
            "name": workload.name,
            "num_modules": workload.num_modules,
            "num_functions": workload.num_functions,
            "ichor_loc": workload.ichor_loc,
            "rust_loc": workload.rust_loc,
        },
        "results": results,
    }
    if regression_section is not None:
        report["regression"] = regression_section

    if args.output_json is not None:
        args.output_json.parent.mkdir(parents=True, exist_ok=True)
        args.output_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    if args.output_csv is not None:
        write_csv_report(report, args.output_csv, append=False)

    if args.append_csv is not None:
        write_csv_report(report, args.append_csv, append=True)

    summary_md = format_markdown_summary(report)
    if args.markdown_summary is not None:
        args.markdown_summary.parent.mkdir(parents=True, exist_ok=True)
        args.markdown_summary.write_text(summary_md, encoding="utf-8")

    print(summary_md)

    if args.github_annotations or os.environ.get("GITHUB_ACTIONS") == "true":
        emit_github_annotations(findings)

    if args.fail_on_regression and any(f.status == "FAIL" for f in findings):
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
