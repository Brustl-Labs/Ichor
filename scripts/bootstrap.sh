#!/usr/bin/env bash
# Reproducible Stage 0 -> Stage 1 -> Stage 2 self-hosting bootstrap for Ichor.
#
# Usage:
#   ./scripts/bootstrap.sh [--out-dir=<dir>] [--opt=0|1|2|3]
#
# Stages:
#   Stage 0: Rust seed compiler (`target/release/ichor` or `target/debug/ichor`)
#   Stage 1: Self-hosted `.ichor` compiler (`compiler/main.ichor`) compiled by Stage 0
#   Stage 2: Self-hosted `.ichor` compiler (`compiler/main.ichor`) self-compiled by Stage 1
#   Verify : Fixed-point check (`stage1 --emit=c` == `stage2 --emit=c`) + example execution

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$REPO_ROOT/target/bootstrap"
OPT_LEVEL="2"

for arg in "$@"; do
    case "$arg" in
        --out-dir=*) OUT_DIR="${arg#*=}" ;;
        --opt=*) OPT_LEVEL="${arg#*=}" ;;
        -h|--help)
            sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown option '$arg'" >&2
            exit 2
            ;;
    esac
done

cd "$REPO_ROOT"

# Locate or build Stage 0 Rust seed compiler
if [[ -n "${ICHOR_STAGE0:-}" && -x "$ICHOR_STAGE0" ]]; then
    STAGE0="$ICHOR_STAGE0"
elif [[ -x "$REPO_ROOT/target/release/ichor" ]]; then
    STAGE0="$REPO_ROOT/target/release/ichor"
elif [[ -x "$REPO_ROOT/target/debug/ichor" ]]; then
    STAGE0="$REPO_ROOT/target/debug/ichor"
else
    echo "==> [bootstrap] Building Stage 0 seed compiler (Rust)"
    cargo build --release --bin ichor
    STAGE0="$REPO_ROOT/target/release/ichor"
fi

mkdir -p "$OUT_DIR/stage1" "$OUT_DIR/stage2" "$OUT_DIR/verify"

STAGE1="$OUT_DIR/stage1/ichorc"
STAGE2="$OUT_DIR/stage2/ichorc"
STAGE1_C="$OUT_DIR/verify/stage1_self.c"
STAGE2_C="$OUT_DIR/verify/stage2_self.c"

echo "==> [bootstrap] Stage 0 -> Stage 1 ($STAGE0 -> $STAGE1)"
"$STAGE0" build compiler/main.ichor --opt="$OPT_LEVEL" -o "$STAGE1"
"$STAGE1" version

echo "==> [bootstrap] Stage 1 -> Stage 2 ($STAGE1 -> $STAGE2)"
"$STAGE1" build compiler/main.ichor --opt="$OPT_LEVEL" -o "$STAGE2"
"$STAGE2" version

echo "==> [bootstrap] Verifying deterministic fixed-point self-compilation (Stage 1 vs Stage 2)"
"$STAGE1" build compiler/main.ichor --emit=c -o "$STAGE1_C"
"$STAGE2" build compiler/main.ichor --emit=c -o "$STAGE2_C"

if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$STAGE1_C" "$STAGE2_C"
elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$STAGE1_C" "$STAGE2_C"
fi

if ! cmp -s "$STAGE1_C" "$STAGE2_C"; then
    echo "error: Stage 1 and Stage 2 emitted C differ! Fixed-point verification failed." >&2
    exit 1
fi
echo "==> [bootstrap] Fixed-point verified: Stage 1 and Stage 2 emit bit-for-bit identical C!"

verify_example() {
    local src="$1"
    local expected="$2"
    local name
    name="$(basename "$src" .ichor)"

    "$STAGE1" build "$src" --opt="$OPT_LEVEL" -o "$OUT_DIR/verify/s1_${name}"
    "$STAGE2" build "$src" --opt="$OPT_LEVEL" -o "$OUT_DIR/verify/s2_${name}"

    local out1 out2
    out1="$("$OUT_DIR/verify/s1_${name}")"
    out2="$("$OUT_DIR/verify/s2_${name}")"

    if [[ "$out1" != "$expected" || "$out2" != "$expected" ]]; then
        echo "error: example $src output mismatch (expected='$expected', stage1='$out1', stage2='$out2')" >&2
        exit 1
    fi
    echo "    [ok] $src -> $out2 (Stage 1 & Stage 2 match)"
}

echo "==> [bootstrap] Verifying sample .ichor programs with Stage 1 & Stage 2"
verify_example "examples/hello.ichor" "55"
verify_example "examples/ownership.ichor" "350"
verify_example "compiler/examples/ffi_platform.ichor" "ichor-ffi-platform-ok"

if [[ "$(uname -s)" == "Linux" && "$(uname -m)" == "x86_64" ]]; then
    echo "==> [bootstrap] Verifying Stage 2 direct native x86_64 ELF64 emission (--backend=native)"
    "$STAGE2" build examples/hello.ichor --backend=native -o "$OUT_DIR/verify/s2_hello_native"
    native_out="$("$OUT_DIR/verify/s2_hello_native")"
    if [[ "$native_out" != "55" ]]; then
        echo "error: Stage 2 native ELF64 output mismatch (expected='55', got='$native_out')" >&2
        exit 1
    fi
    echo "    [ok] examples/hello.ichor (--backend=native ELF64) -> $native_out"
fi

echo "==> [bootstrap] Verifying Stage 2 direct WebAssembly emission (--emit=wasm)"
"$STAGE2" build examples/hello.ichor --emit=wasm -o "$OUT_DIR/verify/s2_hello.wasm"
if [[ ! -s "$OUT_DIR/verify/s2_hello.wasm" ]]; then
    echo "error: Stage 2 emitted empty .wasm file" >&2
    exit 1
fi
echo "    [ok] examples/hello.ichor (--emit=wasm) -> $(wc -c < "$OUT_DIR/verify/s2_hello.wasm") bytes"

echo "==> [bootstrap] Self-hosting bootstrap succeeded!"
