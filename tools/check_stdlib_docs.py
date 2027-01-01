#!/usr/bin/env python3
"""Verify that docs/stdlib.md covers all modules and submodules under std/.

Zero external dependencies (Python standard library only).
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_STD_DIR = REPO_ROOT / "std"
DEFAULT_DOC_PATH = REPO_ROOT / "docs" / "stdlib.md"


def canonical_module_name(file_path: Path, std_dir: Path) -> str:
    """Match `ichor map std` canonical module naming."""
    rel = file_path.relative_to(std_dir)
    parts = ["std"] + list(rel.parts)
    if parts[-1].endswith(".ichor"):
        parts[-1] = parts[-1][:-6]
    if len(parts) > 1 and parts[-1] == "mod":
        parts.pop()
    return "::".join(parts)


def discover_std_modules(std_dir: Path) -> Tuple[Set[str], Set[str]]:
    """Return (top_level_modules, all_canonical_modules) under std_dir."""
    top_level: Set[str] = set()
    all_modules: Set[str] = set()
    if not std_dir.is_dir():
        raise FileNotFoundError(f"std directory not found: {std_dir}")

    for path in sorted(std_dir.rglob("*.ichor")):
        name = path.name
        if name.endswith("_test.ichor") or name.endswith("_bench.ichor"):
            continue
        mod_name = canonical_module_name(path, std_dir)
        all_modules.add(mod_name)
        parts = mod_name.split("::")
        if len(parts) >= 2:
            top_level.add(f"{parts[0]}::{parts[1]}")

    return top_level, all_modules


def extract_documented_modules(markdown_text: str) -> Set[str]:
    """Extract all backticked `std::...` module references from markdown."""
    return set(re.findall(r"`(std(?:::[a-zA-Z0-9_]+)+)`", markdown_text))


def query_ichor_map_std(ichor_bin: Path, repo_root: Path) -> Set[str]:
    """Run `ichor map std --json` and return the set of reported module names."""
    proc = subprocess.run(
        [str(ichor_bin), "map", "std", "--json"],
        cwd=repo_root,
        check=True,
        capture_output=True,
        text=True,
    )
    data = json.loads(proc.stdout)
    return {m["module"] for m in data.get("modules", [])}


def verify_stdlib_docs(
    std_dir: Path = DEFAULT_STD_DIR,
    doc_path: Path = DEFAULT_DOC_PATH,
    ichor_bin: Optional[Path] = None,
) -> Tuple[bool, List[str], Dict[str, object]]:
    """Verify docs/stdlib.md against std/ (and optionally `ichor map std --json`)."""
    errors: List[str] = []
    if not doc_path.is_file():
        return False, [f"stdlib doc file not found: {doc_path}"], {}

    top_level, all_modules = discover_std_modules(std_dir)
    documented = extract_documented_modules(doc_path.read_text(encoding="utf-8"))

    missing_top = sorted(top_level - documented)
    missing_all = sorted(all_modules - documented)

    if missing_top:
        errors.append(
            f"docs/stdlib.md is missing top-level std/ module(s): {', '.join(missing_top)}"
        )
    if missing_all:
        errors.append(
            f"docs/stdlib.md is missing std/ submodule(s): {', '.join(missing_all)}"
        )

    map_modules: Optional[Set[str]] = None
    if ichor_bin is not None and ichor_bin.is_file():
        map_modules = query_ichor_map_std(ichor_bin, std_dir.parent)
        missing_from_doc_via_map = sorted(map_modules - documented)
        if missing_from_doc_via_map:
            errors.append(
                "docs/stdlib.md is missing module(s) reported by `ichor map std`: "
                + ", ".join(missing_from_doc_via_map)
            )
        drift = sorted(map_modules.symmetric_difference(all_modules))
        if drift:
            errors.append(
                "filesystem std/ scan drifted from `ichor map std`: " + ", ".join(drift)
            )

    summary: Dict[str, object] = {
        "top_level_count": len(top_level),
        "module_count": len(all_modules),
        "documented_count": len(documented),
        "ichor_map_verified": map_modules is not None,
    }
    return len(errors) == 0, errors, summary


def find_default_ichor_bin(repo_root: Path) -> Optional[Path]:
    for candidate in (
        repo_root / "target" / "release" / "ichor",
        repo_root / "target" / "debug" / "ichor",
    ):
        if candidate.is_file():
            return candidate
    return None


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify docs/stdlib.md covers all modules under std/."
    )
    parser.add_argument("--std-dir", type=Path, default=DEFAULT_STD_DIR)
    parser.add_argument("--doc", type=Path, default=DEFAULT_DOC_PATH)
    parser.add_argument(
        "--ichor-bin",
        type=Path,
        default=None,
        help="Optional path to `ichor` binary for cross-checking `ichor map std --json`",
    )
    parser.add_argument(
        "--no-ichor",
        action="store_true",
        help="Skip invoking `ichor map std --json` even if a binary is built",
    )
    args = parser.parse_args(argv)

    ichor_bin = None
    if not args.no_ichor:
        ichor_bin = args.ichor_bin or find_default_ichor_bin(REPO_ROOT)

    ok, errors, summary = verify_stdlib_docs(
        std_dir=args.std_dir,
        doc_path=args.doc,
        ichor_bin=ichor_bin,
    )
    if not ok:
        for err in errors:
            print(f"error: {err}", file=sys.stderr)
        return 1

    via = " (verified against `ichor map std --json`)" if summary["ichor_map_verified"] else ""
    print(
        f"OK: {args.doc.name} covers all {summary['top_level_count']} top-level std/ modules "
        f"and {summary['module_count']} module files{via}."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
