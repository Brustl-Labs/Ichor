#!/usr/bin/env python3
"""Unit tests for tools/check_stdlib_docs.py."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tools.check_stdlib_docs import (
    DEFAULT_DOC_PATH,
    DEFAULT_STD_DIR,
    discover_std_modules,
    verify_stdlib_docs,
)


class TestCheckStdlibDocs(unittest.TestCase):
    def test_repo_stdlib_docs_cover_all_26_top_level_modules(self) -> None:
        top_level, all_modules = discover_std_modules(DEFAULT_STD_DIR)
        self.assertGreaterEqual(len(top_level), 26)
        ok, errors, summary = verify_stdlib_docs(
            std_dir=DEFAULT_STD_DIR,
            doc_path=DEFAULT_DOC_PATH,
            ichor_bin=None,
        )
        self.assertTrue(ok, f"Expected repo docs/stdlib.md to pass, got: {errors}")
        self.assertEqual(summary["top_level_count"], len(top_level))
        self.assertEqual(summary["module_count"], len(all_modules))

    def test_detects_new_undocumented_std_module(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            std_dir = root / "std"
            (std_dir / "crypto").mkdir(parents=True)
            (std_dir / "option.ichor").write_text("enum Option<T> { Some(T), None }\n", encoding="utf-8")
            (std_dir / "crypto" / "sha256.ichor").write_text("fn sha256() -> i64 { return 0; }\n", encoding="utf-8")
            # Test files should be ignored.
            (std_dir / "crypto" / "sha256_test.ichor").write_text("fn t() {}\n", encoding="utf-8")

            doc_path = root / "stdlib.md"
            doc_path.write_text("# Std\n- `std::option`\n", encoding="utf-8")

            ok, errors, _ = verify_stdlib_docs(std_dir=std_dir, doc_path=doc_path)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("std::crypto", joined)
            self.assertIn("std::crypto::sha256", joined)
            self.assertNotIn("sha256_test", joined)

            # Once documented, verification succeeds.
            doc_path.write_text(
                "# Std\n- `std::option`\n- `std::crypto` (`std::crypto::sha256`)\n",
                encoding="utf-8",
            )
            ok2, errors2, _ = verify_stdlib_docs(std_dir=std_dir, doc_path=doc_path)
            self.assertTrue(ok2, f"Expected pass after documenting, got: {errors2}")


if __name__ == "__main__":
    unittest.main()
