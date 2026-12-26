#!/usr/bin/env python3
"""CI safety ratchet check for Brustl-Labs/Ichor.

Enforces three invariants on pull requests and pushes to `main`:
1. `SECURITY.md` exists at the repository root and contains required vulnerability
   disclosure, triage timeline, safety scope, and pre-alpha soundness gap sections.
2. `tests/compile_fail/` contains valid `.ichor` fixtures and no fixture is skipped
   without an explicit `// SAFETY-REVIEW:` justification.
3. Git diff ratchet:
   - Blocks deletion (or moving out) of any `tests/compile_fail/*.ichor` fixture.
   - Blocks newly added unannotated safety bypasses or skipped safety tests
     (`unsafe {`, `unsafe fn`, `extern "..."`, `#[ignore]`, `skip-compile-fail`,
     `xfail`) unless accompanied by an explicit `// SAFETY:` or `// SAFETY-REVIEW:`
     marker on the same or immediately preceding line.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path
from typing import List, Optional, Sequence, Tuple


REQUIRED_SECURITY_PATTERNS: Sequence[Tuple[str, str]] = (
    ("GitHub Security Advisories", r"security/advisories|Security Advisories"),
    ("Triage timelines", r"(?i)triage.*timeline|acknowledgment"),
    ("Covered components / safety scope", r"(?i)covered components|safety scope"),
    ("Known pre-alpha soundness gaps", r"(?i)known pre-alpha.*gaps"),
)

REVIEW_MARKER_RE = re.compile(r"//\s*SAFETY(?:-REVIEW)?\s*:")

# Patterns checked in non-fixture `.rs` and `.ichor` additions
UNSAFE_BYPASS_PATTERNS: Sequence[Tuple[str, re.Pattern[str]]] = (
    ("unannotated `unsafe` block", re.compile(r"\bunsafe\s*\{")),
    ("unannotated `unsafe fn`", re.compile(r"\bunsafe\s+fn\b")),
    ("unannotated `extern` FFI declaration", re.compile(r'\bextern\s+"[^"]*"')),
)

# Patterns checked across ALL `.rs` and `.ichor` additions (including tests)
SKIPPED_TEST_PATTERNS: Sequence[Tuple[str, re.Pattern[str]]] = (
    ("unannotated `#[ignore]` test skip", re.compile(r"#\[\s*ignore\b")),
    ("unannotated compile-fail skip", re.compile(r"\b(?:skip-compile-fail|xfail)\s*:")),
)

# Directories where negative fixtures intentionally contain unsafe/extern syntax
NEGATIVE_FIXTURE_PREFIXES = (
    "tests/compile_fail/",
    "tests/conformance/",
)


def repo_root_from_script() -> Path:
    return Path(__file__).resolve().parent.parent


def check_security_md(repo_root: Path) -> List[str]:
    errors: List[str] = []
    sec_path = repo_root / "SECURITY.md"
    if not sec_path.is_file():
        return ["SECURITY.md is missing from the repository root"]

    content = sec_path.read_text(encoding="utf-8")
    for label, pattern in REQUIRED_SECURITY_PATTERNS:
        if not re.search(pattern, content):
            errors.append(f"SECURITY.md is missing required section/content: {label}")
    return errors


def check_compile_fail_dir(repo_root: Path) -> List[str]:
    errors: List[str] = []
    cf_dir = repo_root / "tests" / "compile_fail"
    if not cf_dir.is_dir():
        return ["tests/compile_fail/ directory is missing"]

    fixtures = [p for p in sorted(cf_dir.rglob("*")) if p.is_file() and p.name != "README.md"]
    if not fixtures:
        return ["tests/compile_fail/ contains no `.ichor` fixtures"]

    for path in fixtures:
        if path.suffix != ".ichor":
            errors.append(
                f"{path.relative_to(repo_root)}: compile-fail fixture must use `.ichor` extension"
            )
            continue
        text = path.read_text(encoding="utf-8")
        if re.search(r"//\s*(?:skip|skip-compile-fail|xfail|ignore)\s*:", text, re.IGNORECASE):
            if not REVIEW_MARKER_RE.search(text):
                errors.append(
                    f"{path.relative_to(repo_root)}: skipped compile-fail fixture missing `// SAFETY-REVIEW:` marker"
                )
    return errors


def run_git(repo_root: Path, git_args: Sequence[str]) -> str:
    proc = subprocess.run(
        ["git", *git_args],
        cwd=str(repo_root),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git {' '.join(git_args)} failed: {proc.stderr.strip()}")
    return proc.stdout


def check_name_status(name_status_text: str) -> List[str]:
    errors: List[str] = []
    for raw_line in name_status_text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split("\t")
        status = parts[0]
        if status == "D" and len(parts) >= 2:
            deleted = parts[1]
            if deleted.startswith("tests/compile_fail/") and deleted.endswith(".ichor"):
                errors.append(
                    f"ratchet violation: compile-fail fixture `{deleted}` was deleted; "
                    "removing safety regression tests is blocked by CI"
                )
        elif status.startswith("R") and len(parts) >= 3:
            old_path, new_path = parts[1], parts[2]
            if old_path.startswith("tests/compile_fail/") and old_path.endswith(".ichor"):
                if not (new_path.startswith("tests/compile_fail/") and new_path.endswith(".ichor")):
                    errors.append(
                        f"ratchet violation: compile-fail fixture `{old_path}` was moved out of "
                        f"`tests/compile_fail/` to `{new_path}`"
                    )
    return errors


def is_code_file(path: str) -> bool:
    return path.endswith(".rs") or path.endswith(".ichor")


def is_negative_fixture_path(path: str) -> bool:
    return any(path.startswith(prefix) for prefix in NEGATIVE_FIXTURE_PREFIXES)


def strip_line_comment(line: str) -> str:
    idx = line.find("//")
    return line[:idx] if idx >= 0 else line


def check_unified_diff(diff_text: str) -> List[str]:
    errors: List[str] = []
    current_file: Optional[str] = None
    prev_line_had_marker = False

    for raw_line in diff_text.splitlines():
        if raw_line.startswith("+++ "):
            target = raw_line[4:].strip()
            if target == "/dev/null":
                current_file = None
            elif target.startswith("b/"):
                current_file = target[2:]
            else:
                current_file = target
            prev_line_had_marker = False
            continue

        if raw_line.startswith("--- ") or raw_line.startswith("diff --git ") or raw_line.startswith("@@"):
            prev_line_had_marker = False
            continue

        if current_file is None or not is_code_file(current_file):
            continue

        if raw_line.startswith("+"):
            added = raw_line[1:]
            has_marker = bool(REVIEW_MARKER_RE.search(added)) or prev_line_had_marker

            for label, regex in SKIPPED_TEST_PATTERNS:
                if regex.search(added) and not has_marker:
                    errors.append(
                        f"ratchet violation in `{current_file}`: {label} added without "
                        "`// SAFETY:` or `// SAFETY-REVIEW:` marker"
                    )

            if not is_negative_fixture_path(current_file):
                code_part = strip_line_comment(added)
                for label, regex in UNSAFE_BYPASS_PATTERNS:
                    if regex.search(code_part) and not has_marker:
                        errors.append(
                            f"ratchet violation in `{current_file}`: {label} added without "
                            "`// SAFETY:` or `// SAFETY-REVIEW:` marker"
                        )

            prev_line_had_marker = bool(REVIEW_MARKER_RE.search(added))
        elif raw_line.startswith(" "):
            context = raw_line[1:]
            prev_line_had_marker = bool(REVIEW_MARKER_RE.search(context))
        else:
            # Deleted lines ('-') do not carry forward a safety marker for new additions
            pass

    return errors


def resolve_base_ref(repo_root: Path, base: Optional[str], head: str) -> Optional[str]:
    if base:
        # Handle all-zero SHA from GitHub initial branch pushes
        if set(base) == {"0"}:
            return None
        return base

    # Try merge-base with origin/main or main if available
    for candidate in ("origin/main", "main"):
        proc = subprocess.run(
            ["git", "rev-parse", "--verify", "--quiet", candidate],
            cwd=str(repo_root),
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0:
            mb = subprocess.run(
                ["git", "merge-base", candidate, head],
                cwd=str(repo_root),
                capture_output=True,
                text=True,
                check=False,
            )
            if mb.returncode == 0 and mb.stdout.strip():
                return mb.stdout.strip()
    return None


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Run Ichor CI safety ratchet checks.")
    parser.add_argument("--repo-root", type=Path, default=None, help="Repository root path")
    parser.add_argument("--base", type=str, default=None, help="Base git ref/SHA for diff check")
    parser.add_argument("--head", type=str, default="HEAD", help="Head git ref/SHA (default: HEAD)")
    parser.add_argument(
        "--diff-file",
        type=Path,
        default=None,
        help="Optional unified diff file to inspect instead of invoking git diff",
    )
    parser.add_argument(
        "--name-status-file",
        type=Path,
        default=None,
        help="Optional git diff --name-status file to inspect instead of invoking git",
    )
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve() if args.repo_root else repo_root_from_script()
    errors: List[str] = []

    errors.extend(check_security_md(repo_root))
    errors.extend(check_compile_fail_dir(repo_root))

    if args.name_status_file is not None or args.diff_file is not None:
        if args.name_status_file is not None:
            errors.extend(check_name_status(args.name_status_file.read_text(encoding="utf-8")))
        if args.diff_file is not None:
            errors.extend(check_unified_diff(args.diff_file.read_text(encoding="utf-8")))
    else:
        base_ref = resolve_base_ref(repo_root, args.base, args.head)
        if base_ref:
            diff_range = f"{base_ref}..{args.head}"
            name_status = run_git(repo_root, ["diff", "--name-status", diff_range])
            unified = run_git(repo_root, ["diff", "-U1", diff_range])
            errors.extend(check_name_status(name_status))
            errors.extend(check_unified_diff(unified))
        else:
            print("Note: no base ref available for diff ratchet; ran static policy and fixture checks.")

    if errors:
        print("Safety ratchet check FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("Safety ratchet check PASSED (SECURITY.md verified, compile-fail suite intact, no unannotated safety bypasses).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
