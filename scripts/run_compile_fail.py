#!/usr/bin/env python3
"""Compiler-agnostic compile-fail runner for Ichor (.ichor) safety fixtures.

Discovers the Ichor compiler binary (via --compiler, ICHOR_BIN, ./target/release/ichor,
./target/debug/ichor, or PATH) and verifies that every `.ichor` fixture under
`tests/compile_fail/` fails compilation with a non-zero exit code and matches all
declared diagnostic expectations.

Supports a bootstrap mode that validates fixture metadata when no compiler binary is
present, while refusing to silently pass in bootstrap mode once a compiler binary exists.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import List, Optional, Sequence, Tuple


ANNOTATION_RE = re.compile(r"^\s*//\s*([a-zA-Z0-9_-]+)\s*:\s*(.+?)\s*$")
ERROR_CODE_RE = re.compile(r"^E\d{4}$")
ALLOWED_NON_FIXTURE_FILES = {"README.md"}


@dataclass
class FixtureSpec:
    path: Path
    category: Optional[str] = None
    description: Optional[str] = None
    expect_errors: List[str] = field(default_factory=list)
    expect_substrings: List[str] = field(default_factory=list)
    expect_patterns: List[str] = field(default_factory=list)
    skip_marker: Optional[str] = None
    has_safety_review: bool = False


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


def parse_fixture(path: Path) -> Tuple[FixtureSpec, List[str]]:
    spec = FixtureSpec(path=path)
    errors: List[str] = []

    if path.suffix != ".ichor":
        errors.append(f"{path}: fixture must use the `.ichor` file extension")
        return spec, errors

    content = path.read_text(encoding="utf-8")
    if not content.strip():
        errors.append(f"{path}: fixture file is empty")
        return spec, errors

    for line_no, raw_line in enumerate(content.splitlines(), start=1):
        stripped = raw_line.strip()
        if "SAFETY-REVIEW:" in stripped:
            spec.has_safety_review = True
        match = ANNOTATION_RE.match(raw_line)
        if not match:
            continue
        key = match.group(1).lower()
        val = match.group(2).strip()
        if key == "category":
            spec.category = val
        elif key == "description":
            spec.description = val
        elif key == "expect-error":
            if not ERROR_CODE_RE.match(val):
                errors.append(
                    f"{path}:{line_no}: invalid expect-error code `{val}` (expected E0XXX)"
                )
            spec.expect_errors.append(val)
        elif key == "expect-substring":
            spec.expect_substrings.append(val)
        elif key == "expect-pattern":
            try:
                re.compile(val)
            except re.error as exc:
                errors.append(f"{path}:{line_no}: invalid regex in expect-pattern `{val}`: {exc}")
            spec.expect_patterns.append(val)
        elif key in ("skip", "skip-compile-fail", "xfail", "ignore"):
            spec.skip_marker = f"{key}: {val}"

    if not (spec.expect_errors or spec.expect_substrings or spec.expect_patterns):
        errors.append(
            f"{path}: missing diagnostic assertion (add `// expect-error:`, `// expect-substring:`, or `// expect-pattern:`)"
        )

    if spec.skip_marker and not spec.has_safety_review:
        errors.append(
            f"{path}: skipped fixture (`{spec.skip_marker}`) requires an explicit `// SAFETY-REVIEW:` justification"
        )

    return spec, errors


def collect_fixtures(fixtures_dir: Path) -> Tuple[List[Path], List[str]]:
    errors: List[str] = []
    if not fixtures_dir.is_dir():
        return [], [f"compile-fail directory does not exist: {fixtures_dir}"]

    fixtures: List[Path] = []
    for entry in sorted(fixtures_dir.rglob("*")):
        if entry.is_dir():
            continue
        if entry.name in ALLOWED_NON_FIXTURE_FILES:
            continue
        if entry.suffix != ".ichor":
            errors.append(
                f"{entry}: unexpected non-`.ichor` file in compile-fail suite"
            )
            continue
        fixtures.append(entry)

    if not fixtures:
        errors.append(f"no `.ichor` fixtures found in {fixtures_dir}")

    return fixtures, errors


def run_fixture(
    compiler: Path,
    spec: FixtureSpec,
    subcommand: str,
    extra_args: Sequence[str],
    timeout_seconds: float,
) -> Tuple[bool, str]:
    cmd = [str(compiler)]
    if subcommand:
        cmd.append(subcommand)
    cmd.append(str(spec.path))
    cmd.extend(extra_args)

    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout_seconds,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return False, f"timed out after {timeout_seconds:.1f}s running: {' '.join(cmd)}"
    except OSError as exc:
        return False, f"failed to execute compiler `{compiler}`: {exc}"

    combined = (proc.stderr or "") + ("\n" + proc.stdout if proc.stdout else "")

    if proc.returncode == 0:
        return (
            False,
            "expected non-zero exit code (compilation rejection), but compiler exited 0",
        )

    missing: List[str] = []
    for code in spec.expect_errors:
        if f"error[{code}]" not in combined and code not in combined:
            missing.append(f"expected error code `{code}` not found in diagnostics")

    for sub in spec.expect_substrings:
        if sub not in combined:
            missing.append(f"expected substring `{sub}` not found in diagnostics")

    for pat in spec.expect_patterns:
        if not re.search(pat, combined, flags=re.MULTILINE):
            missing.append(f"expected pattern /{pat}/ did not match diagnostics")

    if missing:
        snippet = "\n".join("    " + line for line in combined.strip().splitlines()[:12])
        return False, "; ".join(missing) + (f"\n  actual output:\n{snippet}" if snippet else "")

    return True, f"rejected as expected (exit {proc.returncode})"


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run Ichor (.ichor) compile-fail negative safety fixtures."
    )
    parser.add_argument(
        "--fixtures-dir",
        type=Path,
        default=None,
        help="Path to compile-fail fixtures directory (default: tests/compile_fail)",
    )
    parser.add_argument(
        "--compiler",
        type=str,
        default=None,
        help="Explicit path to the Ichor compiler binary",
    )
    parser.add_argument(
        "--subcommand",
        type=str,
        default="check",
        help="Compiler subcommand to invoke (default: check; pass '' to omit)",
    )
    parser.add_argument(
        "--extra-arg",
        action="append",
        default=None,
        help="Extra argument(s) passed to the compiler (default: --color=never)",
    )
    parser.add_argument(
        "--bootstrap",
        action="store_true",
        help="Validate fixture metadata only when no compiler binary is available; fails if a compiler binary exists",
    )
    parser.add_argument(
        "--require-compiler",
        action="store_true",
        help="Fail if no Ichor compiler binary is found (disables bootstrap fallback)",
    )
    parser.add_argument(
        "--disable-compiler-discovery",
        action="store_true",
        help="Disable automatic compiler discovery (for testing bootstrap mode)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=15.0,
        help="Per-fixture compiler timeout in seconds (default: 15.0)",
    )
    args = parser.parse_args(argv)

    repo_root = repo_root_from_script()
    fixtures_dir = (
        args.fixtures_dir.resolve()
        if args.fixtures_dir is not None
        else (repo_root / "tests" / "compile_fail")
    )
    extra_args = args.extra_arg if args.extra_arg is not None else ["--color=never"]

    start = time.monotonic()
    fixture_paths, collect_errors = collect_fixtures(fixtures_dir)
    if collect_errors:
        for err in collect_errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    specs: List[FixtureSpec] = []
    meta_errors: List[str] = []
    for path in fixture_paths:
        spec, errs = parse_fixture(path)
        specs.append(spec)
        meta_errors.extend(errs)

    if meta_errors:
        for err in meta_errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    compiler: Optional[Path] = None
    if not args.disable_compiler_discovery:
        compiler = discover_compiler(args.compiler, repo_root)
    elif args.compiler:
        compiler = discover_compiler(args.compiler, repo_root)

    if args.bootstrap:
        if compiler is not None:
            print(
                f"ERROR: --bootstrap mode refused because compiler binary exists at `{compiler}`. "
                "Run without --bootstrap to execute compile-fail checks against the compiler.",
                file=sys.stderr,
            )
            return 2
        elapsed = time.monotonic() - start
        print(
            f"[bootstrap] Validated metadata for {len(specs)} `.ichor` compile-fail fixture(s) "
            f"in {elapsed:.2f}s (no compiler binary present)."
        )
        return 0

    if compiler is None:
        if args.require_compiler:
            print(
                "ERROR: Ichor compiler binary not found (checked --compiler, ICHOR_BIN, "
                "target/release/ichor, target/debug/ichor, PATH). Build with `cargo build --bin ichor`.",
                file=sys.stderr,
            )
            return 2
        elapsed = time.monotonic() - start
        print(
            f"[bootstrap] No compiler binary found; validated metadata for {len(specs)} `.ichor` "
            f"fixture(s) in {elapsed:.2f}s."
        )
        return 0

    print(f"Running {len(specs)} compile-fail `.ichor` fixture(s) with `{compiler}`...")
    passed = 0
    failed = 0
    for spec in specs:
        rel = spec.path
        try:
            rel = spec.path.relative_to(repo_root)
        except ValueError:
            pass

        if spec.skip_marker:
            print(f"  SKIP  {rel} ({spec.skip_marker}, SAFETY-REVIEW present)")
            passed += 1
            continue

        ok, msg = run_fixture(compiler, spec, args.subcommand, extra_args, args.timeout)
        if ok:
            print(f"  PASS  {rel} [{', '.join(spec.expect_errors) or 'pattern'}]")
            passed += 1
        else:
            print(f"  FAIL  {rel}: {msg}", file=sys.stderr)
            failed += 1

    elapsed = time.monotonic() - start
    print(
        f"Compile-fail summary: {passed} passed, {failed} failed ({len(specs)} total) in {elapsed:.2f}s"
    )
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
