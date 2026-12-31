#!/usr/bin/env bash
# Unified builder for Ichor fuzz targets across libFuzzer, AFL++, and C-ABI replay.
#
# Usage:
#   ./fuzz/scripts/build_fuzz.sh --backend=libfuzzer|afl|replay --sanitizer=asan|ubsan|asan+ubsan|msan|none [--target=<name>|a,b|all] [--profile=release|dev]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
FUZZ_DIR="$REPO_ROOT/fuzz"
OUT_DIR="$FUZZ_DIR/out"

# shellcheck source=../profiles/sanitizers.env
source "$FUZZ_DIR/profiles/sanitizers.env"

BACKEND="replay"
SANITIZER="asan+ubsan"
TARGET="all"
PROFILE="release"
HOST_TRIPLE="$(rustc -vV | awk '/^host:/ { print $2 }')"

for arg in "$@"; do
    case "$arg" in
        --backend=*) BACKEND="${arg#*=}" ;;
        --sanitizer=*) SANITIZER="${arg#*=}" ;;
        --target=*) TARGET="${arg#*=}" ;;
        --profile=*) PROFILE="${arg#*=}" ;;
        -h|--help)
            echo "Usage: $0 --backend=libfuzzer|afl|replay --sanitizer=asan|ubsan|asan+ubsan|msan|none [--target=<name>|a,b|all] [--profile=release|dev]"
            exit 0
            ;;
        *)
            echo "error: unknown argument '$arg'" >&2
            exit 2
            ;;
    esac
done

case "$PROFILE" in
    release)
        CARGO_PROFILE_ARGS=(--release)
        PROFILE_DIR="release"
        ;;
    dev|debug)
        CARGO_PROFILE_ARGS=()
        PROFILE_DIR="debug"
        ;;
    *)
        echo "error: unknown profile '$PROFILE' (expected: release, dev)" >&2
        exit 2
        ;;
esac

ALL_TARGETS=(
    fuzz_lexer
    fuzz_parser
    fuzz_std_utf8
    fuzz_std_numeric
    fuzz_std_format
    fuzz_std_collections
    fuzz_std_ichor
    fuzz_typeck_grammar
    fuzz_borrowck_grammar
    fuzz_codegen_grammar
    fuzz_cranelift_codegen
    fuzz_llvm_codegen
    fuzz_ffi_eco_rt
    fuzz_lsp
    fuzz_fmt
    fuzz_lint
    fuzz_manifest
    fuzz_query
)

is_structure_aware() {
    case "$1" in
        fuzz_typeck_grammar|fuzz_borrowck_grammar|fuzz_codegen_grammar|fuzz_cranelift_codegen|fuzz_llvm_codegen) return 0 ;;
        *) return 1 ;;
    esac
}

if [[ "$TARGET" == "all" ]]; then
    TARGETS=("${ALL_TARGETS[@]}")
else
    IFS=',' read -r -a TARGETS <<< "$TARGET"
fi

ichor_configure_sanitizer "$SANITIZER"

mkdir -p "$OUT_DIR/$BACKEND/$SANITIZER"

# Build the shared Rust staticlib (`libichor_fuzz.a`) once for all targets.
RUST_FLAGS=""
if [[ "$BACKEND" == "libfuzzer" || "$BACKEND" == "afl" ]]; then
    RUST_FLAGS="$ICHOR_RUST_SANCOV_FLAGS"
fi
if [[ -n "$ICHOR_RUST_SAN_FLAGS" ]]; then
    RUST_FLAGS="${RUST_FLAGS:+${RUST_FLAGS} }${ICHOR_RUST_SAN_FLAGS}"
fi

CARGO_EXTRA_ARGS=()
if [[ "$SANITIZER" == "msan" ]]; then
    CARGO_EXTRA_ARGS+=(-Zbuild-std)
fi

echo "==> Building libichor_fuzz.a (backend=$BACKEND, sanitizer=$SANITIZER, profile=$PROFILE_DIR, target=$HOST_TRIPLE)"
if [[ -n "$RUST_FLAGS" ]]; then
    ICHOR_FUZZ_EXTERNAL_C_OBJ=1 RUSTC_BOOTSTRAP=1 RUSTFLAGS="$RUST_FLAGS" cargo build \
        "${CARGO_EXTRA_ARGS[@]}" \
        --manifest-path "$FUZZ_DIR/Cargo.toml" \
        "${CARGO_PROFILE_ARGS[@]}" \
        --lib \
        --target "$HOST_TRIPLE"
