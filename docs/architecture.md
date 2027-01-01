# Ichor Compiler Architecture

## Overview

The Ichor compiler and tooling ecosystem is structured as a modular **18-crate Rust workspace** (17 crates under `crates/` plus `benchmarks/runner`, with `fuzz` and `editors/zed` excluded in `Cargo.toml`) with a focused external dependency footprint. Separating each compiler phase and developer tool into its own crate enforces strict boundaries, enables parallel Cargo compilation, and keeps the compiler fast to build and iterate on.

```text
Source (.ichor) + ichor.toml ([ichor-manifest])
  │
  ▼
[ichor-lexer]     Single-pass O(N) byte-slice tokenizer
  │
  ▼
[ichor-parser]    LL(1) recursive descent + Pratt expression parser -> ichor-ast
  │
  ▼
[ichor-typeck]    2-pass name resolution, local type inference, parallel fn checking
  │               (memoized via [ichor-query] incremental frontend)
  ▼
[ichor-borrowck]  Ownership, move tracking, mutability, aliasing XOR mutability, lifetime escape checks
  │
  ▼
[ichor-mir]       Typed CFG Mid-Level IR + deterministic RAII Drop elaboration + constant folding
  │
  ▼
[ichor-codegen]   4 native backends (dispatched via --backend=auto|native|cranelift|llvm|c):
  ├──▶ x86_64_backend     (--backend=native)    Direct x86_64 Linux ELF64 emitter (sub-ms dev compile)
  ├──▶ cranelift_backend  (--backend=cranelift) Pure-Rust Cranelift 0.116 object emitter + linker (fast dev)
  ├──▶ llvm_backend       (--backend=llvm)      Textual LLVM 18 IR + clang -O3 / ThinLTO / PGO (release)
  └──▶ c_backend          (--backend=c)         Zero-cost C11 emitter + clang/cc (portable, FFI/runtime, sanitizers)
```

## Crate Breakdown

The root `Cargo.toml` defines 18 workspace members:

