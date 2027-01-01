#!/usr/bin/env python3
"""Validation tests for the tiered CI pipeline, nightly QA workflow, ruleset, and verify.sh."""

from __future__ import annotations

import hashlib
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
VERIFY_SH = REPO_ROOT / "scripts" / "verify.sh"
MAKEFILE = REPO_ROOT / "Makefile"
CI_WORKFLOW = REPO_ROOT / ".github" / "workflows" / "ci.yml"
RELEASE_WORKFLOW = REPO_ROOT / ".github" / "workflows" / "release.yml"
NIGHTLY_WORKFLOW = REPO_ROOT / ".github" / "workflows" / "nightly-qa.yml"
FUZZ_NIGHTLY_WORKFLOW = REPO_ROOT / ".github" / "workflows" / "fuzz-nightly.yml"
PACKAGE_RELEASE_SH = REPO_ROOT / "scripts" / "package-release.sh"
INSTALL_SH = REPO_ROOT / "scripts" / "install.sh"
SANITIZERS_ENV = REPO_ROOT / "fuzz" / "profiles" / "sanitizers.env"
RULESET_JSON = REPO_ROOT / ".github" / "rulesets" / "main-branch-protection.json"


def load_yaml_via_ruby(path: Path) -> dict:
    """Parse YAML using Ruby's stdlib YAML parser (PyYAML is not guaranteed)."""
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