else
    ICHOR_FUZZ_EXTERNAL_C_OBJ=1 cargo build \
        "${CARGO_EXTRA_ARGS[@]}" \
        --manifest-path "$FUZZ_DIR/Cargo.toml" \
        "${CARGO_PROFILE_ARGS[@]}" \
        --lib \
        --target "$HOST_TRIPLE"
fi
STATICLIB="$FUZZ_DIR/target/$HOST_TRIPLE/$PROFILE_DIR/libichor_fuzz.a"

# Emit and compile the `.ichor` standard library bytecode dispatcher with backend
# sanitizer + coverage instrumentation so libichor_fuzz.a links cleanly against it.
# Keep intermediate `.c`/`.o` files outside `$OUT_DIR/$BACKEND/$SANITIZER` so
# replay loops over `$OUT_DIR/$BACKEND/$SANITIZER/*` only see executable targets.
ICHOR_C_BUILD_DIR="$FUZZ_DIR/target/ichor-c-obj/$BACKEND/$SANITIZER"
mkdir -p "$ICHOR_C_BUILD_DIR"
GEN_C="$ICHOR_C_BUILD_DIR/ichor_std_fuzz_dispatch.c"
ICHOR_STD_OBJ="$ICHOR_C_BUILD_DIR/ichor_std_fuzz_dispatch.o"
ICHOR_ECO_C="$REPO_ROOT/runtime/ichor_eco_rt.c"
ICHOR_ECO_OBJ="$ICHOR_C_BUILD_DIR/ichor_eco_rt.o"
rm -f "$OUT_DIR/$BACKEND/$SANITIZER/ichor_std_fuzz_dispatch.c" \
      "$OUT_DIR/$BACKEND/$SANITIZER/ichor_std_fuzz_dispatch.o" \
      "$OUT_DIR/$BACKEND/$SANITIZER/ichor_eco_rt.o"
echo "==> Emitting C source for compiled .ichor stdlib fuzz dispatcher -> $GEN_C"
cargo run \
    --manifest-path "$FUZZ_DIR/Cargo.toml" \
    --bin emit-std-ichor-c \
    -- --output="$GEN_C"

case "$BACKEND" in
    libfuzzer)
        CC_BIN="${CC:-clang}"
        if [[ "$SANITIZER" == "none" ]]; then
            SAN_NO_LINK_FLAG="-fsanitize=fuzzer-no-link"
        elif [[ "$SANITIZER" == "asan" ]]; then
            SAN_NO_LINK_FLAG="-fsanitize=fuzzer-no-link,address -fno-omit-frame-pointer"
        elif [[ "$SANITIZER" == "ubsan" ]]; then
            SAN_NO_LINK_FLAG="-fsanitize=fuzzer-no-link,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"
        elif [[ "$SANITIZER" == "asan+ubsan" ]]; then
            SAN_NO_LINK_FLAG="-fsanitize=fuzzer-no-link,address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"
        elif [[ "$SANITIZER" == "msan" ]]; then
            SAN_NO_LINK_FLAG="-fsanitize=fuzzer-no-link,memory -fsanitize-memory-track-origins=2 -fno-omit-frame-pointer"
        fi
        echo "==> Compiling .ichor stdlib fuzz dispatcher and eco runtime (libFuzzer coverage + $SANITIZER)"
        # shellcheck disable=SC2086
        "$CC_BIN" -std=c11 -O1 -g $SAN_NO_LINK_FLAG -c "$GEN_C" -o "$ICHOR_STD_OBJ"
        # shellcheck disable=SC2086
        "$CC_BIN" -std=c11 -fwrapv -O1 -g $SAN_NO_LINK_FLAG -I"$REPO_ROOT/runtime" -c "$ICHOR_ECO_C" -o "$ICHOR_ECO_OBJ"
        ;;
    afl)
        AFL_CC="${AFL_CC:-afl-clang-fast}"
        if ! command -v "$AFL_CC" >/dev/null 2>&1; then
            echo "error: '$AFL_CC' not found in PATH; install AFL++ to build AFL++ binaries" >&2
            exit 1
        fi
        echo "==> Compiling .ichor stdlib fuzz dispatcher and eco runtime (AFL++ coverage + $SANITIZER)"
        # shellcheck disable=SC2086
        env $ICHOR_AFL_ENV "$AFL_CC" -std=c11 -O1 -g $ICHOR_C_SAN_FLAGS -c "$GEN_C" -o "$ICHOR_STD_OBJ"
        # shellcheck disable=SC2086
        env $ICHOR_AFL_ENV "$AFL_CC" -std=c11 -fwrapv -O1 -g $ICHOR_C_SAN_FLAGS -I"$REPO_ROOT/runtime" -c "$ICHOR_ECO_C" -o "$ICHOR_ECO_OBJ"
        ;;
    replay)
        CC_BIN="${CC:-cc}"
        echo "==> Compiling .ichor stdlib fuzz dispatcher and eco runtime (replay + $SANITIZER)"
        # shellcheck disable=SC2086
        "$CC_BIN" -std=c11 -O1 -g $ICHOR_C_SAN_FLAGS -c "$GEN_C" -o "$ICHOR_STD_OBJ"
        # shellcheck disable=SC2086
        "$CC_BIN" -std=c11 -fwrapv -O1 -g $ICHOR_C_SAN_FLAGS -I"$REPO_ROOT/runtime" -c "$ICHOR_ECO_C" -o "$ICHOR_ECO_OBJ"
        ;;
