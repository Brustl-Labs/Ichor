#!/usr/bin/env bash
# Unified runner for local fuzzing (libFuzzer / AFL++), corpus replay, and crash minimization.
#
# Examples:
#   ./fuzz/scripts/run_fuzz.sh replay --sanitizer=asan+ubsan
#   ./fuzz/scripts/run_fuzz.sh libfuzzer --target=fuzz_borrowck_grammar --time=60 --sanitizer=asan+ubsan
#   ./fuzz/scripts/run_fuzz.sh afl --target=fuzz_parser --time=60 --sanitizer=asan
#   ./fuzz/scripts/run_fuzz.sh minimize --backend=libfuzzer --target=fuzz_parser --crash=/path/to/crash

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
FUZZ_DIR="$REPO_ROOT/fuzz"
OUT_DIR="$FUZZ_DIR/out"

# shellcheck source=../profiles/sanitizers.env
source "$FUZZ_DIR/profiles/sanitizers.env"

MODE="${1:-replay}"
shift || true

TARGET="all"
SANITIZER="asan+ubsan"
BACKEND="libfuzzer"
MAX_TIME=30
CRASH_FILE=""
SMOKE_RUNS=0

for arg in "$@"; do
    case "$arg" in
        --target=*) TARGET="${arg#*=}" ;;
        --sanitizer=*) SANITIZER="${arg#*=}" ;;
        --backend=*) BACKEND="${arg#*=}" ;;
        --time=*) MAX_TIME="${arg#*=}" ;;
        --crash=*) CRASH_FILE="${arg#*=}" ;;
        --smoke-runs=*) SMOKE_RUNS="${arg#*=}" ;;
        *)
            echo "error: unknown argument '$arg'" >&2
            exit 2
            ;;
    esac
done

ichor_configure_sanitizer "$SANITIZER"

case "$MODE" in
    replay)
        HOST_TRIPLE="$(rustc -vV | awk '/^host:/ { print $2 }')"
        if [[ -n "$ICHOR_RUST_SAN_FLAGS" ]]; then
            RUSTC_BOOTSTRAP=1 RUSTFLAGS="$ICHOR_RUST_SAN_FLAGS" cargo run \
                --manifest-path "$FUZZ_DIR/Cargo.toml" \
                --bin ichor-fuzz-replay \
                --target "$HOST_TRIPLE" \
                -- --target="$TARGET" --fuzz-dir="$FUZZ_DIR" --smoke-runs="$SMOKE_RUNS"
        else
            cargo run \
                --manifest-path "$FUZZ_DIR/Cargo.toml" \
                --bin ichor-fuzz-replay \
                -- --target="$TARGET" --fuzz-dir="$FUZZ_DIR" --smoke-runs="$SMOKE_RUNS"
        fi
        ;;
    libfuzzer)
        if [[ "$TARGET" == "all" ]]; then
            echo "error: specify a single --target=<name> for libfuzzer mode" >&2
            exit 2
        fi
        "$SCRIPT_DIR/build_fuzz.sh" --backend=libfuzzer --sanitizer="$SANITIZER" --target="$TARGET"
        ARTIFACT_DIR="$OUT_DIR/artifacts/libfuzzer/$TARGET"
        mkdir -p "$ARTIFACT_DIR"
        "$OUT_DIR/libfuzzer/$SANITIZER/$TARGET" \
            -max_total_time="$MAX_TIME" \
            -max_len=65536 \
            -artifact_prefix="$ARTIFACT_DIR/" \
            "$FUZZ_DIR/corpus/$TARGET" \
            "$FUZZ_DIR/regressions/$TARGET"
        ;;
    afl)
        if [[ "$TARGET" == "all" ]]; then
            echo "error: specify a single --target=<name> for afl mode" >&2
            exit 2
        fi
        "$SCRIPT_DIR/build_fuzz.sh" --backend=afl --sanitizer="$SANITIZER" --target="$TARGET"
        AFL_OUT="$OUT_DIR/artifacts/afl/$TARGET"
        mkdir -p "$AFL_OUT"
        if [[ "$SANITIZER" == "asan" || "$SANITIZER" == "asan+ubsan" ]]; then
            ASAN_OPTIONS="$(ichor_afl_asan_options)"
            export ASAN_OPTIONS
        fi
        AFL_SKIP_CPUFREQ=1 AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES=1 \
            afl-fuzz \
            -V "$MAX_TIME" \
            -i "$FUZZ_DIR/corpus/$TARGET" \
            -o "$AFL_OUT" \
            -- "$OUT_DIR/afl/$SANITIZER/$TARGET"
        ;;
    minimize)
        if [[ -z "$CRASH_FILE" || "$TARGET" == "all" ]]; then
            echo "error: minimize requires --target=<name> and --crash=<file>" >&2
            exit 2
        fi
        MIN_OUT="$OUT_DIR/artifacts/minimized_${TARGET}_$(basename "$CRASH_FILE")"
        mkdir -p "$(dirname "$MIN_OUT")"
        if [[ "$BACKEND" == "libfuzzer" ]]; then
            "$SCRIPT_DIR/build_fuzz.sh" --backend=libfuzzer --sanitizer="$SANITIZER" --target="$TARGET"
            "$OUT_DIR/libfuzzer/$SANITIZER/$TARGET" \
                -minimize_crash=1 \
                -max_total_time=30 \
                -exact_artifact_path="$MIN_OUT" \
                "$CRASH_FILE"
        elif [[ "$BACKEND" == "afl" ]]; then
            "$SCRIPT_DIR/build_fuzz.sh" --backend=afl --sanitizer="$SANITIZER" --target="$TARGET"
            if [[ "$SANITIZER" == "asan" || "$SANITIZER" == "asan+ubsan" ]]; then
                ASAN_OPTIONS="$(ichor_afl_asan_options)"
                export ASAN_OPTIONS
            fi
            afl-tmin -i "$CRASH_FILE" -o "$MIN_OUT" -- "$OUT_DIR/afl/$SANITIZER/$TARGET" @@
        else
            echo "error: minimize supports --backend=libfuzzer or --backend=afl" >&2
            exit 2
        fi
        echo "==> Minimized crash written to $MIN_OUT"
        ;;
    *)
        echo "error: unknown mode '$MODE' (expected: replay, libfuzzer, afl, minimize)" >&2
        exit 2
        ;;
esac
