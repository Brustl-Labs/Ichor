# Ichor Normative Language Conformance Suite (`tests/conformance/spec/`)

This directory contains the executable positive (`pass/`) and negative (`fail/`) `.ichor` conformance fixtures for the normative specification in [`docs/language-spec.md`](../../../docs/language-spec.md) and formal grammar in [`docs/grammar/ichor.ebnf`](../../../docs/grammar/ichor.ebnf).

## Running the Suite

```bash
# Verify 0 LALR(1) grammar conflicts and run all pass, fail, and kickoff-compat fixtures:
python3 tools/spec_check.py

# Machine-readable JSON output for CI or tooling integration:
python3 tools/spec_check.py --json
```

## Categories (Aligned with Specification Chapters & `anomalyco/blood` Traps)

| Directory | Spec Chapter / Trap Coverage |
| --- | --- |
| `01_lexical_and_interpolation` | Ch. 2 — Comments, numeric/char/raw literals, string interpolation `{expr}`, `{{`/`}}`, format specs |
| `02_modules_and_visibility` | Ch. 3 — Private-by-default visibility, `pub`, `pub(pkg)`, `pub(super)`, `mod`, `import` |
| `03_attributes_and_derive` | Ch. 4 — `@derive(...)`, `@repr`, `@align`, `@layout`, `#[...]` compatibility |
| `04_types_and_generics` | Ch. 5 — `struct`, `enum`, `trait`, `impl`, `type`, generics, `view T`, `mut view T`, `Simd`, raw pointers |
| `05_ownership_modes` | Ch. 6 — Lifetime-free borrow-by-default, explicit `mut` and `move` parameter modes |
| `06_errors_and_effects` | Ch. 7 — Typed errors (`fails`, `?`, `try`/`catch`) and algebraic effects (`effect`, `needs`, `provide`) |
| `07_semicolon_free_continuation` | Ch. 2.6 & 8 — Semicolon-free blocks, trailing-op & leading-dot continuation, optional `;` compat |
| `08_header_closures` | Ch. 2.7 & 9.1 — Unambiguous trailing closures in `if`, `while`, `for`, and `match` headers |
| `09_control_flow_and_patterns` | Ch. 9 — Control flow, exhaustive `match` patterns, guards, ranges, or-patterns, `unsafe`, `async`/`await` |
| `10_collections_and_iterators` | Ch. 10 — Borrow-by-default `Vec.get`/`Map.get`, `Vec.iter()`/`Map.iter()`, explicit `*_cloned` |
| `11_concurrency` | Concurrency Spec — `unsafe impl`, negative marker traits `impl !Trait for Type`, structured `scope { ... }` blocks |

## Fixture Header Convention

- Every positive fixture in `pass/` MUST lex and parse cleanly under `docs/grammar/ichor.ebnf`.
- Every negative fixture in `fail/` MUST include a `// expect-error: <lex|parse|syntax>` header on one of its first 10 lines and MUST be rejected at the specified stage.
