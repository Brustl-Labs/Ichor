# Releasing & Installing Verified Ichor Binaries

This document covers how end users install cryptographically verified prebuilt `ichor` binaries and how maintainers cut and publish GitHub releases via `.github/workflows/release.yml`.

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

## Publishing a Release (`v0.0.1-pre-alpha` and Future Releases)

`.github/workflows/release.yml` builds all 4 platform binaries, runs native smoke tests, aggregates & verifies `SHA256SUMS.txt` (`--require-all-targets`), smoke-tests `scripts/install.sh`, creates or updates the GitHub Release (automatically marking tags containing `-` as pre-releases), and verifies all 9 expected assets are attached.

### Option A: Run Directly via `workflow_dispatch` (Recommended for `v0.0.1-pre-alpha`)

You can publish or update `v0.0.1-pre-alpha` directly from GitHub Actions — even if tag `v0.0.1-pre-alpha` already exists on GitHub:

1. Open **Actions → Release → Run workflow** on `main`.
2. Keep `version` set to `v0.0.1-pre-alpha` (or specify another `vX.Y.Z[-prerelease]` tag matching `Cargo.toml`) and keep `publish` checked (`true`).
3. Click **Run workflow**.

To run a **dry-run** build and package verification without creating or modifying a GitHub Release, uncheck `publish` (`false`) before clicking **Run workflow**.

### Option B: Push an Annotated Tag

Pushing any `v*` tag triggers `.github/workflows/release.yml` automatically:

```bash
git checkout main
git pull --ff-only origin main

# Confirm Cargo.toml workspace version matches the tag (e.g. 0.0.1 -> v0.0.1-pre-alpha)
grep -A 3 '^\[workspace\.package\]' Cargo.toml

# Create an annotated tag and push it to GitHub
git tag -a v0.0.1-pre-alpha -m "Ichor v0.0.1-pre-alpha"
git push origin v0.0.1-pre-alpha
```

### Local Pre-Release Verification

```bash
# Verify release workflow, packaging script, checksum aggregation, and installer tests
python3 -m unittest -v scripts/test_verify.py scripts/test_release.py

# Build release binary and re-run release tests to exercise real-binary packaging & install
cargo build --release -p ichor-cli
./target/release/ichor --version
python3 -m unittest -v scripts/test_release.py
```

### Post-Release Verification

1. Open the published GitHub Release page (e.g. `v0.0.1-pre-alpha`) and confirm it is marked as a pre-release with all 9 assets present (4 `.tar.gz` archives, 4 `.tar.gz.sha256` files, and `SHA256SUMS.txt`).
2. Verify end-to-end download and checksum verification from a clean shell:
   ```bash
   ICHOR_VERSION=v0.0.1-pre-alpha ./scripts/install.sh --verify-only
   ```