| Crate | Path | Responsibility | Direct External Dependencies |
| --- | --- | --- | --- |
| `ichor-span` | `crates/ichor-span` | Byte-offset `Span`, diagnostic registry (`E0xxx`/`W0xxx`), fix suggestions, and caret/JSON/SARIF rendering. | `serde`, `serde_json` |
| `ichor-lexer` | `crates/ichor-lexer` | Zero-backtracking byte-slice lexer supporting keywords, numeric literals (with `_` separators), strings, operators, and comments. | None (workspace-only) |
| `ichor-ast` | `crates/ichor-ast` | Strongly-typed AST nodes (`Program`, `Item`, `FnDef`, `StructDef`, `Block`, `Stmt`, `Expr`, `TypeExpr`). | None (workspace-only) |
| `ichor-parser` | `crates/ichor-parser` | Fast LL(1) + Pratt precedence-climbing parser with error synchronization and compound-assignment desugaring. | None (workspace-only) |
| `ichor-typeck` | `crates/ichor-typeck` | Two-pass type checker (signatures first for mutual recursion, then parallel function body checking with local type inference). | None (workspace-only) |
| `ichor-borrowck` | `crates/ichor-borrowck` | Compile-time memory safety verifier with lifetime-free ownership, aliasing XOR mutability, and liveness-aware borrow release. | None (workspace-only) |
| `ichor-mir` | `crates/ichor-mir` | Basic-block CFG IR with deterministic RAII `Drop` insertion for `Box<T>` / owning structs, layout computation, and constant folding. | None (workspace-only) |
| `ichor-codegen` | `crates/ichor-codegen` | Four native backends (`native`, `cranelift`, `llvm`, `c`), `auto` backend routing, parallel multi-CGU emission, and fast linker discovery. | `cranelift-{codegen,frontend,module,object,native}` `0.116` |
| `ichor-manifest` | `crates/ichor-manifest` | `ichor.toml` / `ichor.lock` parsing, SemVer resolution, default-deny capability checks, registry/archive operations, and toolchain management. | `flate2`, `tar` |
| `ichor-query` | `crates/ichor-query` | Demand-driven incremental frontend query engine with 128-bit structural fingerprinting and on-disk signature caching. | None (workspace-only) |
| `ichor-driver` | `crates/ichor-driver` | End-to-end pipeline orchestrator, microsecond phase timings (`--timings`), FNV-1a binary cache (`--cache`), scaffolding, guides, and test runner. | None (`serde_json` dev-only) |
| `ichor-fmt` | `crates/ichor-fmt` | Lossless CST-based `.ichor` formatter with trivia preservation, config discovery, and unified diffs. | `serde`, `serde_json` |
| `ichor-lint` | `crates/ichor-lint` | Static analysis linter with configurable rule groups, validated auto-fixes, caching, and JSON output. | `serde`, `serde_json` |
| `ichor-lsp` | `crates/ichor-lsp` | LSP 3.17 language server over stdio backed by the incremental analysis database. | `serde`, `serde_json` |
| `ichor-cli` | `crates/ichor-cli` | User-facing `ichor` CLI (`new`, `guide`, `map`, `show`, `build`, `run`, `check`, `test`, `bench`, `doc`, `fmt`, `lint`, `pkg`, `toolchain`, `audit`, `lsp`). | None (`serde_json` dev-only) |
| `ichor-std` | `crates/ichor-std` | Internal host-side Rust reference oracle for `ichor-proptest`, Miri, and differential fuzzing (the authoritative Ichor standard library lives in `std/*.ichor`). | **None (zero dependencies)** |
| `ichor-proptest` | `crates/ichor-proptest` | In-house host-language property-based testing harness, generators, shrinking engine, and deterministic seed persistence. | None (workspace-only) |
| `ichor-bench-runner` | `benchmarks/runner` | Self-contained Rust runtime benchmark runner with JSON reports and CI regression gating for Ichor vs Rust and Blood. | **None (zero dependencies)** |

## Compile-Time Memory Safety Model

Ichor uses a **lifetime-free ownership model** with `view T` / `mut view T` borrows, deterministic signature-local origin inference, and lexical/arena scope-escape checks. See [docs/ownership-spec.md](ownership-spec.md) for the normative 16-rule specification and [.github/SECURITY.md](../.github/SECURITY.md) for the soundness register and pre-alpha gap tracker.

`ichor-borrowck` verifies every function in linear time (parallelized across CPU cores via `std::thread::scope`) before MIR lowering and rejects unsafe programs with structured error codes:

| Code | Rule Enforced |
| --- | --- |
| `E0301` | Use or borrow of moved or conditionally/loop-moved value (applies to non-`Copy` types: `Box<T>`, structs, `mut view T`). |
| `E0302` | Mutation of an immutable binding or immutable `Box<T>` contents. |
| `E0303` | Exclusive mutable borrow (`mut view T` / `&mut x`) of an immutable variable. |
| `E0304` | Assignment through a shared immutable view (`view T` / `&T`). |
| `E0305` | Exclusive mutable borrow while already borrowed (shared or exclusive), including aliasing call arguments, moved views, and arena resets. |
| `E0306` | Shared borrow or read while mutably borrowed or reborrowed. |
| `E0307` | Mutation of a variable while any view/borrow is active. |
| `E0308` | Moving out of a variable or arena while borrowed. |
| `E0309` | Returning a view derived from a local variable (direct, indirect, branch-merged, reborrowed, or call-propagated). |
| `E0310` | View escaping its owning lexical scope into an outer-scope binding. |
| `E0311` | View derived from an arena escaping its owning arena scope or function. |
| `E0313` | Moving a non-`Copy` value or field out of a borrowed `view T` / `mut view T`. |

