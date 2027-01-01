#!/usr/bin/env python3
"""Automated verification tests for the Ichor release workflow, packaging script, and installer."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
RELEASE_WORKFLOW = REPO_ROOT / ".github" / "workflows" / "release.yml"
RELEASE_DRAFTER_WORKFLOW = REPO_ROOT / ".github" / "workflows" / "release-drafter.yml"
RELEASE_DRAFTER_CONFIG = REPO_ROOT / ".github" / "release-drafter.yml"
RELEASE_DRAFTER_HELPER = REPO_ROOT / "scripts" / "release_drafter_helper.py"
PACKAGE_RELEASE_SH = REPO_ROOT / "scripts" / "package-release.sh"
INSTALL_SH = REPO_ROOT / "scripts" / "install.sh"

EXPECTED_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
)


def load_yaml_via_ruby(path: Path) -> dict:
    """Parse YAML using Ruby's stdlib YAML parser."""
    proc = subprocess.run(
        [
            "ruby",
            "-ryaml",
            "-rjson",
            "-e",
            "data = YAML.load_file(ARGV[0]); puts JSON.generate(data)",
            str(path),
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(proc.stdout)


def make_fake_binary(path: Path, exit_code: int = 0, version_text: str = "ichor 0.1.0-test") -> Path:
    """Create a small executable script acting as a compiled ichor binary."""
    path.write_text(
        "#!/usr/bin/env bash\n"
        "case \"${1:-}\" in\n"
        f"  --version|-V) echo \"{version_text}\"; exit {exit_code} ;;\n"
        f"  --help|-h) echo \"Usage: ichor\"; exit {exit_code} ;;\n"
        f"  *) exit {exit_code} ;;\n"
        "esac\n",
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


def detect_host_target() -> str:
    proc = subprocess.run(
        [str(INSTALL_SH), "--print-target"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


class TestReleaseWorkflowHardening(unittest.TestCase):
    def test_release_workflow_permissions_triggers_and_matrix(self) -> None:
        self.assertTrue(RELEASE_WORKFLOW.is_file(), "release.yml must exist")
        data = load_yaml_via_ruby(RELEASE_WORKFLOW)

        # Least-privilege top-level permissions; contents: write scoped to publish-release only.
        self.assertEqual(data.get("permissions"), {"contents": "read"})

        concurrency = data.get("concurrency", {})
        self.assertIn("group", concurrency)
        self.assertIs(concurrency.get("cancel-in-progress"), False)

        triggers = data.get("on") or data.get("true")
        self.assertIsInstance(triggers, dict)
        self.assertIn("push", triggers)
        self.assertIn("v*", triggers["push"].get("tags", []))
        self.assertIn("workflow_dispatch", triggers)

        jobs = data.get("jobs", {})
        self.assertIn("build-release", jobs)
        self.assertIn("publish-release", jobs)

        build_job = jobs["build-release"]
        publish_job = jobs["publish-release"]

        self.assertNotIn("permissions", build_job)
        self.assertEqual(publish_job.get("permissions"), {"contents": "write"})
        self.assertEqual(publish_job.get("needs"), "build-release")

        matrix = build_job.get("strategy", {}).get("matrix", {}).get("include", [])
        targets = {entry.get("target") for entry in matrix}
        self.assertEqual(targets, set(EXPECTED_TARGETS))

        for entry in matrix:
            os_label = entry.get("os", "")
            self.assertNotEqual(os_label, "macos-14", "macos-14 is unsupported; use macos-latest")
            if "apple-darwin" in entry.get("target", ""):
                self.assertEqual(os_label, "macos-latest")

        for job_id, job in jobs.items():
            self.assertIsInstance(
                job.get("timeout-minutes"),
                int,
                f"release job '{job_id}' must set explicit timeout-minutes",
            )
            for step in job.get("steps", []):
                uses = step.get("uses")
                if uses:
                    self.assertIn("@", uses, f"action '{uses}' must pin version")
                run_script = step.get("run", "")
                self.assertNotIn(
                    "${{ github.event.inputs.",
                    run_script,
                    f"step '{step.get('name')}' must pass workflow inputs via env, not shell interpolation",
                )

        publish_runs = "\n".join(step.get("run", "") for step in publish_job.get("steps", []))
        self.assertIn("--aggregate-checksums", publish_runs)
        self.assertIn("--require-all-targets", publish_runs)
        self.assertIn("install.sh", publish_runs)
        self.assertIn("--verify-tag", publish_runs)
        self.assertIn("gh release view", publish_runs)
        self.assertIn("gh release upload", publish_runs)
        self.assertIn("gh release edit", publish_runs)
        self.assertIn("summarize-notes", publish_runs)
        self.assertNotIn("--generate-notes", publish_runs)

        # workflow_call support so release-drafter.yml can invoke release.yml without a PAT
        self.assertIn("workflow_call", triggers)
        wc_inputs = triggers["workflow_call"].get("inputs", {})
        self.assertIn("tag", wc_inputs)
        self.assertTrue(wc_inputs["tag"].get("required"))
        self.assertIn("prerelease", wc_inputs)
        self.assertIn("workflow_call", str(publish_job.get("if", "")))

    def test_release_drafter_config_and_workflow_hardening(self) -> None:
        self.assertTrue(RELEASE_DRAFTER_CONFIG.is_file(), ".github/release-drafter.yml must exist")
        self.assertTrue(RELEASE_DRAFTER_WORKFLOW.is_file(), ".github/workflows/release-drafter.yml must exist")
        self.assertTrue(RELEASE_DRAFTER_HELPER.is_file(), "scripts/release_drafter_helper.py must exist")
        self.assertTrue(RELEASE_DRAFTER_HELPER.stat().st_mode & stat.S_IXUSR)

        cfg = load_yaml_via_ruby(RELEASE_DRAFTER_CONFIG)
        self.assertIn("pre-alpha", cfg.get("tag-template", ""))
        self.assertIn("pre-alpha", cfg.get("name-template", ""))
        self.assertIs(cfg.get("prerelease"), True)
        self.assertIs(cfg.get("include-pre-releases"), True)
        self.assertIn("release", cfg.get("exclude-labels", []))
        self.assertTrue(cfg.get("categories"), "release-drafter.yml must define categories")
        self.assertIn("$CHANGES", cfg.get("template", ""))
        self.assertNotIn("$AUTHOR", cfg.get("change-template", ""))
        self.assertNotIn("@$AUTHOR", cfg.get("change-template", ""))
        self.assertNotIn("$CONTRIBUTORS", cfg.get("template", ""))
        raw_cfg_text = RELEASE_DRAFTER_CONFIG.read_text(encoding="utf-8")
        self.assertNotIn("$AUTHOR", raw_cfg_text)
        self.assertNotIn("$CONTRIBUTORS", raw_cfg_text)

        wf = load_yaml_via_ruby(RELEASE_DRAFTER_WORKFLOW)
        self.assertEqual(wf.get("permissions"), {"contents": "read"})

        concurrency = wf.get("concurrency", {})
        self.assertIn("group", concurrency)
        self.assertIs(concurrency.get("cancel-in-progress"), False)

        triggers = wf.get("on") or wf.get("true")
        self.assertIsInstance(triggers, dict)
        self.assertIn("push", triggers)
        self.assertIn("main", triggers["push"].get("branches", []))
        self.assertIn("workflow_dispatch", triggers)

        jobs = wf.get("jobs", {})
        for job_name in ("detect-release", "prepare-release", "release-binaries", "sync-release-pr"):
            self.assertIn(job_name, jobs)

        self.assertEqual(jobs["release-binaries"].get("uses"), "./.github/workflows/release.yml")
        self.assertEqual(jobs["release-binaries"].get("permissions"), {"contents": "write"})
        self.assertIs(jobs["release-binaries"].get("with", {}).get("prerelease"), True)

        self.assertEqual(
            jobs["sync-release-pr"].get("permissions"),
            {"contents": "write", "pull-requests": "write"},
        )
        self.assertIn("release-binaries", jobs["sync-release-pr"].get("needs", []))

        prepare_runs = "\n".join(step.get("run", "") for step in jobs["prepare-release"].get("steps", []))
        self.assertIn("summarize-notes", prepare_runs)
        sync_runs = "\n".join(step.get("run", "") for step in jobs["sync-release-pr"].get("steps", []))
        self.assertIn("summarize-notes", sync_runs)

        for job_id, job in jobs.items():
            if "uses" in job:
                continue
            self.assertIsInstance(
                job.get("timeout-minutes"),
                int,
                f"release-drafter job '{job_id}' must set explicit timeout-minutes",
            )
            for step in job.get("steps", []):
                uses = step.get("uses")
                if uses:
                    self.assertIn("@", uses, f"action '{uses}' must pin version")
                    if uses.startswith("release-drafter/release-drafter@"):
                        version_input = str(step.get("with", {}).get("version", ""))
                        self.assertNotIn(
                            "-pre-alpha",
                            version_input,
                            f"step '{step.get('name')}' must pass bare semver to version (templates already append -pre-alpha)",
                        )
                run_script = step.get("run", "")
                self.assertNotIn(
                    "${{ github.event.",
                    run_script,
                    f"step '{step.get('name')}' must not interpolate untrusted event context directly in run",
                )

    def test_release_drafter_helper_version_and_pr_body(self) -> None:
        # 1. Verify current Cargo.toml version is valid semver and release-meta increments patch cleanly
        cur = subprocess.run(
            ["python3", str(RELEASE_DRAFTER_HELPER), "read-version", "--repo-root", str(REPO_ROOT)],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        parts = cur.split(".")
        self.assertEqual(len(parts), 3, f"expected X.Y.Z semver in Cargo.toml, got {cur!r}")
        major, minor, patch = (int(p) for p in parts)
        expected_next = f"{major}.{minor}.{patch + 1}"

        meta = json.loads(
            subprocess.run(
                ["python3", str(RELEASE_DRAFTER_HELPER), "release-meta", "--repo-root", str(REPO_ROOT)],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
        )
        self.assertEqual(meta["current_version"], cur)
        self.assertEqual(meta["current_tag"], f"v{cur}-pre-alpha")
        self.assertEqual(meta["next_version"], expected_next)
        self.assertEqual(meta["next_tag"], f"v{expected_next}-pre-alpha")
        self.assertEqual(meta["next_branch"], f"release/v{expected_next}-pre-alpha")

        # Verify explicit pre-alpha progression 0.0.1 -> 0.0.2 -> 0.0.3
        step1 = json.loads(
            subprocess.run(
                ["python3", str(RELEASE_DRAFTER_HELPER), "next-version", "--version", "0.0.1"],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
        )
        self.assertEqual(step1["next_tag"], "v0.0.2-pre-alpha")
        step2 = json.loads(
            subprocess.run(
                ["python3", str(RELEASE_DRAFTER_HELPER), "next-version", "--version", "0.0.2"],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
        )
        self.assertEqual(step2["next_tag"], "v0.0.3-pre-alpha")

        # 2. Verify bump-version updates Cargo.toml and fuzz/Cargo.toml cleanly in a sandbox
        with tempfile.TemporaryDirectory() as sandbox:
            sb = Path(sandbox)
            (sb / "fuzz").mkdir()
            (sb / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/a"]\n\n[workspace.package]\nversion = "0.0.1"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (sb / "fuzz" / "Cargo.toml").write_text(
                '[package]\nname = "ichor-fuzz"\nversion = "0.0.1"\nedition = "2021"\n',
                encoding="utf-8",
            )
            bump_out = json.loads(
                subprocess.run(
                    ["python3", str(RELEASE_DRAFTER_HELPER), "bump-version", "--repo-root", str(sb), "--version", "0.0.2"],
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout
            )
            self.assertEqual(bump_out["version"], "0.0.2")
            self.assertEqual(bump_out["changed"], ["Cargo.toml", "fuzz/Cargo.toml"])
            self.assertIn('version = "0.0.2"', (sb / "Cargo.toml").read_text(encoding="utf-8"))
            self.assertIn('version = "0.0.2"', (sb / "fuzz" / "Cargo.toml").read_text(encoding="utf-8"))

            # 3. Verify render-pr-body embeds summarized notes without author clutter and next tag
            notes_file = sb / "notes.md"
            notes_file.write_text(
                "## What's Changed\n\n"
                "## 🚀 Features\n\n"
                "- feat(cli): add json diagnostics (#123) @google-labs-stitch[bot]\n",
                encoding="utf-8",
            )
            body = subprocess.run(
                [
                    "python3",
                    str(RELEASE_DRAFTER_HELPER),
                    "render-pr-body",
                    "--version",
                    "0.0.2",
                    "--tag",
                    "v0.0.2-pre-alpha",
                    "--next-tag",
                    "v0.0.3-pre-alpha",
                    "--notes-file",
                    str(notes_file),
                ],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
            self.assertIn("v0.0.2-pre-alpha", body)
            self.assertIn("v0.0.3-pre-alpha", body)
            self.assertIn("- **🚀 Features** (#123): cli: add json diagnostics.", body)
            self.assertNotIn("@google-labs-stitch[bot]", body)
            self.assertIn("workflow_call", body)

            # 4. Reject invalid semver
            bad = subprocess.run(
                ["python3", str(RELEASE_DRAFTER_HELPER), "next-version", "--version", "not-a-version"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(bad.returncode, 0)

    def _run_summarize(self, raw_notes: str) -> str:
        proc = subprocess.run(
            ["python3", str(RELEASE_DRAFTER_HELPER), "summarize-notes"],
            input=raw_notes,
            capture_output=True,
            text=True,
            check=True,
        )
        return proc.stdout

    def test_changelog_summarizer_strips_authors_and_groups_categories(self) -> None:
        raw_notes = (
            "## What's Changed\n\n"
            "## 🚀 Features\n\n"
            "- feat(parser): support @derive(Debug) on structs (#145) (@google-labs-stitch[bot])\n"
            "- feat(typeck): generic const params (#140) @google-labs-stitch[bot]\n"
            "- feat(cli): add `--json` diagnostics output (#142) by @someone\n\n"
            "## 🐛 Bug Fixes\n\n"
            "- fix(borrowck): handle nested mutable reborrow (#141) @google-labs-stitch[bot]\n\n"
            "## 🧰 Maintenance\n\n"
            "- chore(ci): tighten workflow timeouts (#143) (@dev-user)\n"
            "- chore: update Cargo.lock (#144) @google-labs-stitch[bot]\n"
            "- ci: cache rust artifacts (#146) @google-labs-stitch[bot]\n"
            "- chore(release): polish release drafter (#147) @google-labs-stitch[bot]\n"
            "- docs(ci): document release steps (#148) @google-labs-stitch[bot]\n\n"
            "**Full Changelog**: https://github.com/Brustl-Labs/Ichor/compare/v0.0.1-pre-alpha...v0.0.2-pre-alpha\n"
        )

        summarized = self._run_summarize(raw_notes)

        # Zero bot/author handle clutter, while preserving Ichor @derive syntax
        self.assertNotIn("@google-labs-stitch[bot]", summarized)
        self.assertNotIn("(@google-labs-stitch[bot])", summarized)
        self.assertNotIn("@someone", summarized)
        self.assertNotIn("@dev-user", summarized)
        self.assertIn("@derive(Debug)", summarized)

        # Grouped per-category lines with sorted PR numbers
        self.assertIn("- **🚀 Features** (#140, #142, #145):", summarized)
        self.assertIn("- **🐛 Bug Fixes** (#141): borrowck: handle nested mutable reborrow.", summarized)
        self.assertIn("- **🧰 Maintenance** (#143, #144, #146, #147, #148): 5 changes covering ", summarized)
        self.assertIn("; and 2 more.", summarized)

        # No long per-PR bullet list remains
        bullet_lines = [ln for ln in summarized.splitlines() if ln.startswith("- ")]
        self.assertEqual(len(bullet_lines), 3)

        # Full Changelog link preserved
        self.assertIn(
            "**Full Changelog**: https://github.com/Brustl-Labs/Ichor/compare/v0.0.1-pre-alpha...v0.0.2-pre-alpha",
            summarized,
        )

        # Strictly idempotent on re-run
        resummarized = self._run_summarize(summarized)
        self.assertEqual(resummarized, summarized)

        # Release PR body embeds the exact summarized notes without author clutter
        with tempfile.TemporaryDirectory() as sandbox:
            sb = Path(sandbox)
            raw_file = sb / "raw.md"
            raw_file.write_text(raw_notes, encoding="utf-8")
            sum_file = sb / "sum.md"
            sum_file.write_text(summarized, encoding="utf-8")

            body_from_raw = subprocess.run(
                [
                    "python3",
                    str(RELEASE_DRAFTER_HELPER),
                    "render-pr-body",
                    "--version",
                    "0.0.2",
                    "--tag",
                    "v0.0.2-pre-alpha",
                    "--next-tag",
                    "v0.0.3-pre-alpha",
                    "--notes-file",
                    str(raw_file),
                ],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
            body_from_sum = subprocess.run(
                [
                    "python3",
                    str(RELEASE_DRAFTER_HELPER),
                    "render-pr-body",
                    "--version",
                    "0.0.2",
                    "--tag",
                    "v0.0.2-pre-alpha",
                    "--next-tag",
                    "v0.0.3-pre-alpha",
                    "--notes-file",
                    str(sum_file),
                ],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
            self.assertEqual(body_from_raw, body_from_sum)
            self.assertNotIn("@google-labs-stitch[bot]", body_from_raw)
            self.assertIn("- **🚀 Features** (#140, #142, #145):", body_from_raw)

    def test_changelog_summarizer_edge_cases(self) -> None:
        # 1. Empty / no-changes input
        for empty_input in (
            "",
            "   \n\n",
            "## What's Changed\n\n* No changes merged since the previous release yet.\n",
        ):
            out = self._run_summarize(empty_input)
            self.assertIn("## What's Changed", out)
            self.assertIn("* No changes merged since the previous release yet.", out)
            self.assertEqual(self._run_summarize(out), out)

        # 2. Uncategorized PRs mixed with categorized PRs
        mixed = (
            "## What's Changed\n\n"
            "- Add benchmark harness (#138) @google-labs-stitch[bot]\n"
            "- Update README badges (#139) (@google-labs-stitch[bot])\n\n"
            "## 🐛 Bug Fixes\n\n"
            "- fix(tls): strict SNI verification (#140) @google-labs-stitch[bot]\n"
        )
        mixed_out = self._run_summarize(mixed)
        self.assertNotIn("@google-labs-stitch[bot]", mixed_out)
        self.assertIn("- **🐛 Bug Fixes** (#140): tls: strict SNI verification.", mixed_out)
        self.assertIn("- **📦 Other Changes** (#138, #139): Add benchmark harness; Update README badges.", mixed_out)
        self.assertEqual(self._run_summarize(mixed_out), mixed_out)

        # 3. GitHub generate-notes format with `by @author in https://.../pull/N` and New Contributors
        gh_generated = (
            "## What's Changed\n"
            "* feat(std): generic SwissTable Map by @google-labs-stitch[bot] in https://github.com/Brustl-Labs/Ichor/pull/138\n"
            "* fix(codegen): ELF64 memset width by @google-labs-stitch[bot] in https://github.com/Brustl-Labs/Ichor/pull/143\n\n"
            "## New Contributors\n"
            "* @google-labs-stitch[bot] made their first contribution in https://github.com/Brustl-Labs/Ichor/pull/138\n\n"
            "**Full Changelog**: https://github.com/Brustl-Labs/Ichor/compare/v0.0.1-pre-alpha...v0.0.2-pre-alpha\n"
        )
        gh_out = self._run_summarize(gh_generated)
        self.assertNotIn("@google-labs-stitch[bot]", gh_out)
        self.assertNotIn("New Contributors", gh_out)
        self.assertNotIn("made their first contribution", gh_out)
        self.assertIn("(#138, #143)", gh_out)
        self.assertIn("std: generic SwissTable Map", gh_out)
        self.assertIn("codegen: ELF64 memset width", gh_out)
        self.assertIn(
            "**Full Changelog**: https://github.com/Brustl-Labs/Ichor/compare/v0.0.1-pre-alpha...v0.0.2-pre-alpha",
            gh_out,
        )
        self.assertEqual(self._run_summarize(gh_out), gh_out)


class TestPackageReleaseScript(unittest.TestCase):
    def test_package_and_smoke_test_host_target(self) -> None:
        host_target = detect_host_target()
        version = "v0.1.0-test"

        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            out_dir = sandbox_path / "dist"
            tmp_root = sandbox_path / "tmp"
            tmp_root.mkdir()
            fake_bin = make_fake_binary(sandbox_path / "ichor")

            env = dict(os.environ)
            env["TMPDIR"] = str(tmp_root)

            proc = subprocess.run(
                [
                    "bash",
                    "-euo",
                    "pipefail",
                    str(PACKAGE_RELEASE_SH),
                    "--version",
                    version,
                    "--target",
                    host_target,
                    "--binary",
                    str(fake_bin),
                    "--out-dir",
                    str(out_dir),
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                proc.returncode,
                0,
                f"package-release.sh failed:\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}",
            )
            self.assertNotIn("unbound variable", proc.stderr)
            self.assertEqual(list(tmp_root.iterdir()), [], "staging temp dir must be cleaned up")

            stem = f"ichor-{version}-{host_target}"
            archive_path = out_dir / f"{stem}.tar.gz"
            sha_path = out_dir / f"{stem}.tar.gz.sha256"
            self.assertTrue(archive_path.is_file())
            self.assertTrue(sha_path.is_file())

            expected_digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
            self.assertEqual(
                sha_path.read_text(encoding="utf-8").strip(),
                f"{expected_digest}  {stem}.tar.gz",
            )

            with tarfile.open(archive_path, "r:gz") as tar:
                names = set(tar.getnames())
                self.assertIn(f"{stem}/bin/ichor", names)
                self.assertIn(f"{stem}/README.md", names)
                self.assertIn(f"{stem}/LICENSE", names)
                self.assertTrue(any(n.startswith(f"{stem}/std/") for n in names))
                self.assertTrue(any(n.startswith(f"{stem}/runtime/") for n in names))
                bin_info = tar.getmember(f"{stem}/bin/ichor")
                self.assertTrue(bin_info.mode & 0o111, "packaged ichor binary must be executable")

    def test_package_fails_when_binary_smoke_test_fails(self) -> None:
        host_target = detect_host_target()
        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            bad_bin = make_fake_binary(sandbox_path / "ichor-bad", exit_code=1)
            tmp_root = sandbox_path / "tmp"
            tmp_root.mkdir()

            env = dict(os.environ)
            env["TMPDIR"] = str(tmp_root)

            proc = subprocess.run(
                [
                    str(PACKAGE_RELEASE_SH),
                    "--version",
                    "v0.1.0-test",
                    "--target",
                    host_target,
                    "--binary",
                    str(bad_bin),
                    "--out-dir",
                    str(sandbox_path / "dist"),
                    "--smoke-test",
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("smoke test failed", proc.stderr)
            self.assertEqual(list(tmp_root.iterdir()), [], "temp dir must be cleaned up on failure")

    def test_package_rejects_invalid_arguments_safely(self) -> None:
        cases = [
            (["--version"], "requires a value"),
            (["--version", "../bad", "--target", "x86_64-unknown-linux-gnu", "--binary", "/bin/sh"], "invalid version"),
            (["--version", "v0.1.0", "--target", "riscv64-unknown-linux-gnu", "--binary", "/bin/sh"], "unsupported release target"),
            (["--version", "v0.1.0", "--target", "x86_64-unknown-linux-gnu", "--binary", "/nonexistent/ichor"], "binary not found"),
        ]
        for args, expected_err in cases:
            proc = subprocess.run(
                ["bash", "-euo", "pipefail", str(PACKAGE_RELEASE_SH), *args],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0, f"expected failure for args={args}")
            self.assertNotIn("unbound variable", proc.stderr)
            self.assertIn(expected_err, proc.stderr)

    def test_aggregate_checksums_all_targets_and_tamper_detection(self) -> None:
        version = "v0.1.0"
        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            dist_dir = sandbox_path / "dist-all"
            fake_bin = make_fake_binary(sandbox_path / "ichor")

            for target in EXPECTED_TARGETS:
                proc = subprocess.run(
                    [
                        str(PACKAGE_RELEASE_SH),
                        "--version",
                        version,
                        "--target",
                        target,
                        "--binary",
                        str(fake_bin),
                        "--out-dir",
                        str(dist_dir),
                        "--skip-smoke-test",
                    ],
                    cwd=str(REPO_ROOT),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(proc.returncode, 0, f"packaging {target} failed: {proc.stderr}")

            agg = subprocess.run(
                [
                    str(PACKAGE_RELEASE_SH),
                    "--aggregate-checksums",
                    str(dist_dir),
                    "--version",
                    version,
                    "--require-all-targets",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(agg.returncode, 0, f"aggregate failed:\n{agg.stdout}\n{agg.stderr}")

            sums_path = dist_dir / "SHA256SUMS.txt"
            self.assertTrue(sums_path.is_file())
            lines = [ln for ln in sums_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
            self.assertEqual(len(lines), 4)

            # Tamper with one archive and confirm verification fails.
            victim = dist_dir / f"ichor-{version}-x86_64-unknown-linux-gnu.tar.gz"
            victim.write_bytes(victim.read_bytes() + b"tampered")
            tampered = subprocess.run(
                [
                    str(PACKAGE_RELEASE_SH),
                    "--aggregate-checksums",
                    str(dist_dir),
                    "--version",
                    version,
                    "--require-all-targets",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(tampered.returncode, 0)
            self.assertIn("SHA-256 mismatch", tampered.stderr)

            # Remove one target archive and confirm --require-all-targets fails.
            victim.unlink()
            missing = subprocess.run(
                [
                    str(PACKAGE_RELEASE_SH),
                    "--aggregate-checksums",
                    str(dist_dir),
                    "--version",
                    version,
                    "--require-all-targets",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn("missing expected release archive", missing.stderr)


class TestInstallScriptHardening(unittest.TestCase):
    def _build_local_fixture(self, sandbox_path: Path, binary_path: Path, version: str = "v0.1.0-local") -> tuple[Path, Path, Path]:
        host_target = detect_host_target()
        dist_dir = sandbox_path / "dist"
        subprocess.run(
            [
                str(PACKAGE_RELEASE_SH),
                "--version",
                version,
                "--target",
                host_target,
                "--binary",
                str(binary_path),
                "--out-dir",
                str(dist_dir),
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        )
        subprocess.run(
            [
                str(PACKAGE_RELEASE_SH),
                "--aggregate-checksums",
                str(dist_dir),
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        )
        archive = dist_dir / f"ichor-{version}-{host_target}.tar.gz"
        sums = dist_dir / "SHA256SUMS.txt"
        return dist_dir, archive, sums

    def test_local_archive_dry_run_verify_only_and_install(self) -> None:
        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            fake_bin = make_fake_binary(sandbox_path / "ichor", version_text="ichor 0.1.0-local")
            _, archive, sums = self._build_local_fixture(sandbox_path, fake_bin)
            install_dir = sandbox_path / "install"
            tmp_root = sandbox_path / "tmp"
            tmp_root.mkdir()

            env = dict(os.environ)
            env["TMPDIR"] = str(tmp_root)

            # 1. --dry-run validates checksum without creating install_dir
            dry = subprocess.run(
                [
                    "bash",
                    "-euo",
                    "pipefail",
                    str(INSTALL_SH),
                    "--archive",
                    str(archive),
                    "--checksums",
                    str(sums),
                    "--install-dir",
                    str(install_dir),
                    "--dry-run",
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(dry.returncode, 0, f"dry-run failed: {dry.stderr}")
            self.assertFalse(install_dir.exists(), "--dry-run must not create install_dir")
            self.assertEqual(list(tmp_root.iterdir()), [])

            # 2. --verify-only validates checksum + tarball layout without installing
            verify = subprocess.run(
                [
                    "bash",
                    "-euo",
                    "pipefail",
                    str(INSTALL_SH),
                    "--archive",
                    str(archive),
                    "--checksums",
                    str(sums),
                    "--install-dir",
                    str(install_dir),
                    "--verify-only",
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(verify.returncode, 0, f"verify-only failed: {verify.stderr}")
            self.assertFalse(install_dir.exists(), "--verify-only must not install files")
            self.assertEqual(list(tmp_root.iterdir()), [])

            # 3. Full isolated local install using SHA256SUMS.txt
            inst = subprocess.run(
                [
                    "bash",
                    "-euo",
                    "pipefail",
                    str(INSTALL_SH),
                    "--archive",
                    str(archive),
                    "--checksums",
                    str(sums),
                    "--install-dir",
                    str(install_dir),
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(inst.returncode, 0, f"local install failed: {inst.stderr}")
            installed_bin = install_dir / "ichor"
            self.assertTrue(installed_bin.is_file())
            self.assertTrue(installed_bin.stat().st_mode & stat.S_IXUSR)
            self.assertEqual(list(tmp_root.iterdir()), [])

            ver = subprocess.run(
                [str(installed_bin), "--version"],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("ichor 0.1.0-local", ver.stdout)

    def test_install_rejects_tampered_archive_and_missing_checksum(self) -> None:
        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            fake_bin = make_fake_binary(sandbox_path / "ichor")
            _, archive, sums = self._build_local_fixture(sandbox_path, fake_bin)
            install_dir = sandbox_path / "install"

            # Tamper with archive bytes
            tampered_archive = sandbox_path / archive.name
            tampered_archive.write_bytes(archive.read_bytes() + b"corrupted")

            proc = subprocess.run(
                [
                    str(INSTALL_SH),
                    "--archive",
                    str(tampered_archive),
                    "--checksums",
                    str(sums),
                    "--install-dir",
                    str(install_dir),
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("SHA-256 checksum mismatch", proc.stderr)
            self.assertFalse((install_dir / "ichor").exists())

            # Missing checksum file must fail closed
            isolated_dir = sandbox_path / "isolated"
            isolated_dir.mkdir()
            orphan_archive = isolated_dir / archive.name
            shutil.copy2(archive, orphan_archive)
            no_sum = subprocess.run(
                [
                    str(INSTALL_SH),
                    "--archive",
                    str(orphan_archive),
                    "--install-dir",
                    str(install_dir),
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(no_sum.returncode, 0)
            self.assertIn("no checksum file found", no_sum.stderr)

    def test_install_fails_closed_when_no_sha256_tool_in_path(self) -> None:
        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            fake_bin = make_fake_binary(sandbox_path / "ichor")
            _, archive, sums = self._build_local_fixture(sandbox_path, fake_bin)
            install_dir = sandbox_path / "install"

            # Build a minimal PATH with essential coreutils but NO sha256sum, shasum, or openssl
            minimal_bin = sandbox_path / "minimal-bin"
            minimal_bin.mkdir()
            for tool in ("bash", "uname", "tar", "basename", "dirname", "tr", "awk", "mktemp", "rm", "mkdir", "cp", "chmod", "mv"):
                found = shutil.which(tool)
                if found:
                    os.symlink(found, minimal_bin / tool)

            env = dict(os.environ)
            env["PATH"] = str(minimal_bin)

            proc = subprocess.run(
                [
                    str(minimal_bin / "bash"),
                    "-euo",
                    "pipefail",
                    str(INSTALL_SH),
                    "--archive",
                    str(archive),
                    "--checksums",
                    str(sums),
                    "--install-dir",
                    str(install_dir),
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("SHA-256 verification tool required", proc.stderr)
            self.assertFalse((install_dir / "ichor").exists())

    def test_real_ichor_binary_package_and_install_smoke(self) -> None:
        candidate_bins = [
            REPO_ROOT / "target" / "release" / "ichor",
            REPO_ROOT / "target" / "debug" / "ichor",
        ]
        real_bin = next((p for p in candidate_bins if p.is_file() and os.access(p, os.X_OK)), None)
        if real_bin is None:
            self.skipTest("compiled ichor binary not present; run `cargo build --release -p ichor-cli` to enable")

        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            _, archive, sums = self._build_local_fixture(sandbox_path, real_bin, version="v0.1.0-ci")
            install_dir = sandbox_path / "install"

            proc = subprocess.run(
                [
                    "bash",
                    "-euo",
                    "pipefail",
                    str(INSTALL_SH),
                    "--archive",
                    str(archive),
                    "--checksums",
                    str(sums),
                    "--install-dir",
                    str(install_dir),
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, f"real-binary install failed:\n{proc.stdout}\n{proc.stderr}")

            installed_bin = install_dir / "ichor"
            ver = subprocess.run([str(installed_bin), "--version"], capture_output=True, text=True, check=True)
            self.assertIn("ichor ", ver.stdout)

            chk = subprocess.run(
                [str(installed_bin), "check", str(REPO_ROOT / "examples" / "hello.ichor")],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(chk.returncode, 0, f"installed ichor check failed:\n{chk.stdout}\n{chk.stderr}")


if __name__ == "__main__":
    unittest.main()
