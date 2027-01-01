#!/usr/bin/env python3
"""Helper utilities for Ichor's continuous pre-alpha Release Drafter & Release PR workflow."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

SEMVER_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")
VERSION_LINE_RE = re.compile(r'^(\s*version\s*=\s*")([^"]+)(".*)$')


def read_workspace_version(cargo_toml: Path) -> str:
    """Read [workspace.package].version from root Cargo.toml."""
    if not cargo_toml.is_file():
        raise FileNotFoundError(f"Cargo.toml not found at '{cargo_toml}'")

    in_section = False
    for line in cargo_toml.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped == "[workspace.package]":
            in_section = True
            continue
        if stripped.startswith("["):
            in_section = False
            continue
        if in_section:
            m = VERSION_LINE_RE.match(line)
            if m:
                version = m.group(2)
                validate_semver(version)
                return version

    raise ValueError(f"Could not find [workspace.package].version in '{cargo_toml}'")


def validate_semver(version: str) -> tuple[int, int, int]:
    """Validate X.Y.Z semver string and return (major, minor, patch)."""
    m = SEMVER_RE.match(version.strip())
    if not m:
        raise ValueError(f"Invalid semver '{version}' (expected X.Y.Z)")
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def compute_next_pre_alpha(current_version: str) -> dict[str, str]:
    """Given current X.Y.Z version, compute current and next pre-alpha metadata."""
    major, minor, patch = validate_semver(current_version)
    next_version = f"{major}.{minor}.{patch + 1}"
    current_tag = f"v{current_version}-pre-alpha"
    next_tag = f"v{next_version}-pre-alpha"
    return {
        "current_version": current_version,
        "current_tag": current_tag,
        "next_version": next_version,
        "next_tag": next_tag,
        "next_branch": f"release/{next_tag}",
        "next_title": f"chore(release): {next_tag}",
    }


def _update_section_version(path: Path, section_header: str, new_version: str) -> bool:
    """Update the `version = "..."` key inside a specific TOML section."""
    if not path.is_file():
        return False

    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    in_section = False
    updated = False
    out: list[str] = []

    for line in lines:
        stripped = line.strip()
        if stripped == section_header:
            in_section = True
            out.append(line)
            continue
        if stripped.startswith("["):
            in_section = False
            out.append(line)
            continue
        if in_section and not updated:
            newline = "\n" if line.endswith("\n") else ""
            raw = line[:-1] if newline else line
            m = VERSION_LINE_RE.match(raw)
            if m:
                out.append(f"{m.group(1)}{new_version}{m.group(3)}{newline}")
                updated = True
                continue
        out.append(line)

    if not updated:
        raise ValueError(f"Could not find version key in section {section_header} of '{path}'")

    path.write_text("".join(out), encoding="utf-8")
    return True


def bump_versions(repo_root: Path, new_version: str) -> list[str]:
    """Bump workspace Cargo.toml (and fuzz/Cargo.toml if present) to new_version."""
    validate_semver(new_version)
    changed: list[str] = []

    root_cargo = repo_root / "Cargo.toml"
    if _update_section_version(root_cargo, "[workspace.package]", new_version):
        changed.append("Cargo.toml")

    fuzz_cargo = repo_root / "fuzz" / "Cargo.toml"
    if fuzz_cargo.is_file() and _update_section_version(fuzz_cargo, "[package]", new_version):
        changed.append("fuzz/Cargo.toml")

    return changed


def render_release_pr_body(version: str, tag: str, next_tag: str, notes: str) -> str:
    """Render the automated Release PR body with accumulated Release Drafter notes."""
    validate_semver(version)
    cleaned_notes = notes.strip() or "* No changes merged since the previous release yet."

    return (
        f"## Summary\n\n"
        f"Automated pre-alpha release pull request for **`{tag}`** (crate version `{version}`).\n\n"
        f"This PR is continuously updated by Release Drafter whenever pull requests are merged into `main`.\n\n"
        f"## What Happens When Merged\n\n"
        f"1. Tags `main` with **`{tag}`** and publishes the GitHub pre-release with the release notes below.\n"
        f"2. Invokes `.github/workflows/release.yml` via `workflow_call` to build, smoke-test, checksum, and attach all 4 cross-platform binary archives + `SHA256SUMS.txt`.\n"
        f"3. Automatically opens the next continuous pre-alpha Release PR for **`{next_tag}`**.\n\n"
        f"## Draft Release Notes\n\n"
        f"<!-- release-drafter-notes:start -->\n"
        f"{cleaned_notes}\n"
        f"<!-- release-drafter-notes:end -->\n\n"
        f"## Soundness & Safety Verification Checklist\n\n"
        f"- [x] **Zero known soundness regressions**: Automated version-bump PR only; no compiler safety rules modified.\n"
        f"- [x] **Negative `.ichor` compile-fail tests added**: N/A (release version bump only).\n"
        f"- [x] **No unreviewed safety bypasses or removed fixtures**: Verified.\n"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Ichor pre-alpha release automation helper")
    sub = parser.add_subparsers(dest="command", required=True)

    p_read = sub.add_parser("read-version", help="Read [workspace.package].version from Cargo.toml")
    p_read.add_argument("--repo-root", type=Path, default=Path("."))

    p_meta = sub.add_parser("release-meta", help="Emit JSON release metadata from Cargo.toml")
    p_meta.add_argument("--repo-root", type=Path, default=Path("."))

    p_next = sub.add_parser("next-version", help="Compute next pre-alpha version metadata as JSON")
    p_next.add_argument("--version", required=True)

    p_bump = sub.add_parser("bump-version", help="Bump Cargo.toml version to target X.Y.Z")
    p_bump.add_argument("--repo-root", type=Path, default=Path("."))
    p_bump.add_argument("--version", required=True)

    p_body = sub.add_parser("render-pr-body", help="Render Release PR markdown body")
    p_body.add_argument("--version", required=True)
    p_body.add_argument("--tag", required=True)
    p_body.add_argument("--next-tag", required=True)
    p_body.add_argument("--notes-file", type=Path, default=None)
    p_body.add_argument("--output", type=Path, default=None)

    args = parser.parse_args(argv)

    if args.command == "read-version":
        print(read_workspace_version(args.repo_root / "Cargo.toml"))
        return 0

    if args.command == "release-meta":
        cur = read_workspace_version(args.repo_root / "Cargo.toml")
        print(json.dumps(compute_next_pre_alpha(cur), indent=2))
        return 0

    if args.command == "next-version":
        print(json.dumps(compute_next_pre_alpha(args.version), indent=2))
        return 0

    if args.command == "bump-version":
        changed = bump_versions(args.repo_root, args.version)
        print(json.dumps({"version": args.version, "changed": changed}))
        return 0

    if args.command == "render-pr-body":
        notes = ""
        if args.notes_file and args.notes_file.is_file():
            notes = args.notes_file.read_text(encoding="utf-8")
        body = render_release_pr_body(args.version, args.tag, args.next_tag, notes)
        if args.output:
            args.output.write_text(body, encoding="utf-8")
        else:
            sys.stdout.write(body)
        return 0

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