### Deterministic RAII Drops
During MIR lowering (`ichor-mir`), every live local of type `Box<T>` (or a struct transitively containing `Box<T>`) is tracked per lexical scope:
- Moving a value transfers ownership and clears its drop flag in the original owner.
- Reassigning an owned variable drops the previous value before overwriting.
- Scope exit, early `return`, `break`, and `continue` emit `MirStmt::Drop(local)` in reverse declaration order.

## Four-Backend Codegen Architecture

`ichor-codegen` implements four native codegen backends selectable via `--backend=auto|native|cranelift|llvm|c` (and profile flags `--dev` / `--release`):

| Backend | CLI Flag | Implementation | Target / Platform Constraints | Primary Role |
| --- | --- | --- | --- | --- |
| **Native ELF64** | `--backend=native` | `x86_64_backend.rs` | **`x86_64` Linux only** (`cfg!(all(target_arch = "x86_64", target_os = "linux"))`; fails with `E0400` elsewhere) | Sub-millisecond dev compiles without external assembler/linker |
| **Cranelift** | `--backend=cranelift` | `cranelift_backend.rs` | Host ISA via `cranelift-native` (`0.116`) & ISA default calling convention (Linux/macOS `x86_64` & `aarch64`) | Fast in-memory dev object codegen with full scalar/aggregate/float support |
| **LLVM 18 IR** | `--backend=llvm` | `llvm_backend.rs` | Textual LLVM 18 IR with host-matched target triple/datalayout (`x86_64`/`aarch64` Linux & macOS) compiled via host `clang` | Peak-performance release builds (`-O3`, SIMD, ThinLTO, PGO) |
| **Optimizing C11** | `--backend=c` | `c_backend.rs` | Portable C11 compiled via host `clang` or `cc` (Linux/macOS `x86_64` & `aarch64`) | Optimizing C11 codegen, C/POSIX runtime intrinsics, FFI, and sanitizers |

### Automatic Backend Selection (`--backend=auto`)

By default, `ichor build` and `ichor run` use `--dev` (`--backend=auto`, `-O0`), `ichor test --dev` uses `--backend=cranelift`, and `--release` selects `--backend=llvm` at `-O3`. When `--backend=auto` is active (`crates/ichor-codegen/src/lib.rs`), `compile_to_executable` resolves the backend in this order:

1. **Sanitizers enabled** (`--sanitizer=asan|ubsan|asan+ubsan|tsan`) → **`C`**.
2. **LLVM-specific features or `-O3`** (`Simd<T, N>`, function multiversioning, `cpu_has_*` intrinsics, `-C target-cpu` / `-C target-feature`, or `opt_level >= 3`) → **`Llvm`**.
3. **C runtime intrinsics or FFI types** (`extern` functions, `static` items, raw pointers, `str`, function pointers, lock guards, indirect calls, or `mem_*` / `sys_*` / `sync_*` / `task_rt_*` / `rt_*` / `str_*` / `print_str` / `println_str` calls) → **`C`**.
4. **Dev builds (`opt_level == 0`)**: **`Native`** if no external linker flags (`-l`, `-L`, `--link-arg`) are passed and `x86_64_backend::supports_program(mir)` returns `true`; otherwise **`Cranelift`**.
5. **Other optimization levels (`-O1`, `-O2`)** → **`C`**.

### Backend Details

1. **Direct `x86_64` Linux ELF64 Backend (`--backend=native`, `x86_64_backend.rs`)**:
   - Directly encodes `x86_64` machine instructions and writes a static ELF64 executable (`PT_LOAD` segment with inline `sys_write` / `sys_exit` runtime helpers) with zero external assembler or linker invocations, delivering ~0.15–3 ms compile times and >320K LOC/s throughput. Also supports cached relocatable `NativeModuleArtifact` blobs for incremental builds and relocatable `ET_REL` output when `eco_*` intrinsics are used.
   - **Platform & feature constraints**: Restricted to `x86_64` Linux (`cfg!(all(target_arch = "x86_64", target_os = "linux"))`). Explicitly requesting `--backend=native` with sanitizers or external link flags (`-l`/`-L`/`--link-arg`) returns `E0405`; programs using unsupported MIR features (such as floating-point types, `statics`, `extern` functions, SIMD, indirect calls, multiversioning, or by-value aggregates larger than 8 bytes / sizes other than 1, 4, or 8 bytes) fail with `E0410` (or transparently fall back to Cranelift under `--backend=auto`).

