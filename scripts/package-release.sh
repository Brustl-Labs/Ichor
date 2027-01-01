#!/usr/bin/env bash
# Package an Ichor release archive and SHA-256 checksum for a target triple,
# or aggregate and verify SHA256SUMS.txt across packaged archives.
#
# Supported targets:
#   - x86_64-unknown-linux-gnu
#   - aarch64-unknown-linux-gnu
#   - x86_64-apple-darwin
#   - aarch64-apple-darwin
#
# Usage:
#   ./scripts/package-release.sh --version <vX.Y.Z> --target <triple> --binary <path/to/ichor> [--out-dir <dir>] [--smoke-test | --skip-smoke-test]
#   ./scripts/package-release.sh --aggregate-checksums <dir> [--version <vX.Y.Z>] [--require-all-targets]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SUPPORTED_TARGETS=(
    "x86_64-unknown-linux-gnu"
    "aarch64-unknown-linux-gnu"
    "x86_64-apple-darwin"
    "aarch64-apple-darwin"
)

VERSION=""
TARGET=""
BINARY=""
OUT_DIR="$REPO_ROOT/dist"
SMOKE_TEST_MODE="auto"
AGGREGATE_DIR=""
REQUIRE_ALL_TARGETS=0
STAGE_PARENT=""

cleanup() {
    if [[ -n "${STAGE_PARENT:-}" && -d "$STAGE_PARENT" ]]; then
        rm -rf "$STAGE_PARENT"
    fi
}
trap cleanup EXIT

usage() {
    cat <<'EOF'
Usage:
  ./scripts/package-release.sh --version <version> --target <triple> --binary <path> [OPTIONS]
  ./scripts/package-release.sh --aggregate-checksums <dir> [--version <version>] [--require-all-targets]

Packaging options:
  --version <ver>           Release version label (e.g. v0.1.0 or 0.1.0)
  --target <triple>         Target triple (x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu,
                            x86_64-apple-darwin, aarch64-apple-darwin)
  --binary <path>           Path to the compiled `ichor` executable
  --out-dir <dir>           Destination directory for archive & checksum (default: ./dist)
  --smoke-test              Force running binary smoke tests (`--version`, `--help`)
  --skip-smoke-test         Skip executing the binary (e.g. when cross-compiling)

Checksum aggregation options:
  --aggregate-checksums <d> Generate and cryptographically verify SHA256SUMS.txt in directory <d>
  --require-all-targets     Fail if any of the 4 supported release target archives are missing
                            (requires --version when used with --aggregate-checksums)

General options:
  -h, --help                Show this help message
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

validate_version() {
    local ver="$1"
    if [[ ! "$ver" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
        echo "error: invalid version '${ver}' (allowed characters: A-Z, a-z, 0-9, '.', '_', '-')" >&2
        exit 2
    fi
}

detect_host_target() {
    local os arch
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux) os="unknown-linux-gnu" ;;
        Darwin) os="apple-darwin" ;;
        *) printf 'unknown\n'; return 0 ;;
    esac

    case "$arch" in
        x86_64|amd64) arch="x86_64" ;;
        aarch64|arm64) arch="aarch64" ;;
        *) printf 'unknown\n'; return 0 ;;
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
        echo "error: no SHA-256 tool found in PATH (tried: sha256sum, shasum, openssl)" >&2
        exit 1
    fi

    if [[ ! "$digest" =~ ^[0-9a-fA-F]{64}$ ]]; then
        echo "error: failed to compute valid SHA-256 digest for '${file}' (got '${digest}')" >&2
        exit 1
    fi

    printf '%s\n' "$digest" | tr '[:upper:]' '[:lower:]'
}

verify_checksum_file() {
    local dir="$1"
    local checksum_file="$2"
    local checked=0
    local line expected_hash filename actual_hash

    if [[ ! -f "$checksum_file" ]]; then
        echo "error: checksum file not found at '${checksum_file}'" >&2
        exit 1
    fi

    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" ]] && continue
        if [[ "$line" =~ ^([0-9a-fA-F]{64})[[:space:]]+\*?([^[:space:]]+)$ ]]; then
            expected_hash="$(printf '%s' "${BASH_REMATCH[1]}" | tr '[:upper:]' '[:lower:]')"
            filename="${BASH_REMATCH[2]}"
        else
            echo "error: malformed checksum entry in '${checksum_file}': ${line}" >&2
            exit 1
        fi

        if [[ ! -f "${dir}/${filename}" ]]; then
            echo "error: checksum target '${dir}/${filename}' not found" >&2
            exit 1
        fi

        actual_hash="$(compute_sha256 "${dir}/${filename}")"
        if [[ "$actual_hash" != "$expected_hash" ]]; then
            echo "error: SHA-256 mismatch for '${filename}'" >&2
            echo "  expected: ${expected_hash}" >&2
            echo "  actual:   ${actual_hash}" >&2
            exit 1
        fi
        checked=$((checked + 1))
    done < "$checksum_file"

    if [[ "$checked" -eq 0 ]]; then
        echo "error: checksum file '${checksum_file}' contains no entries" >&2
        exit 1
    fi

    echo "Verified ${checked} SHA-256 checksum(s) in $(basename "$checksum_file")"
}

