#!/usr/bin/env python3
"""Unit tests for tools/spec_check.py (EBNF parser, LALR(1) conflict detector, lexer, conformance)."""

from __future__ import annotations

import unittest
from pathlib import Path

from tools import spec_check as sc


REPO_ROOT = Path(__file__).resolve().parent.parent


class SpecCheckTests(unittest.TestCase):
    def test_detects_shift_reduce_conflict_in_ambiguous_grammar(self) -> None:
        # Classic dangling-else grammar MUST report a shift/reduce conflict.
        ebnf = """
        %token IF THEN ELSE EXPR STMT
        s ::= IF EXPR THEN s
            | IF EXPR THEN s ELSE s
            | STMT ;
        """
        grammar = sc.parse_ebnf(ebnf)
        table = sc.build_lalr1_table(grammar)
        sr = [c for c in table.conflicts if c.kind == "shift/reduce"]
        self.assertGreater(len(sr), 0, "Expected shift/reduce conflict on dangling-else grammar")

    def test_detects_reduce_reduce_conflict_in_ambiguous_grammar(self) -> None:
        ebnf = """
        %token A
        s ::= x | y ;
        x ::= A ;
        y ::= A ;
        """
        grammar = sc.parse_ebnf(ebnf)
        table = sc.build_lalr1_table(grammar)
        rr = [c for c in table.conflicts if c.kind == "reduce/reduce"]
        self.assertGreater(len(rr), 0, "Expected reduce/reduce conflict on duplicate productions")

    def test_detects_undefined_and_unreachable_symbols(self) -> None:
        ebnf = """
        %token A
        start ::= A MISSING ;
        dead ::= A ;
        """
        grammar = sc.parse_ebnf(ebnf)
        issues = sc.check_grammar_health(grammar)
        self.assertTrue(any("Undefined symbol `MISSING`" in i for i in issues))
        self.assertTrue(any("Unreachable non-terminal `dead`" in i for i in issues))

    def test_lexer_closure_open_disambiguation(self) -> None:
        toks = sc.lex_ichor("if items.any { |x| x > 0 } { run() }")
        kinds = [t.kind for t in toks]
        self.assertIn("CLOSURE_OPEN", kinds)
        self.assertIn("LBRACE", kinds)
        # First `{` is CLOSURE_OPEN, second `{` is LBRACE
        self.assertLess(kinds.index("CLOSURE_OPEN"), kinds.index("LBRACE"))

    def test_lexer_zero_arg_closure_open_disambiguation(self) -> None:
        toks = sc.lex_ichor("if check { || ready() } { run() }")
        kinds = [t.kind for t in toks]
        self.assertIn("CLOSURE_OPEN", kinds)
        self.assertIn("LBRACE", kinds)
        self.assertLess(kinds.index("CLOSURE_OPEN"), kinds.index("LBRACE"))

    def test_lexer_semicolon_free_and_continuation(self) -> None:
        src = "fn f() -> i64 {\n    let a = 1 +\n        2\n    items.iter()\n        .count()\n}\n"
        toks = sc.lex_ichor(src)
        kinds = [t.kind for t in toks]
        # `1 +\n 2` must NOT have STMT_END between PLUS and INT_LIT
        plus_idx = kinds.index("PLUS")
        self.assertNotEqual(kinds[plus_idx + 1], "STMT_END")
        # `items.iter()\n .count()` must NOT have STMT_END before DOT
        rparen_indices = [i for i, k in enumerate(kinds) if k == "RPAREN"]
        # The RPAREN of iter() is followed directly by DOT
        iter_rparen = rparen_indices[1]
        self.assertEqual(kinds[iter_rparen + 1], "DOT")

    def test_lexer_scope_open_disambiguation(self) -> None:
        toks = sc.lex_ichor("fn f() { let scope = 1\n scope { work() }\n if scope { done() } }")
        kinds = [(t.kind, t.lexeme) for t in toks]
        # `let scope = 1` keeps `scope` as IDENT
        self.assertIn(("IDENT", "scope"), kinds)
        # `scope { work() }` emits SCOPE_OPEN
        self.assertEqual(sum(1 for k, _ in kinds if k == "SCOPE_OPEN"), 1)
        # `if scope { done() }` keeps `scope` as IDENT (preceded by KW_IF)
        if_idx = [i for i, (k, _) in enumerate(kinds) if k == "KW_IF"][0]
        self.assertEqual(kinds[if_idx + 1], ("IDENT", "scope"))

    def test_lexer_eof_glob_import_stmt_end(self) -> None:
        toks = sc.lex_ichor("import std::simd::*")
        kinds = [t.kind for t in toks]
        self.assertEqual(kinds[-2:], ["STMT_END", sc.EOF_TOKEN])

    def test_lexer_leading_binary_op_continuation_and_closures(self) -> None:
        src = (
            "fn f(a: bool, b: bool, x: i64, y: i64) -> i64 {\n"
            "    if a\n"
            "        || b\n"
            "        && a\n"
            "    {\n"
            "        let s = x\n"
            "            + y\n"
            "            | 1\n"
            "        let g = |v| v + s\n"
            "        g(1)\n"
            "    } else {\n"
            "        0\n"
            "    }\n"
            "}\n"
        )
        toks = sc.lex_ichor(src)
        kinds = [t.kind for t in toks]
        for op in ("PIPE_PIPE", "AMP_AMP", "PLUS", "PIPE"):
            idx = kinds.index(op)
            self.assertNotEqual(kinds[idx - 1], "STMT_END", f"unexpected STMT_END before {op}")

    def test_ichor_grammar_is_zero_conflict_and_conformance_passes(self) -> None:
        grammar_text = (REPO_ROOT / "docs" / "grammar" / "ichor.ebnf").read_text(encoding="utf-8")
        grammar = sc.parse_ebnf(grammar_text)
        issues = sc.check_grammar_health(grammar)
        self.assertEqual(issues, [], f"Grammar health issues: {issues}")

        table = sc.build_lalr1_table(grammar)
        self.assertEqual(table.conflicts, [], f"LALR(1) conflicts: {table.conflicts}")

        conf = sc.run_conformance(REPO_ROOT, table)
        self.assertEqual(conf["coverage_gaps"], [], f"Coverage gaps: {conf['coverage_gaps']}")
        self.assertEqual(conf["failures"], [], f"Conformance failures: {conf['failures']}")
        self.assertGreaterEqual(conf["pass_total"], 15)
        self.assertGreaterEqual(conf["fail_total"], 19)
        self.assertGreaterEqual(conf["compat_total"], 158)
        self.assertEqual(conf["doc_ok"], conf["doc_total"])
        self.assertEqual(conf["doc_total"], 19)


if __name__ == "__main__":
    unittest.main()
