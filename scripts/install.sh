#!/usr/bin/env bash
# Portable, checksum-verified installer for prebuilt Ichor compiler binaries on
# Linux and macOS (x86_64 and arm64/aarch64).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash
#   ICHOR_VERSION=v0.1.0 ICHOR_INSTALL_DIR=$HOME/.local/bin ./scripts/install.sh
#   ./scripts/install.sh --archive dist/ichor-v0.1.0-x86_64-unknown-linux-gnu.tar.gz --checksums dist/SHA256SUMS.txt
#
# Environment variables:
#   ICHOR_REPO         GitHub repository (default: Brustl-Labs/Ichor)
#   ICHOR_VERSION      Release tag to install (default: latest)
#   ICHOR_INSTALL_DIR  Destination bin directory (default: $HOME/.local/bin)

set -euo pipefail

REPO="${ICHOR_REPO:-Brustl-Labs/Ichor}"
VERSION="${ICHOR_VERSION:-latest}"
INSTALL_DIR="${ICHOR_INSTALL_DIR:-}"
LOCAL_ARCHIVE=""
CHECKSUM_FILE=""
VERIFY_ONLY=0
DRY_RUN=0
PRINT_TARGET=0
TMP_DIR=""

cleanup() {
    if [[ -n "${TMP_DIR:-}" && -d "$TMP_DIR" ]]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT

usage() {
    cat <<'EOF'
Usage: ./scripts/install.sh [OPTIONS]

Options:
  --version <ver>       Release tag to install (default: latest; env: ICHOR_VERSION)
  --install-dir <dir>   Destination bin directory (default: $HOME/.local/bin; env: ICHOR_INSTALL_DIR)
  --repo <owner/repo>   GitHub repository (default: Brustl-Labs/Ichor; env: ICHOR_REPO)
  --archive <path>      Install from a local .tar.gz release archive (no network access)
  --checksum <path>     Path to a .sha256 or SHA256SUMS.txt file for checksum verification
  --checksums <path>    Alias for --checksum
  --verify-only         Verify archive SHA-256 checksum and layout without installing
  --dry-run             Validate inputs/checksums and print planned actions without installing
  --print-target        Print detected target triple and exit
  -h, --help            Show this help message
EOF
}

require_value() {
    local opt="$1"
    local argc="$2"
    if [[ "$argc" -lt 2 ]]; then
        echo "error: option '${opt}' requires a value" >&2
        usage >&2
        exit 2
    fi
}

detect_target() {
    local os arch
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux) os="unknown-linux-gnu" ;;
        Darwin) os="apple-darwin" ;;
        *)
            echo "error: unsupported OS '$os' (supported: Linux, macOS/Darwin)" >&2
            exit 1
            ;;
    esac

    case "$arch" in
        x86_64|amd64) arch="x86_64" ;;
        aarch64|arm64) arch="aarch64" ;;
        *)
            echo "error: unsupported architecture '$arch' (supported: x86_64, aarch64/arm64)" >&2
            exit 1
            ;;
    esac

    printf '%s-%s\n' "$arch" "$os"
}

compute_sha256() {
    local file="$1"
    local digest=""
    if command -v sha256sum >/dev/null 2>&1; then
        digest="$(sha256sum "$file" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        digest="$(shasum -a 256 "$file" | awk '{print $1}')"
    elif command -v openssl >/dev/null 2>&1; then
        digest="$(openssl dgst -sha256 "$file" | awk '{print $NF}')"
    else
        echo "error: cryptographic SHA-256 verification tool required (install sha256sum, shasum, or openssl)" >&2
        exit 1
    fi

    if [[ ! "$digest" =~ ^[0-9a-fA-F]{64}$ ]]; then
        echo "error: failed to compute valid SHA-256 digest for '${file}'" >&2
        exit 1
    fi

    printf '%s\n' "$digest" | tr '[:upper:]' '[:lower:]'
}