esac

for t in "${TARGETS[@]}"; do
    ENTRY="ichor_fuzz_target_${t}"
    OUT_BIN="$OUT_DIR/$BACKEND/$SANITIZER/$t"
    EXTRA_DEFS=("-DICHOR_FUZZ_ENTRY=${ENTRY}")
    if is_structure_aware "$t"; then
        EXTRA_DEFS+=("-DICHOR_USE_CUSTOM_MUTATOR=1")
    fi

    case "$BACKEND" in
        libfuzzer)
            CC_BIN="${CC:-clang}"
            if [[ "$SANITIZER" == "none" ]]; then
                SAN_FLAG="-fsanitize=fuzzer"
            elif [[ "$SANITIZER" == "asan" ]]; then
                SAN_FLAG="-fsanitize=fuzzer,address -fno-omit-frame-pointer"
            elif [[ "$SANITIZER" == "ubsan" ]]; then
                SAN_FLAG="-fsanitize=fuzzer,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"
            elif [[ "$SANITIZER" == "asan+ubsan" ]]; then
                SAN_FLAG="-fsanitize=fuzzer,address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"
            elif [[ "$SANITIZER" == "msan" ]]; then
                SAN_FLAG="-fsanitize=fuzzer,memory -fsanitize-memory-track-origins=2 -fno-omit-frame-pointer"
            fi
            echo "==> Linking libFuzzer target: $t -> $OUT_BIN"
            # shellcheck disable=SC2086
            "$CC_BIN" -O1 -g $SAN_FLAG "${EXTRA_DEFS[@]}" \
                "$FUZZ_DIR/drivers/libfuzzer_driver.c" \
                "$ICHOR_STD_OBJ" \
                "$ICHOR_ECO_OBJ" \
                "$STATICLIB" \
                -lpthread -ldl -lm \
                -o "$OUT_BIN"
            ;;
        afl)
            AFL_CC="${AFL_CC:-afl-clang-fast}"
            if ! command -v "$AFL_CC" >/dev/null 2>&1; then
                echo "error: '$AFL_CC' not found in PATH; install AFL++ to build AFL++ binaries" >&2
                exit 1
            fi
            echo "==> Linking AFL++ target: $t -> $OUT_BIN"
            # shellcheck disable=SC2086
            env $ICHOR_AFL_ENV "$AFL_CC" -O1 -g $ICHOR_C_SAN_FLAGS "${EXTRA_DEFS[@]}" \
                "$FUZZ_DIR/drivers/afl_driver.c" \
                "$ICHOR_STD_OBJ" \
                "$ICHOR_ECO_OBJ" \
                "$STATICLIB" \
                -lpthread -ldl -lm \
                -o "$OUT_BIN"
            ;;
        replay)
            CC_BIN="${CC:-cc}"
            echo "==> Linking C-ABI replay target: $t -> $OUT_BIN"
            # shellcheck disable=SC2086
            "$CC_BIN" -O1 -g $ICHOR_C_SAN_FLAGS "${EXTRA_DEFS[@]}" \
                "$FUZZ_DIR/drivers/replay_driver.c" \
                "$ICHOR_STD_OBJ" \
                "$ICHOR_ECO_OBJ" \
                "$STATICLIB" \
                -lpthread -ldl -lm \
                -o "$OUT_BIN"
            ;;
        *)
            echo "error: unknown backend '$BACKEND' (expected: libfuzzer, afl, replay)" >&2
            exit 2
            ;;
    esac
done

echo "==> Done building ${#TARGETS[@]} target(s) in $OUT_DIR/$BACKEND/$SANITIZER"
