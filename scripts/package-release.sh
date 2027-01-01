#!/usr/bin/env bash
# Package an Ichor release archive and SHA-256 checksum for a target triple.
#
# Supported targets:
#   - x86_64-unknown-linux-gnu
#   - aarch64-unknown-linux-gnu
#   - x86_64-apple-darwin
#   - aarch64-apple-darwin
#
# Usage:
#   ./scripts/package-release.sh --version <vX.Y.Z> --target <triple> --binary <path/to/ichor> [--out-dir <dir>]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

VERSION=""
TARGET=""
BINARY=""
OUT_DIR="$REPO_ROOT/dist"

usage() {
    cat <<'EOF'
Usage: ./scripts/package-release.sh --version <version> --target <triple> --binary <path> [--out-dir <dir>]

Options:
  --version <ver>    Release version tag (e.g. v0.1.0 or 0.1.0)
  --target <triple>  Target triple (x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu,
                     x86_64-apple-darwin, aarch64-apple-darwin)
  --binary <path>    Path to the compiled `ichor` executable
  --out-dir <dir>    Destination directory for archive & checksum (default: ./dist)
  -h, --help         Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) VERSION="${2:-}"; shift 2 ;;
        --version=*) VERSION="${1#*=}"; shift ;;
        --target) TARGET="${2:-}"; shift 2 ;;
        --target=*) TARGET="${1#*=}"; shift ;;
        --binary) BINARY="${2:-}"; shift 2 ;;
        --binary=*) BINARY="${1#*=}"; shift ;;
        --out-dir) OUT_DIR="${2:-}"; shift 2 ;;
        --out-dir=*) OUT_DIR="${1#*=}"; shift ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "error: unknown option '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ -z "$VERSION" || -z "$TARGET" || -z "$BINARY" ]]; then
    echo "error: --version, --target, and --binary are required" >&2
    usage >&2
    exit 2
fi

if [[ ! -f "$BINARY" ]]; then
    echo "error: binary not found at '$BINARY'" >&2
    exit 1
fi

case "$TARGET" in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-apple-darwin|aarch64-apple-darwin)
        ;;
    *)
        echo "error: unsupported release target '$TARGET'" >&2
        exit 2
        ;;
esac

ARCHIVE_STEM="ichor-${VERSION}-${TARGET}"
ARCHIVE_NAME="${ARCHIVE_STEM}.tar.gz"

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

STAGE_PARENT="$(mktemp -d)"
trap 'rm -rf "$STAGE_PARENT"' EXIT

STAGE_DIR="${STAGE_PARENT}/${ARCHIVE_STEM}"
mkdir -p "${STAGE_DIR}/bin"

cp "$BINARY" "${STAGE_DIR}/bin/ichor"
chmod 755 "${STAGE_DIR}/bin/ichor"

cp -R "$REPO_ROOT/std" "${STAGE_DIR}/std"
cp -R "$REPO_ROOT/runtime" "${STAGE_DIR}/runtime"
cp "$REPO_ROOT/README.md" "${STAGE_DIR}/README.md"
cp "$REPO_ROOT/LICENSE" "${STAGE_DIR}/LICENSE"

tar -C "$STAGE_PARENT" -czf "${OUT_DIR}/${ARCHIVE_NAME}" "${ARCHIVE_STEM}"

write_sha256() {
    local file="$1"
    local dir base
    dir="$(dirname "$file")"
    base="$(basename "$file")"
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$dir" && sha256sum "$base" > "${base}.sha256")
    elif command -v shasum >/dev/null 2>&1; then
        (cd "$dir" && shasum -a 256 "$base" > "${base}.sha256")
    else
        echo "error: neither sha256sum nor shasum found in PATH" >&2
        exit 1
    fi
}

write_sha256 "${OUT_DIR}/${ARCHIVE_NAME}"

echo "Packaged: ${OUT_DIR}/${ARCHIVE_NAME}"
cat "${OUT_DIR}/${ARCHIVE_NAME}.sha256"