verify_sha256() {
    local archive="$1"
    local sha_file="$2"
    local base expected_hash="" actual_hash line entry_hash entry_name matches=0

    if [[ ! -f "$archive" ]]; then
        echo "error: archive not found at '${archive}'" >&2
        exit 1
    fi
    if [[ ! -f "$sha_file" ]]; then
        echo "error: checksum file not found at '${sha_file}'" >&2
        exit 1
    fi

    base="$(basename "$archive")"

    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" ]] && continue
        if [[ "$line" =~ ^([0-9a-fA-F]{64})[[:space:]]+\*?([^[:space:]]+)$ ]]; then
            entry_hash="$(printf '%s' "${BASH_REMATCH[1]}" | tr '[:upper:]' '[:lower:]')"
            entry_name="${BASH_REMATCH[2]}"
            if [[ "$entry_name" == "$base" || "$(basename "$entry_name")" == "$base" ]]; then
                expected_hash="$entry_hash"
                matches=$((matches + 1))
            fi
        fi
    done < "$sha_file"

    if [[ "$matches" -eq 0 ]]; then
        echo "error: no SHA-256 entry for '${base}' found in '${sha_file}'" >&2
        exit 1
    fi
    if [[ "$matches" -gt 1 ]]; then
        echo "error: multiple SHA-256 entries for '${base}' found in '${sha_file}'" >&2
        exit 1
    fi

    actual_hash="$(compute_sha256 "$archive")"
    if [[ "$actual_hash" != "$expected_hash" ]]; then
        echo "error: SHA-256 checksum mismatch for '${base}'" >&2
        echo "  expected: ${expected_hash}" >&2
        echo "  actual:   ${actual_hash}" >&2
        exit 1
    fi

    echo "    ${base}: OK (${actual_hash})"
}

resolve_install_dir() {
    if [[ -n "${INSTALL_DIR:-}" ]]; then
        printf '%s\n' "$INSTALL_DIR"
        return 0
    fi
    if [[ -z "${HOME:-}" ]]; then
        echo "error: HOME is unset; specify --install-dir or ICHOR_INSTALL_DIR" >&2
        exit 1
    fi
    printf '%s/.local/bin\n' "$HOME"
}

validate_version() {
    local ver="$1"
    if [[ ! "$ver" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
        echo "error: invalid version '${ver}' (expected tag like v0.1.0 or 'latest')" >&2
        exit 2
    fi
}

parse_args() {
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --print-target) PRINT_TARGET=1; shift ;;
            --version) require_value "$1" "$#"; VERSION="$2"; shift 2 ;;
            --version=*) VERSION="${1#*=}"; shift ;;
            --install-dir) require_value "$1" "$#"; INSTALL_DIR="$2"; shift 2 ;;
            --install-dir=*) INSTALL_DIR="${1#*=}"; shift ;;
            --repo) require_value "$1" "$#"; REPO="$2"; shift 2 ;;
            --repo=*) REPO="${1#*=}"; shift ;;
            --archive) require_value "$1" "$#"; LOCAL_ARCHIVE="$2"; shift 2 ;;
            --archive=*) LOCAL_ARCHIVE="${1#*=}"; shift ;;
            --checksum|--checksums) require_value "$1" "$#"; CHECKSUM_FILE="$2"; shift 2 ;;
            --checksum=*|--checksums=*) CHECKSUM_FILE="${1#*=}"; shift ;;
            --verify-only) VERIFY_ONLY=1; shift ;;
            --dry-run) DRY_RUN=1; shift ;;
            -h|--help) usage; exit 0 ;;
            *)
                echo "error: unknown option '$1'" >&2
                usage >&2
                exit 2
                ;;
        esac
    done
}