write_sha256() {
    local file="$1"
    local dir base digest
    dir="$(dirname "$file")"
    base="$(basename "$file")"
    digest="$(compute_sha256 "$file")"
    printf '%s  %s\n' "$digest" "$base" > "${dir}/${base}.sha256"
    verify_checksum_file "$dir" "${dir}/${base}.sha256"
}

aggregate_checksums() {
    local dir="$1"
    if [[ ! -d "$dir" ]]; then
        echo "error: checksum directory not found at '${dir}'" >&2
        exit 1
    fi
    dir="$(cd "$dir" && pwd)"

    if [[ "$REQUIRE_ALL_TARGETS" -eq 1 ]]; then
        if [[ -z "$VERSION" ]]; then
            echo "error: --require-all-targets requires --version" >&2
            exit 2
        fi
        validate_version "$VERSION"
        local t expected_archive expected_sha
        for t in "${SUPPORTED_TARGETS[@]}"; do
            expected_archive="ichor-${VERSION}-${t}.tar.gz"
            expected_sha="${expected_archive}.sha256"
            if [[ ! -f "${dir}/${expected_archive}" ]]; then
                echo "error: missing expected release archive '${expected_archive}' in '${dir}'" >&2
                exit 1
            fi
            if [[ ! -f "${dir}/${expected_sha}" ]]; then
                echo "error: missing expected checksum file '${expected_sha}' in '${dir}'" >&2
                exit 1
            fi
        done
    fi

    local sha_files=()
    local f
    for f in "${dir}"/*.tar.gz.sha256; do
        if [[ -f "$f" ]]; then
            sha_files+=("$f")
        fi
    done

    if [[ "${#sha_files[@]}" -eq 0 ]]; then
        echo "error: no *.tar.gz.sha256 files found in '${dir}'" >&2
        exit 1
    fi

    local tmp_sums="${dir}/.SHA256SUMS.txt.tmp.$$"
    cat "${sha_files[@]}" | LC_ALL=C sort -k2,2 > "$tmp_sums"

    local dupes
    dupes="$(awk '{print $2}' "$tmp_sums" | LC_ALL=C sort | uniq -d)"
    if [[ -n "$dupes" ]]; then
        rm -f "$tmp_sums"
        echo "error: duplicate archive entries detected in SHA256SUMS.txt: ${dupes}" >&2
        exit 1
    fi

    mv -f "$tmp_sums" "${dir}/SHA256SUMS.txt"
    verify_checksum_file "$dir" "${dir}/SHA256SUMS.txt"
    cat "${dir}/SHA256SUMS.txt"
}

run_binary_smoke_test() {
    local bin_path="$1"
    local ver_output=""

    echo "==> Running binary smoke tests on ${bin_path}"
    if ! ver_output="$("$bin_path" --version 2>&1)"; then
        echo "error: binary smoke test failed: '${bin_path} --version' exited non-zero" >&2
        printf '%s\n' "$ver_output" >&2
        exit 1
    fi
    if [[ -z "${ver_output//[[:space:]]/}" ]]; then
        echo "error: binary smoke test failed: '${bin_path} --version' produced empty output" >&2
        exit 1
    fi
    if ! "$bin_path" --help >/dev/null 2>&1; then
        echo "error: binary smoke test failed: '${bin_path} --help' exited non-zero" >&2
        exit 1
    fi
    echo "    --version: ${ver_output}"
}

verify_tarball_layout() {
    local archive_path="$1"
    local stem="$2"
    local listing

    listing="$(tar -tzf "$archive_path")"
    for required in \
        "^${stem}/bin/ichor$" \
        "^${stem}/README\\.md$" \
        "^${stem}/LICENSE$" \
        "^${stem}/std/" \
        "^${stem}/runtime/"
    do
        if ! printf '%s\n' "$listing" | grep -Eq "$required"; then
            echo "error: release archive '${archive_path}' missing expected entry matching '${required}'" >&2
            exit 1
        fi
    done
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version) require_value "$1" "$#"; VERSION="$2"; shift 2 ;;
        --version=*) VERSION="${1#*=}"; shift ;;
        --target) require_value "$1" "$#"; TARGET="$2"; shift 2 ;;
        --target=*) TARGET="${1#*=}"; shift ;;
        --binary) require_value "$1" "$#"; BINARY="$2"; shift 2 ;;
        --binary=*) BINARY="${1#*=}"; shift ;;
        --out-dir) require_value "$1" "$#"; OUT_DIR="$2"; shift 2 ;;
        --out-dir=*) OUT_DIR="${1#*=}"; shift ;;
        --smoke-test) SMOKE_TEST_MODE="force"; shift ;;
        --skip-smoke-test) SMOKE_TEST_MODE="skip"; shift ;;
        --aggregate-checksums) require_value "$1" "$#"; AGGREGATE_DIR="$2"; shift 2 ;;
        --aggregate-checksums=*) AGGREGATE_DIR="${1#*=}"; shift ;;
        --require-all-targets) REQUIRE_ALL_TARGETS=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "error: unknown option '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ -n "$AGGREGATE_DIR" ]]; then
    aggregate_checksums "$AGGREGATE_DIR"
    exit 0
fi

if [[ -z "$VERSION" || -z "$TARGET" || -z "$BINARY" ]]; then
    echo "error: --version, --target, and --binary are required" >&2
    usage >&2
    exit 2
fi

validate_version "$VERSION"

if [[ ! -f "$BINARY" ]]; then
    echo "error: binary not found at '$BINARY'" >&2
    exit 1
fi

if [[ ! -s "$BINARY" ]]; then
    echo "error: binary at '$BINARY' is empty" >&2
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

for req_dir in "$REPO_ROOT/std" "$REPO_ROOT/runtime"; do
    if [[ ! -d "$req_dir" ]]; then
        echo "error: required directory not found at '${req_dir}'" >&2
        exit 1
    fi
done

for req_file in "$REPO_ROOT/README.md" "$REPO_ROOT/LICENSE"; do
    if [[ ! -f "$req_file" ]]; then
        echo "error: required file not found at '${req_file}'" >&2
        exit 1
    fi
done

ARCHIVE_STEM="ichor-${VERSION}-${TARGET}"
ARCHIVE_NAME="${ARCHIVE_STEM}.tar.gz"

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

STAGE_PARENT="$(mktemp -d)"
STAGE_DIR="${STAGE_PARENT}/${ARCHIVE_STEM}"
mkdir -p "${STAGE_DIR}/bin"

cp "$BINARY" "${STAGE_DIR}/bin/ichor"
chmod 755 "${STAGE_DIR}/bin/ichor"

host_target="$(detect_host_target)"
if [[ "$SMOKE_TEST_MODE" == "force" ]]; then
    run_binary_smoke_test "${STAGE_DIR}/bin/ichor"
elif [[ "$SMOKE_TEST_MODE" == "auto" ]]; then
    if [[ "$host_target" == "$TARGET" ]]; then
        run_binary_smoke_test "${STAGE_DIR}/bin/ichor"
    else
        echo "==> Skipping binary smoke test (host=${host_target}, target=${TARGET})"
    fi
else
    echo "==> Skipping binary smoke test (--skip-smoke-test)"
fi

cp -R "$REPO_ROOT/std" "${STAGE_DIR}/std"
cp -R "$REPO_ROOT/runtime" "${STAGE_DIR}/runtime"
cp "$REPO_ROOT/README.md" "${STAGE_DIR}/README.md"
cp "$REPO_ROOT/LICENSE" "${STAGE_DIR}/LICENSE"

COPYFILE_DISABLE=1 tar -C "$STAGE_PARENT" -czf "${OUT_DIR}/${ARCHIVE_NAME}" "${ARCHIVE_STEM}"

verify_tarball_layout "${OUT_DIR}/${ARCHIVE_NAME}" "${ARCHIVE_STEM}"
write_sha256 "${OUT_DIR}/${ARCHIVE_NAME}"

echo "Packaged: ${OUT_DIR}/${ARCHIVE_NAME}"
cat "${OUT_DIR}/${ARCHIVE_NAME}.sha256"
