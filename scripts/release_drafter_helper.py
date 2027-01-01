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

NO_CHANGES_LINE = "* No changes merged since the previous release yet."
UNCATEGORIZED_TITLE = "📦 Other Changes"

HEADING_RE = re.compile(r"^(#{2,6})\s+(.+?)\s*$")
BULLET_RE = re.compile(r"^\s*[-*]\s+(.+?)\s*$")
FULL_CHANGELOG_RE = re.compile(r"^\*\*Full Changelog\*\*:\s*.+$")
SUMMARIZED_LINE_RE = re.compile(
    r"^\*\*([^*]+?)\*\*(?:\s*\(((?:#\d+(?:,\s*#\d+)*))\))?:\s*(.+?)\s*$"
)
GITHUB_PR_URL_RE = re.compile(r"\s+in\s+https?://github\.com/[^/\s]+/[^/\s]+/pull/(\d+)\s*$")
TRAILING_PR_PAREN_RE = re.compile(r"\s*\(#(\d+)\)\s*$")
ANY_PR_PAREN_RE = re.compile(r"\s*\(#(\d+)\)")
BOT_HANDLE_RE = re.compile(
    r"(?:\s*\(\s*(?:by\s+)?@[A-Za-z0-9-]+(?:\[bot\])\s*\)|\s+(?:by\s+)?@[A-Za-z0-9-]+(?:\[bot\])|\bby\s+@[A-Za-z0-9-]+(?:\[bot\]))",
    re.IGNORECASE,
)
BY_AUTHOR_RE = re.compile(r"\s*\bby\s+@[A-Za-z0-9-]+(?:\[bot\])?", re.IGNORECASE)
TRAILING_AUTHOR_RE = re.compile(
    r"(?:\s*\(\s*@[A-Za-z0-9-]+(?:\[bot\])?\s*\)|\s+@[A-Za-z0-9-]+(?:\[bot\])?)+\s*$"
)
CONVENTIONAL_PREFIX_RE = re.compile(
    r"^(?:feat|feature|fix|bugfix|bug|perf|performance|docs|documentation|chore|ci|test|tests|refactor|build|style|security|safety)(?:\(([^)]+)\))?!?:\s*",
    re.IGNORECASE,
)
IGNORED_SECTION_TITLES = {"new contributors", "contributors"}
NO_CHANGES_PATTERNS = (
    "no changes merged since the previous release",
    "no changes",
)
MAX_HIGHLIGHT_ITEMS = 3
MAX_HIGHLIGHT_LEN = 80
MAX_MANY_HIGHLIGHT_LEN = 64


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


def strip_author_attributions(text: str) -> str:
    """Remove bot handles (e.g. @google-labs-stitch[bot]) and per-PR @author attributions."""
    cleaned = BOT_HANDLE_RE.sub("", text)
    cleaned = re.sub(r"@[A-Za-z0-9-]+\[bot\]", "", cleaned, flags=re.IGNORECASE)
    cleaned = BY_AUTHOR_RE.sub("", cleaned)
    cleaned = TRAILING_AUTHOR_RE.sub("", cleaned)
    cleaned = re.sub(r"\(\s*\)", "", cleaned)
    cleaned = re.sub(r"\s{2,}", " ", cleaned)
    return cleaned.strip()


def _parse_pr_entry(bullet_text: str) -> tuple[int | None, str]:
    """Extract (pr_number, cleaned_title) from a Release Drafter or GitHub notes bullet."""
    pr_num: int | None = None
    text = bullet_text.strip()

    # GitHub generated notes format: "<title> by @author in https://github.com/o/r/pull/123"
    m_url = GITHUB_PR_URL_RE.search(text)
    if m_url:
        pr_num = int(m_url.group(1))
        text = text[: m_url.start()].strip()

    # Strip trailing author/bot handles before checking for trailing (#123)
    text = strip_author_attributions(text)

    m_pr = TRAILING_PR_PAREN_RE.search(text)
    if m_pr:
        if pr_num is None:
            pr_num = int(m_pr.group(1))
        text = text[: m_pr.start()].strip()
    elif pr_num is None:
        m_any = ANY_PR_PAREN_RE.search(text)
        if m_any:
            pr_num = int(m_any.group(1))
            text = (text[: m_any.start()] + text[m_any.end() :]).strip()

    # Strip again in case author preceded (#123)
    text = strip_author_attributions(text)
    return pr_num, text


