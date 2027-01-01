#!/usr/bin/env python3
"""Unit and integration tests for benchmarks/compare_blood.py."""

from __future__ import annotations

import json
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import compare_blood as cb  # noqa: E402


class TestStatistics(unittest.TestCase):
    def test_single_sample(self) -> None:
        s = cb.compute_stats([42.5])
        self.assertEqual(s.n, 1)
        self.assertAlmostEqual(s.median, 42.5)
        self.assertAlmostEqual(s.q1, 42.5)
        self.assertAlmostEqual(s.q3, 42.5)
        self.assertAlmostEqual(s.iqr, 0.0)
        self.assertAlmostEqual(s.min_val, 42.5)
        self.assertAlmostEqual(s.max_val, 42.5)

    def test_odd_count_unsorted(self) -> None:
        # Sorted: [10, 20, 30, 40, 50] -> Q1=20, Med=30, Q3=40, IQR=20
        s = cb.compute_stats([50, 10, 40, 20, 30])
        self.assertEqual(s.n, 5)
        self.assertAlmostEqual(s.q1, 20.0)
        self.assertAlmostEqual(s.median, 30.0)
        self.assertAlmostEqual(s.q3, 40.0)
        self.assertAlmostEqual(s.iqr, 20.0)

    def test_even_count_interpolation(self) -> None:
        # Sorted: [1, 2, 3, 4] -> pos(0.25)=0.75 -> 1.75; med=2.5; pos(0.75)=2.25 -> 3.25; IQR=1.5
        s = cb.compute_stats([4, 1, 3, 2])
        self.assertEqual(s.n, 4)
        self.assertAlmostEqual(s.q1, 1.75)
        self.assertAlmostEqual(s.median, 2.5)
        self.assertAlmostEqual(s.q3, 3.25)
        self.assertAlmostEqual(s.iqr, 1.5)

    def test_fifteen_samples(self) -> None:
        # 1..15 -> Q1=4.5, Med=8.0, Q3=11.5, IQR=7.0
        s = cb.compute_stats(list(range(15, 0, -1)))
        self.assertEqual(s.n, 15)
        self.assertAlmostEqual(s.q1, 4.5)
        self.assertAlmostEqual(s.median, 8.0)
        self.assertAlmostEqual(s.q3, 11.5)
        self.assertAlmostEqual(s.iqr, 7.0)

    def test_empty_raises(self) -> None:
        with self.assertRaises(ValueError):
            cb.compute_stats([])

    def test_extended_stats_and_cli_defaults(self) -> None:
        noisy = cb.compute_stats([10.0, 25.0, 11.0, 28.0, 9.0, 30.0])
        self.assertTrue(noisy.high_variance)
        self.assertGreater(noisy.mean, 0.0)
        self.assertGreater(noisy.variance, 0.0)
        self.assertGreater(noisy.stddev, 0.0)
        self.assertGreater(noisy.cv_pct, 10.0)
        self.assertLessEqual(noisy.ci95_low, noisy.ci95_high)
        d = noisy.to_dict()
        self.assertIn("mean", d)
        self.assertIn("stddev", d)
        self.assertIn("ci95", d)
        self.assertIn("high_variance", d)

        args = cb.parse_args([])
        self.assertEqual(args.iterations, 30)
        self.assertEqual(args.warmup, 3)
        self.assertEqual(args.sessions, 1)


class TestParityVerification(unittest.TestCase):
    def test_matching_outputs_pass(self) -> None:
        code, out = cb.verify_parity(
            "fib_rec",
            [
                ("ichor (native)", 0, "39088169"),
                ("ichor (c -O3)", 0, "39088169"),
                ("blood (--release)", 0, "39088169"),
            ],
        )
        self.assertEqual(code, 0)
        self.assertEqual(out, "39088169")

    def test_stdout_mismatch_raises(self) -> None:
        with self.assertRaises(cb.ParityError) as ctx:
            cb.verify_parity(
                "fib_rec",
                [
                    ("ichor (native)", 0, "39088169"),
                    ("blood (--release)", 0, "39088168"),
                ],
            )
        self.assertIn("Parity mismatch", str(ctx.exception))
        self.assertIn("39088168", str(ctx.exception))

    def test_exit_code_mismatch_raises(self) -> None:
        with self.assertRaises(cb.ParityError) as ctx:
            cb.verify_parity(
                "sum_loop",
                [
                    ("ichor (native)", 0, "1952672704"),
                    ("blood (--release)", 1, "1952672704"),
                ],
            )
        self.assertIn("exit=1", str(ctx.exception))

    def test_nonzero_baseline_raises(self) -> None:
        with self.assertRaises(cb.ParityError):
            cb.verify_parity("collatz", [("ichor (native)", 2, "0")])

    def test_empty_outputs_raises(self) -> None:
        with self.assertRaises(cb.ParityError):
            cb.verify_parity("sieve", [])


