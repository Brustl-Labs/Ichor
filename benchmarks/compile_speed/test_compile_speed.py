#!/usr/bin/env python3
"""Unit and end-to-end tests for the dual-language compile-speed benchmark suite."""

from __future__ import annotations

import csv
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from benchmarks.compile_speed.runner import (  # noqa: E402
    CSV_COLUMNS,
    DEFAULT_CONFIG_PATH,
    aggregate_phase_timings,
    compute_stats,
    ensure_ichor_binary,
    evaluate_regressions,
    format_markdown_summary,
    load_config,
    main as runner_main,
    parse_ichor_timings,
    percentile,
    render_command_template,
    write_csv_report,
)
from benchmarks.compile_speed.workloads import (  # noqa: E402
    DEFAULT_WORKLOAD_NAME,
    generate_synthetic_workload,
    load_custom_workload,
    validate_ichor_files,
)


class TestWorkloads(unittest.TestCase):
    def test_synthetic_10m_200f_deterministic_and_ichor_extension(self) -> None:
        with tempfile.TemporaryDirectory() as tmp1, tempfile.TemporaryDirectory() as tmp2:
            w1 = generate_synthetic_workload(Path(tmp1), num_modules=10, functions_per_module=20)
            w2 = generate_synthetic_workload(Path(tmp2), num_modules=10, functions_per_module=20)

            self.assertEqual(w1.num_modules, 10)
            self.assertEqual(w1.num_functions, 200)
            self.assertEqual(len(w1.ichor_files), 11)  # 10 modules + main.ichor
            self.assertEqual(len(w1.rust_files), 11)  # 10 modules + main.rs

            # All Ichor files must use .ichor extension
            for p in w1.ichor_files:
                self.assertEqual(p.suffix, ".ichor")

            # Deterministic content across independent generations
            for p1, p2 in zip(w1.ichor_files, w2.ichor_files):
                self.assertEqual(p1.name, p2.name)
                self.assertEqual(p1.read_text(encoding="utf-8"), p2.read_text(encoding="utf-8"))
            for p1, p2 in zip(w1.rust_files, w2.rust_files):
                self.assertEqual(p1.name, p2.name)
                self.assertEqual(p1.read_text(encoding="utf-8"), p2.read_text(encoding="utf-8"))

    def test_single_fn_mutation_updates_only_target_module(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            wl = generate_synthetic_workload(Path(tmp), num_modules=3, functions_per_module=4)
            before_mod0_ich = wl.mutation_ichor_file.read_text(encoding="utf-8")
            before_mod1_ich = (wl.ichor_dir / "mod_1.ichor").read_text(encoding="utf-8")
            before_mod0_rs = wl.mutation_rust_file.read_text(encoding="utf-8")

            wl.apply_single_fn_mutation(revision=5)

            after_mod0_ich = wl.mutation_ichor_file.read_text(encoding="utf-8")
            after_mod1_ich = (wl.ichor_dir / "mod_1.ichor").read_text(encoding="utf-8")
            after_mod0_rs = wl.mutation_rust_file.read_text(encoding="utf-8")

            self.assertNotEqual(before_mod0_ich, after_mod0_ich)
            self.assertNotEqual(before_mod0_rs, after_mod0_rs)
            self.assertEqual(before_mod1_ich, after_mod1_ich)
            self.assertIn("let mut acc = x + 6;", after_mod0_ich)
            self.assertIn("let mut acc = x + 6;", after_mod0_rs)

    def test_validate_ichor_files_rejects_non_ichor_extension(self) -> None:
        with self.assertRaises(ValueError):
            validate_ichor_files([Path("main.ichor"), Path("helper.ic")])

    def test_load_custom_workload_rejects_bad_extension(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wl_src = root / "custom_src" / "bad_wl"
            (wl_src / "ichor").mkdir(parents=True)
            (wl_src / "rust").mkdir(parents=True)
            (wl_src / "ichor" / "main.txt").write_text("fn main() {}\n", encoding="utf-8")
            (wl_src / "rust" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")

            with self.assertRaises(ValueError):
                load_custom_workload("bad_wl", root / "dest", workloads_dir=root / "custom_src")


class TestStatsAndParsing(unittest.TestCase):
    def test_percentile_and_compute_stats(self) -> None:
        samples = [10.0, 20.0, 30.0, 40.0, 50.0]
        self.assertAlmostEqual(percentile(samples, 50.0), 30.0)
        self.assertAlmostEqual(percentile(samples, 95.0), 48.0)
        stats = compute_stats(samples)
        self.assertEqual(stats.n, 5)
        self.assertAlmostEqual(stats.median_ms, 30.0)
        self.assertAlmostEqual(stats.p95_ms, 48.0)
        self.assertAlmostEqual(stats.min_ms, 10.0)
        self.assertAlmostEqual(stats.max_ms, 50.0)

    def test_parse_ichor_timings_full_and_cache_hit(self) -> None:
        full_line = (
            "timings: lex=0.545ms parse=1.244ms typeck=2.137ms "
            "borrowck=0.911ms mir=1.090ms codegen=235.413ms total=241.847ms"
        )
        parsed = parse_ichor_timings(full_line)
        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertAlmostEqual(parsed["lex_ms"], 0.545)
        self.assertAlmostEqual(parsed["codegen_ms"], 235.413)
        self.assertAlmostEqual(parsed["total_ms"], 241.847)
        self.assertFalse(parsed["cache_hit"])

        with_link_line = (
            "timings: lex=0.545ms parse=1.244ms typeck=2.137ms "
            "borrowck=0.911ms mir=1.090ms codegen=150.000ms "
            "link=12.500ms (linker=mold) total=168.427ms"
        )
        parsed_link = parse_ichor_timings(with_link_line)
        self.assertIsNotNone(parsed_link)
        assert parsed_link is not None
        self.assertAlmostEqual(parsed_link["link_ms"], 12.5)
        self.assertEqual(parsed_link["linker"], "mold")
        self.assertAlmostEqual(parsed_link["total_ms"], 168.427)

        hit_line = "timings: total=1.234ms (incremental cache hit)"
        parsed_hit = parse_ichor_timings(hit_line)
        self.assertIsNotNone(parsed_hit)
        assert parsed_hit is not None
        self.assertTrue(parsed_hit["cache_hit"])
        self.assertAlmostEqual(parsed_hit["total_ms"], 1.234)

        agg = aggregate_phase_timings([parsed, parsed_hit])
        self.assertIsNotNone(agg)
        assert agg is not None
        self.assertEqual(agg["cache_hits"], 1)

    def test_parse_ichor_timings_with_module_cache_counts(self) -> None:
        mod_line = (
            "timings: lex=0.177ms parse=0.220ms typeck=0.017ms "
            "borrowck=0.036ms mir=0.256ms codegen=3.996ms "
            "link=26.100ms (linker=mold) total=32.873ms (modules: cached=10 recompiled=1)"
        )
        parsed = parse_ichor_timings(mod_line)
        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertTrue(parsed["cache_hit"])
        self.assertEqual(parsed["modules_cached"], 10)
        self.assertEqual(parsed["modules_recompiled"], 1)
        self.assertAlmostEqual(parsed["codegen_ms"], 3.996)

        miss_line = (
            "timings: lex=0.761ms parse=1.705ms typeck=2.388ms "
            "borrowck=0.878ms mir=1.796ms codegen=38.177ms "
            "link=25.000ms (linker=mold) total=69.494ms (modules: cached=0 recompiled=11)"
        )
        parsed_miss = parse_ichor_timings(miss_line)
        self.assertIsNotNone(parsed_miss)
        assert parsed_miss is not None
        self.assertFalse(parsed_miss["cache_hit"])
        self.assertEqual(parsed_miss["modules_cached"], 0)
        self.assertEqual(parsed_miss["modules_recompiled"], 11)

        agg = aggregate_phase_timings([parsed, parsed])
        self.assertIsNotNone(agg)
        assert agg is not None
        self.assertEqual(agg["cache_hits"], 2)
        self.assertEqual(agg["modules_cached"], 10)
        self.assertEqual(agg["modules_recompiled"], 1)

    def test_render_command_template_and_config_override(self) -> None:
        cfg = load_config(
            DEFAULT_CONFIG_PATH,
            cmd_overrides=[
                "ichor.clean_debug={ichor} build {entry} --backend=native --opt=0 -o {out} --timings"
            ],
        )
        rendered = render_command_template(
            cfg["profiles"]["clean_debug"]["ichor_cmd"],
            {"ichor": "/bin/ichor", "entry": "/tmp/main.ichor", "out": "/tmp/a.out"},
        )
        self.assertEqual(
            rendered,
            ["/bin/ichor", "build", "/tmp/main.ichor", "--backend=native", "--opt=0", "-o", "/tmp/a.out", "--timings"],
        )


class TestRegressionEvaluation(unittest.TestCase):
    def _make_report(self, clean_debug_ms: float, ratio: float = 0.5) -> dict:
        return {
            "results": {
                "clean_debug": {
                    "ichor": {"median_ms": clean_debug_ms},
                    "ichor_to_rustc_ratio": ratio,
                }
            }
        }

    def test_ok_when_within_threshold(self) -> None:
        base = self._make_report(100.0)
        cur = self._make_report(105.0)["results"]
        findings = evaluate_regressions(
            cur, base, warn_threshold_pct=10.0, fail_threshold_pct=25.0
        )
        self.assertEqual(len(findings), 1)
        self.assertEqual(findings[0].status, "OK")
        self.assertFalse(findings[0].confirmed)

    def test_transient_spike_cleared_by_confirmation_rerun(self) -> None:
        base = self._make_report(100.0)
        cur = self._make_report(135.0)["results"]  # +35% transient spike
        called = []

        def confirm(profile: str) -> dict:
            called.append(profile)
            return {"ichor": {"median_ms": 102.0}, "ichor_to_rustc_ratio": 0.51}

        findings = evaluate_regressions(
            cur,
            base,
            warn_threshold_pct=10.0,
            fail_threshold_pct=25.0,
            confirm_on_regression=True,
            confirm_runner=confirm,
        )
        self.assertEqual(called, ["clean_debug"])
        self.assertEqual(findings[0].status, "TRANSIENT_SPIKE_CLEARED")
        self.assertFalse(findings[0].confirmed)

    def test_confirmed_warn_and_confirmed_fail(self) -> None:
        base = self._make_report(100.0)
        cur = self._make_report(130.0)["results"]  # +30% (> fail 25%)

        # Confirmation is +15% (> warn 10%, <= fail 25%) -> WARN
        f_warn = evaluate_regressions(
            cur,
            base,
            warn_threshold_pct=10.0,
            fail_threshold_pct=25.0,
            confirm_on_regression=True,
            confirm_runner=lambda _: {"ichor": {"median_ms": 115.0}, "ichor_to_rustc_ratio": 0.57},
        )
        self.assertEqual(f_warn[0].status, "WARN")
        self.assertTrue(f_warn[0].confirmed)

        # Confirmation is +28% (> fail 25%) -> FAIL
        f_fail = evaluate_regressions(
            cur,
            base,
            warn_threshold_pct=10.0,
            fail_threshold_pct=25.0,
            confirm_on_regression=True,
            confirm_runner=lambda _: {"ichor": {"median_ms": 128.0}, "ichor_to_rustc_ratio": 0.64},
        )
        self.assertEqual(f_fail[0].status, "FAIL")
        self.assertTrue(f_fail[0].confirmed)

    def test_incremental_profile_fails_on_zero_cache_hits(self) -> None:
        base = {
            "results": {
                "incremental_single_fn": {
                    "incremental": True,
                    "ichor": {"median_ms": 80.0},
                    "ichor_to_rustc_ratio": 0.5,
                    "ichor_phases_ms": {"cache_hits": 0},
                }
            }
        }
        cur_zero = {
            "incremental_single_fn": {
                "incremental": True,
                "ichor": {"median_ms": 75.0},  # faster than baseline, yet 0 cache hits!
                "ichor_to_rustc_ratio": 0.45,
                "ichor_phases_ms": {"cache_hits": 0, "modules_cached": 0, "modules_recompiled": 11},
            }
        }
        findings_zero = evaluate_regressions(
            cur_zero,
            base,
            warn_threshold_pct=10.0,
            fail_threshold_pct=25.0,
        )
        self.assertEqual(len(findings_zero), 1)
        self.assertEqual(findings_zero[0].status, "FAIL")
        self.assertTrue(findings_zero[0].confirmed)

        cur_hit = {
            "incremental_single_fn": {
                "incremental": True,
                "ichor": {"median_ms": 35.0},
                "ichor_to_rustc_ratio": 0.22,
                "ichor_phases_ms": {"cache_hits": 5, "modules_cached": 10, "modules_recompiled": 1},
            }
        }
        findings_hit = evaluate_regressions(
            cur_hit,
            base,
            warn_threshold_pct=10.0,
            fail_threshold_pct=25.0,
        )
        self.assertEqual(len(findings_hit), 1)
        self.assertEqual(findings_hit[0].status, "OK")
        self.assertFalse(findings_hit[0].confirmed)


class TestCsvAndEndToEnd(unittest.TestCase):
    def test_csv_append_time_series(self) -> None:
        sample_report = {
            "timestamp_utc": "2026-12-25T00:00:00Z",
            "git": {"commit_sha": "abc123def456", "branch": "main", "dirty": False},
            "workload": {
                "name": DEFAULT_WORKLOAD_NAME,
                "num_modules": 10,
                "num_functions": 200,
                "ichor_loc": 2400,
                "rust_loc": 2400,
            },
            "compilers": {"ichor_version": "ichor 0.1.0", "rustc_version": "rustc 1.100.1"},
            "hardware": {"os": "Linux", "arch": "x86_64", "cpu_model": "TestCPU", "cpu_count": 4},
            "run_config": {"warmup_runs": 2, "measured_runs": 5},
            "results": {
                "clean_debug": {
                    "ichor": {"median_ms": 100.0, "p95_ms": 110.0},
                    "rustc": {"median_ms": 200.0, "p95_ms": 220.0},
                    "ichor_to_rustc_ratio": 0.5,
                    "speedup_vs_rustc": 2.0,
                    "rustc_reference_ms": 432.0,
                    "ichor_phases_ms": {
                        "lex_ms": 1.0,
                        "parse_ms": 2.0,
                        "typeck_ms": 3.0,
                        "borrowck_ms": 1.0,
                        "mir_ms": 2.0,
                        "codegen_ms": 90.0,
                        "total_ms": 99.0,
                    },
                }
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            csv_path = Path(tmp) / "history.csv"
            write_csv_report(sample_report, csv_path, append=True)
            write_csv_report(sample_report, csv_path, append=True)
            with csv_path.open("r", encoding="utf-8") as fh:
                rows = list(csv.DictReader(fh))
            self.assertEqual(len(rows), 2)
            self.assertEqual(list(rows[0].keys()), CSV_COLUMNS)
            self.assertEqual(rows[0]["profile"], "clean_debug")
            self.assertEqual(rows[0]["ichor_to_rustc_ratio"], "0.5")
            self.assertIn("cache_hits", CSV_COLUMNS)
            self.assertIn("modules_cached", CSV_COLUMNS)
            self.assertIn("modules_recompiled", CSV_COLUMNS)
            md = format_markdown_summary(sample_report)
            self.assertIn("Compile-Speed Benchmark Summary", md)
            self.assertIn("`clean_debug`", md)
            self.assertIn("Cache Hits", md)

    def test_end_to_end_smoke_all_four_profiles(self) -> None:
        ichor_bin = REPO_ROOT / "target" / "release" / "ichor"
        if not ichor_bin.is_file() or shutil.which("rustc") is None:
            self.skipTest("Release ichor binary or rustc not available for E2E smoke test")

        with tempfile.TemporaryDirectory() as tmp:
            out_json = Path(tmp) / "report.json"
            out_csv = Path(tmp) / "report.csv"
            out_md = Path(tmp) / "summary.md"

            rc = runner_main(
                [
                    "--modules",
                    "2",
                    "--functions-per-module",
                    "3",
                    "--warmup",
                    "1",
                    "--runs",
                    "2",
                    "--allow-short-runs",
                    "--ichor-bin",
                    str(ichor_bin),
                    "--output-json",
                    str(out_json),
                    "--output-csv",
                    str(out_csv),
                    "--markdown-summary",
                    str(out_md),
                ]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(out_json.is_file())
            self.assertTrue(out_csv.is_file())
            self.assertTrue(out_md.is_file())

            data = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertEqual(
                set(data["results"].keys()),
                {"clean_debug", "frontend_check", "incremental_single_fn", "clean_release"},
            )
            for prof in ("clean_debug", "frontend_check", "incremental_single_fn", "clean_release"):
                self.assertGreater(data["results"][prof]["ichor"]["median_ms"], 0.0)
                self.assertGreater(data["results"][prof]["rustc"]["median_ms"], 0.0)
                self.assertIsNotNone(data["results"][prof]["ichor_phases_ms"])

            with out_csv.open("r", encoding="utf-8") as fh:
                rows = list(csv.DictReader(fh))
            self.assertEqual(len(rows), 4)

    def test_workflow_upload_artifact_name_valid_for_pr_and_slash_branches(self) -> None:
        workflow_path = REPO_ROOT / ".github" / "workflows" / "compile-speed-benchmark.yml"
        content = workflow_path.read_text(encoding="utf-8")

        # Locate the upload-artifact step and extract its `name:` input.
        import re

        match = re.search(
            r"uses:\s*actions/upload-artifact@[^\n]+\n\s*with:\s*\n\s*name:\s*([^\n]+)",
            content,
        )
        self.assertIsNotNone(match, "Expected actions/upload-artifact step with a `name:` input")
        assert match is not None
        template = match.group(1).strip().strip("'\"")

        # Simulate GitHub Actions expression evaluation on a pull_request event
        # (where github.ref_name is "<pr>/merge" and branch names may contain "/").
        gh_context = {
            "github.ref_name": "8/merge",
            "github.ref": "refs/pull/8/merge",
            "github.head_ref": "stitch/ci-compile-speed-benchmark",
            "github.event_name": "pull_request",
            "github.run_id": "51917735782",
            "github.run_attempt": "1",
            "github.sha": "3481a0214c9baa8cb544411a97390417c6f3c3ed",
        }
        rendered = re.sub(
            r"\$\{\{\s*([^}\s]+)\s*\}\}",
            lambda m: gh_context.get(m.group(1), m.group(0)),
            template,
        )
        invalid_chars = set('":<>|*?\r\n\\/')
        bad_chars = [ch for ch in rendered if ch in invalid_chars]
        self.assertEqual(
            bad_chars,
            [],
            f"Artifact name {rendered!r} (from {template!r}) contains invalid characters: {bad_chars}",
        )

    def test_ensure_ichor_binary_resolves_relative_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "ichor"
            fake_bin.write_text("#!/bin/sh\n", encoding="utf-8")
            import os

            old_cwd = os.getcwd()
            try:
                os.chdir(tmp)
                resolved = ensure_ichor_binary(Path("ichor"))
                self.assertTrue(resolved.is_absolute())
                self.assertEqual(resolved, fake_bin.resolve())
            finally:
                os.chdir(old_cwd)

    def test_workflow_pr_uses_same_runner_base_comparison(self) -> None:
        workflow_path = REPO_ROOT / ".github" / "workflows" / "compile-speed-benchmark.yml"
        content = workflow_path.read_text(encoding="utf-8")
        self.assertIn("fetch-depth: 0", content)
        self.assertIn("github.event.pull_request.base.sha", content)
        self.assertIn("--baseline artifacts/baseline-main.json", content)
        self.assertNotIn("--baseline benchmarks/compile_speed/baseline.json", content)

    def test_markdown_summary_notes_environment_mismatch(self) -> None:
        sample_report = {
            "timestamp_utc": "2026-12-25T00:00:00Z",
            "git": {"commit_sha": "abc123def456", "branch": "main", "dirty": False},
            "workload": {
                "name": DEFAULT_WORKLOAD_NAME,
                "num_modules": 10,
                "num_functions": 200,
                "ichor_loc": 2400,
                "rust_loc": 2400,
            },
            "compilers": {"ichor_version": "ichor 0.1.0", "rustc_version": "rustc 1.100.1"},
            "hardware": {"os": "Linux", "arch": "x86_64", "cpu_model": "RunnerCPU", "cpu_count": 4},
            "run_config": {"warmup_runs": 2, "measured_runs": 5},
            "results": {
                "clean_debug": {
                    "ichor": {"median_ms": 100.0, "p95_ms": 110.0},
                    "rustc": {"median_ms": 200.0, "p95_ms": 220.0},
                    "ichor_to_rustc_ratio": 0.5,
                    "speedup_vs_rustc": 2.0,
                    "rustc_reference_ms": 432.0,
                    "ichor_phases_ms": None,
                }
            },
            "regression": {
                "compare_metric": "ratio",
                "warn_threshold_pct": 10.0,
                "fail_threshold_pct": 25.0,
                "confirm_on_regression": True,
                "environment_mismatches": ["cpu_model (DevBox vs RunnerCPU)"],
                "findings": [
                    {
                        "profile": "clean_debug",
                        "baseline_value": 0.35,
                        "current_value": 0.5,
                        "delta_pct": 42.86,
                        "confirmation_delta_pct": 42.0,
                        "status": "FAIL",
                    }
                ],
            },
        }
        md = format_markdown_summary(sample_report)
        self.assertIn("Baseline was recorded on a different environment", md)
        self.assertIn("cpu_model (DevBox vs RunnerCPU)", md)


if __name__ == "__main__":
    unittest.main()
