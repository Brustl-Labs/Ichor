# Releasing & Installing Verified Ichor Binaries

This document covers how end users install cryptographically verified prebuilt `ichor` binaries and how maintainers cut and publish official GitHub releases.

## Supported Release Targets

Every tagged release publishes verified `.tar.gz` archives, per-archive `.sha256` files, and a combined `SHA256SUMS.txt` manifest across all four supported platform/architecture targets:

| Platform | Architecture | Release Target Triple | GitHub Actions Runner | Archive Name (`vX.Y.Z`) |
| --- | --- | --- | --- | --- |
| Linux | `x86_64` | `x86_64-unknown-linux-gnu` | `ubuntu-latest` | `ichor-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` |
| Linux | `aarch64` / `arm64` | `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | `ichor-vX.Y.Z-aarch64-unknown-linux-gnu.tar.gz` |
| macOS | `arm64` (Apple Silicon) | `aarch64-apple-darwin` | `macos-latest` | `ichor-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
| macOS | `x86_64` (Intel) | `x86_64-apple-darwin` | `macos-latest` (cross) | `ichor-vX.Y.Z-x86_64-apple-darwin.tar.gz` |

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

```bash
# Install the latest official release
curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash

# Install a specific pinned release version into a custom directory
ICHOR_VERSION=v0.1.0 ICHOR_INSTALL_DIR="$HOME/.local/bin" \
  curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash
```

To inspect what will be downloaded without modifying your system:

```bash
./scripts/install.sh --version v0.1.0 --dry-run
```

### Option 2: Manual Download & `SHA256SUMS.txt` Verification

For air-gapped environments or explicit manual verification:

```bash
VERSION=v0.1.0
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

## Cutting and Publishing the First Official GitHub Release (`v0.1.0`)

> **Manual Maintainer Action Required**: Merging pull requests to `main` does **not** automatically publish a GitHub Release. Cutting and pushing a `v*` Git tag must be performed manually by a repository maintainer with tag-push permissions.

### Prerequisites & Permissions

1. **No custom repository secrets required**: `.github/workflows/release.yml` uses least-privilege top-level `contents: read` and job-scoped `contents: write` on `publish-release` via the built-in `GITHUB_TOKEN`. Ensure **Settings → Actions → General → Workflow permissions** permits workflow-scoped `contents: write` (or Read and write permissions).
2. **Tag push access**: The maintainer pushing the tag must have permission to push `refs/tags/v*` to `Brustl-Labs/Ichor`.
3. **Version alignment**: Root `Cargo.toml` `[workspace.package].version` (currently `0.1.0`) must match the release tag (`v0.1.0`). The release workflow enforces this check automatically on tag pushes.
4. **Green CI on `main`**: Confirm all required CI checks (`build-and-test`, `fuzz-smoke`, `multi-arch`, `safety-pr`) are passing on the commit to be tagged.

### Step 1: Local Pre-Release Verification

```bash
# Verify release workflow, packaging script, checksum aggregation, and installer tests
python3 -m unittest -v scripts/test_verify.py scripts/test_release.py

# Build release binary and re-run release tests to exercise real-binary packaging & install
cargo build --release -p ichor-cli
python3 -m unittest -v scripts/test_release.py
```

### Step 2: Optional Dry-Run via `workflow_dispatch`

Before pushing a public tag, you can trigger **Actions → Release → Run workflow** (`workflow_dispatch`) on `main` (optionally setting `version`, e.g. `v0.1.0-dryrun`). This runs all four `package (<target>)` matrix jobs (including native smoke tests and checksum verification) and uploads workflow artifacts **without** publishing a GitHub Release.

### Step 3: Cut and Push the Release Tag

```bash
git checkout main
git pull --ff-only origin main

# Confirm Cargo.toml workspace version matches the tag (e.g. 0.1.0 -> v0.1.0)
grep -A 3 '^\[workspace\.package\]' Cargo.toml

# Create an annotated tag and push it to GitHub
git tag -a v0.1.0 -m "Ichor v0.1.0"
git push origin v0.1.0
```

Pushing `v0.1.0` triggers `.github/workflows/release.yml`, which will:
1. Validate the tag format and check it matches `Cargo.toml`.
2. Build `ichor-cli` in `--release` mode across all four platform targets.
3. Package each target via `scripts/package-release.sh` (running binary smoke tests on native runners, verifying tarball layout, and generating + verifying `<archive>.sha256`).
4. Aggregate and cryptographically verify `SHA256SUMS.txt` across all four targets (`--require-all-targets`).
5. Smoke-test the `x86_64-unknown-linux-gnu` archive via `scripts/install.sh --archive ... --checksums SHA256SUMS.txt`.
6. Create the GitHub Release (`gh release create --verify-tag --generate-notes`) and verify all 9 expected assets (4 `.tar.gz` archives, 4 `.tar.gz.sha256` files, and `SHA256SUMS.txt`) are attached.

### Step 4: Post-Release Verification

1. Open the newly published GitHub Release page for `v0.1.0` and confirm all 9 assets are present.
2. Verify end-to-end download and checksum verification from a clean shell:
   ```bash
   ICHOR_VERSION=v0.1.0 ./scripts/install.sh --verify-only
   ```
3. Confirm `curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash` resolves `latest` to `v0.1.0` and installs a working `ichor` binary.
