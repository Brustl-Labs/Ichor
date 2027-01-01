#!/usr/bin/env python3
"""
Ichor vs. Blood Head-to-Head Benchmark & Comparison Suite.

Compares Ichor (--backend=native, --backend=c, and --release / LLVM) against
Blood (https://github.com/anomalyco/blood, --release and --dev) across:
  - Cold compile latency (ms) and compile throughput (LOC/s, KB/s)
  - Runtime execution latency (ms)
  - Output binary size (bytes)
  - Peak RSS (KB) for both compile and runtime (via POSIX os.wait4 rusage)

Enforces strict stdout and exit-code parity across all targets before recording
timings, runs warmup + configurable iterations (default 15), and reports median,
IQR (Q3 - Q1), and relative speedup ratios in both Markdown and JSON formats.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import platform
import math
import random
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from bench.binary_meta import (  # noqa: E402
    evaluate_comparison_conditions,
    inspect_binary,
    normalize_binary_strip,
)
from bench.blood_release import (  # noqa: E402
    BLOOD_RELEASES_URL,
    ensure_blood_binary,
    fetch_blood_release,
    resolve_latest_blood_release,
)

BLOOD_WORKLOADS_DIR = Path(__file__).resolve().parent / "blood"
DEFAULT_WORKLOADS = ["fib_rec", "sum_loop", "collatz", "sieve", "log_metrics"]
BLOOD_INSTALL_SCRIPT_URL = (
    "https://raw.githubusercontent.com/anomalyco/blood/HEAD/tools/install/install.sh"
)


class ParityError(RuntimeError):
    """Raised when compiled binaries disagree on stdout or exit code."""


@dataclass
class RunResult:
    wall_ms: float
    returncode: int
    stdout: str
    stderr: str
    peak_rss_kb: Optional[float]


@dataclass
class SummaryStats:
    n: int
    median: float
    q1: float
    q3: float
    iqr: float
    min_val: float
    max_val: float
    mean: float = 0.0
    variance: float = 0.0
    stddev: float = 0.0
    cv_pct: float = 0.0
    ci95_low: float = 0.0
    ci95_high: float = 0.0
    high_variance: bool = False

    def to_dict(self) -> Dict[str, Any]:
        return {
            "n": self.n,
            "median": round(self.median, 4),
            "mean": round(self.mean, 4),
            "q1": round(self.q1, 4),
            "q3": round(self.q3, 4),
            "iqr": round(self.iqr, 4),
            "variance": round(self.variance, 4),
            "stddev": round(self.stddev, 4),
            "cv_pct": round(self.cv_pct, 2),
            "ci95": [round(self.ci95_low, 4), round(self.ci95_high, 4)],
            "high_variance": self.high_variance,
            "min": round(self.min_val, 4),
            "max": round(self.max_val, 4),
        }


@dataclass
class TargetMeasurement:
    workload: str
    compiler: str
    language: str
    source_loc: int
    source_bytes: int
    compile_ms: SummaryStats
    compile_loc_per_sec: float
    compile_kb_per_sec: float
    compile_peak_rss_kb: Optional[SummaryStats]
    runtime_ms: SummaryStats
    runtime_peak_rss_kb: Optional[SummaryStats]
    binary_size_bytes: int
    verified_stdout: str
    verified_exit_code: int
    incremental_compile_ms: Optional[SummaryStats] = None
    binary_metadata: Optional[Dict[str, Any]] = None
    session_medians_ms: List[float] = field(default_factory=list)

    def to_dict(self) -> Dict[str, Any]:
        return {
            "workload": self.workload,
            "compiler": self.compiler,
            "language": self.language,
            "source_loc": self.source_loc,
            "source_bytes": self.source_bytes,
            "compile_ms": self.compile_ms.to_dict(),
            "incremental_compile_ms": (
                self.incremental_compile_ms.to_dict()
                if self.incremental_compile_ms is not None
                else None
            ),
            "compile_loc_per_sec": round(self.compile_loc_per_sec, 2),
            "compile_kb_per_sec": round(self.compile_kb_per_sec, 2),
            "compile_peak_rss_kb": (
                self.compile_peak_rss_kb.to_dict()
                if self.compile_peak_rss_kb is not None
                else None
            ),
            "runtime_ms": self.runtime_ms.to_dict(),
            "session_medians_ms": [round(x, 4) for x in self.session_medians_ms],
            "runtime_peak_rss_kb": (
                self.runtime_peak_rss_kb.to_dict()
                if self.runtime_peak_rss_kb is not None
                else None
            ),
            "binary_size_bytes": self.binary_size_bytes,
            "binary_metadata": self.binary_metadata,
            "verified_stdout": self.verified_stdout,
            "verified_exit_code": self.verified_exit_code,
        }


# ---------------------------------------------------------------------------
# Statistics
# ---------------------------------------------------------------------------


def _percentile(sorted_vals: Sequence[float], p: float) -> float:
    """Compute linear-interpolated percentile p in [0.0, 1.0] on sorted values."""
    n = len(sorted_vals)
    if n == 0:
        raise ValueError("Cannot compute percentile of empty sample list")
    if n == 1:
        return float(sorted_vals[0])
    pos = p * (n - 1)
    lo = int(pos)
    hi = min(lo + 1, n - 1)
    frac = pos - lo
    return float(sorted_vals[lo] + frac * (sorted_vals[hi] - sorted_vals[lo]))


def _bootstrap_median_ci95(samples: Sequence[float], resamples: int = 1000, seed: int = 20260101) -> Tuple[float, float]:
    n = len(samples)
    if n == 0:
        return 0.0, 0.0
    if n == 1:
        v = float(samples[0])
        return v, v
    rng = random.Random(seed)
    vals = [float(x) for x in samples]
    meds: List[float] = []
    for _ in range(resamples):
        draw = sorted(vals[rng.randrange(n)] for _ in range(n))
        meds.append(_percentile(draw, 0.50))
    meds.sort()
    return _percentile(meds, 0.025), _percentile(meds, 0.975)


def compute_stats(samples: Sequence[float]) -> SummaryStats:
    """Compute median, mean, Q1, Q3, IQR, variance, stddev, CV%, 95% CI, and variance flag."""
    if not samples:
        raise ValueError("Cannot compute stats for empty sample list")
    ordered = sorted(float(x) for x in samples)
    n = len(ordered)
    q1 = _percentile(ordered, 0.25)
    med = _percentile(ordered, 0.50)
    q3 = _percentile(ordered, 0.75)
    iqr = q3 - q1
    mean = sum(ordered) / n
    variance = sum((x - mean) ** 2 for x in ordered) / (n - 1) if n > 1 else 0.0
    stddev = math.sqrt(variance)
    cv_pct = (stddev / mean * 100.0) if mean > 0.0 else 0.0
    iqr_ratio_pct = (iqr / med * 100.0) if med > 0.0 else 0.0
    ci_lo, ci_hi = _bootstrap_median_ci95(ordered)
    high_variance = (n >= 3) and (cv_pct > 10.0 or iqr_ratio_pct > 15.0)
    return SummaryStats(
        n=n,
        median=med,
        q1=q1,
        q3=q3,
        iqr=iqr,
        min_val=ordered[0],
        max_val=ordered[-1],
        mean=mean,
        variance=variance,
        stddev=stddev,
        cv_pct=cv_pct,
        ci95_low=ci_lo,
        ci95_high=ci_hi,
        high_variance=high_variance,
    )


def safe_ratio(numerator: float, denominator: float) -> Optional[float]:
    """Return numerator / denominator, or None if denominator <= 0."""
    if denominator <= 0.0:
        return None
    return numerator / denominator


# ---------------------------------------------------------------------------
# Process execution with exact per-child peak RSS (via os.wait4)
# ---------------------------------------------------------------------------


def _ru_maxrss_to_kb(ru_maxrss: int) -> float:
    """Convert rusage.ru_maxrss to KiB (macOS reports bytes; Linux reports KiB)."""
    if sys.platform == "darwin":
        return float(ru_maxrss) / 1024.0
    return float(ru_maxrss)


_GNU_TIME_BIN: Optional[str] = None
_GNU_TIME_CHECKED: bool = False


def _detect_gnu_time() -> Optional[str]:
    """Detect GNU /usr/bin/time supporting `-f %M -o <file>` (avoids Python fork RSS floor)."""
    global _GNU_TIME_BIN, _GNU_TIME_CHECKED
    if _GNU_TIME_CHECKED:
        return _GNU_TIME_BIN
    _GNU_TIME_CHECKED = True
    cand = "/usr/bin/time"
    if os.path.isfile(cand) and os.access(cand, os.X_OK):
        try:
            with tempfile.NamedTemporaryFile(delete=True) as f:
                res = subprocess.run(
                    [cand, "-f", "%M", "-o", f.name, "true"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                if res.returncode == 0:
                    val = Path(f.name).read_text(encoding="utf-8").strip()
                    if val.isdigit():
                        _GNU_TIME_BIN = cand
        except Exception:
            _GNU_TIME_BIN = None
    return _GNU_TIME_BIN


def run_measured(
    cmd: Sequence[str],
    cwd: Optional[Path] = None,
    env: Optional[Dict[str, str]] = None,
    check: bool = True,
) -> RunResult:
    """Execute command and measure wall-clock latency (ms) and child peak RSS (KB)."""
    cmd_strs = [str(c) for c in cmd]
    gnu_time = _detect_gnu_time()

    with tempfile.TemporaryFile() as out_f, tempfile.TemporaryFile() as err_f:
        rss_file_path: Optional[Path] = None
        exec_cmd = cmd_strs
        if gnu_time is not None:
            fd, rss_name = tempfile.mkstemp(prefix="ichor_rss_")
            os.close(fd)
            rss_file_path = Path(rss_name)
            exec_cmd = [gnu_time, "-f", "%M", "-o", str(rss_file_path), "--", *cmd_strs]

        peak_rss_kb: Optional[float] = None
        try:
            t0 = time.perf_counter()
            proc = subprocess.Popen(
                exec_cmd,
                cwd=str(cwd) if cwd is not None else None,
                env=env,
                stdout=out_f,
                stderr=err_f,
            )
            if rss_file_path is None and hasattr(os, "wait4"):
                _, status, rusage = os.wait4(proc.pid, 0)
                wall_ms = (time.perf_counter() - t0) * 1000.0
                if hasattr(os, "waitstatus_to_exitcode"):
                    returncode = os.waitstatus_to_exitcode(status)
                elif os.WIFEXITED(status):
                    returncode = os.WEXITSTATUS(status)
                elif os.WIFSIGNALED(status):
                    returncode = -os.WTERMSIG(status)
                else:
                    returncode = 1
                proc.returncode = returncode
                peak_rss_kb = _ru_maxrss_to_kb(rusage.ru_maxrss)
            else:
                returncode = proc.wait()
                wall_ms = (time.perf_counter() - t0) * 1000.0
                if rss_file_path is not None and rss_file_path.is_file():
                    raw = rss_file_path.read_text(encoding="utf-8", errors="replace").strip()
                    if raw.splitlines():
                        last = raw.splitlines()[-1].strip()
                        if last.isdigit():
                            peak_rss_kb = float(int(last))
        finally:
            if rss_file_path is not None and rss_file_path.exists():
                rss_file_path.unlink(missing_ok=True)

        out_f.seek(0)
        err_f.seek(0)
        stdout = out_f.read().decode("utf-8", errors="replace").strip()
        stderr = err_f.read().decode("utf-8", errors="replace").strip()

    if check and returncode != 0:
        raise RuntimeError(
            f"Command failed (exit {returncode}): {' '.join(cmd_strs)}\n"
            f"stdout: {stdout}\nstderr: {stderr}"
        )
    return RunResult(
        wall_ms=wall_ms,
        returncode=returncode,
        stdout=stdout,
        stderr=stderr,
        peak_rss_kb=peak_rss_kb,
    )


# ---------------------------------------------------------------------------
# Parity Verification
# ---------------------------------------------------------------------------


def verify_parity(
    workload: str,
    outputs: Sequence[Tuple[str, int, str]],
) -> Tuple[int, str]:
    """
    Verify that all targets for a workload produced the exact same exit code
    and stdout. Raises ParityError loudly on any mismatch.

    Each entry in `outputs` is (compiler_label, exit_code, stdout).
    """
    if not outputs:
        raise ParityError(f"No target outputs recorded for workload '{workload}'")
    ref_label, ref_code, ref_stdout = outputs[0]
    if ref_code != 0:
        raise ParityError(
            f"Workload '{workload}' baseline target '{ref_label}' exited with non-zero code {ref_code}"
        )
    for label, code, out in outputs[1:]:
        if code != ref_code or out != ref_stdout:
            raise ParityError(
                f"Parity mismatch on workload '{workload}': "
                f"'{label}' produced (exit={code}, stdout={out!r}) "
                f"!= '{ref_label}' (exit={ref_code}, stdout={ref_stdout!r})"
            )
    return ref_code, ref_stdout


# ---------------------------------------------------------------------------
# Toolchain Discovery & Setup
# ---------------------------------------------------------------------------


def detect_blood_binary(explicit_path: Optional[str] = None) -> Optional[Path]:
    """
    Locate the `blood` compiler binary in order of precedence:
      1. explicit_path (--blood-bin)
      2. BLOOD_BIN environment variable
      3. `blood` on PATH
      4. ~/.blood/bin/blood
    Returns None if not found or not executable.
    """
    candidates: List[Optional[str]] = [
        explicit_path,
        os.environ.get("BLOOD_BIN"),
        shutil.which("blood"),
        str(Path.home() / ".blood" / "bin" / "blood"),
    ]
    for cand in candidates:
        if not cand:
            continue
        p = Path(cand).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return p.resolve()
    return None


def detect_ichor_binary(
    explicit_path: Optional[str] = None,
    auto_build: bool = True,
) -> Path:
    """Locate or build the Ichor release compiler binary."""
    for cand in (explicit_path, os.environ.get("ICHOR_BIN")):
        if cand:
            p = Path(cand).expanduser()
            if p.is_file() and os.access(p, os.X_OK):
                return p.resolve()
            raise FileNotFoundError(f"Specified Ichor binary not found or not executable: {p}")

    default_bin = ROOT / "target" / "release" / "ichor"
    if not default_bin.is_file() and auto_build:
        print("Building Ichor compiler (release)...", file=sys.stderr)
        run_measured(["cargo", "build", "--release", "-p", "ichor-cli"], cwd=ROOT)
    if not default_bin.is_file():
        raise FileNotFoundError(
            f"Ichor binary not found at {default_bin}. Build it with "
            "`cargo build --release -p ichor-cli` or pass --ichor-bin."
        )
    return default_bin.resolve()


def setup_blood(
    install_root: Optional[Path] = None,
    version: Optional[str] = None,
) -> Path:
    """Resolve and fetch the latest (or specified) anomalyco/blood release from GitHub Releases."""
    resolution = resolve_latest_blood_release(requested_version=version)
    if resolution.warning:
        print(f"WARNING: {resolution.warning}", file=sys.stderr)
    return fetch_blood_release(resolution.version, install_root=install_root)


def resolve_blood_binary(
    explicit_path: Optional[str] = None,
    *,
    requested_version: Optional[str] = None,
    auto_fetch: Optional[bool] = None,
    install_root: Optional[Path] = None,
) -> Tuple[Optional[Path], str]:
    """Resolve the Blood compiler binary, fetching the latest GitHub release by default."""
    if explicit_path or os.environ.get("BLOOD_BIN"):
        local = detect_blood_binary(explicit_path)
        return local, "explicit" if explicit_path else "env_blood_bin"

    if auto_fetch is False:
        return detect_blood_binary(None), "local"

    res = ensure_blood_binary(
        None,
        requested_version=requested_version,
        auto_fetch=auto_fetch,
        install_root=install_root,
    )
    if res.warning:
        print(f"WARNING: {res.warning}", file=sys.stderr)
    if res.binary is not None:
        return res.binary, res.source
    return detect_blood_binary(None), res.source


def probe_version(cmd: Sequence[str]) -> str:
    """Best-effort version string query."""
    try:
        res = run_measured(cmd, check=False)
        text = res.stdout or res.stderr
        return text.splitlines()[0].strip() if text else "unknown"
    except Exception:
        return "unknown"


# ---------------------------------------------------------------------------
# Generated Multi-Function Compile-Throughput Workload
# ---------------------------------------------------------------------------


def generate_throughput_sources(num_fns: int, tmpdir: Path) -> Tuple[Path, Path]:
    """
    Generate strictly equivalent multi-function programs (~12 LOC/fn) in
    `.ichor` and `.blood` for measuring compile throughput (LOC/s and KB/s).
    """
    ich_lines: List[str] = []
    bld_lines: List[str] = ["namespace bench", ""]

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
        bld_lines.append(
            f"fn calc_{i}(x: i64) -> i64 {{\n"
            f"    let acc: i64 = x + {a}\n"
            f"    let y: i64 = acc * {b}\n"
            f"    if y > 100 {{\n"
            f"        acc = y - {a}\n"
            f"    }} else {{\n"
            f"        acc = y + {b}\n"
            f"    }}\n"
            f"    acc\n"
            f"}}\n"
        )

    ich_calls = "\n".join(f"    total += calc_{i}({i % 20});" for i in range(num_fns))
    ich_lines.append(
        f"fn main() {{\n    let mut total = 0;\n{ich_calls}\n    println_i64(total);\n}}\n"
    )

    bld_calls = "\n".join(f"    total += calc_{i}({i % 20})" for i in range(num_fns))
    bld_lines.append(
        "pub fn main() needs { std.sys.Stdio } fails { std.sys.IoError } {\n"
        "    let total: i64 = 0\n"
        f"{bld_calls}\n"
        '    std.sys.Stdio.write_out("${total}\\n")?\n'
        "}\n"
    )

    ich_path = tmpdir / "compile_throughput.ichor"
    bld_path = tmpdir / "compile_throughput.blood"
    ich_path.write_text("\n".join(ich_lines), encoding="utf-8")
    bld_path.write_text("\n".join(bld_lines), encoding="utf-8")
    return ich_path, bld_path


# ---------------------------------------------------------------------------
# Compiler Target Specifications
# ---------------------------------------------------------------------------


@dataclass
class CompilerTarget:
    label: str
    language: str  # "ichor" or "blood"
    compile_fn: Callable[[Path, Path, Path, int], RunResult]
    incremental_compile_fn: Optional[Callable[[Path, Path, Path, int], RunResult]] = None
    flags: List[str] = field(default_factory=list)


def make_ichor_target(ichor_bin: Path, backend: str) -> CompilerTarget:
    """Create a CompilerTarget for a given Ichor backend."""
    if backend == "native":
        label = "ichor (native)"
        extra_args = ["--backend=native", "--opt=0"]
    elif backend == "c":
        label = "ichor (c -O3)"
        extra_args = ["--backend=c", "--opt=3"]
    elif backend == "llvm":
        label = "ichor (llvm --release)"
        extra_args = ["--release"]
    elif backend == "cranelift":
        label = "ichor (cranelift --dev)"
        extra_args = ["--backend=cranelift", "--opt=0"]
    else:
        raise ValueError(f"Unsupported Ichor backend: {backend}")

    def _compile(src: Path, out_bin: Path, work_dir: Path, _iter_idx: int) -> RunResult:
        if out_bin.exists():
            out_bin.unlink()
        cmd = [str(ichor_bin), "build", str(src), *extra_args, "-o", str(out_bin)]
        return run_measured(cmd, cwd=work_dir)

    def _compile_incremental(src: Path, out_bin: Path, work_dir: Path, _iter_idx: int) -> RunResult:
        cache_dir = work_dir / f"ichor_cache_{backend}"
        cache_dir.mkdir(parents=True, exist_ok=True)
        cmd = [
            str(ichor_bin),
            "build",
            str(src),
            *extra_args,
            "--cache-dir",
            str(cache_dir),
            "-o",
            str(out_bin),
        ]
        return run_measured(cmd, cwd=work_dir)

    return CompilerTarget(
        label=label,
        language="ichor",
        compile_fn=_compile,
        incremental_compile_fn=_compile_incremental,
        flags=list(extra_args),
    )


def make_blood_target(blood_bin: Path, mode: str) -> CompilerTarget:
    """Create a CompilerTarget for Blood (`release` or `dev`) with cold store/cache per build."""
    if mode == "release":
        label = "blood (--release)"
        mode_flag = "--release"
    elif mode == "dev":
        label = "blood (--dev)"
        mode_flag = "--dev"
    else:
        raise ValueError(f"Unsupported Blood mode: {mode}")

    def _compile(src: Path, out_bin: Path, work_dir: Path, iter_idx: int) -> RunResult:
        if out_bin.exists():
            out_bin.unlink()
        # Stage a clean Blood package + fresh --db and BLOOD_CACHE_DIR for true cold compile.
        iter_dir = work_dir / f"blood_{mode}_iter_{iter_idx}"
        pkg_dir = iter_dir / "pkg"
        db_dir = iter_dir / "db"
        cache_dir = iter_dir / "cache"
        pkg_dir.mkdir(parents=True, exist_ok=True)
        cache_dir.mkdir(parents=True, exist_ok=True)
        (pkg_dir / "package.blood").write_text(
            'Package {\n    name: "bench"\n    version: "0.1.0"\n    entry: "bench.main"\n}\n',
            encoding="utf-8",
        )
        shutil.copyfile(src, pkg_dir / "main.blood")

        env = os.environ.copy()
        env["BLOOD_TOOLCHAIN_AUTO"] = "0"
        env["BLOOD_CACHE_DIR"] = str(cache_dir)
        cmd = [
            str(blood_bin),
            "--db",
            str(db_dir),
            "build",
            mode_flag,
            "-o",
            str(out_bin),
        ]
        try:
            return run_measured(cmd, cwd=pkg_dir, env=env)
        finally:
            shutil.rmtree(iter_dir, ignore_errors=True)

    def _compile_incremental(src: Path, out_bin: Path, work_dir: Path, _iter_idx: int) -> RunResult:
        warm_dir = work_dir / f"blood_{mode}_warm"
        pkg_dir = warm_dir / "pkg"
        db_dir = warm_dir / "db"
        cache_dir = warm_dir / "cache"
        pkg_dir.mkdir(parents=True, exist_ok=True)
        cache_dir.mkdir(parents=True, exist_ok=True)
        pkg_manifest = pkg_dir / "package.blood"
        if not pkg_manifest.is_file():
            pkg_manifest.write_text(
                'Package {\n    name: "bench"\n    version: "0.1.0"\n    entry: "bench.main"\n}\n',
                encoding="utf-8",
            )
        main_blood = pkg_dir / "main.blood"
        if not main_blood.is_file():
            shutil.copyfile(src, main_blood)

        env = os.environ.copy()
        env["BLOOD_TOOLCHAIN_AUTO"] = "0"
        env["BLOOD_CACHE_DIR"] = str(cache_dir)
        cmd = [
            str(blood_bin),
            "--db",
            str(db_dir),
            "build",
            mode_flag,
            "-o",
            str(out_bin),
        ]
        return run_measured(cmd, cwd=pkg_dir, env=env)

    return CompilerTarget(
        label=label,
        language="blood",
        compile_fn=_compile,
        incremental_compile_fn=_compile_incremental,
        flags=[mode_flag],
    )


# ---------------------------------------------------------------------------
# Benchmark Execution Loop
# ---------------------------------------------------------------------------


def benchmark_workload(
    workload: str,
    ichor_src: Path,
    blood_src: Optional[Path],
    targets: Sequence[CompilerTarget],
    iterations: int,
    warmup: int,
    tmpdir: Path,
    include_incremental: bool = False,
    sessions: int = 1,
    normalize_strip: bool = True,
) -> List[TargetMeasurement]:
    """
    Compile, verify exact output/exit-code parity across all targets, inspect
    binary metadata, then measure compile latency, interleaved multi-session
    runtime latency, binary size, and peak RSS.
    """
    wl_dir = tmpdir / workload
    wl_dir.mkdir(parents=True, exist_ok=True)
    eff_sessions = max(1, int(sessions))

    # Phase 1: Initial compile + strict output/exit-code parity check across ALL targets
    # before recording any timing results.
    parity_binaries: Dict[str, Path] = {}
    parity_outputs: List[Tuple[str, int, str]] = []
    src_meta: Dict[str, Tuple[Path, int, int]] = {}
    active_targets: List[Tuple[int, CompilerTarget]] = []

    for idx, target in enumerate(targets):
        src = ichor_src if target.language == "ichor" else blood_src
        if src is None:
            continue
        text = src.read_text(encoding="utf-8")
        loc = text.count("\n") + (0 if text.endswith("\n") else 1)
        size_bytes = src.stat().st_size
        src_meta[target.label] = (src, loc, size_bytes)
        active_targets.append((idx, target))

        out_bin = wl_dir / f"bin_{idx}"
        # Warmup compilation(s)
        for w in range(max(1, warmup)):
            target.compile_fn(src, out_bin, wl_dir, -(w + 1))

        # Run binary once to verify exact exit code & stdout parity
        run_res = run_measured([str(out_bin)], check=False)
        parity_binaries[target.label] = out_bin
        parity_outputs.append((target.label, run_res.returncode, run_res.stdout))

    verified_code, verified_stdout = verify_parity(workload, parity_outputs)

    # Phase 2: Timed compile iterations + binary metadata inspection
    compile_results: Dict[str, Tuple[SummaryStats, Optional[SummaryStats], Optional[SummaryStats], int, Dict[str, Any]]] = {}
    for idx, target in active_targets:
        src, _loc, _src_bytes = src_meta[target.label]
        out_bin = parity_binaries[target.label]

        compile_times: List[float] = []
        compile_rss: List[float] = []
        for it in range(iterations):
            res = target.compile_fn(src, out_bin, wl_dir, it)
            compile_times.append(res.wall_ms)
            if res.peak_rss_kb is not None:
                compile_rss.append(res.peak_rss_kb)

        strip_ok = False
        if normalize_strip:
            strip_ok = normalize_binary_strip(out_bin)
        binary_size = out_bin.stat().st_size
        bin_meta = inspect_binary(
            out_bin, target.language, target.flags, normalized_strip=strip_ok
        ).to_dict()

        inc_comp_stats: Optional[SummaryStats] = None
        if include_incremental and target.incremental_compile_fn is not None:
            inc_out = wl_dir / f"bin_inc_{idx}"
            # Prime warm cache once before measuring incremental rebuilds.
            target.incremental_compile_fn(src, inc_out, wl_dir, -1)
            inc_times: List[float] = []
            for it in range(iterations):
                res = target.incremental_compile_fn(src, inc_out, wl_dir, it)
                inc_times.append(res.wall_ms)
            inc_comp_stats = compute_stats(inc_times)

        comp_stats = compute_stats(compile_times)
        comp_rss_stats = compute_stats(compile_rss) if compile_rss else None
        compile_results[target.label] = (
            comp_stats,
            comp_rss_stats,
            inc_comp_stats,
            binary_size,
            bin_meta,
        )

    # Phase 3: Interleaved multi-session runtime measurements (ABBA/alternating order)
    runtime_times_by_label: Dict[str, List[float]] = {t.label: [] for _, t in active_targets}
    runtime_rss_by_label: Dict[str, List[float]] = {t.label: [] for _, t in active_targets}
    session_medians_by_label: Dict[str, List[float]] = {t.label: [] for _, t in active_targets}

    for _sess in range(eff_sessions):
        # Warmup per session across all targets
        for _ in range(max(0, warmup)):
            for _, target in active_targets:
                run_measured([str(parity_binaries[target.label])])

        sess_times: Dict[str, List[float]] = {t.label: [] for _, t in active_targets}
        # Interleave target execution in alternating forward/reverse order per iteration
        for it in range(iterations):
            order = active_targets if (it % 2 == 0) else list(reversed(active_targets))
            for _, target in order:
                out_bin = parity_binaries[target.label]
                res = run_measured([str(out_bin)], check=False)
                if res.returncode != verified_code or res.stdout != verified_stdout:
                    raise ParityError(
                        f"Non-deterministic output on '{workload}' for '{target.label}': "
                        f"(exit={res.returncode}, stdout={res.stdout!r}) != "
                        f"(exit={verified_code}, stdout={verified_stdout!r})"
                    )
                sess_times[target.label].append(res.wall_ms)
                runtime_times_by_label[target.label].append(res.wall_ms)
                if res.peak_rss_kb is not None:
                    runtime_rss_by_label[target.label].append(res.peak_rss_kb)

        for _, target in active_targets:
            st = sess_times[target.label]
            session_medians_by_label[target.label].append(
                _percentile(sorted(st), 0.50)
            )

    measurements: List[TargetMeasurement] = []
    for _idx, target in active_targets:
        _src, loc, src_bytes = src_meta[target.label]
        comp_stats, comp_rss_stats, inc_comp_stats, binary_size, bin_meta = compile_results[
            target.label
        ]
        run_stats = compute_stats(runtime_times_by_label[target.label])
        run_rss = runtime_rss_by_label[target.label]
        run_rss_stats = compute_stats(run_rss) if run_rss else None

        med_sec = comp_stats.median / 1000.0
        loc_per_sec = (loc / med_sec) if med_sec > 0 else 0.0
        kb_per_sec = ((src_bytes / 1024.0) / med_sec) if med_sec > 0 else 0.0

        measurements.append(
            TargetMeasurement(
                workload=workload,
                compiler=target.label,
                language=target.language,
                source_loc=loc,
                source_bytes=src_bytes,
                compile_ms=comp_stats,
                compile_loc_per_sec=loc_per_sec,
                compile_kb_per_sec=kb_per_sec,
                compile_peak_rss_kb=comp_rss_stats,
                runtime_ms=run_stats,
                runtime_peak_rss_kb=run_rss_stats,
                binary_size_bytes=binary_size,
                verified_stdout=verified_stdout,
                verified_exit_code=verified_code,
                incremental_compile_ms=inc_comp_stats,
                binary_metadata=bin_meta,
                session_medians_ms=session_medians_by_label[target.label],
            )
        )
    return measurements


# ---------------------------------------------------------------------------
# Relative Speedups & Report Formatting (Markdown + JSON)
# ---------------------------------------------------------------------------


def compute_speedups(
    measurements: Sequence[TargetMeasurement],
    blood_baseline: str = "blood (--release)",
) -> List[Dict[str, Any]]:
    """
    Compute Ichor vs Blood relative speedup ratios (>1.0x means Ichor is faster / smaller).
    """
    by_wl: Dict[str, Dict[str, TargetMeasurement]] = {}
    for m in measurements:
        by_wl.setdefault(m.workload, {})[m.compiler] = m

    rows: List[Dict[str, Any]] = []
    for wl, targets in by_wl.items():
        base = targets.get(blood_baseline)
        if base is None:
            # Fallback to any available Blood target if release wasn't selected
            blood_targets = [m for m in targets.values() if m.language == "blood"]
            if not blood_targets:
                continue
            base = blood_targets[0]
        for label, m in targets.items():
            if m.language != "ichor":
                continue
            compile_rss_ratio = (
                safe_ratio(
                    base.compile_peak_rss_kb.median,
                    m.compile_peak_rss_kb.median,
                )
                if base.compile_peak_rss_kb is not None and m.compile_peak_rss_kb is not None
                else None
            )
            inc_ratio = (
                safe_ratio(
                    base.incremental_compile_ms.median,
                    m.incremental_compile_ms.median,
                )
                if base.incremental_compile_ms is not None
                and m.incremental_compile_ms is not None
                else None
            )
            rows.append(
                {
                    "workload": wl,
                    "ichor_target": label,
                    "blood_baseline": base.compiler,
                    "compile_speedup_x": safe_ratio(base.compile_ms.median, m.compile_ms.median),
                    "incremental_compile_speedup_x": inc_ratio,
                    "runtime_speedup_x": safe_ratio(base.runtime_ms.median, m.runtime_ms.median),
                    "binary_size_ratio_x": safe_ratio(
                        float(base.binary_size_bytes), float(m.binary_size_bytes)
                    ),
                    "compile_rss_ratio_x": compile_rss_ratio,
                }
            )
    return rows


def _fmt_ratio(val: Optional[float]) -> str:
    return f"{val:.2f}x" if val is not None else "n/a"


def _fmt_rss(stats: Optional[SummaryStats]) -> str:
    if stats is None:
        return "n/a"
    return f"{stats.median:,.0f} (IQR {stats.iqr:,.0f})"


def format_markdown(report: Dict[str, Any]) -> str:
    """Render benchmark results as a readable Markdown document."""
    env = report["environment"]
    lines: List[str] = [
        "# Ichor vs. Blood Head-to-Head Benchmark Report",
        "",
        "## Environment",
        f"- **OS / Arch**: `{env['platform']}` ({env['cpu_count']} CPUs)",
        f"- **Ichor**: `{env['ichor_version']}` (`{env['ichor_bin']}`)",
        f"- **Blood**: `{env['blood_version']}`"
        + (f" (`{env['blood_bin']}`)" if env["blood_available"] else " *(unavailable — graceful CI fallback)*"),
        f"- **Iterations**: `{report['config']['iterations']}` measured × `{report['config'].get('sessions', 1)}` session(s) (interleaved, after `{report['config']['warmup']}` warmup, strip-normalized: `{report['config'].get('normalize_strip', True)}`)",
        "",
    ]

    if not env["blood_available"]:
        lines.extend(
            [
                "> **Note:** `blood` compiler was not found on `PATH`, `BLOOD_BIN`, or `~/.blood/bin/blood`. "
                "Showing Ichor-only measurements. Install Blood via "
                "`python3 benchmarks/compare_blood.py --setup-blood` or pass `--blood-bin /path/to/blood`.",
                "",
            ]
        )

    has_inc = any(m.get("incremental_compile_ms") is not None for m in report["measurements"])
    if has_inc:
        lines.extend(
            [
                "## Compile-Time (Cold & Incremental), Runtime, Size & Peak RSS (Median & IQR)",
                "",
                "| Workload | Compiler | Cold Compile (ms) [IQR] | Incr Compile (ms) [IQR] | Throughput (LOC/s) | Throughput (KB/s) | Runtime (ms) [IQR] | Binary Size (B) | Compile RSS (KB) | Runtime RSS (KB) | Output |",
                "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
            ]
        )
    else:
        lines.extend(
            [
                "## Compile-Time, Runtime, Size & Peak RSS (Median & IQR)",
                "",
                "| Workload | Compiler | Compile (ms) [IQR] | Throughput (LOC/s) | Throughput (KB/s) | Runtime (ms) [IQR] | Binary Size (B) | Compile RSS (KB) | Runtime RSS (KB) | Output |",
                "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
            ]
        )

    for m in report["measurements"]:
        c = m["compile_ms"]
        r = m["runtime_ms"]
        inc_cell = ""
        if has_inc:
            ic = m.get("incremental_compile_ms")
            inc_cell = f"| {ic['median']:.2f} [{ic['iqr']:.2f}] " if ic is not None else "| n/a "
        c_rss = (
            f"{m['compile_peak_rss_kb']['median']:,.0f} [{m['compile_peak_rss_kb']['iqr']:,.0f}]"
            if m["compile_peak_rss_kb"] is not None
            else "n/a"
        )
        r_rss = (
            f"{m['runtime_peak_rss_kb']['median']:,.0f} [{m['runtime_peak_rss_kb']['iqr']:,.0f}]"
            if m["runtime_peak_rss_kb"] is not None
            else "n/a"
        )
        lines.append(
            f"| `{m['workload']}` | {m['compiler']} "
            f"| {c['median']:.2f} [{c['iqr']:.2f}] "
            f"{inc_cell}"
            f"| {m['compile_loc_per_sec']:,.0f} "
            f"| {m['compile_kb_per_sec']:,.1f} "
            f"| {r['median']:.2f} [{r['iqr']:.2f}] "
            f"| {m['binary_size_bytes']:,} "
            f"| {c_rss} "
            f"| {r_rss} "
            f"| `{m['verified_stdout']}` |"
        )

    speedups = report.get("speedups", [])
    if speedups:
        lines.extend(
            [
                "",
                "## Relative Ratios: Ichor vs. Blood (`>1.00x` = Ichor faster / smaller / lower RSS)",
                "",
                "| Workload | Ichor Target | Blood Baseline | Compile Speedup | Runtime Speedup | Binary Size Reduction | Compile RSS Reduction |",
                "|---|---|---|---:|---:|---:|---:|",
            ]
        )
        for s in speedups:
            lines.append(
                f"| `{s['workload']}` | {s['ichor_target']} | {s['blood_baseline']} "
                f"| **{_fmt_ratio(s['compile_speedup_x'])}** "
                f"| **{_fmt_ratio(s['runtime_speedup_x'])}** "
                f"| **{_fmt_ratio(s['binary_size_ratio_x'])}** "
                f"| **{_fmt_ratio(s.get('compile_rss_ratio_x'))}** |"
            )

    bin_meta_rows: List[str] = []
    for m in report["measurements"]:
        bm = m.get("binary_metadata")
        if isinstance(bm, dict):
            libs = ", ".join(bm.get("shared_libraries") or []) or "none"
            stripped = (
                "yes" if bm.get("stripped") is True else ("no" if bm.get("stripped") is False else "n/a")
            )
            dbg = (
                "yes" if bm.get("has_debug_info") is True else ("no" if bm.get("has_debug_info") is False else "n/a")
            )
            bin_meta_rows.append(
                f"| `{m['workload']}` | {m['compiler']} | `{bm.get('optimization_level', 'unknown')}` "
                f"| `{bm.get('format', 'unknown')}` | `{bm.get('linking', 'unknown')}` "
                f"| {stripped} | {dbg} | {bm.get('size_bytes', m['binary_size_bytes']):,} | `{libs}` |"
            )
    if bin_meta_rows:
        lines.extend(
            [
                "",
                "## Binary Metadata",
                "",
                "| Workload | Compiler | Opt | Format | Linking | Stripped | Debug Info | Size (B) | Shared Libs |",
                "|---|---|---|---|---|---:|---:|---:|---|",
                *bin_meta_rows,
            ]
        )

    lines.append("")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Head-to-head benchmark suite comparing Ichor against Blood."
    )
    parser.add_argument(
        "--iterations",
        type=int,
        default=30,
        help="Measured iterations per metric per session after warmup (default: 30).",
    )
    parser.add_argument(
        "--warmup",
        type=int,
        default=3,
        help="Warmup iterations before timing (default: 3).",
    )
    parser.add_argument(
        "--sessions",
        type=int,
        default=1,
        help="Independent benchmark sessions to reduce thermal/scheduling drift (default: 1).",
    )
    parser.add_argument(
        "--no-normalize-strip",
        action="store_true",
        help="Disable strip normalization of compiled binaries before inspection/timing.",
    )
    parser.add_argument(
        "--workloads",
        type=str,
        default=",".join(DEFAULT_WORKLOADS),
        help=f"Comma-separated workloads to run (default: {','.join(DEFAULT_WORKLOADS)}).",
    )
    parser.add_argument(
        "--throughput-fns",
        type=int,
        default=300,
        help="Number of generated functions for compile_throughput workload (0 to skip; default: 300).",
    )
    parser.add_argument(
        "--ichor-bin",
        type=str,
        default=None,
        help="Path to ichor binary (default: auto-detect or cargo build --release).",
    )
    parser.add_argument(
        "--no-build",
        action="store_true",
        help="Do not automatically run `cargo build --release -p ichor-cli` if ichor binary is missing.",
    )
    parser.add_argument(
        "--ichor-backends",
        type=str,
        default="native,c,llvm",
        help="Comma-separated Ichor backends to benchmark (default: native,c,llvm).",
    )
    parser.add_argument(
        "--blood-bin",
        type=str,
        default=None,
        help="Path to blood binary (overrides latest GitHub release auto-fetch).",
    )
    parser.add_argument(
        "--blood-version",
        type=str,
        default=None,
        help=f"Target anomalyco/blood release from {BLOOD_RELEASES_URL} ('latest' or semver; default: latest).",
    )
    parser.add_argument(
        "--no-fetch-blood",
        action="store_true",
        help="Disable automatic latest anomalyco/blood release fetch; only use local binary.",
    )
    parser.add_argument(
        "--blood-modes",
        type=str,
        default="release",
        help="Comma-separated Blood build modes to benchmark: release,dev (default: release).",
    )
    parser.add_argument(
        "--require-blood",
        action="store_true",
        help="Fail with non-zero exit code if the blood compiler is unavailable.",
    )
    parser.add_argument(
        "--setup-blood",
        action="store_true",
        help="Explicitly fetch and install the latest anomalyco/blood release from GitHub Releases before benchmarking.",
    )
    parser.add_argument(
        "--blood-root",
        type=str,
        default=None,
        help="Optional install/cache root for fetched Blood releases (default: ~/.blood).",
    )
    parser.add_argument(
        "--include-incremental",
        action="store_true",
        help="Also measure warm/cached incremental compile latency alongside cold compile latency.",
    )
    parser.add_argument(
        "--format",
        choices=["markdown", "json", "both"],
        default="markdown",
        help="Stdout output format (default: markdown).",
    )
    parser.add_argument(
        "--json-out",
        type=str,
        default=None,
        help="Write machine-readable JSON results to this file path.",
    )
    parser.add_argument(
        "--md-out",
        type=str,
        default=None,
        help="Write Markdown report to this file path.",
    )
    return parser.parse_args(argv)


def run_suite(args: argparse.Namespace) -> Dict[str, Any]:
    if args.iterations < 1:
        raise ValueError("--iterations must be >= 1")
    if args.warmup < 0:
        raise ValueError("--warmup must be >= 0")

    ichor_bin = detect_ichor_binary(args.ichor_bin, auto_build=not args.no_build)

    blood_bin: Optional[Path]
    blood_source: str
    root_path = Path(args.blood_root).expanduser() if args.blood_root else None
    if args.setup_blood:
        blood_bin = setup_blood(root_path, version=args.blood_version)
        blood_source = "setup_blood"
    else:
        blood_bin, blood_source = resolve_blood_binary(
            args.blood_bin,
            requested_version=args.blood_version,
            auto_fetch=False if args.no_fetch_blood else None,
            install_root=root_path,
        )

    if blood_bin is None and args.require_blood:
        raise RuntimeError(
            "Blood compiler not found (checked --blood-bin, BLOOD_BIN, PATH, ~/.blood/bin/blood) "
            "and --require-blood was set."
        )

    ichor_backends = [b.strip() for b in args.ichor_backends.split(",") if b.strip()]
    blood_modes = [m.strip() for m in args.blood_modes.split(",") if m.strip()]
    workloads = [w.strip() for w in args.workloads.split(",") if w.strip()]

    targets: List[CompilerTarget] = [
        make_ichor_target(ichor_bin, b) for b in ichor_backends
    ]
    if blood_bin is not None:
        targets.extend(make_blood_target(blood_bin, m) for m in blood_modes)

    all_measurements: List[TargetMeasurement] = []
    with tempfile.TemporaryDirectory(prefix="ichor_vs_blood_") as tmp:
        tmpdir = Path(tmp)

        if args.throughput_fns > 0:
            tp_ich, tp_bld = generate_throughput_sources(args.throughput_fns, tmpdir)
            all_measurements.extend(
                benchmark_workload(
                    workload=f"compile_throughput_{args.throughput_fns}fn",
                    ichor_src=tp_ich,
                    blood_src=tp_bld if blood_bin is not None else None,
                    targets=targets,
                    iterations=args.iterations,
                    warmup=args.warmup,
                    tmpdir=tmpdir,
                    include_incremental=args.include_incremental,
                    sessions=getattr(args, "sessions", 1),
                    normalize_strip=not getattr(args, "no_normalize_strip", False),
                )
            )

        for wl in workloads:
            ich_src = BLOOD_WORKLOADS_DIR / f"{wl}.ichor"
            bld_src = BLOOD_WORKLOADS_DIR / f"{wl}.blood"
            if not ich_src.is_file():
                raise FileNotFoundError(f"Missing Ichor workload: {ich_src}")
            if blood_bin is not None and not bld_src.is_file():
                raise FileNotFoundError(f"Missing Blood workload: {bld_src}")
            all_measurements.extend(
                benchmark_workload(
                    workload=wl,
                    ichor_src=ich_src,
                    blood_src=bld_src if blood_bin is not None else None,
                    targets=targets,
                    iterations=args.iterations,
                    warmup=args.warmup,
                    tmpdir=tmpdir,
                    include_incremental=args.include_incremental,
                    sessions=getattr(args, "sessions", 1),
                    normalize_strip=not getattr(args, "no_normalize_strip", False),
                )
            )

    speedups = compute_speedups(all_measurements) if blood_bin is not None else []
    report: Dict[str, Any] = {
        "environment": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "python_version": platform.python_version(),
            "ichor_bin": str(ichor_bin),
            "ichor_version": probe_version([str(ichor_bin), "--help"]),
            "blood_available": blood_bin is not None,
            "blood_bin": str(blood_bin) if blood_bin is not None else None,
            "blood_release_source": blood_source,
            "blood_version": (
                probe_version([str(blood_bin), "--version"])
                if blood_bin is not None
                else "unavailable"
            ),
        },
        "config": {
            "iterations": args.iterations,
            "warmup": args.warmup,
            "sessions": getattr(args, "sessions", 1),
            "normalize_strip": not getattr(args, "no_normalize_strip", False),
            "workloads": workloads,
            "throughput_fns": args.throughput_fns,
            "ichor_backends": ichor_backends,
            "blood_modes": blood_modes if blood_bin is not None else [],
        },
        "measurements": [m.to_dict() for m in all_measurements],
        "speedups": speedups,
    }
    return report


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    report = run_suite(args)

    md_text = format_markdown(report)
    json_text = json.dumps(report, indent=2)

    if args.json_out:
        out_path = Path(args.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json_text + "\n", encoding="utf-8")

    if args.md_out:
        out_path = Path(args.md_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(md_text, encoding="utf-8")

    if args.format == "markdown":
        print(md_text)
    elif args.format == "json":
        print(json_text)
    else:
        print(md_text)
        print(json_text)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
