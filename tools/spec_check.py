#!/usr/bin/env python3
"""
Ichor Normative Grammar Ambiguity Checker (LALR(1)) & Conformance Runner.

Zero external dependencies (Python 3.8+ stdlib only).

Capabilities:
  1. Parses `docs/grammar/ichor.ebnf` (machine-readable ISO-style EBNF).
  2. Lowers EBNF constructs (`[ ... ]`, `{ ... }`, `( ... | ... )`) to BNF and
     verifies grammar health (no undefined, unreachable, or unproductive symbols).
  3. Builds canonical LALR(1) parse tables (LR(0) kernels + Dragon Book
     spontaneous/propagated lookahead closure) and proves ZERO shift-reduce
     and ZERO reduce-reduce conflicts.
  4. Lexes `.ichor` source files per the normative lexical rules in
     `docs/language-spec.md` (semicolon-free `STMT_END` insertion, line
     continuation, string interpolation, `CLOSURE_OPEN` disambiguation).
  5. Parses all positive and negative conformance fixtures under
     `tests/conformance/spec/{pass,fail}/` and verifies backward compatibility
     with existing `.ichor` programs in `examples/`, `tests/conformance/ownership/pass/`,
     `tests/conformance/layout/`, and `std/collections/`.
  6. Checks chapter & Blood-trap coverage across the conformance corpus.
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import sys
from collections import defaultdict, deque
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Set, Tuple

EOF_TOKEN = "$EOF"
AUGMENTED_START = "__start__"

# =============================================================================
# 1. Machine-Readable EBNF Parser & BNF Lowering
# =============================================================================


@dataclass(frozen=True)
class Production:
    index: int
    lhs: str
    rhs: Tuple[str, ...]

    def __str__(self) -> str:
        body = " ".join(self.rhs) if self.rhs else "/* empty */"
        return f"{self.lhs} -> {body}"


@dataclass
class Grammar:
    terminals: Set[str]
    nonterminals: Set[str]
    start_symbol: str
    productions: List[Production]
    prods_by_lhs: Dict[str, List[Production]] = field(default_factory=dict)

    def __post_init__(self) -> None:
        self.prods_by_lhs = defaultdict(list)
        for p in self.productions:
            self.prods_by_lhs[p.lhs].append(p)


class EbnfSyntaxError(Exception):
    pass


def _tokenize_ebnf(text: str) -> List[Tuple[str, str, int]]:
    tokens: List[Tuple[str, str, int]] = []
    i = 0
    n = len(text)
    line = 1
    while i < n:
        ch = text[i]
        if ch in " \t\r":
            i += 1
        elif ch == "\n":
            line += 1
            i += 1
        elif ch == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
        elif ch == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                if text[i] == "\n":
                    line += 1
                i += 1
            i += 2
        elif text.startswith("::=", i):
            tokens.append(("::=", "::=", line))
            i += 3
        elif text.startswith("%token", i):
            tokens.append(("%token", "%token", line))
            i += 6
        elif ch in "|;[]{}()":
            tokens.append((ch, ch, line))
            i += 1
        elif ch.isalpha() or ch == "_":
            start = i
            while i < n and (text[i].isalnum() or text[i] == "_"):
                i += 1
            ident = text[start:i]
            tokens.append(("IDENT", ident, line))
        else:
            raise EbnfSyntaxError(f"Line {line}: unexpected character {ch!r} in EBNF")
    tokens.append(("EOF", "", line))
    return tokens


class _EbnfParser:
    def __init__(self, tokens: List[Tuple[str, str, int]]) -> None:
        self.tokens = tokens
        self.pos = 0
        self.terminals: Set[str] = set()
        self.rules: List[Tuple[str, List[Tuple[str, ...]]]] = []
        self.helper_counter = 0
        self.helper_rules: List[Tuple[str, List[Tuple[str, ...]]]] = []

    def peek(self) -> Tuple[str, str, int]:
        return self.tokens[self.pos]

    def bump(self) -> Tuple[str, str, int]:
        tok = self.tokens[self.pos]
        self.pos += 1
        return tok

    def expect(self, kind: str) -> Tuple[str, str, int]:
        tok = self.peek()
        if tok[0] != kind:
            raise EbnfSyntaxError(
                f"Line {tok[2]}: expected {kind!r}, got {tok[0]!r} ({tok[1]!r})"
            )
        return self.bump()

    def fresh_nonterminal(self, prefix: str) -> str:
        self.helper_counter += 1
        return f"__{prefix}_{self.helper_counter}"

    def parse(self) -> Grammar:
        start_symbol: Optional[str] = None
        while self.peek()[0] != "EOF":
            kind, _, _ = self.peek()
            if kind == "%token":
                self.bump()
                while self.peek()[0] == "IDENT":
                    name = self.bump()[1]
                    if name.isupper() or any(c.isupper() for c in name):
                        self.terminals.add(name)
                    else:
                        # Peek ahead: if followed by ::= it's the start of a rule
                        if self.peek()[0] == "::=":
                            self.pos -= 1
                            break
                        self.terminals.add(name)
            elif kind == "IDENT":
                lhs = self.bump()[1]
                if start_symbol is None:
                    start_symbol = lhs
                self.expect("::=")
                alts = self.parse_expr()
                self.expect(";")
                self.rules.append((lhs, alts))
            else:
                tok = self.peek()
                raise EbnfSyntaxError(f"Line {tok[2]}: unexpected token {tok[1]!r}")

        if start_symbol is None:
            raise EbnfSyntaxError("EBNF grammar contains no production rules")

        # Assemble BNF productions with augmented start symbol
        all_rules: List[Tuple[str, List[Tuple[str, ...]]]] = [
            (AUGMENTED_START, [(start_symbol,)])
        ]
        all_rules.extend(self.rules)
        all_rules.extend(self.helper_rules)

        nonterminals: Set[str] = set()
        productions: List[Production] = []
        idx = 0
        for lhs, alts in all_rules:
            nonterminals.add(lhs)
            for rhs in alts:
                productions.append(Production(idx, lhs, rhs))
                idx += 1

        return Grammar(
            terminals=self.terminals | {EOF_TOKEN},
            nonterminals=nonterminals,
            start_symbol=AUGMENTED_START,
            productions=productions,
        )

    def parse_expr(self) -> List[Tuple[str, ...]]:
        alts = [self.parse_seq()]
        while self.peek()[0] == "|":
            self.bump()
            alts.append(self.parse_seq())
        return alts

    def parse_seq(self) -> Tuple[str, ...]:
        syms: List[str] = []
        while self.peek()[0] in ("IDENT", "[", "{", "("):
            kind = self.peek()[0]
            if kind == "IDENT":
                syms.append(self.bump()[1])
            elif kind == "[":
                self.bump()
                inner = self.parse_expr()
                self.expect("]")
                nt = self.fresh_nonterminal("opt")
                self.helper_rules.append((nt, [()] + inner))
                syms.append(nt)
            elif kind == "{":
                self.bump()
                inner = self.parse_expr()
                self.expect("}")
                nt = self.fresh_nonterminal("rep")
                # Left-recursive repetition for LALR(1) stack efficiency & clarity
                rep_alts: List[Tuple[str, ...]] = [()]
                for alt in inner:
                    rep_alts.append((nt,) + alt)
                self.helper_rules.append((nt, rep_alts))
                syms.append(nt)
            elif kind == "(":
                self.bump()
                inner = self.parse_expr()
                self.expect(")")
                if len(inner) == 1:
                    syms.extend(inner[0])
                else:
                    nt = self.fresh_nonterminal("grp")
                    self.helper_rules.append((nt, inner))
                    syms.append(nt)
        return tuple(syms)


def parse_ebnf(text: str) -> Grammar:
    return _EbnfParser(_tokenize_ebnf(text)).parse()


def check_grammar_health(grammar: Grammar) -> List[str]:
    issues: List[str] = []
    # 1. Undefined symbols
    known = grammar.terminals | grammar.nonterminals
    for p in grammar.productions:
        for sym in p.rhs:
            if sym not in known:
                issues.append(f"Undefined symbol `{sym}` in production: {p}")

    # 2. Reachability from start symbol
    reachable: Set[str] = {grammar.start_symbol}
    q: deque[str] = deque([grammar.start_symbol])
    while q:
        nt = q.popleft()
        for p in grammar.prods_by_lhs.get(nt, []):
            for sym in p.rhs:
                if sym in grammar.nonterminals and sym not in reachable:
                    reachable.add(sym)
                    q.append(sym)
    for nt in sorted(grammar.nonterminals - reachable):
        if not nt.startswith("__"):
            issues.append(f"Unreachable non-terminal `{nt}`")

    # 3. Productivity (can derive a terminal string)
    productive: Set[str] = set(grammar.terminals)
    changed = True
    while changed:
        changed = False
        for p in grammar.productions:
            if p.lhs not in productive and all(s in productive for s in p.rhs):
                productive.add(p.lhs)
                changed = True
    for nt in sorted(grammar.nonterminals - productive):
        issues.append(f"Unproductive non-terminal `{nt}` (cannot derive any terminal string)")

    return issues


# =============================================================================
# 2. Canonical LALR(1) Table Builder & Conflict Detector
# =============================================================================

LR0Item = Tuple[int, int]  # (prod_index, dot_pos)


@dataclass
class Conflict:
    kind: str  # "shift/reduce" or "reduce/reduce"
    state: int
    lookahead: str
    detail: str


@dataclass
class LalrTable:
    grammar: Grammar
    action: Dict[int, Dict[str, Tuple[str, int]]]  # state -> tok -> ("shift"|"reduce"|"accept", val)
    goto: Dict[int, Dict[str, int]]  # state -> nt -> next_state
    conflicts: List[Conflict]
    num_states: int


def compute_nullable_and_first(grammar: Grammar) -> Tuple[Set[str], Dict[str, Set[str]]]:
    nullable: Set[str] = set()
    changed = True
    while changed:
        changed = False
        for p in grammar.productions:
            if p.lhs not in nullable and all(s in nullable for s in p.rhs):
                nullable.add(p.lhs)
                changed = True

    first: Dict[str, Set[str]] = {t: {t} for t in grammar.terminals}
    for nt in grammar.nonterminals:
        first[nt] = set()

    changed = True
    while changed:
        changed = False
        for p in grammar.productions:
            lhs_first = first[p.lhs]
            for sym in p.rhs:
                before = len(lhs_first)
                lhs_first.update(first[sym])
                if len(lhs_first) != before:
                    changed = True
                if sym not in nullable:
                    break
    return nullable, first


def first_of_seq(
    seq: Sequence[str],
    nullable: Set[str],
    first: Dict[str, Set[str]],
) -> Tuple[Set[str], bool]:
    out: Set[str] = set()
    all_null = True
    for sym in seq:
        out.update(first[sym])
        if sym not in nullable:
            all_null = False
            break
    return out, all_null


def build_lalr1_table(grammar: Grammar) -> LalrTable:
    nullable, first = compute_nullable_and_first(grammar)
    prods = grammar.productions

    # Closure cache for LR(0)
    def closure_lr0(kernel: frozenset[LR0Item]) -> frozenset[LR0Item]:
        items: Set[LR0Item] = set(kernel)
        work = list(kernel)
        while work:
            pi, dot = work.pop()
            rhs = prods[pi].rhs
            if dot < len(rhs):
                sym = rhs[dot]
                if sym in grammar.nonterminals:
                    for p in grammar.prods_by_lhs[sym]:
                        it = (p.index, 0)
                        if it not in items:
                            items.add(it)
                            work.append(it)
        return frozenset(items)

    # 1. Build LR(0) collection of kernel sets and transitions
    start_kernel = frozenset([(0, 0)])
    kernels: List[frozenset[LR0Item]] = [start_kernel]
    kernel_to_id: Dict[frozenset[LR0Item], int] = {start_kernel: 0}
    transitions: Dict[int, Dict[str, int]] = {}
    closures: List[frozenset[LR0Item]] = []

    idx = 0
    while idx < len(kernels):
        k = kernels[idx]
        c = closure_lr0(k)
        closures.append(c)
        by_sym: Dict[str, Set[LR0Item]] = defaultdict(set)
        for pi, dot in c:
            rhs = prods[pi].rhs
            if dot < len(rhs):
                by_sym[rhs[dot]].add((pi, dot + 1))
        trans: Dict[str, int] = {}
        for sym, next_items in by_sym.items():
            nk = frozenset(next_items)
            nid = kernel_to_id.get(nk)
            if nid is None:
                nid = len(kernels)
                kernel_to_id[nk] = nid
                kernels.append(nk)
            trans[sym] = nid
        transitions[idx] = trans
        idx += 1

    num_states = len(kernels)

    # 2. Compute spontaneous lookaheads and propagation edges (Dragon Book Alg 4.62)
    DUMMY = "__DUMMY_LA__"
    first_with_dummy = dict(first)
    first_with_dummy[DUMMY] = {DUMMY}

    lookaheads: Dict[Tuple[int, LR0Item], Set[str]] = defaultdict(set)
    lookaheads[(0, (0, 0))].add(EOF_TOKEN)
    propagates: Dict[Tuple[int, LR0Item], Set[Tuple[int, LR0Item]]] = defaultdict(set)

    # Precompute for each LR(0) kernel item (state, item) its LR(1) closure with DUMMY
    for st_id in range(num_states):
        trans = transitions[st_id]
        for k_item in kernels[st_id]:
            # Compute LR(1) closure of {(k_item, DUMMY)}
            la_map: Dict[LR0Item, Set[str]] = defaultdict(set)
            la_map[k_item].add(DUMMY)
            work: deque[LR0Item] = deque([k_item])
            in_work: Set[LR0Item] = {k_item}

            while work:
                it = work.popleft()
                in_work.discard(it)
                pi, dot = it
                rhs = prods[pi].rhs
                if dot >= len(rhs):
                    continue
                sym = rhs[dot]
                if sym not in grammar.nonterminals:
                    continue
                tail = rhs[dot + 1 :]
                tail_first, tail_null = first_of_seq(tail, nullable, first)
                item_las = la_map[it]
                add_las = set(tail_first)
                if tail_null:
                    add_las.update(item_las)
                for p in grammar.prods_by_lhs[sym]:
                    nit = (p.index, 0)
                    target_set = la_map[nit]
                    before = len(target_set)
                    target_set.update(add_las)
                    if len(target_set) != before and nit not in in_work:
                        work.append(nit)
                        in_work.add(nit)

            for it, las in la_map.items():
                pi, dot = it
                rhs = prods[pi].rhs
                if dot < len(rhs):
                    sym = rhs[dot]
                    next_st = trans[sym]
                    next_k_item = (pi, dot + 1)
                    if DUMMY in las:
                        propagates[(st_id, k_item)].add((next_st, next_k_item))
                    spont = las - {DUMMY}
                    if spont:
                        lookaheads[(next_st, next_k_item)].update(spont)

    # Fixed-point lookahead propagation
    pq: deque[Tuple[int, LR0Item]] = deque(lookaheads.keys())
    in_pq: Set[Tuple[int, LR0Item]] = set(pq)
    while pq:
        src = pq.popleft()
        in_pq.discard(src)
        src_las = lookaheads[src]
        for dst in propagates.get(src, ()):
            dst_las = lookaheads[dst]
            before = len(dst_las)
            dst_las.update(src_las)
            if len(dst_las) != before and dst not in in_pq:
                pq.append(dst)
                in_pq.add(dst)

    # 3. Expand each state's kernel lookaheads to full LALR(1) state and build tables
    action: Dict[int, Dict[str, Tuple[str, int]]] = {i: {} for i in range(num_states)}
    goto: Dict[int, Dict[str, int]] = {i: {} for i in range(num_states)}
    conflicts: List[Conflict] = []

    for st_id in range(num_states):
        # Populate shift and goto from transitions
        for sym, next_st in transitions[st_id].items():
            if sym in grammar.terminals:
                action[st_id][sym] = ("shift", next_st)
            else:
                goto[st_id][sym] = next_st

        # Expand kernel LALR(1) items to get reduce items with exact lookaheads
        la_map: Dict[LR0Item, Set[str]] = defaultdict(set)
        work = deque()
        in_work = set()
        for k_item in kernels[st_id]:
            las = lookaheads.get((st_id, k_item), set())
            if las:
                la_map[k_item].update(las)
                work.append(k_item)
                in_work.add(k_item)

        while work:
            it = work.popleft()
            in_work.discard(it)
            pi, dot = it
            rhs = prods[pi].rhs
            if dot >= len(rhs):
                continue
            sym = rhs[dot]
            if sym not in grammar.nonterminals:
                continue
            tail = rhs[dot + 1 :]
            tail_first, tail_null = first_of_seq(tail, nullable, first)
            add_las = set(tail_first)
            if tail_null:
                add_las.update(la_map[it])
            for p in grammar.prods_by_lhs[sym]:
                nit = (p.index, 0)
                target_set = la_map[nit]
                before = len(target_set)
                target_set.update(add_las)
                if len(target_set) != before and nit not in in_work:
                    work.append(nit)
                    in_work.add(nit)

        # Register reductions and detect conflicts
        st_act = action[st_id]
        for (pi, dot), las in la_map.items():
            p = prods[pi]
            if dot != len(p.rhs):
                continue
            if pi == 0:
                for la in las:
                    if la == EOF_TOKEN:
                        st_act[EOF_TOKEN] = ("accept", 0)
                continue
            for la in sorted(las):
                existing = st_act.get(la)
                if existing is None:
                    st_act[la] = ("reduce", pi)
                elif existing == ("reduce", pi):
                    continue
                elif existing[0] == "shift":
                    conflicts.append(
                        Conflict(
                            kind="shift/reduce",
                            state=st_id,
                            lookahead=la,
                            detail=f"shift to state {existing[1]} vs reduce ({p})",
                        )
                    )
                elif existing[0] == "reduce":
                    other = prods[existing[1]]
                    conflicts.append(
                        Conflict(
                            kind="reduce/reduce",
                            state=st_id,
                            lookahead=la,
                            detail=f"reduce ({other}) vs reduce ({p})",
                        )
                    )

    return LalrTable(
        grammar=grammar,
        action=action,
        goto=goto,
        conflicts=conflicts,
        num_states=num_states,
    )


# =============================================================================
# 3. Normative `.ichor` Lexer (Semicolon-Free, Interpolation, CLOSURE_OPEN)
# =============================================================================

KEYWORDS: Dict[str, str] = {
    "fn": "KW_FN",
    "async": "KW_ASYNC",
    "await": "KW_AWAIT",
    "struct": "KW_STRUCT",
    "enum": "KW_ENUM",
    "trait": "KW_TRAIT",
    "impl": "KW_IMPL",
    "effect": "KW_EFFECT",
    "type": "KW_TYPE",
    "mod": "KW_MOD",
    "import": "KW_IMPORT",
    "use": "KW_USE",
    "pub": "KW_PUB",
    "pkg": "KW_PKG",
    "super": "KW_SUPER",
    "let": "KW_LET",
    "mut": "KW_MUT",
    "move": "KW_MOVE",
    "view": "KW_VIEW",
    "if": "KW_IF",
    "else": "KW_ELSE",
    "while": "KW_WHILE",
    "for": "KW_FOR",
    "in": "KW_IN",
    "loop": "KW_LOOP",
    "match": "KW_MATCH",
    "return": "KW_RETURN",
    "break": "KW_BREAK",
    "continue": "KW_CONTINUE",
    "provide": "KW_PROVIDE",
    "try": "KW_TRY",
    "catch": "KW_CATCH",
    "fails": "KW_FAILS",
    "needs": "KW_NEEDS",
    "where": "KW_WHERE",
    "unsafe": "KW_UNSAFE",
    "extern": "KW_EXTERN",
    "static": "KW_STATIC",
    "const": "KW_CONST",
    "as": "KW_AS",
    "true": "KW_TRUE",
    "false": "KW_FALSE",
    "Simd": "KW_SIMD",
}

STMT_END_PREV: Set[str] = {
    "IDENT",
    "KW_VIEW",
    "INT_LIT",
    "FLOAT_LIT",
    "CHAR_LIT",
    "STRING_LIT",
    "INTERP_END",
    "KW_TRUE",
    "KW_FALSE",
    "KW_RETURN",
    "KW_BREAK",
    "KW_CONTINUE",
    "KW_AWAIT",
    "RPAREN",
    "RBRACKET",
    "RBRACE",
    "GT",
    "QUESTION",
}

# Next-line tokens that suppress automatic STMT_END insertion (line continuation)
STMT_CONTINUE_NEXT: Set[str] = {
    "DOT",
    "KW_ELSE",
    "KW_WHERE",
    "KW_FAILS",
    "KW_NEEDS",
    "KW_CATCH",
    "LBRACE",
    "CLOSURE_OPEN",
    "FAT_ARROW",
    "PIPE_PIPE",
    "AMP_AMP",
    "PLUS",
    "PIPE",
}

# Tokens immediately preceding `scope {` where `scope` is a name/path/header
# identifier rather than a structured concurrency `scope { ... }` block.
SCOPE_NON_BLOCK_PREV: Set[str] = {
    "KW_IF",
    "KW_WHILE",
    "KW_MATCH",
    "KW_IN",
    "KW_STRUCT",
    "KW_ENUM",
    "KW_TRAIT",
    "KW_IMPL",
    "KW_MOD",
    "KW_EFFECT",
    "DOT",
    "COLON_COLON",
}


@dataclass(frozen=True)
class Token:
    kind: str
    lexeme: str
    line: int
    col: int


class LexError(Exception):
    def __init__(self, message: str, line: int, col: int) -> None:
        super().__init__(f"Lex error at {line}:{col}: {message}")
        self.line = line
        self.col = col


class _IchorLexer:
    def __init__(self, source: str) -> None:
        self.src = source
        self.n = len(source)
        self.pos = 0
        self.line = 1
        self.col = 1

    def peek(self, offset: int = 0) -> str:
        idx = self.pos + offset
        return self.src[idx] if idx < self.n else ""

    def advance(self) -> str:
        ch = self.src[self.pos]
        self.pos += 1
        if ch == "\n":
            self.line += 1
            self.col = 1
        else:
            self.col += 1
        return ch

    def _skip_ws_and_comments(self, stop_at_newline: bool) -> bool:
        """Skips whitespace and comments. Returns True if a newline was crossed."""
        saw_nl = False
        while self.pos < self.n:
            ch = self.src[self.pos]
            if ch in " \t\r":
                self.advance()
            elif ch == "\n":
                if stop_at_newline:
                    return True
                saw_nl = True
                self.advance()
            elif ch == "/" and self.peek(1) == "/":
                while self.pos < self.n and self.src[self.pos] != "\n":
                    self.advance()
            elif ch == "/" and self.peek(1) == "*":
                start_line, start_col = self.line, self.col
                self.advance()
                self.advance()
                depth = 1
                while self.pos < self.n and depth > 0:
                    if self.src[self.pos] == "/" and self.peek(1) == "*":
                        depth += 1
                        self.advance()
                        self.advance()
                    elif self.src[self.pos] == "*" and self.peek(1) == "/":
                        depth -= 1
                        self.advance()
                        self.advance()
                    else:
                        if self.src[self.pos] == "\n":
                            saw_nl = True
                        self.advance()
                if depth != 0:
                    raise LexError("unterminated block comment", start_line, start_col)
            else:
                break
        return saw_nl

    def _is_closure_lbrace(self) -> bool:
        """Single-pass lookahead from `{`: returns True iff `{` is immediately
        followed (skipping horizontal whitespace/comments) by `|` or `||`."""
        j = self.pos + 1
        while j < self.n:
            ch = self.src[j]
            if ch in " \t\r":
                j += 1
            elif ch == "/" and j + 1 < self.n and self.src[j + 1] == "*":
                j += 2
                depth = 1
                while j < self.n and depth > 0:
                    if self.src[j] == "/" and j + 1 < self.n and self.src[j + 1] == "*":
                        depth += 1
                        j += 2
                    elif self.src[j] == "*" and j + 1 < self.n and self.src[j + 1] == "/":
                        depth -= 1
                        j += 2
                    else:
                        j += 1
            else:
                return ch == "|"
        return False

    def _lex_string(self, raw_tokens: List[Tuple[Token, bool]]) -> None:
        start_line, start_col = self.line, self.col
        self.advance()  # consume opening "
        buf: List[str] = []
        has_interp = False

        while self.pos < self.n:
            ch = self.src[self.pos]
            if ch == '"':
                self.advance()
                text = "".join(buf)
                if has_interp:
                    raw_tokens.append((Token("INTERP_END", text, start_line, start_col), False))
                else:
                    raw_tokens.append((Token("STRING_LIT", text, start_line, start_col), False))
                return
            elif ch == "\\":
                self.advance()
                if self.pos >= self.n:
                    raise LexError("unterminated escape sequence", self.line, self.col)
                esc = self.advance()
                if esc not in ('n', 'r', 't', '\\', '"', "'", '0', '{', '}'):
                    raise LexError(f"invalid escape sequence `\\{esc}`", self.line, self.col)
                buf.append(esc)
            elif ch == "{" and self.peek(1) == "{":
                self.advance()
                self.advance()
                buf.append("{")
            elif ch == "}" and self.peek(1) == "}":
                self.advance()
                self.advance()
                buf.append("}")
            elif ch == "{":
                # Begin interpolated expression
                self.advance()
                seg = "".join(buf)
                buf.clear()
                if not has_interp:
                    has_interp = True
                    raw_tokens.append((Token("INTERP_START", seg, start_line, start_col), False))
                else:
                    raw_tokens.append((Token("INTERP_MID", seg, self.line, self.col), False))
                # Lex balanced expression until matching `}`
                expr_start = self.pos
                expr_line, expr_col = self.line, self.col
                brace_depth = 1
                in_str = False
                while self.pos < self.n and brace_depth > 0:
                    c = self.src[self.pos]
                    if in_str:
                        if c == "\\":
                            self.advance()
                            if self.pos < self.n:
                                self.advance()
                        elif c == '"':
                            in_str = False
                            self.advance()
                        else:
                            self.advance()
                    else:
                        if c == '"':
                            in_str = True
                            self.advance()
                        elif c == "{":
                            brace_depth += 1
                            self.advance()
                        elif c == "}":
                            brace_depth -= 1
                            if brace_depth == 0:
                                expr_src = self.src[expr_start : self.pos]
                                self.advance()  # consume closing }
                                break
                            self.advance()
                        else:
                            self.advance()
                else:
                    raise LexError("unterminated string interpolation `{...}`", expr_line, expr_col)

                # Strip optional format specifier (`expr:fmt`) at top level if present
                # Note: `::` (path) is preserved; single `:` outside parens/brackets starts format spec
                expr_code = _strip_interp_format_spec(expr_src)
                if not expr_code.strip():
                    raise LexError("empty string interpolation `{}`", expr_line, expr_col)
                sub_tokens = lex_ichor(expr_code)
                for st in sub_tokens:
                    if st.kind not in (EOF_TOKEN, "STMT_END"):
                        raw_tokens.append((Token(st.kind, st.lexeme, expr_line, expr_col), False))
            elif ch == "}":
                raise LexError("unmatched `}` in string literal (escape as `}}`)", self.line, self.col)
            elif ch == "\n":
                raise LexError("unterminated string literal", start_line, start_col)
            else:
                buf.append(self.advance())

        raise LexError("unterminated string literal", start_line, start_col)

    def lex(self) -> List[Token]:
        # Step 1: scan raw tokens along with `preceded_by_nl` flag
        raw: List[Tuple[Token, bool]] = []
        while self.pos < self.n:
            saw_nl = self._skip_ws_and_comments(stop_at_newline=False)
            if self.pos >= self.n:
                break
            line, col = self.line, self.col
            ch = self.src[self.pos]

            # Raw string literal: r"..."
            if ch == "r" and self.peek(1) == '"':
                self.advance()
                self.advance()
                buf: List[str] = []
                while self.pos < self.n and self.src[self.pos] != '"':
                    buf.append(self.advance())
                if self.pos >= self.n:
                    raise LexError("unterminated raw string literal", line, col)
                self.advance()
                raw.append((Token("STRING_LIT", "".join(buf), line, col), saw_nl))
                continue

            # String literal (with interpolation support)
            if ch == '"':
                before_len = len(raw)
                self._lex_string(raw)
                if len(raw) > before_len:
                    tok0, _ = raw[before_len]
                    raw[before_len] = (tok0, saw_nl)
                continue

            # Char literal
            if ch == "'":
                self.advance()
                if self.pos >= self.n:
                    raise LexError("unterminated char literal", line, col)
                if self.src[self.pos] == "\\":
                    self.advance()
                    if self.pos >= self.n:
                        raise LexError("unterminated char escape", line, col)
                    val = "\\" + self.advance()
                elif self.src[self.pos] == "'":
                    raise LexError("empty char literal", line, col)
                else:
                    val = self.advance()
                if self.pos >= self.n or self.src[self.pos] != "'":
                    raise LexError("unterminated char literal", line, col)
                self.advance()
                raw.append((Token("CHAR_LIT", val, line, col), saw_nl))
                continue

            # Numbers (decimal, hex, bin, oct, float)
            if ch.isdigit():
                start = self.pos
                is_float = False
                if ch == "0" and self.peek(1) in "xXbBoO":
                    prefix = self.peek(1).lower()
                    self.advance()
                    self.advance()
                    dig_start = self.pos
                    valid = (
                        "0123456789abcdefABCDEF_"
                        if prefix == "x"
                        else ("01_" if prefix == "b" else "01234567_")
                    )
                    while self.pos < self.n and self.src[self.pos] in valid:
                        self.advance()
                    if self.pos == dig_start or not any(c != "_" for c in self.src[dig_start : self.pos]):
                        raise LexError(f"empty 0{prefix} integer literal", line, col)
                else:
                    while self.pos < self.n and (self.src[self.pos].isdigit() or self.src[self.pos] == "_"):
                        self.advance()
                    if self.pos < self.n and self.src[self.pos] == "." and self.peek(1).isdigit():
                        is_float = True
                        self.advance()
                        while self.pos < self.n and (self.src[self.pos].isdigit() or self.src[self.pos] == "_"):
                            self.advance()
                    if self.pos < self.n and self.src[self.pos] in "eE":
                        is_float = True
                        self.advance()
                        if self.pos < self.n and self.src[self.pos] in "+-":
                            self.advance()
                        if self.pos >= self.n or not self.src[self.pos].isdigit():
                            raise LexError("invalid float exponent", line, col)
                        while self.pos < self.n and (self.src[self.pos].isdigit() or self.src[self.pos] == "_"):
                            self.advance()
                lexeme = self.src[start : self.pos]
                raw.append((Token("FLOAT_LIT" if is_float else "INT_LIT", lexeme, line, col), saw_nl))
                continue

            # Identifiers & keywords
            if ch.isalpha() or ch == "_":
                start = self.pos
                while self.pos < self.n and (self.src[self.pos].isalnum() or self.src[self.pos] == "_"):
                    self.advance()
                ident = self.src[start : self.pos]
                kind = KEYWORDS.get(ident, "IDENT")
                raw.append((Token(kind, ident, line, col), saw_nl))
                continue

            # Curly braces with CLOSURE_OPEN disambiguation
            if ch == "{":
                kind = "CLOSURE_OPEN" if self._is_closure_lbrace() else "LBRACE"
                self.advance()
                raw.append((Token(kind, "{", line, col), saw_nl))
                continue

            # Multi-char operators (3-char then 2-char then 1-char)
            three = self.src[self.pos : self.pos + 3]
            if three == "..=":
                for _ in range(3):
                    self.advance()
                raw.append((Token("DOT_DOT_EQ", "..=", line, col), saw_nl))
                continue

            two = self.src[self.pos : self.pos + 2]
            two_map = {
                "::": "COLON_COLON",
                "..": "DOT_DOT",
                "->": "ARROW",
                "=>": "FAT_ARROW",
                "==": "EQ_EQ",
                "!=": "BANG_EQ",
                "<=": "LE",
                ">=": "GE",
                "&&": "AMP_AMP",
                "||": "PIPE_PIPE",
                "<<": "SHL",
                ">>": "SHR",
                "+=": "PLUS_EQ",
                "-=": "MINUS_EQ",
                "*=": "STAR_EQ",
                "/=": "SLASH_EQ",
                "%=": "PERCENT_EQ",
            }
            if two in two_map:
                self.advance()
                self.advance()
                raw.append((Token(two_map[two], two, line, col), saw_nl))
                continue

            one_map = {
                "(": "LPAREN",
                ")": "RPAREN",
                "}": "RBRACE",
                "[": "LBRACKET",
                "]": "RBRACKET",
                ",": "COMMA",
                ":": "COLON",
                ";": "STMT_END",
                ".": "DOT",
                "?": "QUESTION",
                "@": "AT",
                "#": "HASH",
                "=": "EQ",
                "+": "PLUS",
                "-": "MINUS",
                "*": "STAR",
                "/": "SLASH",
                "%": "PERCENT",
                "<": "LT",
                ">": "GT",
                "!": "BANG",
                "&": "AMP",
                "|": "PIPE",
                "^": "CARET",
                "~": "TILDE",
            }
            if ch in one_map:
                self.advance()
                raw.append((Token(one_map[ch], ch, line, col), saw_nl))
                continue

            raise LexError(f"unexpected character {ch!r}", line, col)

        # Step 1.5: Lexical disambiguation for structured concurrency `scope { ... }`
        # Emit `SCOPE_OPEN` when `IDENT("scope")` precedes `LBRACE` and is not in
        # a header/declaration/path identifier position.
        for idx_r in range(len(raw)):
            rtok, rsaw_nl = raw[idx_r]
            if rtok.kind == "IDENT" and rtok.lexeme == "scope":
                next_kind = raw[idx_r + 1][0].kind if idx_r + 1 < len(raw) else None
                prev_raw_kind = raw[idx_r - 1][0].kind if idx_r > 0 else None
                if next_kind == "LBRACE" and prev_raw_kind not in SCOPE_NON_BLOCK_PREV:
                    raw[idx_r] = (
                        Token("SCOPE_OPEN", rtok.lexeme, rtok.line, rtok.col),
                        rsaw_nl,
                    )

        # Step 2: Insert virtual STMT_END tokens for semicolon-free blocks & items,
        # and split `>>` in generic type contexts when appropriate.
        out: List[Token] = []
        delim_depth = 0  # tracks `(...)` and `[...]` nesting
        for i, (tok, saw_nl) in enumerate(raw):
            prev_kind = out[-1].kind if out else None
            prev2_kind = out[-2].kind if len(out) >= 2 else None
            prev_can_end = prev_kind in STMT_END_PREV or (
                prev_kind == "STAR" and prev2_kind == "COLON_COLON"
            )

            if (
                saw_nl
                and delim_depth == 0
                and prev_can_end
                and tok.kind not in STMT_CONTINUE_NEXT
                and tok.kind != "STMT_END"
                and tok.kind != "COMMA"
                and tok.kind != "RPAREN"
                and tok.kind != "RBRACKET"
            ):
                out.append(Token("STMT_END", "\\n", tok.line, tok.col))

            # Coalesce consecutive STMT_END tokens
            if tok.kind == "STMT_END" and out and out[-1].kind == "STMT_END":
                continue

            if tok.kind in ("LPAREN", "LBRACKET"):
                delim_depth += 1
            elif tok.kind in ("RPAREN", "RBRACKET") and delim_depth > 0:
                delim_depth -= 1

            out.append(tok)

        # Trailing virtual STMT_END at EOF if needed (e.g. semicolon-free top-level import/glob/const/type)
        last_kind = out[-1].kind if out else None
        last2_kind = out[-2].kind if len(out) >= 2 else None
        last_can_end = last_kind in STMT_END_PREV or (
            last_kind == "STAR" and last2_kind == "COLON_COLON"
        )
        if out and last_can_end and last_kind != "RBRACE":
            last = out[-1]
            out.append(Token("STMT_END", "\\n", last.line, last.col))

        out.append(Token(EOF_TOKEN, "", self.line, self.col))
        return out


def _strip_interp_format_spec(expr_src: str) -> str:
    """Strips a trailing `:fmt` specifier from `{expr:fmt}` while preserving `::` paths."""
    depth = 0
    in_str = False
    i = 0
    n = len(expr_src)
    while i < n:
        c = expr_src[i]
        if in_str:
            if c == "\\":
                i += 2
                continue
            elif c == '"':
                in_str = False
        else:
            if c == '"':
                in_str = True
            elif c in "([{":
                depth += 1
            elif c in ")]}":
                depth -= 1
            elif c == ":" and depth == 0:
                if i + 1 < n and expr_src[i + 1] == ":":
                    i += 2
                    continue
                return expr_src[:i]
        i += 1
    return expr_src


def lex_ichor(source: str) -> List[Token]:
    return _IchorLexer(source).lex()


# =============================================================================
# 4. LALR(1) Parser Driver
# =============================================================================


class ParseError(Exception):
    def __init__(self, message: str, token: Token) -> None:
        super().__init__(f"Parse error at {token.line}:{token.col}: {message}")
        self.token = token


def parse_tokens(table: LalrTable, tokens: List[Token]) -> None:
    """Executes the generated LALR(1) parse table on `tokens`. Raises ParseError on syntax error."""
    prods = table.grammar.productions
    action = table.action
    goto = table.goto

    stack: List[int] = [0]
    pos = 0
    while True:
        state = stack[-1]
        tok = tokens[pos]
        act = action[state].get(tok.kind)
        if act is None:
            # Handle `>>` closing two nested generic type lists (e.g. `Vec<Option<i64>>`)
            if tok.kind == "SHR" and "GT" in action[state]:
                gt1 = Token("GT", ">", tok.line, tok.col)
                gt2 = Token("GT", ">", tok.line, tok.col + 1)
                tokens = tokens[:pos] + [gt1, gt2] + tokens[pos + 1 :]
                continue
            expected = sorted(action[state].keys())
            sample = ", ".join(expected[:8]) + ("..." if len(expected) > 8 else "")
            raise ParseError(
                f"unexpected token {tok.kind} ({tok.lexeme!r}); expected one of: {sample}",
                tok,
            )
        kind, val = act
        if kind == "shift":
            stack.append(val)
            pos += 1
        elif kind == "reduce":
            p = prods[val]
            if p.rhs:
                del stack[-len(p.rhs) :]
            top = stack[-1]
            stack.append(goto[top][p.lhs])
        elif kind == "accept":
            return


def parse_source(table: LalrTable, source: str) -> None:
    tokens = lex_ichor(source)
    parse_tokens(table, tokens)


# =============================================================================
# 5. Conformance Suite Runner & Coverage Verification
# =============================================================================

REQUIRED_CATEGORIES = [
    "01_lexical_and_interpolation",
    "02_modules_and_visibility",
    "03_attributes_and_derive",
    "04_types_and_generics",
    "05_ownership_modes",
    "06_errors_and_effects",
    "07_semicolon_free_continuation",
    "08_header_closures",
    "09_control_flow_and_patterns",
    "10_collections_and_iterators",
    "11_concurrency",
]

SPEC_DOC_FILES = [
    "docs/language-spec.md",
    "docs/concurrency-spec.md",
    "docs/ownership-spec.md",
]

CORPUS_EXCLUDED_DIRS = {
    "target",
    ".git",
    "fail",
    "compile-fail",
    "compile_fail",
}


def discover_corpus_ichor_files(root: Path) -> List[Path]:
    """Automatically discovers all valid non-failing `.ichor` files in the repository
    outside `tests/conformance/spec/` (which is validated separately as pass/fail)."""
    corpus: List[Path] = []
    for p in sorted(root.rglob("*.ichor")):
        rel_parts = p.relative_to(root).parts
        rel_posix = p.relative_to(root).as_posix()
        if any(part in CORPUS_EXCLUDED_DIRS for part in rel_parts):
            continue
        if rel_posix.startswith("tests/conformance/spec/"):
            continue
        if rel_posix.startswith("fuzz/corpus/") or rel_posix.startswith("fuzz/regressions/"):
            continue
        if rel_posix.startswith("tests/conformance/security/") and rel_posix.endswith("_denied.ichor"):
            continue
        corpus.append(p)
    return corpus


def extract_fenced_ichor_blocks(doc_path: Path) -> List[Tuple[int, str]]:
    """Extracts `(start_line, source)` for every ```ichor fenced block in `doc_path`."""
    lines = doc_path.read_text(encoding="utf-8").splitlines()
    blocks: List[Tuple[int, str]] = []
    in_block = False
    start_line = 0
    buf: List[str] = []
    for idx, line in enumerate(lines, start=1):
        stripped = line.strip()
        if not in_block:
            if stripped == "```ichor":
                in_block = True
                start_line = idx + 1
                buf = []
        else:
            if stripped == "```":
                blocks.append((start_line, "\n".join(buf)))
                in_block = False
                buf = []
            else:
                buf.append(line)
    return blocks


