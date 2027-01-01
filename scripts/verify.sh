#!/usr/bin/env bash
# Toolchain-agnostic verification entry point for Brustl-Labs/Ichor.
#
# Standard commands:
#   build        Build the compiler and workspace artifacts
#   lint         Run Clippy lints across workspace libraries and binaries
#   test         Run unit, integration, regression, conformance, and property tests
#   fuzz-smoke   Run fuzz suite unit tests and deterministic corpus/regression replay
#   sanitize     Run sanitizer verification (ASan+UBSan or Miri) and capture logs
#   fuzz-nightly Run time-bounded extended fuzzing (libFuzzer or AFL++) and minimize crashes
#
# Usage:
#   ./scripts/verify.sh <command> [options]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

usage() {
    cat <<'EOF'
Usage: ./scripts/verify.sh <command> [options]

Commands:
  build          Build workspace (env: ICHOR_BUILD_PROFILE=release|dev, default: release)
  lint           Run Clippy lints across workspace libraries and binaries (-D warnings)
  test           Run unit, integration, compile-fail regression, grammar, and property tests
  fuzz-smoke     Run fuzz unit tests and deterministic corpus & regression smoke replay
  sanitize       Run sanitizer verification and write logs to --artifact-dir=<dir>
                   --mode=asan+ubsan|miri (default: asan+ubsan)
                   --artifact-dir=<dir>   (default: artifacts/sanitize)
                   --target=<name|all>    (default: all, for C-ABI replay)
  fuzz-nightly   Run time-bounded extended fuzzing with crash minimization
                   --backend=libfuzzer|afl (default: libfuzzer)
                   --target=<name>         (default: fuzz_lexer)
                   --duration=<seconds>    (default: 300)
                   --sanitizer=<profile>   (default: asan+ubsan for libfuzzer, asan for afl)
                   --artifact-dir=<dir>    (default: artifacts/fuzz-nightly/<backend>/<target>)
  help           Show this help message
EOF
}

cmd_build() {
    local profile="${ICHOR_BUILD_PROFILE:-release}"
    cd "$REPO_ROOT"
    echo "==> [verify:build] Building Ichor workspace (profile=${profile})"
    case "$profile" in
        release)
            cargo build --workspace --release
            ;;
        dev|debug)
            cargo build --workspace
            ;;
        *)
            echo "error: unsupported ICHOR_BUILD_PROFILE='$profile' (expected: release, dev)" >&2
            return 2
            ;;
    esac
}

cmd_lint() {
    cd "$REPO_ROOT"
    echo "==> [verify:lint] Running Clippy lints across workspace libraries and binaries"
    cargo clippy --workspace --lib --bins -- -D warnings
}

cmd_test() {
    local proptest_cases="${ICHOR_PROPTEST_CASES:-256}"
    cd "$REPO_ROOT"

    echo "==> [verify:test] Running workspace unit and integration tests"
    cargo test --workspace

    if [[ ! -x "$REPO_ROOT/target/release/ichor" && ! -x "$REPO_ROOT/target/debug/ichor" ]]; then
        echo "==> [verify:test] Building ichor binary for compile-fail regression suite"
        cargo build --bin ichor
    fi

    echo "==> [verify:test] Running compile-fail regression tests"
    python3 scripts/run_compile_fail.py --require-compiler

    echo "==> [verify:test] Running golden UI regression suite (compile-pass, compile-fail, run-pass, run-fail)"
    python3 scripts/run_ui_tests.py --require-compiler
    python3 -m unittest -v scripts/test_ui_runner.py

    echo "==> [verify:test] Running normative grammar & conformance regression tests"
    python3 tools/spec_check.py
    python3 -m unittest -v tools/test_spec_check.py

    local ichor_bin="$REPO_ROOT/target/release/ichor"
    if [[ ! -x "$ichor_bin" ]]; then
        ichor_bin="$REPO_ROOT/target/debug/ichor"
    fi

    echo "==> [verify:test] Running ichor check normative conformance gate (spec/pass, spec/fail, generic collections)"
    for fixture in "$REPO_ROOT"/tests/conformance/spec/pass/*/*.ichor; do
        "$ichor_bin" check "$fixture" --format compact
    done
    "$ichor_bin" check "$REPO_ROOT/std/collections/vec_generic_test.ichor" --format compact
    for fixture in "$REPO_ROOT"/tests/conformance/spec/fail/*/*.ichor; do
        local out=""
        if out="$("$ichor_bin" check "$fixture" --format compact 2>&1)"; then
            echo "error: expected negative conformance fixture to fail: $fixture" >&2
            return 1
        fi
        if ! printf '%s\n' "$out" | grep -Eq 'error\[E0[1-5][0-9]{2}'; then
            echo "error: negative conformance fixture did not emit structured E01xx-E05xx diagnostic: $fixture" >&2
            printf '%s\n' "$out" >&2
            return 1
        fi
    done

    echo "==> [verify:test] Running property-based test suite (cases=${proptest_cases})"
    ICHOR_PROPTEST_CASES="$proptest_cases" ICHOR_PROPTEST_PERSIST=0 cargo test -p ichor-proptest
}

