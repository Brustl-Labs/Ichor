# Self-Hosting Architecture & Pragmatic Native/Platform Interop

Ichor uses a **Blood-inspired staged self-hosting compiler architecture** paired with a **pragmatic C ABI / native platform interop layer** so both the self-hosted `.ichor` compiler and user `.ichor` programs can call host OS/platform APIs cleanly without waiting for full pure-Ichor kernel coverage.

## Ecosystem Layout

```text
Ichor/
├── crates/                 # Stage 0 Rust seed compiler (ichor-lexer..ichor-cli)
├── compiler/               # Self-hosted Ichor compiler written in `.ichor` (`ichorc`)
│   ├── buf.ichor           # Growable ByteBuf / I64Buf arena utilities
│   ├── lexer.ichor         # Single-pass `.ichor` lexer (incl. `needs`, `provide`, `race`, `verify`, `effect`, `pub`)
│   ├── ast.ichor           # Arena-allocated AST definitions (incl. `@derive`, effects, `race`, `verify`)
│   ├── parser.ichor        # Recursive-descent `.ichor` parser
│   ├── loader.ichor        # Multi-file `.ichor` module & `import` resolver + content hashing
│   ├── sema.ichor          # Type, effect (`E0701`), `@derive` (`E0209`), & `unsafe` (`E0403`) checker
│   ├── borrowck.ichor      # Ownership & borrow checker (`E0301`–`E0306`, `@derive(Copy)`, `race` safety)
│   ├── incremental.ichor   # Content/dependency fingerprinting, disk cache, & `affected-tests` selection
│   ├── codegen_c.ichor     # Deterministic ISO C11 codegen + host C compiler driver
│   ├── codegen_elf.ichor   # Direct Linux x86_64 ELF64 native executable emitter (`--backend=native` / `--emit=elf`)
│   ├── codegen_wasm.ichor  # Direct WebAssembly 1.0 `.wasm` binary emitter (`--backend=wasm` / `--emit=wasm`)
│   ├── main.ichor          # `ichorc` CLI driver (`build`, `check`, `affected-tests`, `version`, `help`)
│   └── examples/
│       └── ffi_platform.ichor # Runnable native C ABI & platform interop example
├── runtime/                # Pragmatic C11/POSIX host runtime bridge (single source of truth)
│   ├── ichor_rt.h          # Stable `ichor_rt_*` C ABI header
│   └── ichor_rt.c          # Portable POSIX implementation (args, env, fs, stdio, proc, mem)
├── std/                    # `.ichor` standard & platform interop library
│   ├── sys/ffi.ichor       # `extern "C"` declarations for `ichor_rt_*` + C-string helpers
│   ├── mem.ichor           # Raw memory & byte-buffer interop
│   ├── io/stdio.ichor      # stdout / stderr I/O
│   ├── fs/file.ichor       # High-level file read/write/exists/remove
│   ├── env.ichor           # CLI arguments, environment variables, and cwd
│   ├── process.ichor       # Process exit, PID, and native command execution
│   └── ...                 # Existing collections, bytes, mmap, io_uring/poll, sync, tasks
└── scripts/bootstrap.sh    # Reproducible Stage 0 -> Stage 1 -> Stage 2 fixed-point bootstrap
```

## Staged Bootstrap Pipeline (Stage 0 -> Stage 1 -> Stage 2)

```text
  Stage 0 (Rust seed: `ichor`)
        │
        │  ichor build compiler/main.ichor -o target/bootstrap/stage1/ichorc
        ▼
  Stage 1 (Self-hosted `.ichor` compiler compiled by Stage 0)
        │
        │  stage1/ichorc build compiler/main.ichor -o target/bootstrap/stage2/ichorc
        ▼
  Stage 2 (Self-hosted `.ichor` compiler self-compiled by Stage 1)
        │
        │  Fixed-point verification:
        │    sha256(stage1 --emit=c compiler/main.ichor)
        │ == sha256(stage2 --emit=c compiler/main.ichor)
        ▼
  Verified Deterministic Self-Hosting Fixed Point
```

### Running the Bootstrap Locally

```bash
# Via Makefile
make bootstrap

# Or directly
./scripts/bootstrap.sh
```

The bootstrap script:
1. Locates or builds the Stage 0 Rust seed (`target/release/ichor`).
2. Compiles `compiler/main.ichor` with Stage 0 into `target/bootstrap/stage1/ichorc`.
3. Self-compiles `compiler/main.ichor` with Stage 1 into `target/bootstrap/stage2/ichorc`.
4. Verifies **bit-for-bit identical** C11 emission (`stage1_self.c == stage2_self.c`) via SHA-256 and `cmp`.
5. Compiles and runs `examples/hello.ichor`, `examples/ownership.ichor`, and `compiler/examples/ffi_platform.ichor` with both Stage 1 and Stage 2.

## Native & Platform API Interop Boundary

1. **Direct C ABI FFI (`extern "C"`)**:
   - Any `.ichor` module can declare external C symbols using `extern "C" fn name(...) -> Ret;` or `extern "C" { ... }`.
   - String literals (`"..."`) evaluate to NUL-terminated `*const u8` pointers for zero-allocation C FFI calls.
   - Calling any `extern "C"` function outside an `unsafe { ... }` block or `unsafe fn` is rejected with `E0403` in both Stage 0 and Stage 1/Stage 2.
2. **Host Runtime Bridge (`runtime/ichor_rt.c`)**:
   - Exposes a minimal, portable C11/POSIX surface (`ichor_rt_*`) for memory, CLI `argc`/`argv`, `getenv`/`getcwd`, POSIX file I/O, stdio, process `exit`/`getpid`, and subprocess execution.
   - Wrapped in safe, modular `.ichor` APIs under `std/sys/ffi.ichor`, `std/mem.ichor`, `std/io/stdio.ichor`, `std/fs/file.ichor`, `std/env.ichor`, and `std/process.ichor`.
   - Automatically embedded when `ichor_rt_*` symbols are referenced, so binaries produced by Stage 0, Stage 1, and Stage 2 are completely standalone.
3. **Mandatory `.ichor` Extension**:
   - Both Stage 0 (`ichor`) and the self-hosted compiler (`ichorc`) enforce `.ichor` as the mandatory source file extension across entry files and imported modules.
