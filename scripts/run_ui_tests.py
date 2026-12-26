#!/usr/bin/env python3
"""Compiler-agnostic golden UI regression test runner for Ichor (.ichor).

Discovers the compiled `ichor` binary and runs all `.ichor` fixtures under:
  - tests/compile-pass/ : must compile cleanly (exit 0); optional .stdout/.stderr golden check
  - tests/compile-fail/ : must fail compilation (non-zero exit), match inline
                          `//~ ERROR: <msg>` and `//~ WARNING: <msg>` span annotations,
                          and match paired `.stderr` golden snapshots
  - tests/run-pass/     : must compile (exit 0) and execute cleanly (exit 0); optional .stdout/.stderr golden check
  - tests/run-fail/     : must compile (exit 0) and fail at runtime (non-zero exit); optional .stderr/.stdout golden check

Exit codes:
  0: all selected tests passed (or blessed)
  1: one or more tests failed
  2: invalid CLI arguments or harness error
"""

from __future__ import annotations

import argparse
import concurrent.futures
import difflib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple

SUITES = ("compile-pass", "compile-fail", "run-pass", "run-fail")
INLINE_ANNOTATION_RE = re.compile(r"//~(\^*)?\s*(ERROR|WARNING)\s*:\s*(.+?)\s*$")
DIAG_LINE_RE = re.compile(r":(\d+):(\d+)")
ARROW_LINE_RE = re.compile(r"-->\s*[^:\n]+:(\d+):(\d+)")


@dataclass
class SpanExpectation:
    line: int
    level: str  # "ERROR" or "WARNING"
    message: str


@dataclass
class UiTestCase:
    suite: str
    path: Path
    name: str
    expectations: List[SpanExpectation] = field(default_factory=list)


@dataclass
class UiTestResult:
    suite: str
    name: str
    file: str
    status: str  # "passed", "failed", "blessed"
    duration_ms: int
    message: Optional[str] = None
    diff: Optional[str] = None


def repo_root_from_script() -> Path:
    return Path(__file__).resolve().parent.parent


def discover_compiler(explicit: Optional[str], repo_root: Path) -> Optional[Path]:
    if explicit:
        candidate = Path(explicit)
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
        which = shutil.which(explicit)
        return Path(which) if which else None

    env_bin = os.environ.get("ICHOR_BIN")
    if env_bin:
        candidate = Path(env_bin)
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
        which = shutil.which(env_bin)
        if which:
            return Path(which)

    for rel in ("target/release/ichor", "target/debug/ichor"):
        candidate = repo_root / rel
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate

    which = shutil.which("ichor")
    return Path(which) if which else None


def normalize_output(
    text: str,
    repo_root: Path,
    tests_root: Path,
    temp_dir: Optional[Path] = None,
) -> str:
    """Normalize absolute workspace and temp paths to stable relative placeholders."""
    norm = text.replace("\r\n", "\n")

    # Replace resolved and unresolved forms of temp_dir, tests_root, and repo_root
    replacements: List[Tuple[str, str]] = []
    if temp_dir is not None:
        for p in {str(temp_dir), str(temp_dir.resolve())}:
            replacements.append((p.replace("\\", "/"), "$TMPDIR"))
            replacements.append((p, "$TMPDIR"))

    for p in {str(tests_root), str(tests_root.resolve())}:
        replacements.append((p.replace("\\", "/") + "/", "$TESTS/"))
        replacements.append((p + os.sep, "$TESTS/"))
        replacements.append((p, "$TESTS"))

    for p in {str(repo_root), str(repo_root.resolve())}:
        replacements.append((p.replace("\\", "/") + "/", "$DIR/"))
        replacements.append((p + os.sep, "$DIR/"))
        replacements.append((p, "$DIR"))

    # Sort longest-first so more specific paths match before prefixes
    replacements.sort(key=lambda kv: len(kv[0]), reverse=True)
    for old, new in replacements:
        if old:
            norm = norm.replace(old, new)

    # Normalize any remaining Windows-style path separators in normalized placeholders
    norm = re.sub(r"(\$DIR|\$TESTS|\$TMPDIR)([^\s\n]*)", lambda m: m.group(0).replace("\\", "/"), norm)
    return norm