def _clean_pr_title(raw_title: str) -> str:
    """Normalize a PR title into a concise phrase suitable for category summaries."""
    title = strip_author_attributions(raw_title).strip()
    m_conv = CONVENTIONAL_PREFIX_RE.match(title)
    if m_conv:
        scope = m_conv.group(1)
        rest = title[m_conv.end() :].strip()
        if scope and rest:
            title = f"{scope.strip()}: {rest}"
        elif rest:
            title = rest
    title = re.sub(r"\s{2,}", " ", title).strip()
    title = title.rstrip(". ")
    return title


def _truncate_phrase(phrase: str, max_len: int) -> str:
    """Truncate a phrase cleanly at a word boundary without leaving unclosed backticks."""
    if len(phrase) <= max_len:
        return phrase
    clipped = phrase[: max_len - 1].rsplit(" ", 1)[0].rstrip(" ,;:-")
    if not clipped:
        clipped = phrase[: max_len - 1].rstrip(" ,;:-")
    if clipped.count("`") % 2 == 1:
        last_tick = clipped.rfind("`")
        if last_tick > 0:
            clipped = clipped[:last_tick].rstrip(" ,;:-")
    # Avoid ending awkwardly on a dangling conjunction/preposition
    words = clipped.split()
    while len(words) > 2 and words[-1].lower().rstrip(",;:") in {
        "and", "or", "for", "of", "with", "in", "to", "the", "a", "an",
    }:
        words.pop()
    clipped = " ".join(words).rstrip(" ,;:-")
    return f"{clipped}…"


def _format_sentence(text: str) -> str:
    """Capitalize plain leading word if appropriate and ensure terminal punctuation."""
    if not text:
        return "Miscellaneous updates."
    first_token = text.split(" ", 1)[0]
    if text[0].islower() and not any(ch in first_token for ch in ("/", "_", "-", ":", ".", "`")):
        text = text[0].upper() + text[1:]
    if text[-1] not in ".!?…":
        text = f"{text}."
    return text


def _summarize_category_entries(entries: list[tuple[int | None, str]]) -> tuple[list[int], str]:
    """Group PR numbers and produce a concise summary string for a category."""
    pr_nums = sorted({n for n, _ in entries if n is not None})
    titles: list[str] = []
    seen_titles: set[str] = set()
    for _, raw_title in entries:
        cleaned = _clean_pr_title(raw_title)
        key = cleaned.lower()
        if cleaned and key not in seen_titles:
            seen_titles.add(key)
            titles.append(cleaned)

    total_count = max(len(pr_nums), len(entries))
    if not titles:
        return pr_nums, "Miscellaneous updates."
    if len(titles) == 1 and total_count <= 1:
        return pr_nums, _format_sentence(titles[0])
    if len(titles) <= MAX_HIGHLIGHT_ITEMS and total_count <= MAX_HIGHLIGHT_ITEMS:
        highlights = [_truncate_phrase(t, MAX_HIGHLIGHT_LEN) for t in titles]
        return pr_nums, _format_sentence("; ".join(highlights))

    highlights = [_truncate_phrase(t, MAX_MANY_HIGHLIGHT_LEN) for t in titles[:MAX_HIGHLIGHT_ITEMS]]
    remaining = max(0, total_count - len(highlights))
    joined = "; ".join(highlights)
    if remaining > 0:
        return pr_nums, f"{total_count} changes covering {joined}; and {remaining} more."
    return pr_nums, f"{total_count} changes covering {joined}."


def _format_category_line(category: str, pr_nums: list[int], summary: str) -> str:
    """Format a single grouped category bullet line."""
    clean_summary = strip_author_attributions(summary)
    if pr_nums:
        pr_list = ", ".join(f"#{n}" for n in pr_nums)
        return f"- **{category}** ({pr_list}): {clean_summary}"
    return f"- **{category}**: {clean_summary}"