class TestBloodDetectionAndFallback(unittest.TestCase):
    def test_detect_missing_blood_returns_none(self) -> None:
        with mock.patch.dict(os.environ, {"BLOOD_BIN": ""}, clear=False):
            with mock.patch.object(cb.shutil, "which", return_value=None):
                with mock.patch.object(
                    cb.Path, "home", return_value=Path("/nonexistent_home_dir_for_test")
                ):
                    self.assertIsNone(cb.detect_blood_binary(None))

    def test_require_blood_fails_when_missing(self) -> None:
        ichor_bin = cb.detect_ichor_binary(auto_build=True)
        args = cb.parse_args(
            [
                "--ichor-bin",
                str(ichor_bin),
                "--no-build",
                "--iterations",
                "1",
                "--warmup",
                "0",
                "--throughput-fns",
                "0",
                "--workloads",
                "collatz",
                "--no-fetch-blood",
                "--require-blood",
            ]
        )
        with mock.patch.dict(os.environ, {"BLOOD_BIN": ""}, clear=False):
            with mock.patch.object(cb, "detect_blood_binary", return_value=None):
                with self.assertRaises(RuntimeError) as ctx:
                    cb.run_suite(args)
        self.assertIn("--require-blood", str(ctx.exception))

    def test_graceful_fallback_without_blood(self) -> None:
        ichor_bin = cb.detect_ichor_binary(auto_build=True)
        args = cb.parse_args(
            [
                "--ichor-bin",
                str(ichor_bin),
                "--no-build",
                "--ichor-backends",
                "native",
                "--iterations",
                "2",
                "--warmup",
                "1",
                "--throughput-fns",
                "0",
                "--workloads",
                "collatz",
                "--no-fetch-blood",
            ]
        )
        with mock.patch.dict(os.environ, {"BLOOD_BIN": ""}, clear=False):
            with mock.patch.object(cb, "detect_blood_binary", return_value=None):
                report = cb.run_suite(args)

        self.assertFalse(report["environment"]["blood_available"])
        self.assertEqual(report["environment"]["blood_version"], "unavailable")
        self.assertEqual(len(report["measurements"]), 1)
        m = report["measurements"][0]
        self.assertEqual(m["workload"], "collatz")
        self.assertEqual(m["verified_stdout"], "22938602")
        self.assertEqual(m["compile_ms"]["n"], 2)
        self.assertEqual(m["runtime_ms"]["n"], 2)
        md = cb.format_markdown(report)
        self.assertIn("graceful CI fallback", md)
        self.assertIn("22938602", md)

    def test_resolve_blood_binary_uses_latest_auto_fetch_by_default(self) -> None:
        fake_path = Path("/tmp/fake_v0030/blood")
        from bench.blood_release import BloodBinaryResult

        with mock.patch.dict(os.environ, {"BLOOD_BIN": ""}, clear=False):
            with mock.patch.object(
                cb,
                "ensure_blood_binary",
                return_value=BloodBinaryResult(
                    binary=fake_path,
                    version="0.0.30",
                    source="fetched:github_api",
                ),
            ) as mock_ensure:
                path, source = cb.resolve_blood_binary(None, requested_version="latest")
        self.assertEqual(path, fake_path)
        self.assertEqual(source, "fetched:github_api")
        mock_ensure.assert_called_once_with(
            None,
            requested_version="latest",
            auto_fetch=None,
            install_root=None,
        )