def parse_inline_annotations(path: Path) -> List[SpanExpectation]:
    expectations: List[SpanExpectation] = []
    lines = path.read_text(encoding="utf-8").splitlines()
    for idx, line in enumerate(lines, start=1):
        m = INLINE_ANNOTATION_RE.search(line)
        if not m:
            continue
        carets = m.group(1) or ""
        level = m.group(2).upper()
        message = m.group(3).strip()
        target_line = max(1, idx - len(carets))
        expectations.append(SpanExpectation(line=target_line, level=level, message=message))
    return expectations


def verify_inline_expectations(
    expectations: Sequence[SpanExpectation],
    stderr: str,
) -> List[str]:
    """Verify every `//~ ERROR:` / `//~ WARNING:` matches a diagnostic on the expected line."""
    errors: List[str] = []
    if not expectations:
        return errors

    # Group diagnostic blocks from stderr. Each diagnostic begins with `error[` / `warning[` / `error:` / `warning:`
    # or contains `file:line:col: error[...]`.
    blocks: List[str] = []
    current: List[str] = []
    for raw_line in stderr.splitlines():
        is_header = bool(
            re.match(r"^(error|warning)(\[[^\]]+\])?:", raw_line)
            or re.search(r":\d+:\d+:\s*(error|warning)", raw_line)
        )
        if is_header and current:
            blocks.append("\n".join(current))
            current = [raw_line]
        else:
            current.append(raw_line)
    if current:
        blocks.append("\n".join(current))

    for exp in expectations:
        level_lc = exp.level.lower()
        matched = False
        for block in blocks:
            block_lc = block.lower()
            if level_lc not in block_lc:
                continue
            if exp.message not in block:
                continue
            # Check that the diagnostic references the expected line number
            line_nums = set()
            for m in ARROW_LINE_RE.finditer(block):
                line_nums.add(int(m.group(1)))
            for m in DIAG_LINE_RE.finditer(block):
                line_nums.add(int(m.group(1)))
            if exp.line in line_nums:
                matched = True
                break
        if not matched:
            errors.append(
                f"expected {exp.level} on line {exp.line} matching `{exp.message}` not found in stderr"
            )
    return errors


def compare_or_bless_snapshot(
    snapshot_path: Path,
    actual: str,
    bless: bool,
    required: bool,
) -> Tuple[str, Optional[str]]:
    """Returns (status, diff_or_error) where status is 'ok', 'blessed', or 'mismatch'."""
    if bless:
        if required or snapshot_path.exists() or actual:
            snapshot_path.write_text(actual, encoding="utf-8")
            return "blessed", None
        return "ok", None

    if not snapshot_path.exists():
        if required:
            return (
                "mismatch",
                f"missing golden snapshot `{snapshot_path.name}` (run with `--bless` to generate)",
            )
        return "ok", None

    expected = snapshot_path.read_text(encoding="utf-8").replace("\r\n", "\n")
    if actual == expected:
        return "ok", None

    diff = "".join(
        difflib.unified_diff(
            expected.splitlines(keepends=True),
            actual.splitlines(keepends=True),
            fromfile=f"expected/{snapshot_path.name}",
            tofile=f"actual/{snapshot_path.name}",
        )
    )
    return "mismatch", diff


