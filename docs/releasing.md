# Releasing & Installing Verified Ichor Binaries

This document covers how end users install cryptographically verified prebuilt `ichor` binaries and how maintainers cut and publish GitHub releases via Ichor's automated Release Drafter + continuous pre-alpha Release PR workflow.

## Supported Release Targets

Every tagged release publishes verified `.tar.gz` archives, per-archive `.sha256` files, and a combined `SHA256SUMS.txt` manifest across all four supported platform/architecture targets:

| Platform | Architecture | Release Target Triple | GitHub Actions Runner | Archive Name (`vX.Y.Z[-pre-alpha]`) |
| --- | --- | --- | --- | --- |
| Linux | `x86_64` | `x86_64-unknown-linux-gnu` | `ubuntu-latest` | `ichor-<tag>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux | `aarch64` / `arm64` | `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | `ichor-<tag>-aarch64-unknown-linux-gnu.tar.gz` |
| macOS | `arm64` (Apple Silicon) | `aarch64-apple-darwin` | `macos-latest` | `ichor-<tag>-aarch64-apple-darwin.tar.gz` |
| macOS | `x86_64` (Intel) | `x86_64-apple-darwin` | `macos-latest` (cross) | `ichor-<tag>-x86_64-apple-darwin.tar.gz` |

Each release archive extracts to `ichor-<version>-<target>/` with the following layout:

```text
ichor-<version>-<target>/
├── bin/ichor     # Executable compiler CLI (mode 0755)
├── std/          # Standard library sources
├── runtime/      # Native C ABI runtime sources
├── README.md
└── LICENSE
```

## Installing Verified Release Binaries

### Option 1: Automated Installer (Recommended)

`scripts/install.sh` detects your OS and CPU architecture, downloads the matching release archive and `.sha256` checksum, verifies the cryptographic SHA-256 digest (failing closed if no SHA-256 tool is installed or if the digest does not match), and atomically installs `ichor` into `$HOME/.local/bin` (configurable via `ICHOR_INSTALL_DIR` or `--install-dir`).

> **Pre-alpha Releases**: GitHub's `/releases/latest` endpoint excludes pre-releases. While Ichor is in the `v0.0.X-pre-alpha` series, specify `ICHOR_VERSION` explicitly (for example, `ICHOR_VERSION=v0.0.1-pre-alpha`).

```bash
# Install a specific pre-alpha (or stable) release version
ICHOR_VERSION=v0.0.1-pre-alpha ICHOR_INSTALL_DIR="$HOME/.local/bin" \
  curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash

# Once stable releases are published, omit ICHOR_VERSION to install the latest stable release
curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash
```

To inspect what will be downloaded without modifying your system:

```bash
./scripts/install.sh --version v0.0.1-pre-alpha --dry-run
```

### Option 2: Manual Download & `SHA256SUMS.txt` Verification

For air-gapped environments or explicit manual verification:

```bash
VERSION=v0.0.1-pre-alpha
TARGET="$(./scripts/install.sh --print-target)"
ARCHIVE="ichor-${VERSION}-${TARGET}.tar.gz"
BASE_URL="https://github.com/Brustl-Labs/Ichor/releases/download/${VERSION}"

# Download the archive and combined checksum manifest
curl -fsSLO "${BASE_URL}/${ARCHIVE}"
curl -fsSLO "${BASE_URL}/SHA256SUMS.txt"

# Verify cryptographic SHA-256 digest against SHA256SUMS.txt
# Linux:
grep "  ${ARCHIVE}$" SHA256SUMS.txt | sha256sum -c -
# macOS:
# grep "  ${ARCHIVE}$" SHA256SUMS.txt | shasum -a 256 -c -

# Verify archive checksum + tarball layout without installing:
./scripts/install.sh --archive "${ARCHIVE}" --checksums SHA256SUMS.txt --verify-only

# Install from the verified local archive (no network access):
./scripts/install.sh --archive "${ARCHIVE}" --checksums SHA256SUMS.txt --install-dir "$HOME/.local/bin"
```

Verify the installation:

```bash
ichor --version
```

---

## Automated Release Drafter & Continuous Pre-Alpha Release PR Workflow

Ichor uses `.github/release-drafter.yml`, `.github/workflows/release-drafter.yml`, `.github/workflows/release.yml`, and `scripts/release_drafter_helper.py` to maintain a continuous pre-alpha release cycle (`v0.0.1-pre-alpha`, `v0.0.2-pre-alpha`, `v0.0.3-pre-alpha`, ...).

### How the Continuous Pre-Alpha Flow Works

