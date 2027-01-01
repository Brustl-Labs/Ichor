#!/usr/bin/env python3
"""Reproducible head-to-head benchmark: `igrep` (Ichor) vs `bgrep 0.1.10`.

Features:
  - Downloads and SHA-256 verifies the official `bgrep 0.1.10` release binary from
    https://anoma.ly/release/bgrep/cli/stable.json matching host OS/arch/CPU.
  - Builds `apps/igrep` with `ichor build --release` (unless `--igrep-bin` is given).
  - Verifies 100% exact exit-code and sorted-output parity on every workload
    before collecting timing samples.
  - Uses warmup + ABBA-interleaved wall-clock sampling (`igrep`, `bgrep`, `bgrep`, `igrep`)
    across 7 realistic repository search workloads.
  - Reports median, IQR (p75 - p25), p95, speedup (`bgrep / igrep`), and binary sizes.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from pathlib import Path

MANIFEST_URL = "https://anoma.ly/release/bgrep/cli/stable.json"
REPO_ROOT = Path(__file__).resolve().parents[1]

WORKLOADS: list[tuple[str, str, list[str]]] = [
    ("file_walk", "File enumeration (`--files .`)", ["--files", "."]),
    ("literal_common", "Common literal (`-F 'fn ' .`)", ["-F", "fn ", "."]),
    ("literal_rare", "Rare literal (`-F 'ichor_rt_memmem' .`)", ["-F", "ichor_rt_memmem", "."]),
    ("literal_ci", "Case-insensitive literal (`-F -i 'capability' .`)", ["-F", "-i", "capability", "."]),
    ("regex_fn", "Regex (`'fn [a-z_]+\\(' .`)", [r"fn [a-z_]+\(", "."]),
    ("count_matches", "Count per file (`-F -c 'unsafe' .`)", ["-F", "-c", "unsafe", "."]),
    ("files_with_matches", "Matching files (`-F -l 'unsafe' .`)", ["-F", "-l", "unsafe", "."]),
]


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def host_has_avx2() -> bool:
    try:
        cpuinfo = Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="ignore")
        return "avx2" in cpuinfo.lower()
    except OSError:
        return False


def select_bgrep_platform_key() -> str:
    sys_name = platform.system().lower()
    mach = platform.machine().lower()
    if sys_name == "linux" and mach in ("x86_64", "amd64"):
        return "linux-x64" if host_has_avx2() else "linux-x64-baseline"
    if sys_name == "linux" and mach in ("aarch64", "arm64"):
        return "linux-arm64"
    if sys_name == "darwin" and mach in ("aarch64", "arm64"):
        return "darwin-arm64"
    if sys_name == "darwin" and mach in ("x86_64", "amd64"):
        return "darwin-x64"
    raise RuntimeError(f"Unsupported host platform for bgrep download: {sys_name}/{mach}")


def ensure_bgrep(cache_dir: Path) -> tuple[Path, str, str]:
    """Downloads and SHA-256 verifies bgrep from the official stable manifest."""
    cache_dir.mkdir(parents=True, exist_ok=True)
    with urllib.request.urlopen(MANIFEST_URL, timeout=30) as resp:
        manifest = json.loads(resp.read().decode("utf-8"))

    rel = manifest["release"]
    version = rel["version"]
    plat_key = select_bgrep_platform_key()
    entry = rel["targets"][plat_key]
    url = entry["url"]
    if url.startswith("/"):
        url = "https://anoma.ly" + url
    expected_sha = entry["sha256"]

    archive_path = cache_dir / Path(url).name
    bin_path = cache_dir / "bgrep"

    if not archive_path.exists() or sha256_file(archive_path) != expected_sha:
        print(f"Downloading bgrep {version} ({plat_key}) from {url} ...", file=sys.stderr)
        urllib.request.urlretrieve(url, archive_path)
        actual_sha = sha256_file(archive_path)
        if actual_sha != expected_sha:
            raise RuntimeError(
                f"SHA-256 mismatch for {archive_path}: expected {expected_sha}, got {actual_sha}"
            )

    if not bin_path.exists():
        with tarfile.open(archive_path, "r:gz") as tf:
            member = next(m for m in tf.getmembers() if Path(m.name).name == "bgrep")
            src = tf.extractfile(member)
            assert src is not None
            bin_path.write_bytes(src.read())
        bin_path.chmod(0o755)

    return bin_path, version, expected_sha


def build_igrep(out_bin: Path) -> Path:
    ichor = REPO_ROOT / "target" / "release" / "ichor"
    if not ichor.exists():
        ichor = Path(shutil.which("ichor") or "ichor")
    print(f"Building apps/igrep --release -> {out_bin} ...", file=sys.stderr)
    subprocess.run(
        [str(ichor), "build", str(REPO_ROOT / "apps" / "igrep"), "--release", "-o", str(out_bin)],
        cwd=str(REPO_ROOT),
        check=True,
    )
    return out_bin


def percentile(sorted_vals: list[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = (len(sorted_vals) - 1) * p
    lo = math.floor(idx)
    hi = math.ceil(idx)
    if lo == hi:
        return sorted_vals[lo]
    return sorted_vals[lo] + (sorted_vals[hi] - sorted_vals[lo]) * (idx - lo)


def summarize(samples_ms: list[float]) -> dict[str, float]:
    s = sorted(samples_ms)
    q1 = percentile(s, 0.25)
    q3 = percentile(s, 0.75)
    return {
        "median_ms": statistics.median(s),
        "iqr_ms": q3 - q1,
        "p95_ms": percentile(s, 0.95),
        "min_ms": s[0],
        "max_ms": s[-1],
    }


def time_once(exe: Path, args: list[str], cwd: Path) -> float:
    t0 = time.perf_counter()
    subprocess.run(
        [str(exe)] + args,
        cwd=str(cwd),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return (time.perf_counter() - t0) * 1000.0


def main() -> int:
    parser = argparse.ArgumentParser(description="Benchmark igrep vs bgrep 0.1.10")
    parser.add_argument("--target", default=str(REPO_ROOT), help="Directory to search (default: repo root)")
    parser.add_argument("--samples", type=int, default=35, help="Timed samples per tool per workload (default: 35)")
    parser.add_argument("--warmup", type=int, default=5, help="Warmup runs per tool per workload (default: 5)")
    parser.add_argument("--igrep-bin", default=None, help="Path to prebuilt igrep binary")
    parser.add_argument("--bgrep-bin", default=None, help="Path to pre-downloaded bgrep binary")
    parser.add_argument("--cache-dir", default="/tmp/bgrep_dl", help="Cache directory for bgrep download")
    parser.add_argument("--include-rg", action="store_true", help="Also collect ripgrep (rg) reference timings if installed")
    parser.add_argument("--json-out", default=None, help="Optional path to write full JSON results")
    args = parser.parse_args()

    target = Path(args.target).resolve()

    if args.bgrep_bin:
        bgrep_bin = Path(args.bgrep_bin).resolve()
        bgrep_ver = subprocess.run([str(bgrep_bin), "--version"], capture_output=True, text=True).stdout.strip()
        bgrep_sha = sha256_file(bgrep_bin)
    else:
        bgrep_bin, bgrep_ver, bgrep_sha = ensure_bgrep(Path(args.cache_dir))

    if args.igrep_bin:
        igrep_bin = Path(args.igrep_bin).resolve()
    else:
        igrep_bin = build_igrep(Path(tempfile.gettempdir()) / "igrep_bench_bin")

    rg_bin: Path | None = None
    rg_ver = ""
    if args.include_rg and shutil.which("rg"):
        rg_bin = Path(shutil.which("rg") or "")
        rg_ver = subprocess.run([str(rg_bin), "--version"], capture_output=True, text=True).stdout.splitlines()[0]

    igrep_ver = subprocess.run([str(igrep_bin), "--version"], capture_output=True, text=True).stdout.strip()
    igrep_size = igrep_bin.stat().st_size
    bgrep_size = bgrep_bin.stat().st_size

    # Count target corpus stats via --files
    files_res = subprocess.run([str(igrep_bin), "--files", "."], cwd=str(target), capture_output=True)
    corpus_files = files_res.stdout.decode(errors="ignore").splitlines()
    corpus_bytes = 0
    for rel in corpus_files:
        try:
            corpus_bytes += (target / rel).stat().st_size
        except OSError:
            pass

    results = []
    for wid, label, wargs in WORKLOADS:
        # 1. Parity verification
        ri = subprocess.run([str(igrep_bin)] + wargs, cwd=str(target), capture_output=True)
        rb = subprocess.run([str(bgrep_bin)] + wargs, cwd=str(target), capture_output=True)
        li = sorted(ri.stdout.splitlines())
        lb = sorted(rb.stdout.splitlines())
        if ri.returncode != rb.returncode or li != lb:
            print(
                f"PARITY FAILURE on {wid}: rc=({ri.returncode},{rb.returncode}), lines=({len(li)},{len(lb)})",
                file=sys.stderr,
            )
            return 1

        # 2. Warmup
        for _ in range(args.warmup):
            time_once(igrep_bin, wargs, target)
            time_once(bgrep_bin, wargs, target)
            if rg_bin:
                time_once(rg_bin, wargs, target)

        # 3. ABBA-interleaved timed samples
        ig_times: list[float] = []
        bg_times: list[float] = []
        rg_times: list[float] = []
        # Run in ABBA pairs (each pair adds 2 samples per tool) plus odd remainder
        pairs = args.samples // 2
        for _ in range(pairs):
            ig_times.append(time_once(igrep_bin, wargs, target))
            bg_times.append(time_once(bgrep_bin, wargs, target))
            if rg_bin:
                rg_times.append(time_once(rg_bin, wargs, target))
            bg_times.append(time_once(bgrep_bin, wargs, target))
            ig_times.append(time_once(igrep_bin, wargs, target))
            if rg_bin:
                rg_times.append(time_once(rg_bin, wargs, target))
        if args.samples % 2 == 1:
            ig_times.append(time_once(igrep_bin, wargs, target))
            bg_times.append(time_once(bgrep_bin, wargs, target))
            if rg_bin:
                rg_times.append(time_once(rg_bin, wargs, target))

        ig_s = summarize(ig_times)
        bg_s = summarize(bg_times)
        speedup = bg_s["median_ms"] / ig_s["median_ms"] if ig_s["median_ms"] > 0 else 0.0
        row = {
            "id": wid,
            "label": label,
            "args": wargs,
            "matched_lines": len(li),
            "parity_exact": True,
            "igrep": ig_s,
            "bgrep": bg_s,
            "speedup_vs_bgrep": speedup,
        }
        if rg_bin:
            row["rg"] = summarize(rg_times)
        results.append(row)

    # Print summary
    print(f"# igrep vs bgrep Benchmark Results")
    print()
    print(f"- **Host**: `{platform.system()} {platform.machine()}` ({os.cpu_count()} logical CPUs, AVX2={host_has_avx2()})")
    print(f"- **Corpus**: `{target}` ({len(corpus_files)} searchable files, {corpus_bytes / (1024 * 1024):.2f} MiB)")
    print(f"- **igrep**: `{igrep_ver}` — **{igrep_size / 1024:.1f} KiB** (`{igrep_size:,}` bytes)")
    print(f"- **bgrep**: `{bgrep_ver}` — **{bgrep_size / (1024 * 1024):.2f} MiB** (`{bgrep_size:,}` bytes, SHA-256 `{bgrep_sha[:16]}...`)")
    if rg_bin:
        print(f"- **rg (reference)**: `{rg_ver}`")
    print(f"- **Protocol**: {args.warmup} warmups + {args.samples} ABBA-interleaved wall-clock samples; 100% exact sorted-output parity verified on every workload.")
    print()

    if rg_bin:
        print("| Workload | Lines | Parity | `igrep` med (IQR / p95) | `bgrep 0.1.10` med (IQR / p95) | `igrep` vs `bgrep` | `rg` med |")
        print("| --- | ---: | :---: | ---: | ---: | ---: | ---: |")
    else:
        print("| Workload | Lines | Parity | `igrep` med (IQR / p95) | `bgrep 0.1.10` med (IQR / p95) | `igrep` vs `bgrep` |")
        print("| --- | ---: | :---: | ---: | ---: | ---: |")

    speedups = []
    for r in results:
        ig = r["igrep"]
        bg = r["bgrep"]
        sp = r["speedup_vs_bgrep"]
        speedups.append(sp)
        ig_col = f"{ig['median_ms']:.2f} ms ({ig['iqr_ms']:.2f} / {ig['p95_ms']:.2f})"
        bg_col = f"{bg['median_ms']:.2f} ms ({bg['iqr_ms']:.2f} / {bg['p95_ms']:.2f})"
        if rg_bin:
            rg_col = f"{r['rg']['median_ms']:.2f} ms"
            print(f"| {r['label']} | {r['matched_lines']} | exact | {ig_col} | {bg_col} | **{sp:.2f}x** | {rg_col} |")
        else:
            print(f"| {r['label']} | {r['matched_lines']} | exact | {ig_col} | {bg_col} | **{sp:.2f}x** |")

    geomean = math.exp(sum(math.log(x) for x in speedups) / len(speedups))
    print()
    print(f"- **Geometric mean speedup (`igrep` vs `bgrep 0.1.10`)**: **{geomean:.2f}x**")
    print(f"- **Binary size ratio (`bgrep / igrep`)**: **{bgrep_size / igrep_size:.1f}x smaller** (`{igrep_size / 1024:.1f} KiB` vs `{bgrep_size / (1024 * 1024):.2f} MiB`)")

    if args.json_out:
        payload = {
            "host": {
                "system": platform.system(),
                "machine": platform.machine(),
                "cpus": os.cpu_count(),
                "avx2": host_has_avx2(),
            },
            "corpus": {
                "path": str(target),
                "files": len(corpus_files),
                "bytes": corpus_bytes,
            },
            "binaries": {
                "igrep": {"version": igrep_ver, "bytes": igrep_size},
                "bgrep": {"version": bgrep_ver, "bytes": bgrep_size, "sha256": bgrep_sha},
            },
            "samples": args.samples,
            "warmup": args.warmup,
            "geomean_speedup_vs_bgrep": geomean,
            "workloads": results,
        }
        Path(args.json_out).write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    return 0


if __name__ == "__main__":
    sys.exit(main())
