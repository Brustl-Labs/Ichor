#!/usr/bin/env bash
# Portable installer for prebuilt Ichor compiler binaries on Linux and macOS
# (x86_64 and arm64/aarch64).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/Brustl-Labs/Ichor/main/scripts/install.sh | bash
#   ICHOR_VERSION=v0.1.0 ICHOR_INSTALL_DIR=$HOME/.local/bin ./scripts/install.sh
#
# Environment variables:
#   ICHOR_REPO         GitHub repository (default: Brustl-Labs/Ichor)
#   ICHOR_VERSION      Release tag to install (default: latest)
#   ICHOR_INSTALL_DIR  Destination bin directory (default: $HOME/.local/bin)

set -euo pipefail

REPO="${ICHOR_REPO:-Brustl-Labs/Ichor}"
VERSION="${ICHOR_VERSION:-latest}"
INSTALL_DIR="${ICHOR_INSTALL_DIR:-$HOME/.local/bin}"
TMP_DIR=""

cleanup() {
    if [[ -n "${TMP_DIR:-}" ]]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT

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

verify_sha256() {
    local archive="$1"
    local sha_file="$2"
    local dir
    dir="$(dirname "$archive")"
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$dir" && sha256sum -c "$(basename "$sha_file")")
    elif command -v shasum >/dev/null 2>&1; then
        (cd "$dir" && shasum -a 256 -c "$(basename "$sha_file")")
    else
        echo "warning: neither sha256sum nor shasum found; skipping checksum verification" >&2
    fi
}

main() {
    local target
    target="$(detect_target)"

    if [[ "${1:-}" == "--print-target" ]]; then
        printf '%s\n' "$target"
        exit 0
    fi

    if ! command -v curl >/dev/null 2>&1; then
        echo "error: curl is required to download Ichor releases" >&2
        exit 1
    fi

    if [[ "$VERSION" == "latest" ]]; then
        VERSION="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
            | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
            | head -n 1)"
        if [[ -z "$VERSION" ]]; then
            echo "error: failed to resolve latest release tag for ${REPO}" >&2
            exit 1
        fi
    fi

    local stem="ichor-${VERSION}-${target}"
    local archive="${stem}.tar.gz"
    local base_url="https://github.com/${REPO}/releases/download/${VERSION}"

    TMP_DIR="$(mktemp -d)"

    echo "==> Downloading Ichor ${VERSION} (${target})"
    curl -fsSL "${base_url}/${archive}" -o "${TMP_DIR}/${archive}"
    curl -fsSL "${base_url}/${archive}.sha256" -o "${TMP_DIR}/${archive}.sha256"

    echo "==> Verifying SHA-256 checksum"
    verify_sha256 "${TMP_DIR}/${archive}" "${TMP_DIR}/${archive}.sha256"

    echo "==> Extracting to ${INSTALL_DIR}"
    tar -C "$TMP_DIR" -xzf "${TMP_DIR}/${archive}"
    mkdir -p "$INSTALL_DIR"
    cp "${TMP_DIR}/${stem}/bin/ichor" "${INSTALL_DIR}/ichor"
    chmod 755 "${INSTALL_DIR}/ichor"

    echo "==> Installed ichor to ${INSTALL_DIR}/ichor"
    if [[ ":$PATH:" != *":${INSTALL_DIR}:"* ]]; then
        echo "Note: add ${INSTALL_DIR} to your PATH:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    fi
}

main "$@"
