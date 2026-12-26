#!/usr/bin/env python3
"""Unit tests for Ichor compile-fail runner and CI safety ratchet checks."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = REPO_ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS_DIR))

import check_safety_ratchet as ratchet  # noqa: E402
import run_compile_fail as runner  # noqa: E402


class CompileFailRunnerTests(unittest.TestCase):
    def test_real_compile_fail_suite_passes_with_compiler(self) -> None:
        compiler = runner.discover_compiler(None, REPO_ROOT)
        self.assertIsNotNone(
            compiler,
            "ichor compiler binary should be built before running safety gate tests",
        )
        rc = runner.main(["--require-compiler"])
        self.assertEqual(rc, 0)

    def test_bootstrap_refuses_when_compiler_exists(self) -> None:
        compiler = runner.discover_compiler(None, REPO_ROOT)
        self.assertIsNotNone(compiler)
        rc = runner.main(["--bootstrap"])
        self.assertEqual(rc, 2)

    def test_bootstrap_passes_when_no_compiler_present(self) -> None:
        rc = runner.main(["--bootstrap", "--disable-compiler-discovery"])
        self.assertEqual(rc, 0)

    def test_fails_when_fixture_unexpectedly_compiles(self) -> None:
        compiler = runner.discover_compiler(None, REPO_ROOT)
        self.assertIsNotNone(compiler)
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "should_fail_but_passes.ichor"
            fixture.write_text(
                "// category: use-after-free\n"
                "// expect-error: E0301\n"
                "fn main() -> i64 { return 0; }\n",
                encoding="utf-8",
            )
            rc = runner.main(["--fixtures-dir", tmp, "--require-compiler"])
            self.assertEqual(rc, 1)

    def test_fails_when_diagnostic_mismatch(self) -> None:
        compiler = runner.discover_compiler(None, REPO_ROOT)
        self.assertIsNotNone(compiler)
        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp) / "wrong_code.ichor"
            fixture.write_text(
                "// category: unsafe-boundary\n"
                "// expect-error: E0999\n"
                "static mut X: i64 = 0;\n"
                "fn main() -> i64 { return X; }\n",
                encoding="utf-8",
            )
            rc = runner.main(["--fixtures-dir", tmp, "--require-compiler"])
            self.assertEqual(rc, 1)

    def test_rejects_non_ichor_extension(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bad = Path(tmp) / "bad_fixture.txt"
            bad.write_text("// expect-error: E0301\n", encoding="utf-8")
            rc = runner.main(["--fixtures-dir", tmp, "--bootstrap", "--disable-compiler-discovery"])
            self.assertEqual(rc, 1)


class SafetyRatchetTests(unittest.TestCase):
    def test_security_md_and_compile_fail_dir_pass(self) -> None:
        self.assertEqual(ratchet.check_security_md(REPO_ROOT), [])
        self.assertEqual(ratchet.check_compile_fail_dir(REPO_ROOT), [])

    def test_ratchet_blocks_deleted_compile_fail_fixture(self) -> None:
        name_status = "D\ttests/compile_fail/use_after_free_box_move.ichor\n"
        errors = ratchet.check_name_status(name_status)
        self.assertEqual(len(errors), 1)
        self.assertIn("was deleted", errors[0])

    def test_ratchet_blocks_moved_out_compile_fail_fixture(self) -> None:
        name_status = "R100\ttests/compile_fail/use_after_free_box_move.ichor\tscratch/old.ichor\n"
        errors = ratchet.check_name_status(name_status)
        self.assertEqual(len(errors), 1)
        self.assertIn("was moved out", errors[0])

    def test_ratchet_blocks_unannotated_unsafe_block(self) -> None:
        diff = (
            "diff --git a/crates/ichor-driver/src/lib.rs b/crates/ichor-driver/src/lib.rs\n"
            "--- a/crates/ichor-driver/src/lib.rs\n"
            "+++ b/crates/ichor-driver/src/lib.rs\n"
            "@@ -1,2 +1,5 @@\n"
            " fn helper() {\n"
            "+    unsafe {\n"
            "+        do_raw_op();\n"
            "+    }\n"
            " }\n"
        )
        errors = ratchet.check_unified_diff(diff)
        self.assertEqual(len(errors), 1)
        self.assertIn("unannotated `unsafe` block", errors[0])

    def test_ratchet_allows_annotated_unsafe_block(self) -> None:
        diff = (
            "diff --git a/crates/ichor-driver/src/lib.rs b/crates/ichor-driver/src/lib.rs\n"
            "--- a/crates/ichor-driver/src/lib.rs\n"
            "+++ b/crates/ichor-driver/src/lib.rs\n"
            "@@ -1,2 +1,6 @@\n"
            " fn helper() {\n"
            "+    // SAFETY: pointer is non-null and uniquely owned here.\n"
            "+    unsafe {\n"
            "+        do_raw_op();\n"
            "+    }\n"
            " }\n"
        )
        errors = ratchet.check_unified_diff(diff)
        self.assertEqual(errors, [])

    def test_ratchet_blocks_unannotated_ignored_test(self) -> None:
        diff = (
            "diff --git a/crates/ichor-borrowck/src/lib.rs b/crates/ichor-borrowck/src/lib.rs\n"
            "--- a/crates/ichor-borrowck/src/lib.rs\n"
            "+++ b/crates/ichor-borrowck/src/lib.rs\n"
            "@@ -10,2 +10,3 @@\n"
            "+#[ignore]\n"
            " #[test]\n"
        )
        errors = ratchet.check_unified_diff(diff)
        self.assertEqual(len(errors), 1)
        self.assertIn("unannotated `#[ignore]`", errors[0])

    def test_ratchet_allows_unsafe_inside_compile_fail_fixtures(self) -> None:
        diff = (
            "diff --git a/tests/compile_fail/new_unsafe.ichor b/tests/compile_fail/new_unsafe.ichor\n"
            "--- /dev/null\n"
            "+++ b/tests/compile_fail/new_unsafe.ichor\n"
            "@@ -0,0 +1,4 @@\n"
            "+// expect-error: E0402\n"
            "+unsafe fn foo() {}\n"
            "+fn main() { foo(); }\n"
        )
        errors = ratchet.check_unified_diff(diff)
        self.assertEqual(errors, [])

    def test_ratchet_cli_fails_on_simulated_pr_diff(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ns = Path(tmp) / "name_status.txt"
            ns.write_text("D\ttests/compile_fail/data_race_static_mut_read.ichor\n", encoding="utf-8")
            proc = subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "check_safety_ratchet.py"), "--name-status-file", str(ns)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 1)
            self.assertIn("was deleted", proc.stderr)


if __name__ == "__main__":
    unittest.main()