def parse_doc_snippet(table: LalrTable, snippet: str) -> None:
    """Parses a fenced `.ichor` documentation snippet as either a top-level program
    or a function-body statement sequence."""
    try:
        parse_source(table, snippet)
    except ParseError as top_err:
        wrapped = f"fn __doc_snippet__() {{\n{snippet}\n}}\n"
        try:
            parse_source(table, wrapped)
        except (LexError, ParseError):
            raise top_err


def _extract_header(src: str, prefix: str) -> Optional[str]:
    for line in src.splitlines()[:10]:
        stripped = line.strip()
        if stripped.startswith(prefix):
            return stripped[len(prefix) :].strip()
    return None


def run_conformance(root: Path, table: LalrTable) -> Dict[str, object]:
    spec_dir = root / "tests" / "conformance" / "spec"
    pass_dir = spec_dir / "pass"
    fail_dir = spec_dir / "fail"

    pass_files = sorted(pass_dir.rglob("*.ichor")) if pass_dir.exists() else []
    fail_files = sorted(fail_dir.rglob("*.ichor")) if fail_dir.exists() else []

    failures: List[str] = []
    pass_ok = 0
    fail_ok = 0

    for p in pass_files:
        rel = p.relative_to(root).as_posix()
        try:
            parse_source(table, p.read_text(encoding="utf-8"))
            pass_ok += 1
        except (LexError, ParseError) as e:
            failures.append(f"PASS fixture failed to parse: {rel}: {e}")

    for p in fail_files:
        rel = p.relative_to(root).as_posix()
        src = p.read_text(encoding="utf-8")
        expect_stage = _extract_header(src, "// expect-error:")
        if not expect_stage:
            failures.append(f"FAIL fixture missing `// expect-error:` header: {rel}")
            continue
        try:
            parse_source(table, src)
            failures.append(
                f"FAIL fixture unexpectedly parsed cleanly (expected {expect_stage}): {rel}"
            )
        except LexError:
            if expect_stage in ("lex", "syntax", "any"):
                fail_ok += 1
            else:
                failures.append(
                    f"FAIL fixture failed at lex stage, expected `{expect_stage}`: {rel}"
                )
        except ParseError:
            if expect_stage in ("parse", "syntax", "any"):
                fail_ok += 1
            else:
                failures.append(
                    f"FAIL fixture failed at parse stage, expected `{expect_stage}`: {rel}"
                )

    # Check category coverage (every spec chapter / trap domain has >=1 pass & >=1 fail)
    coverage_gaps: List[str] = []
    for cat in REQUIRED_CATEGORIES:
        p_cnt = len(list((pass_dir / cat).glob("*.ichor"))) if (pass_dir / cat).exists() else 0
        f_cnt = len(list((fail_dir / cat).glob("*.ichor"))) if (fail_dir / cat).exists() else 0
        if p_cnt == 0:
            coverage_gaps.append(f"Missing positive fixtures for category `{cat}`")
        if f_cnt == 0:
            coverage_gaps.append(f"Missing negative fixtures for category `{cat}`")

    # Full-repository corpus check across all valid non-failing `.ichor` files
    compat_files = discover_corpus_ichor_files(root)

    compat_ok = 0
    for p in compat_files:
        rel = p.relative_to(root).as_posix()
        try:
            parse_source(table, p.read_text(encoding="utf-8"))
            compat_ok += 1
        except (LexError, ParseError) as e:
            failures.append(f"Repository corpus file failed grammar check: {rel}: {e}")

    # Validate fenced `.ichor` blocks in normative specification markdown documents
    doc_total = 0
    doc_ok = 0
    for doc_rel in SPEC_DOC_FILES:
        doc_path = root / doc_rel
        if not doc_path.exists():
            failures.append(f"Missing normative spec document: {doc_rel}")
            continue
        blocks = extract_fenced_ichor_blocks(doc_path)
        for block_idx, (start_line, block_src) in enumerate(blocks, start=1):
            doc_total += 1
            try:
                parse_doc_snippet(table, block_src)
                doc_ok += 1
            except (LexError, ParseError) as e:
                failures.append(
                    f"Spec doc block failed grammar check: {doc_rel} (block #{block_idx}, line {start_line}): {e}"
                )

    return {
        "pass_total": len(pass_files),
        "pass_ok": pass_ok,
        "fail_total": len(fail_files),
        "fail_ok": fail_ok,
        "compat_total": len(compat_files),
        "compat_ok": compat_ok,
        "doc_total": doc_total,
        "doc_ok": doc_ok,
        "coverage_gaps": coverage_gaps,
        "failures": failures,
    }