1. **Always-open Release PR**: After each pre-alpha release (starting immediately after `v0.0.1-pre-alpha`), `.github/workflows/release-drafter.yml` keeps an open Release PR targeting `main` on branch `release/v0.0.<N>-pre-alpha` (labeled `release`) that bumps `Cargo.toml` `[workspace.package].version` (and `fuzz/Cargo.toml`) to `0.0.<N>`.
2. **Accumulating & summarizing changes on every merge to `main`**: Whenever a normal PR is merged into `main`, `release-drafter.yml` runs `release-drafter/release-drafter@v6` and passes the generated notes through `scripts/release_drafter_helper.py summarize-notes` to produce a compact, per-category grouped changelog (listing all PR numbers per category such as `(#140, #142, #145)` alongside a concise summary, omitting repetitive `@author` / bot handles). It updates both the GitHub Draft Release body for `v0.0.<N>-pre-alpha` and the open Release PR's body, and rebases the `release/v0.0.<N>-pre-alpha` branch cleanly onto `main`.
3. **Publishing a pre-alpha release by merging the Release PR**: When a maintainer merges the open Release PR (`chore(release): v0.0.<N>-pre-alpha`) into `main`:
   - `detect-release` sees that `Cargo.toml` is `0.0.<N>` and tag `v0.0.<N>-pre-alpha` does not exist yet.
   - `prepare-release` finalizes and summarizes the Release Drafter draft notes and creates + pushes annotated tag `v0.0.<N>-pre-alpha`.
   - `release-binaries` invokes `.github/workflows/release.yml` directly via **`workflow_call`** (passing `tag: v0.0.<N>-pre-alpha` and `prerelease: true`). Invoking `release.yml` via `workflow_call` avoids GitHub Actions' `GITHUB_TOKEN` restriction (tags pushed with `GITHUB_TOKEN` do not trigger `on: push: tags` workflows) without requiring a Personal Access Token (PAT).
   - `.github/workflows/release.yml` builds all 4 platform binaries, runs smoke tests, aggregates & verifies `SHA256SUMS.txt` (`--require-all-targets`), smoke-tests `scripts/install.sh`, uploads all 9 assets to the Release Drafter draft release, ensures the published release notes use the compact grouped summary format, publishes it as a GitHub pre-release, and verifies all 9 assets are present.
   - `sync-release-pr` then initializes the next Release Drafter draft and opens the next continuous Release PR (`v0.0.<N+1>-pre-alpha`).

### Prerequisites & Repository Settings

1. **No PAT required for binary builds or release publishing**: `.github/workflows/release.yml` and `.github/workflows/release-drafter.yml` use least-privilege top-level `contents: read` with job-scoped `contents: write` / `pull-requests: write` via the built-in `GITHUB_TOKEN`.
2. **Allow GitHub Actions to create pull requests**: In **Settings → Actions → General → Workflow permissions**, enable **Allow GitHub Actions to create and approve pull requests** so `sync-release-pr` can open and update Release PRs.
3. **Optional `RELEASE_PR_TOKEN` secret**: Because GitHub Actions does not trigger `pull_request` CI workflows on commits pushed by `GITHUB_TOKEN`, maintainers can either configure an optional `RELEASE_PR_TOKEN` repository secret (a fine-grained PAT or GitHub App token) so CI runs automatically on automated Release PR updates, or trigger CI on the Release PR before merging (e.g., via branch update or close/reopen).

### Local Pre-Release Verification

```bash
# Verify release workflows, Release Drafter helper, packaging script, checksum aggregation, and installer tests
python3 -m unittest -v scripts/test_verify.py scripts/test_release.py

# Build release binary and re-run release tests to exercise real-binary packaging & install
cargo build --release -p ichor-cli
./target/release/ichor --version
python3 -m unittest -v scripts/test_release.py
```

### Optional Dry-Run via `workflow_dispatch`

Before releasing, you can trigger **Actions → Release → Run workflow** (`workflow_dispatch`) on `main` (optionally setting `version`, e.g. `v0.0.1-dryrun`). This runs all four `package (<target>)` matrix jobs (including native smoke tests and checksum verification) and uploads workflow artifacts **without** publishing a GitHub Release.

You can also trigger **Actions → Release Drafter & Pre-Alpha Release PR → Run workflow** (`workflow_dispatch`) on `main` at any time to re-sync the draft release notes and open Release PR.

---

## Manual Tag Release Fallback

Manual tag pushes (`v*`) remain fully supported by `.github/workflows/release.yml` (for example, when cutting a stable release such as `v0.1.0`):

```bash
git checkout main
git pull --ff-only origin main

# Confirm Cargo.toml workspace version matches the tag (e.g. 0.0.1 -> v0.0.1-pre-alpha)
grep -A 3 '^\[workspace\.package\]' Cargo.toml

# Create an annotated tag and push it to GitHub
git tag -a v0.0.1-pre-alpha -m "Ichor v0.0.1-pre-alpha"
git push origin v0.0.1-pre-alpha
```

Pushing a `v*` tag triggers `.github/workflows/release.yml`, which validates `Cargo.toml` alignment, builds and packages all four targets, verifies `SHA256SUMS.txt` and `scripts/install.sh`, publishes the GitHub Release (automatically marking tags containing `-` as prereleases), and verifies all 9 expected assets are attached.

### Post-Release Verification

1. Open the newly published GitHub Release page (e.g. `v0.0.1-pre-alpha`) and confirm it is marked as a pre-release with all 9 assets present (4 `.tar.gz` archives, 4 `.tar.gz.sha256` files, and `SHA256SUMS.txt`).
2. Verify end-to-end download and checksum verification from a clean shell:
   ```bash
   ICHOR_VERSION=v0.0.1-pre-alpha ./scripts/install.sh --verify-only
   ```
3. Confirm the next continuous Release PR (e.g. `chore(release): v0.0.2-pre-alpha`) has been automatically opened against `main`.