class TestMockedBloodIntegration(unittest.TestCase):
    def _write_fake_blood(self, path: Path, output_text: str, log_file: Path) -> None:
        script = f"""#!/usr/bin/env python3
import os, stat, sys
from pathlib import Path

args = sys.argv[1:]
if "--version" in args:
    print("blood 0.0.30-mock")
    sys.exit(0)

out_path = None
db_path = None
for i, a in enumerate(args):
    if a == "-o" and i + 1 < len(args):
        out_path = Path(args[i + 1])
    elif a == "--db" and i + 1 < len(args):
        db_path = args[i + 1]

with open({str(log_file)!r}, "a", encoding="utf-8") as lf:
    lf.write(f"db={{db_path}} cache={{os.environ.get('BLOOD_CACHE_DIR')}} args={{args}}\\n")

assert out_path is not None, f"missing -o in {{args}}"
assert Path("package.blood").is_file(), "missing package.blood in cwd"
assert Path("main.blood").is_file(), "missing main.blood in cwd"

out_path.write_text("#!/bin/sh\\nprintf '%s\\\\n' '{output_text}'\\n", encoding="utf-8")
out_path.chmod(out_path.stat().st_mode | stat.S_IXUSR)
"""
        path.write_text(script, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def test_end_to_end_real_ichor_and_mocked_blood(self) -> None:
        ichor_bin = cb.detect_ichor_binary(auto_build=True)
        with tempfile.TemporaryDirectory(prefix="test_cmp_blood_") as tmp:
            tmpdir = Path(tmp)
            fake_blood = tmpdir / "blood"
            log_file = tmpdir / "blood_calls.log"
            json_out = tmpdir / "report.json"
            md_out = tmpdir / "report.md"
            self._write_fake_blood(fake_blood, "22938602", log_file)

            rc = cb.main(
                [
                    "--ichor-bin",
                    str(ichor_bin),
                    "--no-build",
                    "--ichor-backends",
                    "native,c",
                    "--blood-bin",
                    str(fake_blood),
                    "--blood-modes",
                    "release",
                    "--iterations",
                    "2",
                    "--warmup",
                    "1",
                    "--throughput-fns",
                    "0",
                    "--workloads",
                    "collatz",
                    "--json-out",
                    str(json_out),
                    "--md-out",
                    str(md_out),
                    "--format",
                    "json",
                ]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(json_out.is_file())
            self.assertTrue(md_out.is_file())

            data = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertTrue(data["environment"]["blood_available"])
            self.assertEqual(data["environment"]["blood_version"], "blood 0.0.30-mock")
            self.assertEqual(len(data["measurements"]), 3)
            self.assertEqual(len(data["speedups"]), 2)

            # Verify Blood was invoked with distinct cold --db dirs per compile
            calls = log_file.read_text(encoding="utf-8").strip().splitlines()
            self.assertEqual(len(calls), 3)  # 1 warmup + 2 measured
            dbs = {line.split()[0] for line in calls}
            self.assertEqual(len(dbs), 3)

    def test_parity_failure_against_mocked_blood(self) -> None:
        ichor_bin = cb.detect_ichor_binary(auto_build=True)
        with tempfile.TemporaryDirectory(prefix="test_cmp_blood_bad_") as tmp:
            tmpdir = Path(tmp)
            fake_blood = tmpdir / "blood"
            log_file = tmpdir / "blood_calls.log"
            self._write_fake_blood(fake_blood, "WRONG_OUTPUT", log_file)

            args = cb.parse_args(
                [
                    "--ichor-bin",
                    str(ichor_bin),
                    "--no-build",
                    "--ichor-backends",
                    "native",
                    "--blood-bin",
                    str(fake_blood),
                    "--blood-modes",
                    "release",
                    "--iterations",
                    "1",
                    "--warmup",
                    "1",
                    "--throughput-fns",
                    "0",
                    "--workloads",
                    "collatz",
                ]
            )
            with self.assertRaises(cb.ParityError):
                cb.run_suite(args)

    def test_log_metrics_and_incremental_compile_benchmark(self) -> None:
        ichor_bin = cb.detect_ichor_binary(auto_build=True)
        with tempfile.TemporaryDirectory(prefix="test_cmp_blood_inc_") as tmp:
            tmpdir = Path(tmp)
            fake_blood = tmpdir / "blood"
            log_file = tmpdir / "blood_calls.log"
            self._write_fake_blood(fake_blood, "1645175", log_file)

            args = cb.parse_args(
                [
                    "--ichor-bin",
                    str(ichor_bin),
                    "--no-build",
                    "--ichor-backends",
                    "native",
                    "--blood-bin",
                    str(fake_blood),
                    "--blood-modes",
                    "release",
                    "--iterations",
                    "2",
                    "--warmup",
                    "1",
                    "--throughput-fns",
                    "0",
                    "--workloads",
                    "log_metrics",
                    "--include-incremental",
                ]
            )
            report = cb.run_suite(args)
            self.assertEqual(len(report["measurements"]), 2)
            for m in report["measurements"]:
                self.assertEqual(m["workload"], "log_metrics")
                self.assertEqual(m["verified_stdout"], "1645175")
                self.assertIsNotNone(m["incremental_compile_ms"])
                self.assertEqual(m["incremental_compile_ms"]["n"], 2)
            md = cb.format_markdown(report)
            self.assertIn("Incr Compile (ms)", md)
            self.assertIn("log_metrics", md)
            self.assertIsNotNone(report["speedups"][0]["incremental_compile_speedup_x"])


if __name__ == "__main__":
    unittest.main()
