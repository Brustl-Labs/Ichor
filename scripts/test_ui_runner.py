#!/usr/bin/env python3
"""Unit and integration tests for scripts/run_ui_tests.py."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
UI_RUNNER = REPO_ROOT / "scripts" / "run_ui_tests.py"

sys.path.insert(0, str(REPO_ROOT / "scripts"))
import run_ui_tests  # noqa: E402


class TestUiRunner(unittest.TestCase):
    def _compiler_path(self) -> Path:
        comp = run_ui_tests.discover_compiler(None, REPO_ROOT)
        self.assertIsNotNone(comp, "ichor compiler binary must be built for UI runner tests")
        assert comp is not None
        return comp

    def test_clean_repo_ui_suite_passes_and_emits_json(self) -> None:
        comp = self._compiler_path()
        proc = subprocess.run(
            [
                sys.executable,
                str(UI_RUNNER),
                "--compiler",
                str(comp),
                "--format",
                "json",
            ],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"stderr: {proc.stderr}\nstdout: {proc.stdout}")
        data = json.loads(proc.stdout)
        self.assertEqual(data["status"], "ok")
        self.assertGreaterEqual(data["summary"]["total"], 8)
        self.assertEqual(data["summary"]["failed"], 0)
        suites = {t["suite"] for t in data["tests"]}
        self.assertEqual(suites, {"compile-pass", "compile-fail", "run-pass", "run-fail"})

    def test_compile_fail_regression_detected_and_bless_recovers(self) -> None:
        comp = self._compiler_path()
        with tempfile.TemporaryDirectory(prefix="ichor_ui_unit_") as tmp:
            root = Path(tmp)
            for s in run_ui_tests.SUITES:
                (root / s).mkdir(parents=True)

            # Copy one compile-fail fixture + snapshot
            src_ichor = REPO_ROOT / "tests" / "compile-fail" / "use_after_move.ichor"
            src_stderr = REPO_ROOT / "tests" / "compile-fail" / "use_after_move.stderr"
            dst_ichor = root / "compile-fail" / "use_after_move.ichor"
            dst_stderr = root / "compile-fail" / "use_after_move.stderr"
            shutil.copy2(src_ichor, dst_ichor)
            shutil.copy2(src_stderr, dst_stderr)

            # 1. Corrupt the golden .stderr snapshot -> must fail with exit code 1
            dst_stderr.write_text("error[E9999]: stale outdated diagnostic\n", encoding="utf-8")
            fail_proc = subprocess.run(
                [
                    sys.executable,
                    str(UI_RUNNER),
                    "--compiler",
                    str(comp),
                    "--tests-dir",
                    str(root),
                    "--suite",
                    "compile-fail",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(fail_proc.returncode, 1)
            self.assertIn("stderr snapshot mismatch", fail_proc.stderr)

            # 2. Run with --bless -> regenerates snapshot and exits 0
            bless_proc = subprocess.run(
                [
                    sys.executable,
                    str(UI_RUNNER),
                    "--compiler",
                    str(comp),
                    "--tests-dir",
                    str(root),
                    "--suite",
                    "compile-fail",
                    "--bless",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(bless_proc.returncode, 0, bless_proc.stderr)
            self.assertIn("E0301", dst_stderr.read_text(encoding="utf-8"))
            self.assertNotIn(str(root), dst_stderr.read_text(encoding="utf-8"))

            # 3. Clean run after --bless -> exits 0
            pass_proc = subprocess.run(
                [
                    sys.executable,
                    str(UI_RUNNER),
                    "--compiler",
                    str(comp),
                    "--tests-dir",
                    str(root),
                    "--suite",
                    "compile-fail",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(pass_proc.returncode, 0, pass_proc.stderr)

    def test_compile_fail_that_unexpectedly_passes_fails_runner(self) -> None:
        comp = self._compiler_path()
        with tempfile.TemporaryDirectory(prefix="ichor_ui_unexpected_pass_") as tmp:
            root = Path(tmp)
            for s in run_ui_tests.SUITES:
                (root / s).mkdir(parents=True)

            # A valid program placed in compile-fail must fail the UI runner
            fixture = root / "compile-fail" / "actually_valid.ichor"
            fixture.write_text("fn main() { let x: i64 = 1; assert_eq(x, 1); }\n", encoding="utf-8")
            (root / "compile-fail" / "actually_valid.stderr").write_text("", encoding="utf-8")

            proc = subprocess.run(
                [
                    sys.executable,
                    str(UI_RUNNER),
                    "--compiler",
                    str(comp),
                    "--tests-dir",
                    str(root),
                    "--suite",
                    "compile-fail",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 1)
            self.assertIn("expected non-zero exit code", proc.stderr)

    def test_invalid_cli_args_return_exit_code_2(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(UI_RUNNER), "--jobs", "0"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 2)

        proc_bad_flag = subprocess.run(
            [sys.executable, str(UI_RUNNER), "--nonexistent-flag"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc_bad_flag.returncode, 2)

    def test_path_normalization_strips_workspace_and_temp_paths(self) -> None:
        fake_repo = Path("/home/alice/workspace/Ichor")
        fake_tests = fake_repo / "tests"
        fake_tmp = Path("/tmp/ichor_ui_xyz")
        raw = (
            f"error[E0301]: use of moved value\n"
            f" --> {fake_tests}/compile-fail/foo.ichor:4:5\n"
            f" = note: built in {fake_tmp}/out\n"
        )
        norm = run_ui_tests.normalize_output(raw, fake_repo, fake_tests, fake_tmp)
        self.assertNotIn("/home/alice", norm)
        self.assertNotIn("/tmp/ichor_ui_xyz", norm)
        self.assertIn("$TESTS/compile-fail/foo.ichor:4:5", norm)
        self.assertIn("$TMPDIR/out", norm)


if __name__ == "__main__":
    unittest.main()