def main(argv: Optional[Sequence[str]] = None) -> int:
    ap = argparse.ArgumentParser(description="Ichor EBNF LALR(1) checker & conformance runner")
    ap.add_argument(
        "--grammar",
        default="docs/grammar/ichor.ebnf",
        help="Path to EBNF grammar file (relative to repo root)",
    )
    ap.add_argument("--grammar-only", action="store_true", help="Only check grammar ambiguity")
    ap.add_argument("--json", action="store_true", help="Emit machine-readable JSON report")
    args = ap.parse_args(argv)

    root = Path(__file__).resolve().parent.parent
    grammar_path = root / args.grammar

    grammar = parse_ebnf(grammar_path.read_text(encoding="utf-8"))
    health_issues = check_grammar_health(grammar)
    table = build_lalr1_table(grammar)

    sr_conflicts = [c for c in table.conflicts if c.kind == "shift/reduce"]
    rr_conflicts = [c for c in table.conflicts if c.kind == "reduce/reduce"]

    report: Dict[str, object] = {
        "grammar": args.grammar,
        "terminals": len(grammar.terminals),
        "nonterminals": len(grammar.nonterminals),
        "productions": len(grammar.productions),
        "lalr1_states": table.num_states,
        "health_issues": health_issues,
        "shift_reduce_conflicts": len(sr_conflicts),
        "reduce_reduce_conflicts": len(rr_conflicts),
        "conflicts": [
            {"kind": c.kind, "state": c.state, "lookahead": c.lookahead, "detail": c.detail}
            for c in table.conflicts
        ],
    }

    ok = not health_issues and not table.conflicts

    if not args.grammar_only and ok:
        conf = run_conformance(root, table)
        report["conformance"] = conf
        if conf["failures"] or conf["coverage_gaps"]:
            ok = False

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(f"Grammar: {args.grammar}")
        print(
            f"  Terminals: {report['terminals']} | Non-terminals: {report['nonterminals']} "
            f"| BNF productions: {report['productions']} | LALR(1) states: {report['lalr1_states']}"
        )
        print(
            f"  Shift/Reduce conflicts: {report['shift_reduce_conflicts']} "
            f"| Reduce/Reduce conflicts: {report['reduce_reduce_conflicts']}"
        )
        for issue in health_issues:
            print(f"  [HEALTH ERROR] {issue}")
        for c in table.conflicts[:20]:
            print(f"  [CONFLICT] {c.kind} in state {c.state} on {c.lookahead}: {c.detail}")
        if "conformance" in report:
            conf = report["conformance"]
            print(
                f"Conformance: pass={conf['pass_ok']}/{conf['pass_total']} "
                f"| fail={conf['fail_ok']}/{conf['fail_total']} "
                f"| corpus={conf['compat_ok']}/{conf['compat_total']} "
                f"| docs={conf['doc_ok']}/{conf['doc_total']}"
            )
            for gap in conf["coverage_gaps"]:
                print(f"  [COVERAGE GAP] {gap}")
            for fail in conf["failures"]:
                print(f"  [FAILURE] {fail}")

    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
