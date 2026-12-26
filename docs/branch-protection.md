# Branch Protection & Required Safety Checks (`main`)

This document describes how `Brustl-Labs/Ichor` maintainers configure GitHub branch protection rules on `main` so that the fast pull request safety gate (`safety-pr`) cannot be bypassed.

## Required Status Checks

The workflow [`.github/workflows/safety-pr.yml`](../.github/workflows/safety-pr.yml) defines the required status check job:

- **Status check context**: `safety-pr`

This job completes in under 5 minutes and enforces:
1. Presence and required structure of root `SECURITY.md`.
2. Execution of all negative `.ichor` fixtures in `tests/compile_fail/` via `scripts/run_compile_fail.py --require-compiler`.
3. The CI safety ratchet (`scripts/check_safety_ratchet.py`), which fails pull requests that delete compile-fail fixtures or introduce unannotated `unsafe` escapes or skipped safety tests.

Maintainers may additionally require `build-and-test` (from `ci.yml`) and `Replay Seed & Regression Corpora (ASan + UBSan)` (from `fuzz-replay.yml`).

---

## Configuring Branch Protection in GitHub UI

1. Open **Settings → Branches** in `Brustl-Labs/Ichor` (or **Settings → Rules → Rulesets**).
2. Click **Add branch protection rule** (or edit the existing rule for `main`).
3. Set **Branch name pattern** to `main`.
4. Enable the following protections:
   - **Require a pull request before merging**
     - Require approvals: at least **1** approving review.
     - Dismiss stale pull request approvals when new commits are pushed.
   - **Require status checks to pass before merging**
     - Enable **Require branches to be up to date before merging**.
     - Search for and add **`safety-pr`** to the required status checks list.
   - **Do not allow bypassing the above settings** (recommended for all maintainers).
   - **Restrict deletions** and **Block force pushes**.
5. Click **Create** / **Save changes**.

---

## Configuring Branch Protection via GitHub CLI (`gh api`)

Repository administrators can apply the baseline branch protection rule programmatically:

```bash
gh api \
  --method PUT \
  -H "Accept: application/vnd.github+json" \
  /repos/Brustl-Labs/Ichor/branches/main/protection \
  --input - <<'EOF'
{
  "required_status_checks": {
    "strict": true,
    "contexts": [
      "safety-pr"
    ]
  },
  "enforce_admins": true,
  "required_pull_request_reviews": {
    "dismiss_stale_reviews": true,
    "require_code_owner_reviews": false,
    "required_approving_review_count": 1
  },
  "restrictions": null,
  "allow_force_pushes": false,
  "allow_deletions": false
}
EOF
```

---

## Nightly Sanitizer & Fuzzing Triage

The nightly workflow [`.github/workflows/safety-nightly.yml`](../.github/workflows/safety-nightly.yml) runs ASan, UBSan, TSan, and bounded `.ichor` lexer/parser fuzzing against `main` every day at `04:00 UTC` (and on manual `workflow_dispatch`).

When a nightly job fails:
1. The workflow uploads sanitizer logs and minimized crashing inputs as downloadable GitHub Actions artifacts (`retention-days: 30`).
2. The `report-failure` job automatically opens (or updates) a GitHub issue labeled `safety-nightly` and `security` linking to the failing run and commit SHA.
3. Maintainers reproduce the crash locally, commit a regression `.ichor` fixture under `tests/compile_fail/` (or minimized corpus seed under `fuzz/regressions/<target>/`), and fix the underlying bug via a PR gated by `safety-pr`.
