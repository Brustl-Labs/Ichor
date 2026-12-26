# Ichor Compile-Fail Safety Suite (`tests/compile_fail/`)

This directory holds negative `.ichor` test fixtures that **must** fail compilation with specific safety diagnostics. It is executed on every pull request and push to `main` by `.github/workflows/safety-pr.yml` via `scripts/run_compile_fail.py`.

## Fixture Rules

1. Every test fixture **must** use the `.ichor` file extension.
2. Every fixture **must** declare at least one diagnostic assertion header comment:
   - `// expect-error: E0XXX` — asserts `error[E0XXX]` appears in compiler diagnostics.
   - `// expect-substring: <text>` — asserts `<text>` appears in compiler diagnostics.
   - `// expect-pattern: <regex>` — asserts `<regex>` matches compiler diagnostics.
   - `// category: <use-after-free|mutable-aliasing|data-race|unsafe-boundary|...>`
   - `// description: <short human-readable description>`
3. Fixtures in `tests/compile_fail/` are protected by the CI safety ratchet (`scripts/check_safety_ratchet.py`): deleting a fixture without explicit review fails CI.

## Running Locally

```bash
# Build the Ichor compiler binary (dev build is fast)
cargo build --bin ichor

# Run all compile-fail fixtures against the compiler
python3 scripts/run_compile_fail.py --require-compiler
```
