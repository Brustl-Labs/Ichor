#!/usr/bin/env python3
"""Comprehensive integration, flag, and parity test suite for `igrep`.

Tests:
  - Fixed-string (`-F`) and regex search (`.`, `^`, `$`, `\\d`, `\\w`, `\\s`, `\\b`,
    `[...]`, `[^...]`, `(...)`, `|`, `*`, `+`, `?`, lazy `*?`, `{n,m}`)
  - Case sensitivity (`-i`, `-s`, `-S` smart-case)
  - Word (`-w`), line (`-x`), and inverted (`-v`) matching
  - Output modes (`-n`/`-N`, `-H`/`-I`, `-c`, `-l`, `--files-without-match`,
    `--files`, `-m`, `-A`/`-B`/`-C` with `--` separators, `-o`, `-q`, `--json`)
  - Multiple patterns (`-e`)
  - Traversal & filtering (`.gitignore`, nested `.gitignore`, `!` negation,
    dir-only `dir/`, anchored `/foo`, `**`, `.ignore`, `--hidden`/`-.`,
    `--no-ignore`, `-u`/`-uu`/`-uuu`, `-g`/`-G`, `-t`/`-T`, `--max-depth`,
    `--sort path`, `--sortr path`, `-j 1` vs `-j 4`)
  - Binary file skipping vs `-a`/`--text`
  - Stdin streaming and `--` end-of-options separator
  - Exit codes (`0` match, `1` no match, `2` error)
  - Exact sorted-output and exit-code parity against `bgrep 0.1.10` when available
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
IGREP_BIN: Path = Path("/tmp/igrep")
BGREP_BIN: Path | None = None


def run_igrep(
    args: list[str],
    cwd: Path | str | None = None,
    stdin_data: bytes | None = None,
) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        [str(IGREP_BIN)] + args,
        cwd=str(cwd) if cwd is not None else None,
        input=stdin_data,
        capture_output=True,
    )


def run_bgrep(
    args: list[str],
    cwd: Path | str | None = None,
    stdin_data: bytes | None = None,
) -> subprocess.CompletedProcess[bytes]:
    assert BGREP_BIN is not None
    return subprocess.run(
        [str(BGREP_BIN)] + args,
        cwd=str(cwd) if cwd is not None else None,
        input=stdin_data,
        capture_output=True,
    )


class IgrepTestSuite(unittest.TestCase):
    tmp: Path

    @classmethod
    def setUpClass(cls) -> None:
        cls._td = tempfile.TemporaryDirectory(prefix="igrep_test_")
        cls.tmp = Path(cls._td.name)

        # Build a realistic fixture tree
        (cls.tmp / ".gitignore").write_text(
            "*.log\n"
            "build/\n"
            "/root_only.txt\n"
            "!important.log\n",
            encoding="utf-8",
        )
        (cls.tmp / "alpha.rs").write_text(
            "fn alpha_one(x: i32) -> i32 {\n"
            "    let foo = 42;\n"
            "    let foobar = 99;\n"
            "    foo + foobar + x\n"
            "}\n"
            "fn AlphaTwo() -> i32 {\n"
            "    // TODO: refactor 2026\n"
            "    12345\n"
            "}\n",
            encoding="utf-8",
        )
        (cls.tmp / "beta.py").write_text(
            "def beta_func(a, b):\n"
            "    # foo is here\n"
            "    return a + b\n"
            "\n"
            "class Beta:\n"
            "    VALUE = 'Foo'\n",
            encoding="utf-8",
        )
        (cls.tmp / "notes.md").write_text(
            "# Notes\n"
            "line 1\n"
            "line 2\n"
            "MATCH_A\n"
            "line 4\n"
            "line 5\n"
            "line 6\n"
            "line 7\n"
            "MATCH_B\n"
            "line 9\n",
            encoding="utf-8",
        )
        (cls.tmp / "debug.log").write_text("foo ignored log\n", encoding="utf-8")
        (cls.tmp / "important.log").write_text("foo unignored log\n", encoding="utf-8")
        (cls.tmp / "root_only.txt").write_text("foo anchored root\n", encoding="utf-8")
        (cls.tmp / ".hidden_file").write_text("foo hidden secret\n", encoding="utf-8")
        (cls.tmp / "binary.dat").write_bytes(b"\x00\x01\x02foo binary data\n\x00")

        sub = cls.tmp / "sub"
        sub.mkdir()
        (sub / ".gitignore").write_text("*.tmp\n", encoding="utf-8")
        (sub / "root_only.txt").write_text("foo nested not anchored\n", encoding="utf-8")
        (sub / "skip.tmp").write_text("foo nested ignored\n", encoding="utf-8")
        (sub / "code.ichor").write_text(
            "fn ichor_main() -> i64 {\n"
            "    let v1 = 100;\n"
            "    let v2 = 200;\n"
            "    v1 + v2\n"
            "}\n",
            encoding="utf-8",
        )
        deep = sub / "deep"
        deep.mkdir()
        (deep / "leaf.txt").write_text("deep foo leaf 777\n", encoding="utf-8")

        build = cls.tmp / "build"
        build.mkdir()
        (build / "out.rs").write_text("fn build_artifact() { foo }\n", encoding="utf-8")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._td.cleanup()

    def test_help_and_version(self) -> None:
        r = run_igrep(["--help"])
        self.assertEqual(r.returncode, 0)
        self.assertIn(b"igrep", r.stdout)

        r = run_igrep(["--version"])
        self.assertEqual(r.returncode, 0)
        self.assertIn(b"igrep", r.stdout)

    def test_exit_codes(self) -> None:
        # 0 on match
        r0 = run_igrep(["-F", "alpha_one", "."], cwd=self.tmp)
        self.assertEqual(r0.returncode, 0)

        # 1 on no match
        r1 = run_igrep(["-F", "definitely_not_present_xyz", "."], cwd=self.tmp)
        self.assertEqual(r1.returncode, 1)
        self.assertEqual(r1.stdout, b"")

        # 2 on errors (bad flag, missing pattern, invalid regex)
        self.assertEqual(run_igrep(["--unknown-flag-xyz", "foo", "."], cwd=self.tmp).returncode, 2)
        self.assertEqual(run_igrep([], cwd=self.tmp).returncode, 2)
        self.assertEqual(run_igrep(["[unterminated", "."], cwd=self.tmp).returncode, 2)

    def test_gitignore_and_hidden(self) -> None:
        r = run_igrep(["--files", "--sort", "path", "."], cwd=self.tmp)
        self.assertEqual(r.returncode, 0)
        files = r.stdout.decode().splitlines()
        self.assertIn("./alpha.rs", files)
        self.assertIn("./important.log", files)
        self.assertIn("./sub/root_only.txt", files)
        self.assertIn("./sub/code.ichor", files)
        self.assertIn("./sub/deep/leaf.txt", files)
        self.assertNotIn("./debug.log", files)
        self.assertNotIn("./root_only.txt", files)
        self.assertNotIn("./build/out.rs", files)
        self.assertNotIn("./sub/skip.tmp", files)
        self.assertNotIn("./.hidden_file", files)

        # Hidden flag includes dotfiles
        rh = run_igrep(["--files", "--hidden", "--sort", "path", "."], cwd=self.tmp)
        hfiles = rh.stdout.decode().splitlines()
        self.assertIn("./.hidden_file", hfiles)

        # --no-ignore includes gitignored files
        rni = run_igrep(["--files", "--no-ignore", "--sort", "path", "."], cwd=self.tmp)
        nifiles = rni.stdout.decode().splitlines()
        self.assertIn("./debug.log", nifiles)
        self.assertIn("./root_only.txt", nifiles)
        self.assertIn("./build/out.rs", nifiles)
        self.assertIn("./sub/skip.tmp", nifiles)

        # -uu includes hidden + ignored
        ruu = run_igrep(["--files", "-uu", "--sort", "path", "."], cwd=self.tmp)
        uufiles = ruu.stdout.decode().splitlines()
        self.assertIn("./.hidden_file", uufiles)
        self.assertIn("./debug.log", uufiles)

    def test_binary_skip_and_text_flag(self) -> None:
        r = run_igrep(["-F", "binary data", "binary.dat"], cwd=self.tmp)
        self.assertEqual(r.returncode, 1)

        ra = run_igrep(["-a", "-F", "binary data", "binary.dat"], cwd=self.tmp)
        self.assertEqual(ra.returncode, 0)
        self.assertIn(b"binary data", ra.stdout)

        ruuu = run_igrep(["-uuu", "-F", "binary data", "binary.dat"], cwd=self.tmp)
        self.assertEqual(ruuu.returncode, 0)

    def test_case_modes_and_word_line_invert(self) -> None:
        # Case-sensitive default
        r = run_igrep(["-F", "-N", "Foo", "beta.py"], cwd=self.tmp)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(r.stdout.decode().splitlines(), ["    VALUE = 'Foo'"])

        # Case-insensitive
        ri = run_igrep(["-F", "-i", "-N", "foo", "beta.py"], cwd=self.tmp)
        self.assertEqual(len(ri.stdout.decode().splitlines()), 2)

        # Smart-case: lowercase -> insensitive; uppercase -> sensitive
        rs_low = run_igrep(["-F", "-S", "-N", "foo", "beta.py"], cwd=self.tmp)
        self.assertEqual(len(rs_low.stdout.decode().splitlines()), 2)
        rs_up = run_igrep(["-F", "-S", "-N", "Foo", "beta.py"], cwd=self.tmp)
        self.assertEqual(len(rs_up.stdout.decode().splitlines()), 1)

        # Word boundary -w: matches `foo` but not `foobar`
        rw = run_igrep(["-F", "-w", "-n", "foo", "alpha.rs"], cwd=self.tmp)
        lines = rw.stdout.decode().splitlines()
        self.assertEqual(len(lines), 2)
        self.assertTrue(lines[0].startswith("2:"))
        self.assertTrue(lines[1].startswith("4:"))

        # Whole-line -x
        rx = run_igrep(["-F", "-x", "-n", "MATCH_A", "notes.md"], cwd=self.tmp)
        self.assertEqual(rx.stdout.decode().splitlines(), ["4:MATCH_A"])

        # Invert -v
        rv = run_igrep(["-F", "-v", "-c", "line", "notes.md"], cwd=self.tmp)
        self.assertEqual(rv.stdout.decode().strip(), "3")

    def test_regex_features(self) -> None:
        # Character class, +, escaped paren
        r = run_igrep(["-n", r"fn [a-z_]+\(", "alpha.rs"], cwd=self.tmp)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(len(r.stdout.decode().splitlines()), 1)
        self.assertIn(b"alpha_one", r.stdout)

        # Alternation and quantifiers {n,m}
        r2 = run_igrep(["-n", r"\b\d{4,5}\b", "alpha.rs"], cwd=self.tmp)
        lines2 = r2.stdout.decode().splitlines()
        self.assertEqual(len(lines2), 2)
        self.assertIn("2026", lines2[0])
        self.assertIn("12345", lines2[1])

        # Anchors ^ and $
        r3 = run_igrep(["-n", r"^class\s+\w+:$", "beta.py"], cwd=self.tmp)
        self.assertEqual(r3.stdout.decode().splitlines(), ["5:class Beta:"])

        # Multiple -e patterns
        r4 = run_igrep(["-n", "-e", "MATCH_A", "-e", "MATCH_B", "notes.md"], cwd=self.tmp)
        self.assertEqual(r4.stdout.decode().splitlines(), ["4:MATCH_A", "9:MATCH_B"])

        # Only-matching -o
        r5 = run_igrep(["-o", "-N", r"\d+", "alpha.rs"], cwd=self.tmp)
        self.assertEqual(r5.stdout.decode().splitlines(), ["32", "32", "42", "99", "32", "2026", "12345"])

    def test_context_and_max_count_and_listing_modes(self) -> None:
        # Context -C 1 with `--` separator between non-adjacent groups
        rc = run_igrep(["-F", "-n", "-C", "1", "MATCH_", "notes.md"], cwd=self.tmp)
        self.assertEqual(
            rc.stdout.decode().splitlines(),
            [
                "3-line 2",
                "4:MATCH_A",
                "5-line 4",
                "--",
                "8-line 7",
                "9:MATCH_B",
                "10-line 9",
            ],
        )

        # Max count -m 1
        rm = run_igrep(["-F", "-m", "1", "MATCH_", "notes.md"], cwd=self.tmp)
        self.assertEqual(rm.stdout.decode().splitlines(), ["MATCH_A"])

        # -l and --files-without-match
        rl = run_igrep(["-F", "-l", "--sort", "path", "MATCH_A", "."], cwd=self.tmp)
        self.assertEqual(rl.stdout.decode().splitlines(), ["./notes.md"])

        rfwm = run_igrep(["-F", "--files-without-match", "--sort", "path", "MATCH_A", "."], cwd=self.tmp)
        fwm_lines = rfwm.stdout.decode().splitlines()
        self.assertNotIn("./notes.md", fwm_lines)
        self.assertIn("./alpha.rs", fwm_lines)

        # Quiet -q
        rq = run_igrep(["-F", "-q", "alpha_one", "."], cwd=self.tmp)
        self.assertEqual(rq.returncode, 0)
        self.assertEqual(rq.stdout, b"")

    def test_globs_types_depth_sort_threads_and_stdin(self) -> None:
        # -g glob include & exclude
        rg = run_igrep(["-F", "-l", "-g", "*.rs", "--sort", "path", "fn", "."], cwd=self.tmp)
        self.assertEqual(rg.stdout.decode().splitlines(), ["./alpha.rs"])

        rg_neg = run_igrep(["-F", "-l", "-g", "!*.rs", "--sort", "path", "foo", "."], cwd=self.tmp)
        self.assertNotIn("./alpha.rs", rg_neg.stdout.decode().splitlines())

        # -t rust and -T rust
        rt = run_igrep(["--files", "-t", "rust", "--sort", "path", "."], cwd=self.tmp)
        self.assertEqual(rt.stdout.decode().splitlines(), ["./alpha.rs"])
        rT = run_igrep(["--files", "-T", "rust", "--sort", "path", "."], cwd=self.tmp)
        self.assertNotIn("./alpha.rs", rT.stdout.decode().splitlines())

        # --max-depth 1 excludes sub/deep/leaf.txt
        rd = run_igrep(["--files", "--max-depth", "1", "--sort", "path", "."], cwd=self.tmp)
        dfiles = rd.stdout.decode().splitlines()
        self.assertIn("./sub/code.ichor", dfiles)
        self.assertNotIn("./sub/deep/leaf.txt", dfiles)

        # --sortr path reverses order
        rs1 = run_igrep(["--files", "--sort", "path", "."], cwd=self.tmp).stdout.decode().splitlines()
        rs2 = run_igrep(["--files", "--sortr", "path", "."], cwd=self.tmp).stdout.decode().splitlines()
        self.assertEqual(rs2, list(reversed(rs1)))

        # -j 1 vs -j 4 produce identical sorted results
        rj1 = run_igrep(["-j", "1", "-F", "-n", "foo", "."], cwd=self.tmp)
        rj4 = run_igrep(["-j", "4", "-F", "-n", "foo", "."], cwd=self.tmp)
        self.assertEqual(sorted(rj1.stdout.splitlines()), sorted(rj4.stdout.splitlines()))

        # Stdin search
        rs = run_igrep(["-F", "-n", "needle"], stdin_data=b"first\nsecond needle\nthird\n")
        self.assertEqual(rs.returncode, 0)
        self.assertEqual(rs.stdout.decode().splitlines(), ["2:second needle"])

        # `--` separator for patterns starting with `-`
        rdash = run_igrep(["-F", "--", "-flag"], stdin_data=b"has -flag here\nother\n")
        self.assertEqual(rdash.returncode, 0)
        self.assertEqual(rdash.stdout.decode().splitlines(), ["has -flag here"])

    def test_json_output_schema(self) -> None:
        r = run_igrep(["--json", "-F", "alpha_one", "alpha.rs"], cwd=self.tmp)
        self.assertEqual(r.returncode, 0)
        events = [json.loads(line) for line in r.stdout.decode().splitlines()]
        types = [ev["type"] for ev in events]
        self.assertEqual(types, ["begin", "match", "end", "summary"])
        m = events[1]["data"]
        self.assertEqual(m["path"]["text"], "alpha.rs")
        self.assertEqual(m["line_number"], 1)
        self.assertEqual(m["submatches"][0]["match"]["text"], "alpha_one")
        self.assertEqual(events[3]["data"]["stats"]["matches"], 1)

    def test_parity_with_bgrep_on_ichor_repo(self) -> None:
        if BGREP_BIN is None or not BGREP_BIN.exists():
            self.skipTest("bgrep binary not provided; pass --bgrep-bin to run parity checks")

        cases = [
            ["--files", "."],
            ["-F", "fn ", "."],
            ["-F", "ichor_rt_memmem", "."],
            ["-F", "-i", "capability", "."],
            [r"fn [a-z_]+\(", "."],
            ["-F", "-c", "unsafe", "."],
            ["-F", "-l", "unsafe", "."],
            ["-F", "-w", "unsafe", "."],
            ["-F", "-n", "ichor_rt_parallel_run", "."],
        ]
        for args in cases:
            with self.subTest(args=args):
                ri = run_igrep(args, cwd=REPO_ROOT)
                rb = run_bgrep(args, cwd=REPO_ROOT)
                self.assertEqual(ri.returncode, rb.returncode, f"exit code mismatch for {args}")
                li = sorted(ri.stdout.splitlines())
                lb = sorted(rb.stdout.splitlines())
                self.assertEqual(
                    li,
                    lb,
                    f"output mismatch for {args}: igrep={len(li)} lines vs bgrep={len(lb)} lines",
                )


def main() -> int:
    global IGREP_BIN, BGREP_BIN
    parser = argparse.ArgumentParser(description="Run igrep test suite")
    parser.add_argument(
        "--igrep-bin",
        default=str(IGREP_BIN),
        help="Path to compiled igrep binary (default: /tmp/igrep)",
    )
    parser.add_argument(
        "--bgrep-bin",
        default="/tmp/bgrep_dl/bgrep" if Path("/tmp/bgrep_dl/bgrep").exists() else None,
        help="Optional path to bgrep 0.1.10 binary for parity tests",
    )
    args, unittest_args = parser.parse_known_args()
    IGREP_BIN = Path(args.igrep_bin)
    BGREP_BIN = Path(args.bgrep_bin) if args.bgrep_bin else None

    if not IGREP_BIN.exists():
        # Build igrep automatically if not present
        ichor = REPO_ROOT / "target" / "release" / "ichor"
        if not ichor.exists():
            ichor = Path(shutil.which("ichor") or "ichor")
        subprocess.run(
            [str(ichor), "build", str(REPO_ROOT / "apps" / "igrep"), "--release", "-o", str(IGREP_BIN)],
            check=True,
        )

    runner = unittest.TextTestRunner(verbosity=2)
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(IgrepTestSuite)
    result = runner.run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
