#!/usr/bin/env python3
"""Manifest-driven ABBA benchmark runner with mandatory SHA-256/CRC-32 parity gate.

Features:
  - Declarative suite discovery & schema validation from bench/manifest.json
  - Offline deterministic dataset generation (fixed seeds, SHA-256 verified)
  - Warmup rounds + ABBA alternating execution order (A, B, B, A blocks)
  - Linux CPU core pinning via `taskset -c <core>` with graceful warning fallback on non-Linux
  - Mandatory SHA-256 / CRC-32 output parity gate (non-zero exit & no passing report on failure)
  - Toolchain version locking & hardware/kernel/toolchain metadata in JSON reports
  - Statistical analysis: median, p95, 95% bootstrap CI, speedup ratio, winner, regression gate
  - Explicit support for `pending` and `skipped` suites/targets
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

# Ensure repo root is importable when invoked as `python3 bench/runner.py`
_REPO_ROOT = Path(__file__).resolve().parent.parent
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from bench.binary_meta import (
    evaluate_comparison_conditions,
    inspect_binary,
    normalize_binary_strip,
)
from bench.blood_release import ensure_blood_binary
from bench.datasets import ensure_dataset
from bench.parity import ParityGateError, ParityResult, verify_parity
from bench.schema import SchemaValidationError, load_and_validate_manifest
from bench.stats import (
    compare_against_competitor,
    evaluate_regression_gate,
    summarize_samples,
)


def generate_abba_schedule(blocks: int) -> List[str]:
    """Return an ABBA alternating schedule of length 4 * blocks."""
    if blocks < 1:
        raise ValueError("blocks must be >= 1")
    schedule: List[str] = []
    for _ in range(blocks):
        schedule.extend(("A", "B", "B", "A"))
    return schedule


def build_pinned_command(
    cmd: Sequence[str],
    cpu_core: Optional[int],
    platform_name: Optional[str] = None,
    taskset_path: Optional[str] = None,
) -> Tuple[List[str], bool, Optional[str]]:
    """Wrap command with `taskset -c <core>` on Linux; warn and fall back elsewhere."""
    cmd_list = [str(c) for c in cmd]
    if cpu_core is None:
        return cmd_list, False, None

    plat = sys.platform if platform_name is None else platform_name
    if not plat.startswith("linux"):
        return (
            cmd_list,
            False,
            f"CPU pinning via taskset and full ABBA isolation are only supported on Linux "
            f"(detected platform: {plat}); falling back without taskset.",
        )

    ts_bin = shutil.which("taskset") if taskset_path is None else taskset_path
    if not ts_bin:
        return (
            cmd_list,
            False,
            "taskset binary not found in PATH; falling back without CPU pinning.",
        )

    return [ts_bin, "-c", str(cpu_core), *cmd_list], True, None


def detect_binary(explicit: Optional[str], env_var: Optional[str], default_names: Sequence[str]) -> Optional[str]:
    """Locate a compiler binary via explicit CLI path, env var, or default candidates."""
    if explicit:
        p = Path(explicit)
        if p.is_file() and os.access(str(p), os.X_OK):
            return str(p.resolve())
        found = shutil.which(explicit)
        return found
    if env_var and os.environ.get(env_var):
        val = os.environ[env_var]
        p = Path(val)
        if p.is_file() and os.access(str(p), os.X_OK):
            return str(p.resolve())
        found = shutil.which(val)
        if found:
            return found
    for cand in default_names:
        p = Path(cand).expanduser()
        if p.is_file() and os.access(str(p), os.X_OK):
            return str(p.resolve())
        found = shutil.which(cand)
        if found:
            return found
    return None


def _version_matches(detected: str, expected: str) -> bool:
    """Return True if detected matches expected exactly or at a version boundary."""
    if not expected:
        return False
    if detected == expected:
        return True
    return detected.startswith(expected) and detected[len(expected)] in (".", "-", "+")


def inspect_toolchains(
    tc_lock: Dict[str, Any],
    bins: Dict[str, Optional[str]],
    resolved_versions: Optional[Dict[str, Optional[str]]] = None,
) -> Tuple[Dict[str, Any], List[str]]:
    """Detect toolchain versions and compare against bench/toolchains.json locks."""
    results: Dict[str, Any] = {}
    strict_failures: List[str] = []

    for name, cfg in tc_lock.get("toolchains", {}).items():
        bin_path = bins.get(name)
        locked = cfg["locked_version"]
        resolved_target = (resolved_versions or {}).get(name)
        expected_version = resolved_target or locked
        enforcement = cfg.get("enforcement", "warn")
        entry: Dict[str, Any] = {
            "binary": bin_path,
            "available": bin_path is not None,
            "locked_version": locked,
            "resolved_version": resolved_target,
            "release_policy": cfg.get("release_policy", "locked"),
            "detected_version": None,
            "raw_version": None,
            "lock_matched": False,
            "enforcement": enforcement,
        }
        if bin_path is not None:
            fmt_vars = {
                "ichor_bin": bins.get("ichor") or "",
                "rustc_bin": bins.get("rust") or "",
                "blood_bin": bins.get("blood") or "",
            }
            cmd = [arg.format(**fmt_vars) for arg in cfg["version_cmd"]]
            try:
                proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
                raw = (proc.stdout.strip() or proc.stderr.strip()).splitlines()
                first_line = raw[0] if raw else ""
                entry["raw_version"] = first_line
                m = re.search(cfg["version_regex"], first_line)
                if m:
                    detected = m.group(1)
                    entry["detected_version"] = detected
                    entry["lock_matched"] = _version_matches(detected, expected_version)
            except Exception as exc:
                entry["raw_version"] = f"error: {exc}"

        if entry["available"] and not entry["lock_matched"] and enforcement == "strict":
            strict_failures.append(
                f"{name}: locked={expected_version}, detected={entry['detected_version']}"
            )
        results[name] = entry

    return results, strict_failures


def collect_hardware_metadata() -> Dict[str, Any]:
    """Collect hardware, OS, and kernel metadata for the JSON report."""
    cpu_model = platform.processor() or "unknown"
    mem_total_kb: Optional[int] = None

    if sys.platform.startswith("linux"):
        cpuinfo = Path("/proc/cpuinfo")
        if cpuinfo.is_file():
            for line in cpuinfo.read_text(encoding="utf-8", errors="ignore").splitlines():
                if line.lower().startswith("model name"):
                    parts = line.split(":", 1)
                    if len(parts) == 2 and parts[1].strip():
                        cpu_model = parts[1].strip()
                        break
        meminfo = Path("/proc/meminfo")
        if meminfo.is_file():
            for line in meminfo.read_text(encoding="utf-8", errors="ignore").splitlines():
                if line.startswith("MemTotal:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        mem_total_kb = int(parts[1])
                        break

    return {
        "os": platform.system(),
        "platform": platform.platform(),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "memory_total_kb": mem_total_kb,
        "python_version": platform.python_version(),
    }


def _format_cmd(template: Sequence[str], ctx: Dict[str, str]) -> List[str]:
    return [arg.format(**ctx) for arg in template]


def _run_once(
    cmd: Sequence[str],
    cwd: Path,
) -> Tuple[float, int, bytes, bytes]:
    t0 = time.perf_counter_ns()
    proc = subprocess.run(cmd, cwd=str(cwd), capture_output=True)
    wall_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
    return wall_ms, proc.returncode, proc.stdout, proc.stderr


def _build_target(
    suite_id: str,
    target_name: str,
    target_cfg: Dict[str, Any],
    ctx: Dict[str, str],
    repo_root: Path,
) -> Tuple[Path, List[str]]:
    if target_name == "blood":
        stage_dir = Path(ctx["build_dir"]) / "blood_stage"
        pkg_dir = stage_dir / "pkg"
        db_dir = stage_dir / "db"
        cache_dir = stage_dir / "cache"
        pkg_dir.mkdir(parents=True, exist_ok=True)
        cache_dir.mkdir(parents=True, exist_ok=True)
        (pkg_dir / "package.blood").write_text(
            'Package {\n    name: "bench"\n    version: "0.1.0"\n    entry: "bench.main"\n}\n',
            encoding="utf-8",
        )
        shutil.copy2(ctx["source"], pkg_dir / "main.blood")
        build_cmd = [
            ctx["blood_bin"],
            "--db",
            str(db_dir),
            "build",
            "--release",
            "-o",
            ctx["bin"],
        ]
        env = dict(os.environ)
        env["BLOOD_TOOLCHAIN_AUTO"] = "0"
        env["BLOOD_CACHE_DIR"] = str(cache_dir)
        proc = subprocess.run(
            build_cmd, cwd=str(pkg_dir), env=env, capture_output=True, text=True
        )
        shutil.rmtree(stage_dir, ignore_errors=True)
    else:
        build_cmd = _format_cmd(target_cfg["build_cmd"], ctx)
        proc = subprocess.run(
            build_cmd, cwd=str(repo_root), capture_output=True, text=True
        )
    if proc.returncode != 0:
        raise RuntimeError(
            f"Build failed for {suite_id}/{target_name}: cmd={build_cmd}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    bin_path = Path(ctx["bin"])
    if not bin_path.is_file():
        raise RuntimeError(
            f"Build succeeded for {suite_id}/{target_name} but binary not found at {bin_path}"
        )
    return bin_path, build_cmd


def _load_baseline_metrics(
    baseline_path: Optional[Path],
) -> Tuple[Dict[str, float], Dict[str, float], Optional[str]]:
    if baseline_path is None:
        return {}, {}, None
    data = json.loads(baseline_path.read_text(encoding="utf-8"))
    hardware = data.get("hardware")
    baseline_cpu_model: Optional[str] = None
    if isinstance(hardware, dict):
        raw_cpu = hardware.get("cpu_model")
        if isinstance(raw_cpu, str) and raw_cpu.strip():
            baseline_cpu_model = raw_cpu.strip()
    medians: Dict[str, float] = {}
    rust_ratios: Dict[str, float] = {}
    for s in data.get("suites", []):
        sid = s.get("id")
        if not sid:
            continue
        ichor_stats = (s.get("targets") or {}).get("ichor", {}).get("runtime")
        if isinstance(ichor_stats, dict) and "median_ms" in ichor_stats:
            medians[sid] = float(ichor_stats["median_ms"])
        for comp in s.get("comparisons", []):
            if comp.get("competitor") == "rust":
                im = float(comp.get("ichor_median_ms", 0.0))
                rm = float(comp.get("competitor_median_ms", 0.0))
                if im > 0.0 and rm > 0.0:
                    rust_ratios[sid] = im / rm
                    break
    return medians, rust_ratios, baseline_cpu_model


def render_markdown_report(report: Dict[str, Any]) -> str:
    """Render a Markdown summary table with statistical rigor and binary metadata."""
    cfg = report.get("config") or {}
    sessions = cfg.get("sessions", 1)
    samples_per_target = int(cfg.get("abba_blocks", 0)) * 2 * int(sessions)
    lines = [
        "# Ichor Manifest ABBA Benchmark Report",
        "",
        f"- **Timestamp (UTC)**: `{report['timestamp_utc']}`",
        f"- **Platform / Kernel**: `{report['hardware']['platform']}` (kernel `{report['hardware']['kernel']}`)",
        f"- **CPU**: `{report['hardware']['cpu_model']}` ({report['hardware']['cpu_count']} cores)",
        f"- **CPU Pinning**: `taskset_used={report['cpu_pinning']['taskset_used']}`, `core={report['cpu_pinning']['requested_core']}`",
        f"- **Sampling**: warmup `{cfg.get('warmup_iters')}`, ABBA blocks `{cfg.get('abba_blocks')}` × sessions `{sessions}` (`{samples_per_target}` samples/target, strip-normalized: `{cfg.get('normalize_strip', True)}`)",
        "",
        "| Suite | Domain | Status | Parity | Ichor ms (med / mean ± sd [IQR]) | Competitor | Comp ms (med / mean ± sd [IQR]) | Speedup [95% CI] | Winner | Flags | Regression Gate |",
        "|---|---|---|---|---:|---|---:|---|---|---|---|",
    ]
    for s in report["suites"]:
        sid = s["id"]
        dom = s["domain"]
        st = s["status"]
        if st != "ready":
            lines.append(
                f"| `{sid}` | `{dom}` | `{st}` | - | - | - | - | - | - | - | - |"
            )
            continue
        parity_str = f"{s['parity']['method']}: PASS"
        ich_rt = s["targets"]["ichor"]["runtime"]
        ich_cell = (
            f"{ich_rt['median_ms']:.2f} / {ich_rt['mean_ms']:.2f} ± "
            f"{ich_rt.get('stddev_ms', 0.0):.2f} [{ich_rt['iqr_ms']:.2f}]"
        )
        reg_status = s["regression_gate"]["status"]
        conds = s.get("comparison_conditions") or {}
        bin_flag = [] if conds.get("apples_to_apples", True) else ["BIN-MISMATCH"]
        comps = s.get("comparisons", [])
        if not comps:
            flags_str = ",".join(bin_flag) if bin_flag else "ok"
            lines.append(
                f"| `{sid}` | `{dom}` | `ready` | {parity_str} | {ich_cell} | - | - | - | - | {flags_str} | `{reg_status}` |"
            )
        else:
            for c in comps:
                ci = c["speedup_ci95"]
                comp_t = s["targets"].get(c["competitor"], {})
                comp_rt = comp_t.get("runtime") or {}
                comp_cell = (
                    f"{comp_rt.get('median_ms', c['competitor_median_ms']):.2f} / "
                    f"{comp_rt.get('mean_ms', c['competitor_median_ms']):.2f} ± "
                    f"{comp_rt.get('stddev_ms', 0.0):.2f} [{comp_rt.get('iqr_ms', 0.0):.2f}]"
                )
                row_flags = list(c.get("flags", [])) + bin_flag
                flags_str = ",".join(row_flags) if row_flags else "ok"
                lines.append(
                    f"| `{sid}` | `{dom}` | `ready` | {parity_str} | {ich_cell} | "
                    f"`{c['competitor']}` | {comp_cell} | "
                    f"**{c['speedup_ratio']:.2f}x** [{ci[0]:.2f}x, {ci[1]:.2f}x] | "
                    f"`{c['winner']}` | {flags_str} | `{reg_status}` |"
                )
    summary = report.get("summary") or {}
    gm_rust = summary.get("geomean_ichor_vs_rust")
    gm_blood = summary.get("geomean_ichor_vs_blood")
    if gm_rust is not None or gm_blood is not None:
        rust_str = f"{gm_rust:.4f}x" if gm_rust is not None else "n/a"
        blood_str = f"{gm_blood:.4f}x" if gm_blood is not None else "n/a"
        lines.append("")
        lines.append(
            f"**Domain Geometric Mean Ratios** (`< 1.000x` = Ichor faster): "
            f"Ichor/Rust = **{rust_str}** | Ichor/Blood = **{blood_str}**"
        )
    lines.append(
        f"**Statistical Rigor & Binary Fairness**: "
        f"high-variance `{summary.get('suites_high_variance', 0)}/{summary.get('suites_ready', 0)}`, "
        f"inconclusive vs Rust `{summary.get('suites_inconclusive_vs_rust', 0)}/{summary.get('suites_ready', 0)}`, "
        f"apples-to-apples `{summary.get('suites_apples_to_apples', 0)}/{summary.get('suites_ready', 0)}`"
    )

    # Binary metadata & comparison conditions transparency table
    bin_rows: List[str] = []
    for s in report["suites"]:
        if s.get("status") != "ready":
            continue
        conds = s.get("comparison_conditions") or {}
        parity_label = (
            "MATCH"
            if conds.get("apples_to_apples", True)
            else f"MISMATCH ({'; '.join(conds.get('mismatches', []))})"
        )
        for t_name, t_data in (s.get("targets") or {}).items():
            bm = t_data.get("binary_metadata")
            if not isinstance(bm, dict):
                continue
            libs = ", ".join(bm.get("shared_libraries") or []) or "none"
            stripped = (
                "yes" if bm.get("stripped") is True else ("no" if bm.get("stripped") is False else "n/a")
            )
            dbg = (
                "yes"
                if bm.get("has_debug_info") is True
                else ("no" if bm.get("has_debug_info") is False else "n/a")
            )
            bin_rows.append(
                f"| `{s['id']}` | `{t_name}` | `{bm.get('optimization_level', 'unknown')}` | "
                f"`{bm.get('format', 'unknown')}` | `{bm.get('linking', 'unknown')}` | "
                f"{stripped} | {dbg} | {bm.get('size_bytes', 0)} | `{libs}` | {parity_label} |"
            )
    if bin_rows:
        lines.extend(
            [
                "",
                "## Binary Metadata & Apples-to-Apples Comparison Conditions",
                "",
                "| Suite | Target | Opt | Format | Linking | Stripped | Debug Info | Size (B) | Shared Libs | Parity |",
                "|---|---|---|---|---|---:|---:|---:|---|---|",
                *bin_rows,
            ]
        )
    return "\n".join(lines) + "\n"


def run_benchmark_manifest(
    manifest_path: Path,
    repo_root: Optional[Path] = None,
    suite_filter: Optional[Sequence[str]] = None,
    domain_filter: Optional[Sequence[str]] = None,
    competitors: Sequence[str] = ("rust", "blood"),
    warmup_iters: Optional[int] = None,
    abba_blocks: Optional[int] = None,
    sessions: Optional[int] = None,
    cpu_core: Optional[int] = None,
    disable_taskset: bool = False,
    ichor_bin: Optional[str] = None,
    rustc_bin: Optional[str] = None,
    blood_bin: Optional[str] = None,
    blood_version: Optional[str] = None,
    auto_fetch_blood: Optional[bool] = None,
    require_blood: bool = False,
    strict_toolchains: bool = False,
    normalize_strip: bool = True,
    strict_binary_parity: bool = False,
    baseline_path: Optional[Path] = None,
    noise_margin_pct: float = 0.0,
    bootstrap_resamples: Optional[int] = None,
    bootstrap_seed: Optional[int] = None,
    platform_override: Optional[str] = None,
    taskset_override: Optional[str] = None,
) -> Tuple[Dict[str, Any], int]:
    """Execute the manifest-driven ABBA benchmark suite and return (report_dict, exit_code)."""
    root = repo_root if repo_root is not None else manifest_path.resolve().parent.parent
    manifest, tc_lock = load_and_validate_manifest(
        manifest_path, repo_root=root, check_files_exist=True
    )

    defaults = manifest["runner_defaults"]
    eff_warmup = defaults["warmup_iters"] if warmup_iters is None else warmup_iters
    eff_blocks = defaults["abba_blocks"] if abba_blocks is None else abba_blocks
    eff_sessions = int(defaults.get("sessions", 1)) if sessions is None else int(sessions)
    if eff_sessions < 1:
        raise ValueError("sessions must be >= 1")
    eff_core = None if disable_taskset else (defaults["cpu_core"] if cpu_core is None else cpu_core)
    eff_resamples = (
        defaults["bootstrap_resamples"]
        if bootstrap_resamples is None
        else bootstrap_resamples
    )
    eff_seed = defaults["bootstrap_seed"] if bootstrap_seed is None else bootstrap_seed

    blood_res_version: Optional[str] = None
    blood_detected_bin: Optional[str] = None
    if "blood" in competitors or blood_bin is not None or require_blood:
        tc_path = root / manifest["toolchain_lock_file"]
        blood_res = ensure_blood_binary(
            blood_bin,
            requested_version=blood_version,
            auto_fetch=auto_fetch_blood,
            toolchains_path=tc_path,
        )
        if blood_res.warning:
            print(f"WARNING: {blood_res.warning}", file=sys.stderr)
        blood_detected_bin = str(blood_res.binary) if blood_res.binary is not None else None
        blood_res_version = blood_res.version
    else:
        blood_detected_bin = detect_binary(blood_bin, "BLOOD_BIN", ["blood", "~/.blood/bin/blood"])

    bins = {
        "ichor": detect_binary(
            ichor_bin,
            "ICHOR_BIN",
            [str(root / "target" / "release" / "ichor"), str(root / "target" / "debug" / "ichor"), "ichor"],
        ),
        "rust": detect_binary(rustc_bin, "RUSTC_BIN", ["rustc"]),
        "blood": blood_detected_bin,
    }

    if bins["ichor"] is None:
        raise RuntimeError(
            "Ichor binary not found. Build it first with `cargo build --release -p ichor-cli` "
            "or pass --ichor-bin."
        )
    if "rust" in competitors and bins["rust"] is None:
        raise RuntimeError("rustc not found in PATH; pass --rustc-bin or exclude rust.")
    if require_blood and bins["blood"] is None:
        raise RuntimeError("blood binary not found and --require-blood was specified.")

    toolchain_report, strict_failures = inspect_toolchains(
        tc_lock,
        bins,
        resolved_versions={"blood": blood_res_version} if blood_res_version else None,
    )
    if strict_toolchains:
        for name, info in toolchain_report.items():
            if info["available"] and not info["lock_matched"]:
                expected = info.get("resolved_version") or info["locked_version"]
                msg = f"{name}: locked={expected}, detected={info['detected_version']}"
                if msg not in strict_failures:
                    strict_failures.append(msg)
    if strict_failures:
        raise RuntimeError(
            "Toolchain version lock mismatch:\n  - " + "\n  - ".join(strict_failures)
        )

    # Probe taskset pinning once for global report metadata
    _, taskset_used, pin_warning = build_pinned_command(
        ["true"],
        eff_core,
        platform_name=platform_override,
        taskset_path=taskset_override,
    )
    warnings: List[str] = []
    if pin_warning:
        warnings.append(pin_warning)
        print(f"WARNING: {pin_warning}", file=sys.stderr)

    hardware_info = collect_hardware_metadata()
    baseline_medians, baseline_rust_ratios, baseline_cpu_model = _load_baseline_metrics(
        baseline_path
    )
    current_cpu_model = str(hardware_info.get("cpu_model") or "").strip()
    hardware_mismatch = bool(
        baseline_cpu_model
        and current_cpu_model
        and baseline_cpu_model.lower() != "unknown"
        and current_cpu_model.lower() != "unknown"
        and baseline_cpu_model != current_cpu_model
    )
    if hardware_mismatch:
        print(
            f"WARNING: Baseline CPU ({baseline_cpu_model}) differs from current CPU "
            f"({current_cpu_model}); enabling cross-architecture regression gate fallback.",
            file=sys.stderr,
        )
    selected_suites = list(manifest["suites"])
    if suite_filter:
        wanted = set(suite_filter)
        selected_suites = [s for s in selected_suites if s["id"] in wanted]
    if domain_filter:
        wanted_doms = set(domain_filter)
        selected_suites = [s for s in selected_suites if s["domain"] in wanted_doms]

    abba_schedule = generate_abba_schedule(eff_blocks)
    suite_reports: List[Dict[str, Any]] = []
    any_regression_failed = False

    with tempfile.TemporaryDirectory(prefix="ichor_bench_") as tmp_dir:
        tmp_root = Path(tmp_dir)

        for suite in selected_suites:
            sid = suite["id"]
            status = suite["status"]
            ds_id = suite["dataset_id"]
            ds_cfg = manifest["datasets"][ds_id]

            if status in ("pending", "skipped"):
                suite_reports.append(
                    {
                        "id": sid,
                        "name": suite["name"],
                        "domain": suite["domain"],
                        "status": status,
                        "status_reason": suite.get("status_reason"),
                        "dataset_id": ds_id,
                        "targets": {
                            t: {"status": cfg["status"], "source": cfg["source"]}
                            for t, cfg in suite["targets"].items()
                        },
                    }
                )
                continue

            # Ensure deterministic offline dataset exists and matches expected SHA-256
            ds_path, ds_sha = ensure_dataset(ds_id, ds_cfg, root)

            parity_cfg = suite["parity"]
            parity_method = parity_cfg["method"]
            parity_source = parity_cfg["source"]
            parity_expected = parity_cfg["expected"]
            parity_file_rel = parity_cfg.get("output_file")

            # Determine active targets for this suite
            targets_cfg = suite["targets"]
            ichor_cfg = targets_cfg["ichor"]
            if ichor_cfg["status"] != "ready":
                suite_reports.append(
                    {
                        "id": sid,
                        "name": suite["name"],
                        "domain": suite["domain"],
                        "status": ichor_cfg["status"],
                        "status_reason": f"ichor target status is {ichor_cfg['status']}",
                        "dataset_id": ds_id,
                    }
                )
                continue

            active_competitors: List[str] = []
            skipped_targets: Dict[str, str] = {}
            for comp in competitors:
                if comp not in targets_cfg:
                    continue
                c_cfg = targets_cfg[comp]
                if c_cfg["status"] != "ready":
                    skipped_targets[comp] = f"target status is {c_cfg['status']}"
                elif bins.get(comp) is None:
                    skipped_targets[comp] = f"{comp} binary unavailable"
                else:
                    active_competitors.append(comp)

            # Build all active targets (ichor + active competitors)
            built_run_cmds: Dict[str, List[str]] = {}
            built_out_files: Dict[str, Optional[Path]] = {}
            built_missing_ds_cmds: Dict[str, Optional[List[str]]] = {}
            target_binary_meta: Dict[str, Dict[str, Any]] = {}
            target_binary_meta_objs: Dict[str, Any] = {}
            for t_name in ["ichor", *active_competitors]:
                t_cfg = targets_cfg[t_name]
                t_dir = tmp_root / sid / t_name
                t_dir.mkdir(parents=True, exist_ok=True)
                bin_path = t_dir / f"{sid}_{t_name}"
                ctx = {
                    "root": str(root),
                    "ichor_bin": bins["ichor"] or "",
                    "rustc_bin": bins["rust"] or "",
                    "blood_bin": bins["blood"] or "",
                    "source": str(root / t_cfg["source"]),
                    "bin": str(bin_path),
                    "dataset": str(ds_path),
                    "build_dir": str(t_dir),
                }
                built_bin, used_build_cmd = _build_target(sid, t_name, t_cfg, ctx, root)
                strip_ok = False
                if normalize_strip:
                    strip_ok = normalize_binary_strip(built_bin)
                meta_obj = inspect_binary(
                    built_bin,
                    t_name,
                    used_build_cmd,
                    normalized_strip=strip_ok,
                )
                target_binary_meta_objs[t_name] = meta_obj
                target_binary_meta[t_name] = meta_obj.to_dict()
                raw_run_cmd = _format_cmd(t_cfg["run_cmd"], ctx)
                pinned_cmd, _, _ = build_pinned_command(
                    raw_run_cmd,
                    eff_core,
                    platform_name=platform_override,
                    taskset_path=taskset_override,
                )
                built_run_cmds[t_name] = pinned_cmd
                built_out_files[t_name] = (
                    (t_dir / parity_file_rel) if parity_file_rel else None
                )
                if any("{dataset}" in arg for arg in t_cfg["run_cmd"]):
                    missing_ctx = dict(ctx)
                    missing_ctx["dataset"] = str(t_dir / "__nonexistent_dataset__.dat")
                    built_missing_ds_cmds[t_name] = _format_cmd(
                        t_cfg["run_cmd"], missing_ctx
                    )
                else:
                    built_missing_ds_cmds[t_name] = None

            comparison_conditions = evaluate_comparison_conditions(
                target_binary_meta_objs
            ).to_dict()
            if strict_binary_parity and not comparison_conditions["apples_to_apples"]:
                raise RuntimeError(
                    f"Binary comparison condition mismatch on suite '{sid}': "
                    + "; ".join(comparison_conditions["mismatches"])
                )

            def _verify_dataset_dependency(target_name: str) -> None:
                probe_cmd = built_missing_ds_cmds.get(target_name)
                if probe_cmd is None:
                    return
                run_cwd = tmp_root / sid / target_name
                _, probe_rc, _, _ = _run_once(probe_cmd, cwd=run_cwd)
                if probe_rc == 0:
                    raise ParityGateError(
                        suite_id=sid,
                        target=target_name,
                        method=parity_method,
                        expected="non-zero exit on missing dataset",
                        actual="0",
                        reason="target exited 0 with non-existent dataset path (possible hardcoded LCG bypass)",
                    )

            def _exec_and_gate(target_name: str) -> Tuple[float, ParityResult]:
                out_f = built_out_files[target_name]
                if out_f is not None and out_f.exists():
                    out_f.unlink()
                run_cwd = (
                    out_f.parent if out_f is not None else (tmp_root / sid / target_name)
                )
                wall_ms, rc, stdout_b, _stderr_b = _run_once(
                    built_run_cmds[target_name], cwd=run_cwd
                )
                p_res = verify_parity(
                    suite_id=sid,
                    target=target_name,
                    method=parity_method,
                    source=parity_source,
                    expected_digest=parity_expected,
                    returncode=rc,
                    stdout_bytes=stdout_b,
                    output_file=out_f,
                )
                return wall_ms, p_res

            # Mandatory pre-timing dataset-dependency & parity gate on every active target
            parity_results: Dict[str, Dict[str, Any]] = {}
            for t_name in ["ichor", *active_competitors]:
                _verify_dataset_dependency(t_name)
                _, p_res = _exec_and_gate(t_name)
                parity_results[t_name] = p_res.to_dict()

            # Execute warmup + ABBA blocks across independent sessions
            target_samples: Dict[str, List[float]] = {"ichor": []}
            target_session_medians: Dict[str, List[float]] = {"ichor": []}
            comparisons: List[Dict[str, Any]] = []
            abba_runs: Dict[str, List[str]] = {}

            if not active_competitors:
                for _sess in range(eff_sessions):
                    for _ in range(eff_warmup):
                        _exec_and_gate("ichor")
                    sess_samples: List[float] = []
                    for _ in range(eff_blocks * 2):
                        ms, _ = _exec_and_gate("ichor")
                        sess_samples.append(ms)
                    target_samples["ichor"].extend(sess_samples)
                    target_session_medians["ichor"].append(
                        round(sorted(sess_samples)[len(sess_samples) // 2], 4)
                    )
            else:
                for comp in active_competitors:
                    pair_a: List[float] = []
                    pair_b: List[float] = []
                    comp_sess_meds_a: List[float] = []
                    comp_sess_meds_b: List[float] = []
                    executed_seq: List[str] = []
                    for _sess in range(eff_sessions):
                        # Warmup alternating A, B per session
                        for _ in range(eff_warmup):
                            _exec_and_gate("ichor")
                            _exec_and_gate(comp)

                        sess_a: List[float] = []
                        sess_b: List[float] = []
                        for slot in abba_schedule:
                            if slot == "A":
                                ms, _ = _exec_and_gate("ichor")
                                sess_a.append(ms)
                                executed_seq.append("ichor")
                            else:
                                ms, _ = _exec_and_gate(comp)
                                sess_b.append(ms)
                                executed_seq.append(comp)
                        pair_a.extend(sess_a)
                        pair_b.extend(sess_b)
                        comp_sess_meds_a.append(
                            round(sorted(sess_a)[len(sess_a) // 2], 4)
                        )
                        comp_sess_meds_b.append(
                            round(sorted(sess_b)[len(sess_b) // 2], 4)
                        )

                    target_samples["ichor"].extend(pair_a)
                    target_session_medians["ichor"].extend(comp_sess_meds_a)
                    target_samples[comp] = pair_b
                    target_session_medians[comp] = comp_sess_meds_b
                    abba_runs[comp] = executed_seq
                    comp_res = compare_against_competitor(
                        ichor_samples=pair_a,
                        competitor_samples=pair_b,
                        competitor_name=comp,
                        resamples=eff_resamples,
                        seed=eff_seed,
                    )
                    comparisons.append(comp_res.to_dict())

            # Summaries per target
            target_summaries: Dict[str, Any] = {}
            for t_name, samples in target_samples.items():
                summary = summarize_samples(
                    samples, resamples=eff_resamples, seed=eff_seed
                )
                target_summaries[t_name] = {
                    "status": "ready",
                    "source": targets_cfg[t_name]["source"],
                    "runtime": summary.to_dict(),
                    "session_medians_ms": target_session_medians.get(t_name, []),
                    "samples_ms": [round(x, 4) for x in samples],
                    "parity": parity_results[t_name],
                    "binary_metadata": target_binary_meta.get(t_name),
                }
            for t_name, reason in skipped_targets.items():
                target_summaries[t_name] = {
                    "status": "skipped",
                    "reason": reason,
                    "source": targets_cfg[t_name]["source"],
                }

            ichor_median = target_summaries["ichor"]["runtime"]["median_ms"]
            cur_rust_ratio: Optional[float] = None
            for comp in comparisons:
                if comp.get("competitor") == "rust":
                    im = float(comp.get("ichor_median_ms", 0.0))
                    rm = float(comp.get("competitor_median_ms", 0.0))
                    if im > 0.0 and rm > 0.0:
                        cur_rust_ratio = im / rm
                        break
            reg_gate = evaluate_regression_gate(
                ichor_median_ms=ichor_median,
                max_regression_pct=float(suite["max_regression_pct"]),
                baseline_median_ms=baseline_medians.get(sid),
                noise_margin_pct=noise_margin_pct,
                ichor_vs_rust_ratio=cur_rust_ratio,
                baseline_ichor_vs_rust_ratio=baseline_rust_ratios.get(sid),
                hardware_mismatch=hardware_mismatch,
            )
            if not reg_gate["passed"]:
                any_regression_failed = True

            suite_reports.append(
                {
                    "id": sid,
                    "name": suite["name"],
                    "domain": suite["domain"],
                    "status": "ready",
                    "dataset": {
                        "id": ds_id,
                        "path": str(ds_path.relative_to(root)),
                        "seed": ds_cfg["seed"],
                        "sha256": ds_sha,
                    },
                    "parity": {
                        "method": parity_method,
                        "source": parity_source,
                        "expected_digest": parity_expected,
                        "all_passed": True,
                    },
                    "abba_schedule": abba_schedule,
                    "abba_sequences": abba_runs,
                    "comparison_conditions": comparison_conditions,
                    "targets": target_summaries,
                    "comparisons": comparisons,
                    "regression_gate": reg_gate,
                }
            )

    def _geomean(vals: List[float]) -> Optional[float]:
        if not vals:
            return None
        return round(math.exp(sum(math.log(v) for v in vals) / len(vals)), 6)

    rust_ratios: List[float] = []
    blood_ratios: List[float] = []
    ready_count = 0
    high_var_count = 0
    inconclusive_rust_count = 0
    apples_to_apples_count = 0
    for sr in suite_reports:
        if sr.get("status") != "ready":
            continue
        ready_count += 1
        if (sr.get("comparison_conditions") or {}).get("apples_to_apples", False):
            apples_to_apples_count += 1
        any_hv = any(
            bool((td.get("runtime") or {}).get("high_variance", False))
            for td in (sr.get("targets") or {}).values()
            if isinstance(td, dict)
        )
        if any_hv:
            high_var_count += 1
        for comp in sr.get("comparisons", []):
            ichor_m = float(comp.get("ichor_median_ms", 0.0))
            comp_m = float(comp.get("competitor_median_ms", 0.0))
            if ichor_m > 0.0 and comp_m > 0.0:
                ratio = ichor_m / comp_m
                if comp.get("competitor") == "rust":
                    rust_ratios.append(ratio)
                    if comp.get("inconclusive"):
                        inconclusive_rust_count += 1
                elif comp.get("competitor") == "blood":
                    blood_ratios.append(ratio)

    report = {
        "schema_version": manifest["schema_version"],
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "manifest_path": str(manifest_path),
        "hardware": hardware_info,
        "cpu_pinning": {
            "requested_core": eff_core,
            "taskset_used": taskset_used,
            "warnings": warnings,
        },
        "config": {
            "warmup_iters": eff_warmup,
            "abba_blocks": eff_blocks,
            "sessions": eff_sessions,
            "normalize_strip": normalize_strip,
            "strict_binary_parity": strict_binary_parity,
            "bootstrap_resamples": eff_resamples,
            "bootstrap_seed": eff_seed,
            "competitors": list(competitors),
        },
        "toolchains": toolchain_report,
        "suites": suite_reports,
        "summary": {
            "suites_ready": ready_count,
            "suites_high_variance": high_var_count,
            "suites_inconclusive_vs_rust": inconclusive_rust_count,
            "suites_apples_to_apples": apples_to_apples_count,
            "geomean_ichor_vs_rust": _geomean(rust_ratios),
            "geomean_ichor_vs_blood": _geomean(blood_ratios),
        },
        "overall_regression_passed": not any_regression_failed,
    }

    exit_code = 3 if any_regression_failed else 0
    return report, exit_code


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Manifest-driven ABBA benchmark runner with SHA-256/CRC-32 parity gate"
    )
    parser.add_argument(
        "--manifest",
        type=Path,
        default=Path(__file__).resolve().parent / "manifest.json",
        help="Path to bench/manifest.json",
    )
    parser.add_argument("--suite", action="append", help="Filter by suite ID (repeatable)")
    parser.add_argument("--domain", action="append", help="Filter by domain (repeatable)")
    parser.add_argument(
        "--competitors",
        default="rust,blood",
        help="Comma-separated competitor targets (default: rust,blood)",
    )
    parser.add_argument("--warmup", type=int, default=None, help="Warmup iterations per session")
    parser.add_argument("--blocks", type=int, default=None, help="Number of ABBA blocks per session")
    parser.add_argument("--sessions", type=int, default=None, help="Number of independent benchmark sessions")
    parser.add_argument(
        "--no-normalize-strip",
        action="store_true",
        help="Disable strip normalization of compiled binaries before inspection/timing",
    )
    parser.add_argument(
        "--strict-binary-parity",
        action="store_true",
        help="Fail if compared binaries violate apples-to-apples build conditions",
    )
    parser.add_argument("--cpu-core", type=int, default=None, help="CPU core for taskset -c")
    parser.add_argument("--no-taskset", action="store_true", help="Disable taskset pinning")
    parser.add_argument("--ichor-bin", default=None, help="Path to ichor binary")
    parser.add_argument("--rustc-bin", default=None, help="Path to rustc binary")
    parser.add_argument("--blood-bin", default=None, help="Path to blood binary")
    parser.add_argument(
        "--blood-version",
        default=None,
        help="Target anomalyco/blood release version ('latest' or semver; default: latest)",
    )
    parser.add_argument(
        "--no-fetch-blood",
        action="store_true",
        help="Disable automatic latest anomalyco/blood release fetch from GitHub Releases",
    )
    parser.add_argument("--require-blood", action="store_true", help="Fail if blood is unavailable")
    parser.add_argument(
        "--strict-toolchains",
        action="store_true",
        help="Fail if any available toolchain mismatches bench/toolchains.json",
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Previous JSON report for regression gate comparison",
    )
    parser.add_argument(
        "--noise-margin-pct",
        type=float,
        default=0.0,
        help="Extra noise margin (%%) added to suite max_regression_pct for shared CI runners",
    )
    parser.add_argument("--json-out", type=Path, default=None, help="Write JSON report to file")
    parser.add_argument("--md-out", type=Path, default=None, help="Write Markdown report to file")
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    comps = [c.strip() for c in args.competitors.split(",") if c.strip()]

    try:
        report, exit_code = run_benchmark_manifest(
            manifest_path=args.manifest,
            suite_filter=args.suite,
            domain_filter=args.domain,
            competitors=comps,
            warmup_iters=args.warmup,
            abba_blocks=args.blocks,
            sessions=args.sessions,
            cpu_core=args.cpu_core,
            disable_taskset=args.no_taskset,
            ichor_bin=args.ichor_bin,
            rustc_bin=args.rustc_bin,
            blood_bin=args.blood_bin,
            blood_version=args.blood_version,
            auto_fetch_blood=False if args.no_fetch_blood else None,
            require_blood=args.require_blood,
            strict_toolchains=args.strict_toolchains,
            normalize_strip=not args.no_normalize_strip,
            strict_binary_parity=args.strict_binary_parity,
            baseline_path=args.baseline,
            noise_margin_pct=args.noise_margin_pct,
        )
    except ParityGateError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2
    except SchemaValidationError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 4
    except Exception as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    md = render_markdown_report(report)
    if args.md_out is not None:
        args.md_out.parent.mkdir(parents=True, exist_ok=True)
        args.md_out.write_text(md, encoding="utf-8")

    print(md)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