main() {
    parse_args "$@"

    local target
    target="$(detect_target)"

    if [[ "$PRINT_TARGET" -eq 1 ]]; then
        printf '%s\n' "$target"
        exit 0
    fi

    if ! command -v tar >/dev/null 2>&1; then
        echo "error: tar is required to extract Ichor release archives" >&2
        exit 1
    fi

    local dest_dir
    dest_dir="$(resolve_install_dir)"

    local archive_path=""
    local sha_path=""
    local stem=""

    if [[ -n "$LOCAL_ARCHIVE" ]]; then
        if [[ ! -f "$LOCAL_ARCHIVE" ]]; then
            echo "error: local archive not found at '${LOCAL_ARCHIVE}'" >&2
            exit 1
        fi
        archive_path="$LOCAL_ARCHIVE"
        local archive_base
        archive_base="$(basename "$archive_path")"
        if [[ "$archive_base" != *.tar.gz ]]; then
            echo "error: local archive must be a .tar.gz file (got '${archive_base}')" >&2
            exit 2
        fi
        stem="${archive_base%.tar.gz}"

        if [[ -n "$CHECKSUM_FILE" ]]; then
            sha_path="$CHECKSUM_FILE"
        elif [[ -f "${archive_path}.sha256" ]]; then
            sha_path="${archive_path}.sha256"
        elif [[ -f "$(dirname "$archive_path")/SHA256SUMS.txt" ]]; then
            sha_path="$(dirname "$archive_path")/SHA256SUMS.txt"
        else
            echo "error: no checksum file found for '${archive_path}' (provide --checksum <path>, or place ${archive_base}.sha256 or SHA256SUMS.txt alongside the archive)" >&2
            exit 1
        fi

        echo "==> Verifying local archive SHA-256 checksum"
        verify_sha256 "$archive_path" "$sha_path"

        if [[ "$DRY_RUN" -eq 1 ]]; then
            echo "==> Dry run: would extract '${archive_base}' and install ichor to ${dest_dir}/ichor"
            exit 0
        fi
    else
        if ! command -v curl >/dev/null 2>&1; then
            echo "error: curl is required to download Ichor releases" >&2
            exit 1
        fi

        if [[ "$VERSION" == "latest" ]]; then
            local release_json=""
            if ! release_json="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")"; then
                echo "error: failed to fetch latest release metadata for ${REPO} (ensure a release has been published or set ICHOR_VERSION)" >&2
                exit 1
            fi
            VERSION="$(printf '%s\n' "$release_json" \
                | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
                | head -n 1)"
            if [[ -z "$VERSION" ]]; then
                echo "error: failed to resolve latest release tag for ${REPO}" >&2
                exit 1
            fi
        fi

        validate_version "$VERSION"

        stem="ichor-${VERSION}-${target}"
        local archive="${stem}.tar.gz"
        local base_url="https://github.com/${REPO}/releases/download/${VERSION}"

        if [[ "$DRY_RUN" -eq 1 ]]; then
            echo "==> Dry run: target=${target} version=${VERSION}"
            echo "    archive:  ${base_url}/${archive}"
            echo "    checksum: ${base_url}/${archive}.sha256"
            echo "    install:  ${dest_dir}/ichor"
            exit 0
        fi

        TMP_DIR="$(mktemp -d)"
        archive_path="${TMP_DIR}/${archive}"
        sha_path="${TMP_DIR}/${archive}.sha256"

        echo "==> Downloading Ichor ${VERSION} (${target})"
        if ! curl -fsSL "${base_url}/${archive}" -o "$archive_path"; then
            echo "error: failed to download '${base_url}/${archive}'" >&2
            exit 1
        fi

        if [[ -n "$CHECKSUM_FILE" ]]; then
            sha_path="$CHECKSUM_FILE"
        else
            if ! curl -fsSL "${base_url}/${archive}.sha256" -o "$sha_path"; then
                echo "error: failed to download checksum '${base_url}/${archive}.sha256'" >&2
                exit 1
            fi
        fi

        echo "==> Verifying SHA-256 checksum"
        verify_sha256 "$archive_path" "$sha_path"
    fi

    if [[ -z "${TMP_DIR:-}" ]]; then
        TMP_DIR="$(mktemp -d)"
    fi

    echo "==> Extracting ${stem}"
    tar -C "$TMP_DIR" -xzf "$archive_path"

    local extracted_bin="${TMP_DIR}/${stem}/bin/ichor"
    if [[ ! -f "$extracted_bin" ]]; then
        echo "error: extracted archive does not contain expected binary '${stem}/bin/ichor'" >&2
        exit 1
    fi

    if [[ "$VERIFY_ONLY" -eq 1 ]]; then
        echo "==> Verification succeeded (--verify-only; no files installed)"
        exit 0
    fi

    echo "==> Installing to ${dest_dir}"
    mkdir -p "$dest_dir"
    local staged_target="${dest_dir}/.ichor.tmp.$$"
    cp "$extracted_bin" "$staged_target"
    chmod 755 "$staged_target"
    mv -f "$staged_target" "${dest_dir}/ichor"

    echo "==> Installed ichor to ${dest_dir}/ichor"
    if [[ ":${PATH:-}:" != *":${dest_dir}:"* ]]; then
        echo "Note: add ${dest_dir} to your PATH:"
        echo "  export PATH=\"${dest_dir}:\$PATH\""
    fi
}

main "$@"