cmd_fuzz_smoke() {
    local sanitizer="${ICHOR_FUZZ_SMOKE_SANITIZER:-asan}"
    local smoke_runs="${ICHOR_FUZZ_SMOKE_RUNS:-200}"
    local target="all"

    for arg in "$@"; do
        case "$arg" in
            --sanitizer=*) sanitizer="${arg#*=}" ;;
            --smoke-runs=*) smoke_runs="${arg#*=}" ;;
            --target=*) target="${arg#*=}" ;;
            *)
                echo "error: unknown fuzz-smoke option '$arg'" >&2
                return 2
                ;;
        esac
    done

    cd "$REPO_ROOT"
    echo "==> [verify:fuzz-smoke] Running fuzz suite unit and grammar mutator tests"
    cargo test --manifest-path fuzz/Cargo.toml

    echo "==> [verify:fuzz-smoke] Replaying seed & regression corpora (sanitizer=${sanitizer}, smoke_runs=${smoke_runs}, target=${target})"
    ./fuzz/scripts/run_fuzz.sh replay \
        --target="$target" \
        --sanitizer="$sanitizer" \
        --smoke-runs="$smoke_runs"
}

cmd_sanitize() {
    local mode="asan+ubsan"
    local artifact_dir="$REPO_ROOT/artifacts/sanitize"
    local target="all"

    for arg in "$@"; do
        case "$arg" in
            --mode=*) mode="${arg#*=}" ;;
            --artifact-dir=*) artifact_dir="${arg#*=}" ;;
            --target=*) target="${arg#*=}" ;;
            *)
                echo "error: unknown sanitize option '$arg'" >&2
                return 2
                ;;
        esac
    done

    cd "$REPO_ROOT"
    mkdir -p "$artifact_dir"

    case "$mode" in
        asan+ubsan)
            local host_triple
            host_triple="$(rustc -vV | awk '/^host:/ { print $2 }')"
            export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=1:abort_on_error=1:symbolize=1}"
            export UBSAN_OPTIONS="${UBSAN_OPTIONS:-print_stacktrace=1:halt_on_error=1}"

            echo "==> [verify:sanitize] Running Rust workspace tests under AddressSanitizer (${host_triple})"
            RUSTC_BOOTSTRAP=1 cargo test \
                --config "target.${host_triple}.rustflags=[\"-Zsanitizer=address\"]" \
                --workspace --exclude ichor-proptest --target "$host_triple" \
                2>&1 | tee "$artifact_dir/rust-asan.log"

            echo "==> [verify:sanitize] Running compiled .ichor stdlib, ecosystem, differential, runtime safety, and FFI tests under ASan+UBSan and TSan"
            cargo test -p ichor-driver \
                --test differential_matrix_tests \
                --test runtime_safety_sanitizer_tests \
                --test std_collections_tests \
                --test std_io_tests \
                --test std_concurrency_tests \
                --test concurrency_soundness_tests \
                --test ecosystem_tests \
                --test ffi_interop_tests \
                2>&1 | tee "$artifact_dir/std-ichor-sanitizers.log"

            echo "==> [verify:sanitize] Running compiled .ichor stdlib property tests under ASan+UBSan"
            ICHOR_PROPTEST_PERSIST=0 cargo test -p ichor-proptest \
                2>&1 | tee "$artifact_dir/proptest-ichor-asan.log"

            echo "==> [verify:sanitize] Building C-ABI fuzz replay targets under ASan+UBSan (target=${target})"
            ./fuzz/scripts/build_fuzz.sh --backend=replay --sanitizer=asan+ubsan --target="$target" \
                2>&1 | tee "$artifact_dir/c-abi-build.log"

            if [[ "$target" == "all" ]]; then
                for bin in "$REPO_ROOT"/fuzz/out/replay/asan+ubsan/*; do
                    [[ -x "$bin" ]] || continue
                    local t
                    t="$(basename "$bin")"
                    echo "==> [verify:sanitize] Replaying C-ABI ASan+UBSan target: $t"
                    "$bin" "$REPO_ROOT/fuzz/corpus/$t" "$REPO_ROOT/fuzz/regressions/$t" \
                        2>&1 | tee "$artifact_dir/replay-${t}.log"
                done
            else
                local bin="$REPO_ROOT/fuzz/out/replay/asan+ubsan/$target"
                echo "==> [verify:sanitize] Replaying C-ABI ASan+UBSan target: $target"
                "$bin" "$REPO_ROOT/fuzz/corpus/$target" "$REPO_ROOT/fuzz/regressions/$target" \
                    2>&1 | tee "$artifact_dir/replay-${target}.log"
            fi
            ;;
        miri)
            echo "==> [verify:sanitize] Running Miri over pure-Rust compiler & std crates"
            MIRIFLAGS="${MIRIFLAGS:+${MIRIFLAGS} }-Zmiri-disable-isolation" cargo miri test \
                -p ichor-span \
                -p ichor-lexer \
                -p ichor-parser \
                -p ichor-std \
                2>&1 | tee "$artifact_dir/miri.log"
            ;;
        *)
            echo "error: unknown sanitize mode '$mode' (expected: asan+ubsan, miri)" >&2
            return 2
            ;;
    esac
}

cmd_fuzz_nightly() {
    local backend="libfuzzer"
    local target="fuzz_lexer"
    local duration="300"
    local sanitizer=""
    local artifact_dir=""

    for arg in "$@"; do
        case "$arg" in
            --backend=*) backend="${arg#*=}" ;;
            --target=*) target="${arg#*=}" ;;
            --duration=*) duration="${arg#*=}" ;;
            --sanitizer=*) sanitizer="${arg#*=}" ;;
            --artifact-dir=*) artifact_dir="${arg#*=}" ;;
            *)
                echo "error: unknown fuzz-nightly option '$arg'" >&2
                return 2
                ;;
        esac
    done

    if [[ -z "$sanitizer" ]]; then
        if [[ "$backend" == "afl" ]]; then
            sanitizer="asan"
        else
            sanitizer="asan+ubsan"
        fi
    fi

    if [[ -z "$artifact_dir" ]]; then
        artifact_dir="$REPO_ROOT/artifacts/fuzz-nightly/${backend}/${target}"
    fi

    cd "$REPO_ROOT"
    mkdir -p "$artifact_dir"

    case "$backend" in
        libfuzzer)
            export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=1:abort_on_error=1:symbolize=1}"
            export UBSAN_OPTIONS="${UBSAN_OPTIONS:-print_stacktrace=1:halt_on_error=1}"

            echo "==> [verify:fuzz-nightly] Building libFuzzer target=${target} sanitizer=${sanitizer}"
            CC="${CC:-clang}" ./fuzz/scripts/build_fuzz.sh \
                --backend=libfuzzer \
                --sanitizer="$sanitizer" \
                --target="$target" \
                2>&1 | tee "$artifact_dir/build.log"

            local crash_dir="$REPO_ROOT/fuzz/out/crashes/nightly-qa/libfuzzer/${target}"
            mkdir -p "$crash_dir"

            echo "==> [verify:fuzz-nightly] Running libFuzzer target=${target} for ${duration}s"
            set +e
            "$REPO_ROOT/fuzz/out/libfuzzer/${sanitizer}/${target}" \
                -max_total_time="$duration" \
                -max_len=65536 \
                -artifact_prefix="$crash_dir/" \
                "$REPO_ROOT/fuzz/corpus/${target}" \
                "$REPO_ROOT/fuzz/regressions/${target}" \
                2>&1 | tee "$artifact_dir/fuzzer.log"
            local status=${PIPESTATUS[0]}
            set -e

            if [[ "$status" -ne 0 ]]; then
                echo "==> [verify:fuzz-nightly] Crash detected (exit=${status}); minimizing artifacts into ${artifact_dir}"
                for crash in "$crash_dir"/*; do
                    [[ -f "$crash" ]] || continue
                    local base
                    base="$(basename "$crash")"
                    cp "$crash" "$artifact_dir/$base"
                    "$REPO_ROOT/fuzz/out/libfuzzer/${sanitizer}/${target}" \
                        -minimize_crash=1 \
                        -max_total_time=30 \
                        -exact_artifact_path="$artifact_dir/min_${base}" \
                        "$crash" \
                        2>&1 | tee "$artifact_dir/minimize_${base}.log" || true
                done
            fi
            return "$status"
            ;;
        afl)
            export AFL_SKIP_CPUFREQ=1
            export AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES=1
            export AFL_AUTORESUME=0
            if [[ "$sanitizer" == "asan" || "$sanitizer" == "asan+ubsan" ]]; then
                # shellcheck source=../fuzz/profiles/sanitizers.env
                source "$REPO_ROOT/fuzz/profiles/sanitizers.env"
                ASAN_OPTIONS="$(ichor_afl_asan_options)"
                export ASAN_OPTIONS
            fi

            echo "==> [verify:fuzz-nightly] Building AFL++ target=${target} sanitizer=${sanitizer}"
            ./fuzz/scripts/build_fuzz.sh \
                --backend=afl \
                --sanitizer="$sanitizer" \
                --target="$target" \
                2>&1 | tee "$artifact_dir/build.log"

            local afl_out="$REPO_ROOT/fuzz/out/afl/nightly-qa/${target}"
            mkdir -p "$afl_out"

            echo "==> [verify:fuzz-nightly] Running AFL++ target=${target} for ${duration}s"
            set +e
            afl-fuzz \
                -V "$duration" \
                -i "$REPO_ROOT/fuzz/corpus/${target}" \
                -o "$afl_out" \
                -- "$REPO_ROOT/fuzz/out/afl/${sanitizer}/${target}" \
                2>&1 | tee "$artifact_dir/afl.log"
            local afl_status=${PIPESTATUS[0]}
            set -e

            local crash_count=0
            if [[ -d "$afl_out/default/crashes" ]]; then
                for crash in "$afl_out/default/crashes"/id:*; do
                    [[ -f "$crash" ]] || continue
                    crash_count=$((crash_count + 1))
                    local base
                    base="$(basename "$crash")"
                    cp "$crash" "$artifact_dir/$base"
                    afl-tmin -i "$crash" -o "$artifact_dir/min_${base}" \
                        -- "$REPO_ROOT/fuzz/out/afl/${sanitizer}/${target}" @@ || true
                    if [[ "$sanitizer" == "asan" || "$sanitizer" == "asan+ubsan" ]]; then
                        ASAN_OPTIONS="detect_leaks=0:abort_on_error=1:symbolize=1" \
                            "$REPO_ROOT/fuzz/out/afl/${sanitizer}/${target}" \
                            "$artifact_dir/min_${base}" >"$artifact_dir/trace_${base}.log" 2>&1 || true
                    else
                        "$REPO_ROOT/fuzz/out/afl/${sanitizer}/${target}" \
                            "$artifact_dir/min_${base}" >"$artifact_dir/trace_${base}.log" 2>&1 || true
                    fi
                done
            fi

            if [[ "$crash_count" -gt 0 ]]; then
                echo "error: AFL++ found ${crash_count} crash(es) for ${target}; artifacts saved to ${artifact_dir}" >&2
                return 1
            fi
            return "$afl_status"
            ;;
        *)
            echo "error: unknown fuzz-nightly backend '$backend' (expected: libfuzzer, afl)" >&2
            return 2
            ;;
    esac
}

COMMAND="${1:-help}"
shift || true

case "$COMMAND" in
    build)        cmd_build "$@" ;;
    lint)         cmd_lint "$@" ;;
    test)         cmd_test "$@" ;;
    fuzz-smoke)   cmd_fuzz_smoke "$@" ;;
    sanitize)     cmd_sanitize "$@" ;;
    fuzz-nightly) cmd_fuzz_nightly "$@" ;;
    help|-h|--help)
        usage
        ;;
    *)
        echo "error: unknown command '$COMMAND'" >&2
        usage >&2
        exit 2
        ;;
esac