class TestVerificationEntryPoints(unittest.TestCase):
    def test_verify_script_exists_and_is_executable(self) -> None:
        self.assertTrue(VERIFY_SH.is_file(), "scripts/verify.sh must exist")
        mode = VERIFY_SH.stat().st_mode
        self.assertTrue(mode & stat.S_IXUSR, "scripts/verify.sh must be executable")

    def test_verify_help_lists_all_required_commands(self) -> None:
        proc = subprocess.run(
            [str(VERIFY_SH), "help"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        )
        for cmd in ("build", "lint", "test", "fuzz-smoke", "sanitize", "fuzz-nightly"):
            self.assertIn(cmd, proc.stdout)

    def test_verify_unknown_command_fails_cleanly(self) -> None:
        proc = subprocess.run(
            [str(VERIFY_SH), "nonexistent-command"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("unknown command", proc.stderr)

    def test_verify_invalid_sanitize_mode_fails_cleanly(self) -> None:
        proc = subprocess.run(
            [str(VERIFY_SH), "sanitize", "--mode=invalid-san"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("unknown sanitize mode", proc.stderr)

    def test_verify_invalid_fuzz_backend_fails_cleanly(self) -> None:
        proc = subprocess.run(
            [str(VERIFY_SH), "fuzz-nightly", "--backend=invalid-backend"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("unknown fuzz-nightly backend", proc.stderr)

    def test_makefile_defines_required_targets(self) -> None:
        self.assertTrue(MAKEFILE.is_file(), "Makefile must exist")
        content = MAKEFILE.read_text(encoding="utf-8")
        for target in ("build:", "lint:", "test:", "fuzz-smoke:", "sanitize:", "fuzz-nightly:"):
            self.assertIn(target, content)


class TestWorkflowsAndRuleset(unittest.TestCase):
    def test_ci_workflow_structure_and_guardrails(self) -> None:
        self.assertTrue(CI_WORKFLOW.is_file())
        data = load_yaml_via_ruby(CI_WORKFLOW)

        triggers = data.get("on") or data.get("true")
        self.assertIsInstance(triggers, dict)
        self.assertIn("pull_request", triggers)
        self.assertIn("push", triggers)
        self.assertIn("main", triggers["push"]["branches"])

        self.assertEqual(data.get("permissions"), {"contents": "read"})

        jobs = data.get("jobs", {})
        self.assertIn("build-and-test", jobs)
        self.assertIn("fuzz-smoke", jobs)
        self.assertIn("multi-arch", jobs)

        multi_arch_matrix = (
            jobs["multi-arch"].get("strategy", {}).get("matrix", {}).get("include", [])
        )
        multi_arch_targets = {entry.get("target") for entry in multi_arch_matrix}
        self.assertTrue(
            {
                "aarch64-unknown-linux-gnu",
                "aarch64-apple-darwin",
                "x86_64-apple-darwin",
            }.issubset(multi_arch_targets),
            f"multi-arch CI matrix missing expected targets: {multi_arch_targets}",
        )
        for entry in multi_arch_matrix:
            if "apple-darwin" in entry.get("target", ""):
                self.assertEqual(
                    entry.get("os"),
                    "macos-latest",
                    f"macOS CI runner must use macos-latest, got {entry.get('os')}",
                )

        for job_id, job in jobs.items():
            timeout = job.get("timeout-minutes")
            self.assertIsInstance(timeout, int, f"{job_id} must set timeout-minutes")
            max_timeout = 25 if job_id == "multi-arch" else 10
            self.assertLessEqual(
                timeout,
                max_timeout,
                f"{job_id} must target <= {max_timeout} minutes",
            )
            for step in job.get("steps", []):
                uses = step.get("uses")
                if uses:
                    self.assertIn("@", uses, f"action '{uses}' must pin a version")

    def test_nightly_qa_workflow_structure_and_guardrails(self) -> None:
        self.assertTrue(NIGHTLY_WORKFLOW.is_file())
        data = load_yaml_via_ruby(NIGHTLY_WORKFLOW)

        triggers = data.get("on") or data.get("true")
        self.assertIsInstance(triggers, dict)
        self.assertIn("schedule", triggers)
        self.assertIn("workflow_dispatch", triggers)
        self.assertTrue(len(triggers["schedule"]) >= 1)

        self.assertEqual(data.get("permissions"), {"contents": "read"})

        jobs = data.get("jobs", {})
        for required_job in ("sanitize-asan-ubsan", "sanitize-miri", "fuzz-libfuzzer", "fuzz-afl"):
            self.assertIn(required_job, jobs)

        for job_id, job in jobs.items():
            timeout = job.get("timeout-minutes")
            self.assertIsInstance(timeout, int, f"{job_id} must set explicit timeout-minutes")
            self.assertGreater(timeout, 0)

            steps = job.get("steps", [])
            has_failure_upload = False
            for step in steps:
                uses = step.get("uses")
                if uses:
                    self.assertIn("@", uses, f"action '{uses}' must pin a version")
                    if uses.startswith("actions/upload-artifact@") and step.get("if") == "failure()":
                        has_failure_upload = True
            self.assertTrue(
                has_failure_upload,
                f"nightly job '{job_id}' must upload crash/sanitizer artifacts on failure()",
            )

    def test_main_ruleset_matches_ci_status_checks(self) -> None:
        self.assertTrue(RULESET_JSON.is_file())
        ruleset = json.loads(RULESET_JSON.read_text(encoding="utf-8"))
        ci_data = load_yaml_via_ruby(CI_WORKFLOW)

        self.assertEqual(ruleset["target"], "branch")
        self.assertEqual(ruleset["enforcement"], "active")
        self.assertIn("refs/heads/main", ruleset["conditions"]["ref_name"]["include"])

        status_rules = [r for r in ruleset["rules"] if r["type"] == "required_status_checks"]
        self.assertEqual(len(status_rules), 1)
        required_contexts = {
            c["context"] for c in status_rules[0]["parameters"]["required_status_checks"]
        }

        ci_job_names = {
            job.get("name", job_id) for job_id, job in ci_data["jobs"].items()
        }
        self.assertTrue(
            required_contexts.issubset(ci_job_names),
            f"Ruleset checks {required_contexts} must match ci.yml jobs {ci_job_names}",
        )
        self.assertIn("build-and-test", required_contexts)
        self.assertIn("fuzz-smoke", required_contexts)

    def test_fuzz_nightly_afl_asan_options(self) -> None:
        self.assertTrue(FUZZ_NIGHTLY_WORKFLOW.is_file())
        data = load_yaml_via_ruby(FUZZ_NIGHTLY_WORKFLOW)

        afl_job = data["jobs"]["afl-nightly"]
        afl_step = next(
            step
            for step in afl_job["steps"]
            if step.get("name") == "Run AFL++ campaign and minimize crashes"
        )
        asan_opts = afl_step["env"]["ASAN_OPTIONS"]
        self.assertIn("detect_leaks=0", asan_opts)
        self.assertIn("abort_on_error=1", asan_opts)
        self.assertIn("symbolize=0", asan_opts)
        self.assertNotIn("symbolize=1", asan_opts)
        self.assertIn(
            'ASAN_OPTIONS="detect_leaks=0:abort_on_error=1:symbolize=1"',
            afl_step["run"],
        )

    def test_sanitizer_env_and_afl_asan_options_helper(self) -> None:
        self.assertTrue(SANITIZERS_ENV.is_file())
        env = {k: v for k, v in os.environ.items() if k != "ASAN_OPTIONS"}

        # libfuzzer/replay profiles keep detect_leaks=1 and symbolize=1
        for profile in ("asan", "asan+ubsan"):
            proc = subprocess.run(
                [
                    "bash",
                    "-c",
                    f'source "{SANITIZERS_ENV}" && ichor_configure_sanitizer "{profile}" && printf "%s" "${{ASAN_OPTIONS:-}}"',
                ],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(proc.stdout, "detect_leaks=1:abort_on_error=1:symbolize=1")

        # non-ASan profiles do not export ASAN_OPTIONS
        for profile in ("ubsan", "msan", "none"):
            proc = subprocess.run(
                [
                    "bash",
                    "-c",
                    f'source "{SANITIZERS_ENV}" && ichor_configure_sanitizer "{profile}" && printf "%s" "${{ASAN_OPTIONS:-}}"',
                ],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(proc.stdout, "")

        # ichor_afl_asan_options normalizes empty, default, and custom ASAN_OPTIONS
        cases = [
            ("", "detect_leaks=0:abort_on_error=1:symbolize=0"),
            (
                "detect_leaks=1:abort_on_error=1:symbolize=1",
                "detect_leaks=0:abort_on_error=1:symbolize=0",
            ),
            (
                "verbosity=1:symbolize=1:detect_leaks=1:halt_on_error=1",
                "verbosity=1:halt_on_error=1:detect_leaks=0:abort_on_error=1:symbolize=0",
            ),
        ]
        for raw, expected in cases:
            case_env = dict(env)
            if raw:
                case_env["ASAN_OPTIONS"] = raw
            proc = subprocess.run(
                [
                    "bash",
                    "-c",
                    f'source "{SANITIZERS_ENV}" && ichor_afl_asan_options',
                ],
                env=case_env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(proc.stdout.strip(), expected)

    def test_release_workflow_and_packaging_scripts_cover_all_four_targets(self) -> None:
        self.assertTrue(RELEASE_WORKFLOW.is_file(), "release.yml must exist")
        self.assertTrue(PACKAGE_RELEASE_SH.is_file(), "scripts/package-release.sh must exist")
        self.assertTrue(INSTALL_SH.is_file(), "scripts/install.sh must exist")
        self.assertTrue(PACKAGE_RELEASE_SH.stat().st_mode & stat.S_IXUSR)
        self.assertTrue(INSTALL_SH.stat().st_mode & stat.S_IXUSR)

        data = load_yaml_via_ruby(RELEASE_WORKFLOW)
        jobs = data.get("jobs", {})
        self.assertIn("build-release", jobs)
        self.assertIn("publish-release", jobs)

        matrix = jobs["build-release"].get("strategy", {}).get("matrix", {}).get("include", [])
        targets = {entry.get("target") for entry in matrix}
        self.assertEqual(
            targets,
            {
                "x86_64-unknown-linux-gnu",
                "aarch64-unknown-linux-gnu",
                "x86_64-apple-darwin",
                "aarch64-apple-darwin",
            },
        )
        for entry in matrix:
            if "apple-darwin" in entry.get("target", ""):
                self.assertEqual(
                    entry.get("os"),
                    "macos-latest",
                    f"macOS release runner must use macos-latest, got {entry.get('os')}",
                )
        for job_id, job in jobs.items():
            for step in job.get("steps", []):
                uses = step.get("uses")
                if uses:
                    self.assertIn("@", uses, f"release job '{job_id}' action '{uses}' must pin version")

        proc = subprocess.run(
            [str(INSTALL_SH), "--print-target"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn(
            proc.stdout.strip(),
            {
                "x86_64-unknown-linux-gnu",
                "aarch64-unknown-linux-gnu",
                "x86_64-apple-darwin",
                "aarch64-apple-darwin",
            },
        )

    def test_install_script_exits_cleanly_and_removes_tmp_dir_under_set_u(self) -> None:
        target = subprocess.run(
            [str(INSTALL_SH), "--print-target"],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()

        version = "v0.0.0-test"
        stem = f"ichor-{version}-{target}"
        archive_name = f"{stem}.tar.gz"

        with tempfile.TemporaryDirectory() as sandbox:
            sandbox_path = Path(sandbox)
            fixtures_dir = sandbox_path / "fixtures"
            fake_bin_dir = sandbox_path / "fake-bin"
            install_dir = sandbox_path / "install"
            tmp_root = sandbox_path / "tmp-root"
            for directory in (fixtures_dir, fake_bin_dir, install_dir, tmp_root):
                directory.mkdir()

            payload_bin = sandbox_path / "payload" / stem / "bin" / "ichor"
            payload_bin.parent.mkdir(parents=True)
            payload_bin.write_text("#!/usr/bin/env bash\necho ichor-test-ok\n", encoding="utf-8")
            payload_bin.chmod(0o755)

            archive_path = fixtures_dir / archive_name
            with tarfile.open(archive_path, "w:gz") as tar:
                tar.add(sandbox_path / "payload" / stem, arcname=stem)

            digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
            sha_path = fixtures_dir / f"{archive_name}.sha256"
            sha_path.write_text(f"{digest}  {archive_name}\n", encoding="utf-8")

            fake_curl = fake_bin_dir / "curl"
            fake_curl.write_text(
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                "url=\"\"\n"
                "out=\"\"\n"
                "while [[ $# -gt 0 ]]; do\n"
                "  case \"$1\" in\n"
                "    -o) out=\"$2\"; shift 2 ;;\n"
                "    -*) shift ;;\n"
                "    *) url=\"$1\"; shift ;;\n"
                "  esac\n"
                "done\n"
                f"cp \"{fixtures_dir}/$(basename \"$url\")\" \"$out\"\n",
                encoding="utf-8",
            )
            fake_curl.chmod(0o755)

            env = dict(os.environ)
            env["PATH"] = f"{fake_bin_dir}:{env.get('PATH', '')}"
            env["ICHOR_VERSION"] = version
            env["ICHOR_INSTALL_DIR"] = str(install_dir)
            env["TMPDIR"] = str(tmp_root)

            proc = subprocess.run(
                ["bash", "-euo", "pipefail", str(INSTALL_SH)],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                proc.returncode,
                0,
                f"install.sh failed under bash -euo pipefail:\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}",
            )
            self.assertNotIn("unbound variable", proc.stderr)
            installed_bin = install_dir / "ichor"
            self.assertTrue(installed_bin.is_file(), "installed ichor binary must exist")
            self.assertTrue(installed_bin.stat().st_mode & stat.S_IXUSR)
            self.assertEqual(
                list(tmp_root.iterdir()),
                [],
                "install.sh EXIT trap must remove its temporary directory",
            )


if __name__ == "__main__":
    unittest.main()
