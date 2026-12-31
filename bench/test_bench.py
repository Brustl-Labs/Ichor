#!/usr/bin/env python3
"""Unit and integration tests for the manifest-driven ABBA benchmark runner and parity gate."""

from __future__ import annotations

import contextlib
import copy
import io
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
MANIFEST_PATH = REPO_ROOT / "bench" / "manifest.json"
TOOLCHAINS_PATH = REPO_ROOT / "bench" / "toolchains.json"

if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from bench.datasets import ensure_dataset, file_sha256
from bench.parity import ParityGateError, compute_digest, verify_parity
from bench.runner import (
    build_arg_parser,
    build_pinned_command,
    generate_abba_schedule,
    main as runner_main,
    run_benchmark_manifest,
)
from bench.schema import (
    ALLOWED_DOMAINS,
    SchemaValidationError,
    load_and_validate_manifest,
    validate_manifest,
    validate_toolchain_lock,
)
from bench.stats import (
    compare_against_competitor,
    evaluate_regression_gate,
    summarize_samples,
)


class TestManifestSchema(unittest.TestCase):
    def test_repo_manifest_and_toolchains_are_valid(self) -> None:
        manifest, tc = load_and_validate_manifest(
            MANIFEST_PATH, repo_root=REPO_ROOT, check_files_exist=True
        )
        self.assertEqual(manifest["schema_version"], "1.0.0")
        self.assertIn("ichor", tc["toolchains"])
        self.assertIn("rust", tc["toolchains"])
        self.assertIn("blood", tc["toolchains"])

        # All 4 core domains must be represented with at least one suite and a Rust reference
        domains_present = {s["domain"] for s in manifest["suites"]}
        self.assertEqual(domains_present, ALLOWED_DOMAINS)
        for s in manifest["suites"]:
            self.assertIn("rust", s["targets"])
            self.assertTrue(s["targets"]["ichor"]["source"].endswith(".ichor"))

    def test_invalid_ichor_extension_rejected(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        bad = copy.deepcopy(manifest)
        bad["suites"][0]["targets"]["ichor"]["source"] = "bench/workloads/foo/main.ic"
        errs = validate_manifest(bad)
        self.assertTrue(any(".ichor" in e for e in errs), f"Expected .ichor error, got {errs}")

    def test_invalid_parity_digest_rejected(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        bad = copy.deepcopy(manifest)
        bad["suites"][0]["parity"]["expected"] = "not-a-sha256"
        errs = validate_manifest(bad)
        self.assertTrue(any("sha256" in e for e in errs), f"Expected sha256 error, got {errs}")

    def test_pending_and_skipped_require_reason(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        bad = copy.deepcopy(manifest)
        bad["suites"][0]["status"] = "skipped"
        bad["suites"][0].pop("status_reason", None)
        errs = validate_manifest(bad)
        self.assertTrue(any("status_reason" in e for e in errs), f"Expected status_reason error, got {errs}")

    def test_invalid_toolchain_lock_rejected(self) -> None:
        errs = validate_toolchain_lock({"schema_version": "1.0.0", "toolchains": {"ichor": {}}})
        self.assertTrue(any("rust" in e for e in errs))
        self.assertTrue(any("blood" in e for e in errs))

    def test_repo_manifest_ready_targets_all_use_dataset(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        for suite in manifest["suites"]:
            if suite["status"] != "ready":
                continue
            for t_name, t_cfg in suite["targets"].items():
                if t_cfg["status"] == "ready":
                    self.assertIn(
                        "{dataset}",
                        t_cfg["run_cmd"],
                        f"Ready target {suite['id']}/{t_name} must pass {{dataset}} in run_cmd",
                    )

    def test_asymmetric_dataset_run_cmd_rejected(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        bad = copy.deepcopy(manifest)
        bad["suites"][0]["targets"]["ichor"]["run_cmd"] = ["{bin}"]
        errs = validate_manifest(bad)
        self.assertTrue(
            any("{dataset}" in e and "asymmetric" in e for e in errs),
            f"Expected asymmetric {{dataset}} error, got {errs}",
        )
        with tempfile.TemporaryDirectory() as td:
            bad_path = Path(td) / "manifest.json"
            bad_path.write_text(json.dumps(bad), encoding="utf-8")
            with self.assertRaises(SchemaValidationError):
                load_and_validate_manifest(bad_path, repo_root=REPO_ROOT, check_files_exist=False)

    def test_pending_suite_asymmetric_when_target_ready_rejected(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        bad = copy.deepcopy(manifest)
        pending_suite = next(s for s in bad["suites"] if s["id"] == "async_work_scheduler")
        pending_suite["targets"]["ichor"]["status"] = "ready"
        pending_suite["targets"]["ichor"]["run_cmd"] = ["{bin}"]
        errs = validate_manifest(bad)
        self.assertTrue(
            any("{dataset}" in e and "asymmetric" in e for e in errs),
            f"Expected asymmetric {{dataset}} error on pending suite, got {errs}",
        )

    def test_ready_suite_all_targets_missing_dataset_rejected(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        bad = copy.deepcopy(manifest)
        for t_cfg in bad["suites"][0]["targets"].values():
            t_cfg["run_cmd"] = ["{bin}"]
        errs = validate_manifest(bad)
        self.assertTrue(
            any("{dataset}" in e for e in errs),
            f"Expected missing {{dataset}} error on ready suite, got {errs}",
        )


class TestDeterministicDatasets(unittest.TestCase):
    def test_datasets_are_deterministic_and_offline(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as td1, tempfile.TemporaryDirectory() as td2:
            r1, r2 = Path(td1), Path(td2)
            for ds_id, ds_cfg in manifest["datasets"].items():
                p1, sha1 = ensure_dataset(ds_id, ds_cfg, r1, force=True)
                p2, sha2 = ensure_dataset(ds_id, ds_cfg, r2, force=True)
                self.assertEqual(sha1, sha2)
                self.assertEqual(sha1, ds_cfg["expected_sha256"])
                self.assertEqual(file_sha256(p1), sha1)
                self.assertEqual(p1.read_bytes(), p2.read_bytes())


class TestParityGate(unittest.TestCase):
    def test_sha256_and_crc32_stdout_pass(self) -> None:
        payload = b"128\n421870472\n"
        sha = compute_digest(payload, "sha256")
        crc = compute_digest(payload, "crc32")

        res_sha = verify_parity("s1", "ichor", "sha256", "stdout", sha, 0, stdout_bytes=payload)
        self.assertTrue(res_sha.passed)
        self.assertEqual(res_sha.actual_digest, sha)

        res_crc = verify_parity("s1", "rust", "crc32", "stdout", crc, 0, stdout_bytes=payload)
        self.assertTrue(res_crc.passed)
        self.assertEqual(res_crc.actual_digest, crc)

    def test_file_parity_pass_and_missing_file_fail(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            f = Path(td) / "out.txt"
            f.write_bytes(b"hello parity\n")
            expected = compute_digest(b"hello parity\n", "sha256")
            res = verify_parity("s1", "ichor", "sha256", "file", expected, 0, output_file=f)
            self.assertTrue(res.passed)

            missing = Path(td) / "does_not_exist.txt"
            with self.assertRaises(ParityGateError):
                verify_parity("s1", "ichor", "sha256", "file", expected, 0, output_file=missing)

    def test_corrupted_or_empty_output_raises(self) -> None:
        expected = compute_digest(b"expected\n", "sha256")
        with self.assertRaises(ParityGateError):
            verify_parity("s1", "ichor", "sha256", "stdout", expected, 0, stdout_bytes=b"corrupted\n")
        with self.assertRaises(ParityGateError):
            verify_parity("s1", "ichor", "sha256", "stdout", expected, 0, stdout_bytes=b"")
        with self.assertRaises(ParityGateError):
            verify_parity("s1", "ichor", "sha256", "stdout", expected, 1, stdout_bytes=b"expected\n")


class TestStatisticsAndRegressionGate(unittest.TestCase):
    def test_summary_and_bootstrap_ci(self) -> None:
        samples = [10.0, 10.2, 10.1, 10.3, 9.9, 10.0, 10.4, 10.1, 10.2, 10.0]
        s = summarize_samples(samples, resamples=500, seed=42)
        self.assertEqual(s.n, 10)
        self.assertAlmostEqual(s.median_ms, 10.1, places=3)
        self.assertGreaterEqual(s.p95_ms, s.median_ms)
        self.assertLessEqual(s.ci95_low_ms, s.median_ms)
        self.assertGreaterEqual(s.ci95_high_ms, s.median_ms)

    def test_compare_winners(self) -> None:
        fast = [5.0, 5.1, 4.9, 5.0, 5.2, 5.0]
        slow = [10.0, 10.2, 9.8, 10.1, 10.0, 9.9]
        r1 = compare_against_competitor(fast, slow, "rust", resamples=500, seed=42)
        self.assertEqual(r1.winner, "ichor")
        self.assertGreater(r1.speedup_ratio, 1.8)
        self.assertGreater(r1.speedup_ci95_low, 1.0)

        r2 = compare_against_competitor(slow, fast, "rust", resamples=500, seed=42)
        self.assertEqual(r2.winner, "rust")
        self.assertLess(r2.speedup_ci95_high, 1.0)

        r3 = compare_against_competitor(fast, fast, "rust", resamples=500, seed=42)
        self.assertEqual(r3.winner, "tie")

    def test_regression_gate(self) -> None:
        ok = evaluate_regression_gate(104.0, max_regression_pct=5.0, baseline_median_ms=100.0)
        self.assertTrue(ok["passed"])
        self.assertEqual(ok["status"], "pass")

        bad = evaluate_regression_gate(106.5, max_regression_pct=5.0, baseline_median_ms=100.0)
        self.assertFalse(bad["passed"])
        self.assertEqual(bad["status"], "fail")

        # Hardware-normalized Ichor/Rust ratio gate: even if raw wall-clock ms is 40% slower
        # on a slower CI runner, an unchanged Ichor/Rust ratio passes.
        ratio_ok = evaluate_regression_gate(
            140.0,
            max_regression_pct=5.0,
            baseline_median_ms=100.0,
            noise_margin_pct=3.0,
            ichor_vs_rust_ratio=1.06,
            baseline_ichor_vs_rust_ratio=1.00,
        )
        self.assertTrue(ratio_ok["passed"])
        self.assertEqual(ratio_ok["metric"], "ichor_vs_rust_ratio")
        self.assertEqual(ratio_ok["status"], "pass")

        # A real Ichor/Rust ratio regression above max_regression_pct + noise_margin_pct fails.
        ratio_bad = evaluate_regression_gate(
            95.0,
            max_regression_pct=5.0,
            baseline_median_ms=100.0,
            noise_margin_pct=3.0,
            ichor_vs_rust_ratio=1.10,
            baseline_ichor_vs_rust_ratio=1.00,
        )
        self.assertFalse(ratio_bad["passed"])
        self.assertEqual(ratio_bad["metric"], "ichor_vs_rust_ratio")
        self.assertEqual(ratio_bad["status"], "fail")

        # Cross-architecture mismatch (e.g. Intel Xeon baseline vs faster AMD EPYC runner):
        # passes on ichor_median_ms when Ichor is faster than baseline despite ratio shift.
        cross_arch_faster = evaluate_regression_gate(
            60.0,
            max_regression_pct=5.0,
            baseline_median_ms=100.0,
            noise_margin_pct=3.0,
            ichor_vs_rust_ratio=1.15,
            baseline_ichor_vs_rust_ratio=1.00,
            hardware_mismatch=True,
        )
        self.assertTrue(cross_arch_faster["passed"])
        self.assertEqual(cross_arch_faster["metric"], "ichor_median_ms")
        self.assertTrue(cross_arch_faster["hardware_mismatch"])
        self.assertEqual(cross_arch_faster["status"], "pass")

        # Cross-architecture mismatch on a slower runner still passes if ratio is within limit.
        cross_arch_slower_ratio_ok = evaluate_regression_gate(
            135.0,
            max_regression_pct=5.0,
            baseline_median_ms=100.0,
            noise_margin_pct=3.0,
            ichor_vs_rust_ratio=1.05,
            baseline_ichor_vs_rust_ratio=1.00,
            hardware_mismatch=True,
        )
        self.assertTrue(cross_arch_slower_ratio_ok["passed"])
        self.assertEqual(cross_arch_slower_ratio_ok["metric"], "ichor_vs_rust_ratio")
        self.assertTrue(cross_arch_slower_ratio_ok["hardware_mismatch"])

        # Cross-architecture mismatch still fails if BOTH ratio and wall-clock median regress.
        cross_arch_both_bad = evaluate_regression_gate(
            125.0,
            max_regression_pct=5.0,
            baseline_median_ms=100.0,
            noise_margin_pct=3.0,
            ichor_vs_rust_ratio=1.15,
            baseline_ichor_vs_rust_ratio=1.00,
            hardware_mismatch=True,
        )
        self.assertFalse(cross_arch_both_bad["passed"])
        self.assertTrue(cross_arch_both_bad["hardware_mismatch"])
        self.assertEqual(cross_arch_both_bad["status"], "fail")


class TestAbbaAndTaskset(unittest.TestCase):
    def test_abba_schedule_order(self) -> None:
        self.assertEqual(generate_abba_schedule(1), ["A", "B", "B", "A"])
        self.assertEqual(
            generate_abba_schedule(2),
            ["A", "B", "B", "A", "A", "B", "B", "A"],
        )

    def test_taskset_linux_and_non_linux_fallback(self) -> None:
        cmd, used, warn = build_pinned_command(
            ["/bin/true"], cpu_core=0, platform_name="linux", taskset_path="/usr/bin/taskset"
        )
        self.assertTrue(used)
        self.assertIsNone(warn)
        self.assertEqual(cmd, ["/usr/bin/taskset", "-c", "0", "/bin/true"])

        cmd_mac, used_mac, warn_mac = build_pinned_command(
            ["/bin/true"], cpu_core=0, platform_name="darwin", taskset_path="/usr/bin/taskset"
        )
        self.assertFalse(used_mac)
        self.assertIsNotNone(warn_mac)
        self.assertIn("Linux", warn_mac)
        self.assertEqual(cmd_mac, ["/bin/true"])

        cmd_nots, used_nots, warn_nots = build_pinned_command(
            ["/bin/true"], cpu_core=0, platform_name="linux", taskset_path=""
        )
        self.assertFalse(used_nots)
        self.assertIsNotNone(warn_nots)
        self.assertEqual(cmd_nots, ["/bin/true"])


class TestEndToEndRunner(unittest.TestCase):
    def _write_mock_blood(
        self,
        directory: Path,
        stdout_text: str,
        require_dataset: bool = True,
    ) -> Path:
        script = directory / "mock_blood"
        if require_dataset:
            payload_script = (
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "from pathlib import Path\n"
                "if len(sys.argv) < 2 or not Path(sys.argv[1]).is_file():\n"
                "    sys.exit(1)\n"
                f"sys.stdout.write({stdout_text!r})\n"
            )
        else:
            payload_script = (
                f"#!/usr/bin/env python3\nimport sys\nsys.stdout.write({stdout_text!r})\n"
            )
        script.write_text(
            "#!/usr/bin/env python3\n"
            "import stat, sys\n"
            "from pathlib import Path\n"
            "if '--version' in sys.argv:\n"
            "    print('blood 0.0.23 (mock)')\n"
            "    raise SystemExit(0)\n"
            "out_idx = sys.argv.index('-o') + 1\n"
            "out_path = Path(sys.argv[out_idx])\n"
            f"out_path.write_text({payload_script!r}, encoding='utf-8')\n"
            "out_path.chmod(out_path.stat().st_mode | stat.S_IXUSR)\n",
            encoding="utf-8",
        )
        script.chmod(script.stat().st_mode | stat.S_IXUSR)
        return script

    def test_end_to_end_abba_with_ichor_rust_and_mock_blood(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            mock_blood = self._write_mock_blood(td_path, "128\n421870472\n")
            json_out = td_path / "report.json"

            rc = runner_main(
                [
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--suite",
                    "hash_agg_1brc",
                    "--suite",
                    "async_work_scheduler",
                    "--blocks",
                    "2",
                    "--warmup",
                    "1",
                    "--cpu-core",
                    "0",
                    "--blood-bin",
                    str(mock_blood),
                    "--require-blood",
                    "--json-out",
                    str(json_out),
                ]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(json_out.is_file())

            report = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertIn("hardware", report)
            self.assertIn("toolchains", report)
            self.assertTrue(report["toolchains"]["blood"]["available"])
            self.assertTrue(report["toolchains"]["blood"]["lock_matched"])
            if sys.platform.startswith("linux"):
                self.assertTrue(report["cpu_pinning"]["taskset_used"])

            suites_by_id = {s["id"]: s for s in report["suites"]}
            self.assertIn("hash_agg_1brc", suites_by_id)
            self.assertIn("async_work_scheduler", suites_by_id)
            self.assertEqual(suites_by_id["async_work_scheduler"]["status"], "pending")

            s = suites_by_id["hash_agg_1brc"]
            self.assertEqual(s["status"], "ready")
            self.assertTrue(s["parity"]["all_passed"])
            self.assertEqual(s["abba_schedule"], ["A", "B", "B", "A", "A", "B", "B", "A"])
            self.assertEqual(
                s["abba_sequences"]["rust"],
                ["ichor", "rust", "rust", "ichor", "ichor", "rust", "rust", "ichor"],
            )
            self.assertEqual(
                s["abba_sequences"]["blood"],
                ["ichor", "blood", "blood", "ichor", "ichor", "blood", "blood", "ichor"],
            )
            self.assertIn("ci95_ms", s["targets"]["ichor"]["runtime"])
            self.assertIn("p95_ms", s["targets"]["ichor"]["runtime"])
            self.assertEqual(len(s["comparisons"]), 2)
            self.assertTrue(s["regression_gate"]["passed"])

    def test_corrupted_output_caught_by_parity_gate_nonzero_exit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            bad_blood = self._write_mock_blood(td_path, "128\n999999999\n")
            json_out = td_path / "should_not_exist.json"

            rc = runner_main(
                [
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--suite",
                    "hash_agg_1brc",
                    "--competitors",
                    "blood",
                    "--blocks",
                    "1",
                    "--warmup",
                    "0",
                    "--blood-bin",
                    str(bad_blood),
                    "--require-blood",
                    "--json-out",
                    str(json_out),
                ]
            )
            self.assertNotEqual(rc, 0)
            self.assertEqual(rc, 2)
            self.assertFalse(
                json_out.exists(),
                "Parity gate failure must NOT emit a passing JSON report",
            )

    def test_lcg_bypass_ignoring_dataset_rejected_by_runner(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            bypass_blood = self._write_mock_blood(
                td_path, "128\n421870472\n", require_dataset=False
            )
            json_out = td_path / "should_not_exist.json"

            rc = runner_main(
                [
                    "--manifest",
                    str(MANIFEST_PATH),
                    "--suite",
                    "hash_agg_1brc",
                    "--competitors",
                    "blood",
                    "--blocks",
                    "1",
                    "--warmup",
                    "0",
                    "--blood-bin",
                    str(bypass_blood),
                    "--require-blood",
                    "--json-out",
                    str(json_out),
                ]
            )
            self.assertEqual(rc, 2)
            self.assertFalse(
                json_out.exists(),
                "LCG bypass ignoring missing dataset must NOT emit a passing JSON report",
            )

    def test_all_ready_suites_disk_io_sensitivity_and_parity(self) -> None:
        manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
        ichor_bin = (
            REPO_ROOT / "target" / "release" / "ichor"
            if (REPO_ROOT / "target" / "release" / "ichor").is_file()
            else REPO_ROOT / "target" / "debug" / "ichor"
        )
        self.assertTrue(ichor_bin.is_file(), f"ichor binary not found at {ichor_bin}")

        modified_payloads = {
            "hash_agg_1brc": "S001;42\nS002;-17\n",
            "stream_log_scan": "INFO id=0 st=500 sz=128\nWARN id=1 st=200 sz=64\n",
            "arena_tree_walk": "# nodes=4096 rounds=60 seed=9999\n0 -1 777\n1 0 333\n",
        }

        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            for suite in manifest["suites"]:
                if suite["status"] != "ready":
                    continue
                sid = suite["id"]
                ds_id = suite["dataset_id"]
                ds_path, _ = ensure_dataset(ds_id, manifest["datasets"][ds_id], REPO_ROOT)
                parity = suite["parity"]
                mod_path = td_path / f"{sid}_modified.dat"
                mod_path.write_text(modified_payloads[sid], encoding="utf-8")
                missing_path = td_path / f"{sid}_does_not_exist.dat"

                for target_name in ("ichor", "rust"):
                    t_cfg = suite["targets"][target_name]
                    bin_path = td_path / f"{sid}_{target_name}"
                    ctx = {
                        "root": str(REPO_ROOT),
                        "ichor_bin": str(ichor_bin),
                        "rustc_bin": "rustc",
                        "blood_bin": "",
                        "source": str(REPO_ROOT / t_cfg["source"]),
                        "bin": str(bin_path),
                        "dataset": str(ds_path),
                        "build_dir": str(td_path),
                    }
                    build_cmd = [arg.format(**ctx) for arg in t_cfg["build_cmd"]]
                    bproc = subprocess.run(
                        build_cmd, cwd=str(REPO_ROOT), capture_output=True, text=True
                    )
                    self.assertEqual(
                        bproc.returncode,
                        0,
                        f"Build failed for {sid}/{target_name}:\n{bproc.stdout}\n{bproc.stderr}",
                    )

                    # 1. Real dataset passes parity
                    ok_proc = subprocess.run([str(bin_path), str(ds_path)], capture_output=True)
                    res = verify_parity(
                        suite_id=sid,
                        target=target_name,
                        method=parity["method"],
                        source=parity["source"],
                        expected_digest=parity["expected"],
                        returncode=ok_proc.returncode,
                        stdout_bytes=ok_proc.stdout,
                    )
                    self.assertTrue(res.passed)

                    # 2. Missing CLI argument exits non-zero (no LCG fallback)
                    noarg_proc = subprocess.run([str(bin_path)], capture_output=True)
                    self.assertNotEqual(
                        noarg_proc.returncode,
                        0,
                        f"{sid}/{target_name} must exit non-zero when dataset argument is omitted",
                    )

                    # 3. Non-existent dataset path exits non-zero
                    miss_proc = subprocess.run(
                        [str(bin_path), str(missing_path)], capture_output=True
                    )
                    self.assertNotEqual(
                        miss_proc.returncode,
                        0,
                        f"{sid}/{target_name} must exit non-zero on non-existent dataset path",
                    )

                    # 4. Modified dataset produces a different digest (or fails)
                    mod_proc = subprocess.run(
                        [str(bin_path), str(mod_path)], capture_output=True
                    )
                    if mod_proc.returncode == 0:
                        mod_digest = compute_digest(mod_proc.stdout, parity["method"])
                        self.assertNotEqual(
                            mod_digest,
                            parity["expected"].lower(),
                            f"{sid}/{target_name} produced unchanged digest on modified dataset",
                        )


class TestRunnerCliHelp(unittest.TestCase):
    def test_format_help_renders_all_options(self) -> None:
        help_text = build_arg_parser().format_help()
        self.assertIn("--noise-margin-pct", help_text)
        self.assertIn("Extra noise margin (%)", help_text)

    def test_cli_help_flag_exits_zero(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            with self.assertRaises(SystemExit) as ctx:
                runner_main(["--help"])
        self.assertEqual(ctx.exception.code, 0)
        self.assertIn("--noise-margin-pct", buf.getvalue())
        self.assertIn("Extra noise margin (%)", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
