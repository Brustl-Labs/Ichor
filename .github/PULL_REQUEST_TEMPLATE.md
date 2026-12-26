## Summary

<!-- Briefly describe what this pull request changes and why. -->

## Changes

- <!-- Key change 1 -->
- <!-- Key change 2 -->

## Soundness & Safety Verification Checklist

All pull requests targeting `main` must verify the following safety invariants:

- [ ] **Zero known soundness regressions**: This change does not weaken ownership checking (`ichor-borrowck`), type safety (`ichor-typeck`), `unsafe` boundary enforcement (`E0401`–`E0405`), or default-deny package capabilities (`E0501`–`E0503`).
- [ ] **Negative `.ichor` compile-fail tests added** (required for any PR touching parsing, type checking, ownership/borrowing, `unsafe` rules, or capability enforcement):
  - Added `.ichor` fixture(s) under `tests/compile_fail/`: <!-- list paths or write "N/A (no safety rules touched)" -->
- [ ] **No unreviewed safety bypasses or removed fixtures**: No existing `tests/compile_fail/*.ichor` fixtures were removed, and any new `unsafe` block, `extern` declaration, or skipped test includes an explicit `// SAFETY:` or `// SAFETY-REVIEW:` justification comment.
- [ ] **Local safety gate verified**:
  - [ ] `python3 scripts/run_compile_fail.py --require-compiler`
  - [ ] `python3 scripts/check_safety_ratchet.py`
  - [ ] `cargo test --workspace`

## Testing Notes

<!-- Summarize commands run and any additional verification performed. -->