2. **Pure-Rust Cranelift Dev Backend (`--backend=cranelift`, `cranelift_backend.rs`)**:
   - Uses Cranelift `0.116` (`cranelift-codegen`, `cranelift-frontend`, `cranelift-module`, `cranelift-object`, `cranelift-native`) to lower MIR to native object files in memory without LLVM build dependencies, then links with the resolved fast linker (`mold`, `lld`, `ld.gold`, or `ld.bfd`) and a small C runtime shim. Supports `--emit=clif`.
   - Handles full dev-mode language constructs (`Box<T>`, structs, enums, arrays, floats, RAII drops) in ~40ms. Automatically routes to `Backend::C` if sanitizers are enabled or if the program uses C runtime intrinsics.

3. **Textual LLVM 18 IR Release Backend (`--backend=llvm`, `llvm_backend.rs`)**:
   - Emits opaque-pointer textual LLVM 18 IR (`x86_64-pc-linux-gnu` target triple/datalayout) annotated with ownership-derived aliasing metadata (`noalias`, `noundef`, `dereferenceable`, `inbounds`), native vector IR for `Simd<T, N>`, `!llvm.loop` vectorization metadata, and optional startup CPUID multiversioning. Supports parallel multi-CGU emission (`cgu.rs`), ThinLTO (`--lto=thin`), PGO (`--pgo-generate` / `--pgo-use`), and `--emit=llvm-ir`.
   - Compiles and links via host `clang` (`-O3 -march=native` in `--release`). Routes to `Backend::C` when sanitizer instrumentation is enabled.

4. **Optimizing C11 Backend (`--backend=c`, `c_backend.rs`)**:
   - Emits strict, portable C11 with `restrict` qualifiers on `&mut T` parameters (guaranteed sound by `ichor-borrowck`'s aliasing XOR mutability check), value-wrapped fixed arrays, and zero-overhead struct layouts, compiled via host `clang` or `cc`. Supports parallel multi-CGU emission, external FFI link options (`-L`, `-l`, `--link-arg`), and `--emit=c`.
   - Serves as the runtime-complete backend for C/POSIX FFI (`extern`, `static`, raw pointers, function pointers), `mem_*` / `sys_*` / `sync_*` / `task_rt_*` / `str_*` intrinsics, and sanitizer profiles (`asan`, `ubsan`, `asan+ubsan`, `tsan`).

## Memory Layout & IR Aliasing Contract

See [docs/layout-and-ir-aliasing.md](layout-and-ir-aliasing.md) for the normative specification of Ichor's default ABI-free struct layout, niche packing, `@repr(C)` / `@repr(packed)` / `@align(N)` / `@layout(SoA)` attributes, compile-time layout intrinsics (`size_of`, `align_of`, `offset_of`), `--emit=layout`, full monomorphization, zero-cost iterator lowering, and Ownership-to-LLVM IR aliasing metadata (`noalias`, `dereferenceable`, `nonnull`, `noundef`).

## Roadmap Toward Next Milestones

- Register allocator + SSA optimizations (GVN, LICM, inlining) in the direct x86\_64 backend to combine sub-millisecond compilation with `-O3`-class runtime speed.
- Generics, traits/interfaces, algebraic enums & pattern matching, and module/package system.
- Fine-grained query-based incremental compilation (per-function MIR/object caching).
- Expanded benchmark comparisons against `anomalyco/blood` and `rustc`.
