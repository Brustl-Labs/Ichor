# Tiered CI & Nightly Verification Pipeline

Ichor separates fast pull-request verification from deep nightly sanitizer and fuzzing runs to protect `main` while keeping daily contributor feedback under 10 minutes.

## Toolchain-Agnostic Verification Entry Points

All CI workflows invoke standard repository commands exposed by both `Makefile` and `scripts/verify.sh`:

| Command | `Makefile` | `scripts/verify.sh` | Purpose |
| --- | --- | --- | --- |
| Build | `make build` | `./scripts/verify.sh build` | Build compiler and workspace artifacts (`ICHOR_BUILD_PROFILE=release\|dev`) |
| Test | `make test` | `./scripts/verify.sh test` | Run unit, integration, compile-fail regression, grammar conformance, and property tests |
| Fuzz Smoke | `make fuzz-smoke` | `./scripts/verify.sh fuzz-smoke` | Run fuzz crate unit tests and deterministic seed/regression corpus replay |
| Sanitize | `make sanitize` | `./scripts/verify.sh sanitize --mode=asan+ubsan\|miri` | Run ASan+UBSan or Miri checks and persist logs to `artifacts/sanitize` |
| Nightly Fuzz | `make fuzz-nightly` | `./scripts/verify.sh fuzz-nightly --backend=libfuzzer\|afl --target=<t> --duration=<s>` | Run time-bounded extended fuzzing and minimize any crashes into the artifact directory |

## Workflows

### 1. Fast PR Gate (`.github/workflows/ci.yml`)
- **Triggers**: `pull_request` and `push` to `main`.
- **Permissions**: Least-privilege `contents: read`.
- **Runtime guardrail**: Explicit `timeout-minutes: 10` per job with Cargo artifact caching.
- **Jobs**:
  - `build-and-test`: Runs `./scripts/verify.sh build`, `./scripts/verify.sh test`, CI harness tests, example programs, and benchmark smoke checks.
  - `fuzz-smoke`: Runs `./scripts/verify.sh fuzz-smoke` in parallel to replay all fuzz seed and regression corpora deterministically.

### 2. Nightly Deep QA (`.github/workflows/nightly-qa.yml`)
- **Triggers**: Daily `schedule` (`0 2 * * *` UTC) and manual `workflow_dispatch` (configurable `fuzz_duration_seconds` and `fuzz_backend`).
- **Permissions**: Least-privilege `contents: read`.
- **Runtime guardrails**: Explicit `timeout-minutes` on every job (20–30 minutes).
- **Jobs**:
  - `sanitize-asan-ubsan`: Runs Rust ASan workspace tests and C-ABI ASan+UBSan corpus replay.
  - `sanitize-miri`: Runs Miri on pure-Rust compiler and standard library crates (`ichor-span`, `ichor-lexer`, `ichor-parser`, `ichor-std`).
  - `fuzz-libfuzzer`: Matrix across all 9 fuzz targets running time-bounded libFuzzer under ASan+UBSan.
  - `fuzz-afl`: Matrix across all 9 fuzz targets running time-bounded AFL++ under ASan.
- **Crash & log artifacts**: On failure, every job uploads minimized crash inputs and sanitizer/fuzzer logs (`actions/upload-artifact@v4`, 30-day retention).

### 3. Release Pipeline (`.github/workflows/release.yml`)
- **Triggers**: Version tag pushes (`v*`) and manual `workflow_dispatch` dry-runs.
- **Permissions**: Least-privilege top-level `contents: read`; job-scoped `contents: write` on `publish-release` only.
- **Verification**: Builds and packages all 4 targets (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin` on `macos-latest`), runs binary smoke tests, aggregates and verifies `SHA256SUMS.txt`, smoke-tests `scripts/install.sh`, and verifies all 9 GitHub Release assets after publishing. See [docs/releasing.md](releasing.md) for full installation and release cutting instructions.

## Branch Ruleset for `main`

The repository ruleset definition is version-controlled in `.github/rulesets/main-branch-protection.json`. It protects `refs/heads/main` against deletion and non-fast-forward pushes, requires pull requests, and gates merging on the `.github/workflows/ci.yml` status checks (`build-and-test` and `fuzz-smoke`).

A repository administrator can apply it via GitHub CLI:

```bash
gh api --method POST repos/Brustl-Labs/Ichor/rulesets \
  --input .github/rulesets/main-branch-protection.json
```

Or via the GitHub UI: **Settings → Rules → Rulesets → New ruleset → Import a ruleset** and select `.github/rulesets/main-branch-protection.json`.

## Promoting Nightly Crash Inputs to Regression Tests

1. Download the failed job artifact (`nightly-qa-libfuzzer-crash-<target>` or `nightly-qa-afl-crash-<target>`) from the GitHub Actions run.
2. Copy the minimized crash file (`min_*`) into `fuzz/regressions/<target>/`.
3. Confirm it reproduces locally before the fix and passes after:
   ```bash
   ./scripts/verify.sh fuzz-smoke --target=<target>
   ```
4. Commit the regression input alongside the fix.