def collect_ui_tests(
    tests_root: Path,
    suites: Sequence[str],
    filter_pat: Optional[str],
) -> Tuple[List[UiTestCase], List[str]]:
    cases: List[UiTestCase] = []
    errors: List[str] = []
    for suite in suites:
        suite_dir = tests_root / suite
        if not suite_dir.is_dir():
            errors.append(f"missing UI test suite directory: {suite_dir}")
            continue
        for entry in sorted(suite_dir.rglob("*.ichor")):
            rel = entry.relative_to(suite_dir)
            name = f"{suite}/{rel.with_suffix('').as_posix()}"
            if filter_pat and filter_pat not in name:
                continue
            expectations = parse_inline_annotations(entry) if suite == "compile-fail" else []
            cases.append(
                UiTestCase(
                    suite=suite,
                    path=entry,
                    name=name,
                    expectations=expectations,
                )
            )
    return cases, errors


def run_single_test(
    case: UiTestCase,
    compiler: Path,
    repo_root: Path,
    tests_root: Path,
    bless: bool,
    timeout_seconds: float,
) -> UiTestResult:
    start = time.monotonic()
    rel_file = str(case.path)
    try:
        rel_file = case.path.relative_to(repo_root).as_posix()
    except ValueError:
        pass

    with tempfile.TemporaryDirectory(prefix="ichor_ui_") as tmp_str:
        tmp_dir = Path(tmp_str)
        stderr_snap = case.path.with_suffix(".stderr")
        stdout_snap = case.path.with_suffix(".stdout")

        if case.suite == "compile-fail":
            cmd = [str(compiler), "check", str(case.path), "--color=never"]
            try:
                proc = subprocess.run(
                    cmd,
                    cwd=str(tmp_dir),
                    capture_output=True,
                    text=True,
                    timeout=timeout_seconds,
                    check=False,
                )
            except subprocess.TimeoutExpired:
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=int((time.monotonic() - start) * 1000),
                    message=f"timed out after {timeout_seconds:.1f}s",
                )

            if proc.returncode == 0:
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=int((time.monotonic() - start) * 1000),
                    message="expected non-zero exit code for compile-fail fixture, but compiler exited 0",
                )

            norm_stderr = normalize_output(proc.stderr or "", repo_root, tests_root, tmp_dir)
            inline_errs = verify_inline_expectations(case.expectations, norm_stderr)
            if inline_errs:
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=int((time.monotonic() - start) * 1000),
                    message="; ".join(inline_errs),
                    diff=norm_stderr,
                )

            snap_status, snap_diff = compare_or_bless_snapshot(
                stderr_snap, norm_stderr, bless=bless, required=True
            )
            elapsed_ms = int((time.monotonic() - start) * 1000)
            if snap_status == "mismatch":
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=elapsed_ms,
                    message="stderr snapshot mismatch",
                    diff=snap_diff,
                )
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="blessed" if snap_status == "blessed" else "passed",
                duration_ms=elapsed_ms,
            )

        # compile-pass, run-pass, run-fail all compile to an isolated binary first
        out_bin = tmp_dir / "fixture_bin"
        build_cmd = [
            str(compiler),
            "build",
            str(case.path),
            "-o",
            str(out_bin),
            "--color=never",
        ]
        try:
            build_proc = subprocess.run(
                build_cmd,
                cwd=str(tmp_dir),
                capture_output=True,
                text=True,
                timeout=timeout_seconds,
                check=False,
            )
        except subprocess.TimeoutExpired:
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="failed",
                duration_ms=int((time.monotonic() - start) * 1000),
                message=f"compilation timed out after {timeout_seconds:.1f}s",
            )

        if build_proc.returncode != 0:
            norm_err = normalize_output(build_proc.stderr or "", repo_root, tests_root, tmp_dir)
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="failed",
                duration_ms=int((time.monotonic() - start) * 1000),
                message=f"expected compilation to succeed, exited {build_proc.returncode}",
                diff=norm_err,
            )

        if case.suite == "compile-pass":
            norm_stderr = normalize_output(build_proc.stderr or "", repo_root, tests_root, tmp_dir)
            snap_status, snap_diff = compare_or_bless_snapshot(
                stderr_snap, norm_stderr, bless=bless, required=False
            )
            elapsed_ms = int((time.monotonic() - start) * 1000)
            if snap_status == "mismatch":
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=elapsed_ms,
                    message="stderr snapshot mismatch",
                    diff=snap_diff,
                )
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="blessed" if snap_status == "blessed" else "passed",
                duration_ms=elapsed_ms,
            )

        # Execute compiled binary for run-pass / run-fail
        try:
            run_proc = subprocess.run(
                [str(out_bin)],
                cwd=str(tmp_dir),
                capture_output=True,
                text=True,
                timeout=timeout_seconds,
                check=False,
            )
        except subprocess.TimeoutExpired:
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="failed",
                duration_ms=int((time.monotonic() - start) * 1000),
                message=f"execution timed out after {timeout_seconds:.1f}s",
            )

        norm_stdout = normalize_output(run_proc.stdout or "", repo_root, tests_root, tmp_dir)
        norm_stderr = normalize_output(run_proc.stderr or "", repo_root, tests_root, tmp_dir)
        elapsed_ms = int((time.monotonic() - start) * 1000)

        if case.suite == "run-pass":
            if run_proc.returncode != 0:
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=elapsed_ms,
                    message=f"expected run-pass exit 0, got {run_proc.returncode}",
                    diff=norm_stderr or norm_stdout,
                )
            s_out, d_out = compare_or_bless_snapshot(
                stdout_snap, norm_stdout, bless=bless, required=False
            )
            if s_out == "mismatch":
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=elapsed_ms,
                    message="stdout snapshot mismatch",
                    diff=d_out,
                )
            s_err, d_err = compare_or_bless_snapshot(
                stderr_snap, norm_stderr, bless=bless, required=False
            )
            if s_err == "mismatch":
                return UiTestResult(
                    suite=case.suite,
                    name=case.name,
                    file=rel_file,
                    status="failed",
                    duration_ms=elapsed_ms,
                    message="stderr snapshot mismatch",
                    diff=d_err,
                )
            blessed_any = s_out == "blessed" or s_err == "blessed"
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="blessed" if blessed_any else "passed",
                duration_ms=elapsed_ms,
            )

        # run-fail
        if run_proc.returncode == 0:
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="failed",
                duration_ms=elapsed_ms,
                message="expected non-zero runtime exit code for run-fail fixture, got 0",
            )
        s_err, d_err = compare_or_bless_snapshot(
            stderr_snap, norm_stderr, bless=bless, required=False
        )
        if s_err == "mismatch":
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="failed",
                duration_ms=elapsed_ms,
                message="stderr snapshot mismatch",
                diff=d_err,
            )
        s_out, d_out = compare_or_bless_snapshot(
            stdout_snap, norm_stdout, bless=bless, required=False
        )
        if s_out == "mismatch":
            return UiTestResult(
                suite=case.suite,
                name=case.name,
                file=rel_file,
                status="failed",
                duration_ms=elapsed_ms,
                message="stdout snapshot mismatch",
                diff=d_out,
            )
        blessed_any = s_err == "blessed" or s_out == "blessed"
        return UiTestResult(
            suite=case.suite,
            name=case.name,
            file=rel_file,
            status="blessed" if blessed_any else "passed",
            duration_ms=elapsed_ms,
        )


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run Ichor golden UI regression suites (compile-pass, compile-fail, run-pass, run-fail)."
    )
    parser.add_argument(
        "--tests-dir",
        type=Path,
        default=None,
        help="Root directory containing compile-pass/, compile-fail/, run-pass/, run-fail/ (default: tests/)",
    )
    parser.add_argument(
        "--compiler",
        type=str,
        default=None,
        help="Explicit path to the ichor compiler binary",
    )
    parser.add_argument(
        "--suite",
        action="append",
        choices=SUITES,
        default=None,
        help="Run only the specified suite(s) (repeatable)",
    )
    parser.add_argument(
        "--filter",
        type=str,
        default=None,
        help="Run only UI tests whose name contains this substring",
    )
    parser.add_argument(
        "--bless",
        action="store_true",
        help="Regenerate .stderr / .stdout golden snapshot files",
    )
    parser.add_argument(
        "--jobs",
        "-j",
        type=int,
        default=max(1, os.cpu_count() or 4),
        help="Maximum number of parallel worker threads",
    )
    parser.add_argument(
        "--format",
        choices=("pretty", "json"),
        default="pretty",
        help="Output format (default: pretty)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=20.0,
        help="Per-fixture subprocess timeout in seconds (default: 20.0)",
    )
    parser.add_argument(
        "--require-compiler",
        action="store_true",
        help="Fail with exit code 2 if no compiler binary is found",
    )
    return parser.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    try:
        args = parse_args(argv)
    except SystemExit as exc:
        # argparse exits with 2 on invalid CLI arguments, 0 on --help
        return int(exc.code) if isinstance(exc.code, int) else 2

    if args.jobs <= 0:
        print("error: `--jobs` must be a positive integer", file=sys.stderr)
        return 2

    repo_root = repo_root_from_script()
    tests_root = (
        args.tests_dir.resolve()
        if args.tests_dir is not None
        else (repo_root / "tests")
    )
    selected_suites = tuple(args.suite) if args.suite else SUITES

    compiler = discover_compiler(args.compiler, repo_root)
    if compiler is None:
        print(
            "error: Ichor compiler binary not found (checked --compiler, ICHOR_BIN, "
            "target/release/ichor, target/debug/ichor, PATH). Build with `cargo build --bin ichor`.",
            file=sys.stderr,
        )
        return 2

    cases, collect_errors = collect_ui_tests(tests_root, selected_suites, args.filter)
    if collect_errors:
        for err in collect_errors:
            print(f"error: {err}", file=sys.stderr)
        return 2

    start = time.monotonic()
    results_map: Dict[int, UiTestResult] = {}
    worker_count = min(args.jobs, max(1, len(cases)))

    with concurrent.futures.ThreadPoolExecutor(max_workers=worker_count) as pool:
        future_to_idx = {
            pool.submit(
                run_single_test,
                case,
                compiler,
                repo_root,
                tests_root,
                args.bless,
                args.timeout,
            ): idx
            for idx, case in enumerate(cases)
        }
        for future in concurrent.futures.as_completed(future_to_idx):
            idx = future_to_idx[future]
            results_map[idx] = future.result()

    results = [results_map[i] for i in range(len(cases))]
    passed = sum(1 for r in results if r.status in ("passed", "blessed"))
    failed = sum(1 for r in results if r.status == "failed")
    blessed = sum(1 for r in results if r.status == "blessed")
    elapsed_ms = int((time.monotonic() - start) * 1000)

    if args.format == "json":
        payload = {
            "schema_version": "1.0.0",
            "status": "ok" if failed == 0 else "failed",
            "compiler": str(compiler),
            "summary": {
                "total": len(results),
                "passed": passed,
                "failed": failed,
                "blessed": blessed,
                "duration_ms": elapsed_ms,
            },
            "tests": [
                {
                    "suite": r.suite,
                    "name": r.name,
                    "file": r.file,
                    "status": r.status,
                    "duration_ms": r.duration_ms,
                    "message": r.message,
                }
                for r in results
            ],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(f"Running {len(results)} UI test(s) with `{compiler}`...")
        for r in results:
            tag = r.status.upper()
            if r.status == "failed":
                print(f"  FAIL    {r.name}: {r.message}", file=sys.stderr)
                if r.diff:
                    for line in r.diff.splitlines():
                        print(f"    {line}", file=sys.stderr)
            else:
                print(f"  {tag:<7} {r.name}")
        print(
            f"UI test summary: {passed} passed, {failed} failed"
            + (f" ({blessed} blessed)" if blessed else "")
            + f" ({len(results)} total) in {elapsed_ms / 1000.0:.2f}s"
        )

    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
