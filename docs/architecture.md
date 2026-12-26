# Ichor Compiler Architecture

## Overview

The Ichor compiler is structured as a modular, zero-external-dependency Rust workspace of 10 focused crates. Separating each compiler phase into its own crate enforces strict boundaries, enables parallel Cargo compilation, and keeps the compiler itself fast to build and iterate on.

```text
Source (.ichor)
  │
  ▼
[ichor-lexer]     Single-pass O(N) byte-slice tokenizer
  │
  ▼
[ichor-parser]    LL(1) recursive descent + Pratt expression parser -> ichor-ast
  │
  ▼
[ichor-typeck]    2-pass name resolution, local type inference, parallel fn checking
  │
  ▼
[ichor-borrowck]  Ownership, move tracking, mutability, aliasing XOR mutability, lifetime escape checks
  │
  ▼
[ichor-mir]       Typed CFG Mid-Level IR + deterministic RAII Drop elaboration + constant folding
  │
  ├──▶ [ichor-codegen::x86_64_backend]  Direct x86_64 Linux ELF64 emitter (sub-ms dev compile)
  └──▶ [ichor-codegen::c_backend]       Zero-cost C11 emitter + clang/cc -O3 (peak runtime speed)
```

## Crate Breakdown

| Crate | Responsibility |
| --- | --- |
| `ichor-span` | Byte-offset `Span`, structured `Diagnostic` with error codes and caret-highlighted source rendering. |
| `ichor-lexer` | Zero-backtracking byte-slice lexer supporting keywords, numeric literals (with `_` separators), operators, and comments. |
| `ichor-ast` | Strongly-typed AST nodes (`Program`, `Item`, `FnDef`, `StructDef`, `Block`, `Stmt`, `Expr`, `TypeExpr`). |
| `ichor-parser` | Fast LL(1) + Pratt precedence-climbing parser with error synchronization and compound-assignment desugaring. |
| `ichor-typeck` | Two-pass type checker (signatures first for mutual recursion, then parallel function body checking with local type inference). |
| `ichor-borrowck` | Compile-time memory safety verifier with liveness-aware (NLL-lite) borrow release. |
| `ichor-mir` | Basic-block CFG IR with deterministic RAII `Drop` insertion for `Box<T>` / owning structs and constant folding. |
| `ichor-codegen` | Dual native backends: direct x86\_64 Linux ELF64 machine code emitter and optimizing C11 backend. |
| `ichor-driver` | Pipeline orchestrator, microsecond phase timings (`--timings`), and FNV-1a content-addressed binary cache (`--cache`). |
| `ichor-cli` | User-facing `ichor` CLI (`build`, `run`, `check`). |

## Compile-Time Memory Safety Model

`ichor-borrowck` verifies every function before MIR lowering and rejects unsafe programs with structured error codes:

| Code | Rule Enforced |
| --- | --- |
| `E0301` | Use of moved or conditionally moved value (applies to non-`Copy` types: `Box<T>`, structs, `&mut T`). |
| `E0302` | Mutation of an immutable binding or immutable `Box<T>` contents. |
| `E0303` | Mutable borrow (`&mut x`) of an immutable variable. |
| `E0304` | Assignment through a shared immutable reference (`&T`). |
| `E0305` | Mutable borrow while already borrowed (shared or exclusive), including aliasing call arguments. |
| `E0306` | Shared borrow or read while mutably borrowed. |
| `E0307` | Mutation of a variable while any borrow is active. |
| `E0308` | Moving out of a variable while borrowed. |
| `E0309` | Returning a reference derived from a local variable (dangling reference prevention). |

### Deterministic RAII Drops
During MIR lowering (`ichor-mir`), every live local of type `Box<T>` (or a struct transitively containing `Box<T>`) is tracked per lexical scope:
- Moving a value transfers ownership and clears its drop flag in the original owner.
- Reassigning an owned variable drops the previous value before overwriting.
- Scope exit, early `return`, `break`, and `continue` emit `MirStmt::Drop(local)` in reverse declaration order.

## Dual Native Codegen Strategy

1. **Fast Dev Backend (`--backend=native`)**:
   - Directly encodes x86\_64 machine instructions and writes a static ELF64 header + `PT_LOAD` segment with inline `sys_write` / `sys_exit` runtime helpers.
   - Eliminates external assembler and linker overhead completely, delivering ~0.15–3 ms compile times and >340K LOC/s throughput.
2. **Optimizing Release Backend (`--backend=c`)**:
   - Emits strict C11 with `restrict` qualifiers on `&mut T` parameters (guaranteed sound by `ichor-borrowck`'s aliasing XOR mutability check!), value-wrapped fixed arrays, and zero-overhead struct layouts.
   - Delegates register allocation, inlining, and SIMD auto-vectorization to `clang -O3` / `gcc -O3`, achieving C/Rust-level runtime speed.

## Memory Layout & IR Aliasing Contract

See [docs/layout-and-ir-aliasing.md](layout-and-ir-aliasing.md) for the normative specification of Ichor's default ABI-free struct layout, niche packing, `@repr(C)` / `@repr(packed)` / `@align(N)` / `@layout(SoA)` attributes, compile-time layout intrinsics (`size_of`, `align_of`, `offset_of`), `--emit=layout`, full monomorphization, zero-cost iterator lowering, and Ownership-to-LLVM IR aliasing metadata (`noalias`, `dereferenceable`, `nonnull`, `noundef`).

## Roadmap Toward Next Milestones

- Register allocator + SSA optimizations (GVN, LICM, inlining) in the direct x86\_64 backend to combine sub-millisecond compilation with `-O3`-class runtime speed.
- Generics, traits/interfaces, algebraic enums & pattern matching, and module/package system.
- Fine-grained query-based incremental compilation (per-function MIR/object caching).
- Expanded benchmark comparisons against `anomalyco/blood` and `rustc`.