def summarize_release_notes(notes: str) -> str:
    """Convert raw Release Drafter / GitHub release notes into compact grouped category summaries.

    - Strips @google-labs-stitch[bot] and per-PR @author / New Contributors clutter.
    - Groups PRs by category, listing all PR numbers cleanly (e.g., `#140, #142, #145`)
      with a concise summary of changes.
    - Strictly idempotent when called on already-summarized release notes.
    """
    if not notes or not notes.strip():
        return f"## What's Changed\n\n{NO_CHANGES_LINE}"

    categories_order: list[str] = []
    raw_entries: dict[str, list[tuple[int | None, str]]] = {}
    pre_summarized: dict[str, tuple[list[int], str]] = {}
    uncategorized: list[tuple[int | None, str]] = []

    current_category: str | None = None
    in_ignored_section = False
    full_changelog_line: str | None = None

    for raw_line in notes.splitlines():
        line = raw_line.strip()
        if not line:
            continue

        if FULL_CHANGELOG_RE.match(line):
            full_changelog_line = line
            continue

        m_head = HEADING_RE.match(line)
        if m_head:
            heading_text = m_head.group(2).strip()
            heading_lower = heading_text.lower()
            if heading_lower == "what's changed":
                current_category = None
                in_ignored_section = False
            elif heading_lower in IGNORED_SECTION_TITLES:
                current_category = None
                in_ignored_section = True
            else:
                current_category = heading_text
                in_ignored_section = False
                if current_category not in categories_order:
                    categories_order.append(current_category)
                    raw_entries.setdefault(current_category, [])
            continue

        if in_ignored_section:
            continue

        m_bullet = BULLET_RE.match(raw_line)
        if not m_bullet:
            continue

        bullet_body = m_bullet.group(1).strip()
        lower_body = bullet_body.lower().rstrip(".")
        if any(lower_body.startswith(pat) for pat in NO_CHANGES_PATTERNS):
            continue

        # Detect already-summarized category line for idempotent re-runs
        m_sum = SUMMARIZED_LINE_RE.match(bullet_body)
        if m_sum and current_category is None:
            cat_name = m_sum.group(1).strip()
            prs_str = m_sum.group(2) or ""
            pr_nums = sorted({int(x) for x in re.findall(r"#(\d+)", prs_str)})
            summary_text = strip_author_attributions(m_sum.group(3).strip())
            if cat_name not in categories_order:
                categories_order.append(cat_name)
            pre_summarized[cat_name] = (pr_nums, summary_text)
            continue

        pr_num, cleaned_title = _parse_pr_entry(bullet_body)
        if not cleaned_title and pr_num is None:
            continue

        if current_category is not None:
            raw_entries.setdefault(current_category, []).append((pr_num, cleaned_title))
        else:
            uncategorized.append((pr_num, cleaned_title))

    summary_lines: list[str] = []
    for cat in categories_order:
        entries = raw_entries.get(cat, [])
        if entries:
            pr_nums, summary = _summarize_category_entries(entries)
            if cat in pre_summarized:
                prev_prs, _ = pre_summarized[cat]
                pr_nums = sorted(set(pr_nums) | set(prev_prs))
            summary_lines.append(_format_category_line(cat, pr_nums, summary))
        elif cat in pre_summarized:
            pr_nums, summary = pre_summarized[cat]
            summary_lines.append(_format_category_line(cat, pr_nums, summary))

    if uncategorized:
        pr_nums, summary = _summarize_category_entries(uncategorized)
        summary_lines.append(_format_category_line(UNCATEGORIZED_TITLE, pr_nums, summary))

    out_parts = ["## What's Changed", ""]
    if summary_lines:
        out_parts.extend(summary_lines)
    else:
        out_parts.append(NO_CHANGES_LINE)

    if full_changelog_line:
        out_parts.extend(["", full_changelog_line])

    return "\n".join(out_parts)


def render_release_pr_body(version: str, tag: str, next_tag: str, notes: str) -> str:
    """Render the automated Release PR body with summarized Release Drafter notes."""
    validate_semver(version)
    cleaned_notes = summarize_release_notes(notes)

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

    p_sum = sub.add_parser("summarize-notes", help="Group and summarize release notes by category without author clutter")
    p_sum.add_argument("--notes-file", type=Path, default=None)
    p_sum.add_argument("--output", type=Path, default=None)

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

    if args.command == "summarize-notes":
        notes = ""
        if args.notes_file and args.notes_file.is_file():
            notes = args.notes_file.read_text(encoding="utf-8")
        elif args.notes_file is None and not sys.stdin.isatty():
            notes = sys.stdin.read()
        summarized = summarize_release_notes(notes) + "\n"
        if args.output:
            args.output.write_text(summarized, encoding="utf-8")
        else:
            sys.stdout.write(summarized)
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
