# Ichor Fuzzing Suite (libFuzzer + AFL++ + Grammar Mutators)

This directory contains the dual-backend fuzzing and sanitizer verification suite for the Ichor compiler (`ichor-lexer`, `ichor-parser`, `ichor-typeck`, `ichor-borrowck`, `ichor-mir`, `ichor-codegen`) and core standard library (`ichor-std`).

## Architecture

- **Single Target Definition (`fuzz/src/targets/`)**: Every target implements `ichor_fuzz::FuzzTarget` once and is exported as a C ABI symbol (`ichor_fuzz_target_<name>`) in `libichor_fuzz.a`.
- **Shared Drivers (`fuzz/drivers/`)**:
  - `libfuzzer_driver.c`: Links with `clang -fsanitize=fuzzer,...`, providing `LLVMFuzzerTestOneInput` and (for grammar targets) `LLVMFuzzerCustomMutator`.
  - `afl_driver.c`: Links with `afl-clang-fast`, supporting AFL++ persistent mode (`__AFL_LOOP(10000)`) and file/`stdin` execution.
  - `replay_driver.c`: Links with any C compiler (`clang`/`gcc`) under ASan/UBSan/MSan to deterministically replay corpora through the exact same C ABI symbol.
- **Structure-Aware `.ichor` Grammar Mutator (`fuzz/src/mutator/`)**: Generates syntactically valid `.ichor` source files, token streams, and ASTs (with bounded recursion and array lengths) to reach `ichor-typeck`, `ichor-borrowck`, `ichor-mir`, and both codegen backends (`c_backend` and `x86_64_backend::emit_elf64_bytes`) completely in-process.
- **Corpora (`fuzz/corpus/` and `fuzz/regressions/`)**: Version-controlled per-target seed and minimized crash-regression corpora.
- **Sanitizer Profiles (`fuzz/profiles/sanitizers.env`)**: Supports `asan`, `ubsan`, `asan+ubsan`, `msan`, and `none`.

## Targets

| Target | Kind | Coverage |
| --- | --- | --- |
| `fuzz_lexer` | Raw bytes | `ichor-lexer` tokenization + diagnostic rendering |
| `fuzz_parser` | Raw bytes | `ichor-lexer` + `ichor-parser` + diagnostic rendering |
| `fuzz_std_utf8` | Raw bytes | `ichor-std::utf8` (differential check vs `std::str::from_utf8`) |
| `fuzz_std_numeric` | Raw bytes | `ichor-std::num` (`i64`, radix, `u64`, `f64` parsers + round-trip) |
| `fuzz_std_format` | Raw bytes | `ichor-std::fmt` template & numeric formatting with output cap |
| `fuzz_std_collections` | Raw bytes | `ichor-std::collections` (`IchorVec`, `IchorRingBuf`, `IchorMap` vs `std`) |
| `fuzz_typeck_grammar` | Structure-aware | `.ichor` grammar mutator -> `lex` -> `parse` -> `ichor-typeck` |
| `fuzz_borrowck_grammar` | Structure-aware | `.ichor` ownership/borrow stress -> `ichor-borrowck` (`E0301`-`E0309`) |
| `fuzz_codegen_grammar` | Structure-aware | Full in-process pipeline -> `ichor-mir` -> C11 + x86_64 ELF64 emitters |

## Quick Start

### 1. Replay All Seed & Regression Corpora (Under ASan)
```bash
./fuzz/scripts/run_fuzz.sh replay --sanitizer=asan
```

### 2. Run libFuzzer Locally
```bash
./fuzz/scripts/run_fuzz.sh libfuzzer --target=fuzz_borrowck_grammar --time=60 --sanitizer=asan+ubsan
```

### 3. Run AFL++ Locally
```bash
./fuzz/scripts/run_fuzz.sh afl --target=fuzz_parser --time=60 --sanitizer=asan
```

### 4. Triage, Minimize, and Commit a Regression
1. Download the crash artifact from the nightly GitHub Actions run (or reproduce locally).
2. Minimize the crashing input:
   ```bash
   ./fuzz/scripts/run_fuzz.sh minimize --backend=libfuzzer --target=<target> --crash=/path/to/crash
   ```
3. Copy the minimized file into `fuzz/regressions/<target>/` and verify it fails before your fix and passes after:
   ```bash
   ./fuzz/scripts/run_fuzz.sh replay --target=<target> --sanitizer=asan+ubsan
   ```

## Adding a New Target

1. Add a new module under `fuzz/src/targets/<name>.rs` implementing `FuzzTarget`.
2. Register it in `ALL_TARGETS` and add `export_c_target!` in `fuzz/src/lib.rs`.
3. Add its name to `ALL_TARGETS` in `fuzz/scripts/build_fuzz.sh`.
4. Add initial seeds under `fuzz/corpus/<name>/` and create `fuzz/regressions/<name>/.gitkeep`.
   Both libFuzzer, AFL++, PR corpus replay, and nightly CI will pick it up automatically.
