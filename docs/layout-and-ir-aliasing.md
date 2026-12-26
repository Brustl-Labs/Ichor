# Ichor Memory Layout, Monomorphization, and LLVM IR Aliasing Specification

**Status:** Normative Specification (v0.1)  
**Applies to:** `ichor-parser`, `ichor-typeck`, `ichor-borrowck`, `ichor-mir`, `ichor-codegen`, and `.ichor` source modules.

---

## 1. Scope and Design Contract

Ichor is engineered to outperform Rust and `anomalyco/blood` on runtime speed through cache-friendly memory representation, zero-cost abstractions, and aggressive LLVM vectorization. This specification establishes the **normative, deterministic contract** governing:

1. **Default ABI-free layout** with automatic field reordering and niche packing for structs and tagged unions.
2. **Opt-in layout attributes**: `@repr(C)`, `@repr(packed)`, `@align(N)`, and `@layout(SoA)`.
3. **Compile-time layout intrinsics** (`size_of`, `align_of`, `offset_of`) and the `--emit=layout` inspection flag.
4. **Full monomorphization** for generics by default and **zero-cost iterator/closure lowering**.
5. **Strict Ownership-to-LLVM IR aliasing emission** (`noalias`, `dereferenceable`, `nonnull`, `noundef`).
6. **Conformance test plan** backed by executable `.ichor` fixtures.

### Determinism Guarantee
For a fixed compiler version and target architecture (e.g., `x86_64-pc-linux-gnu`), the layout algorithm is **strictly deterministic**. Identical `.ichor` type definitions MUST always produce identical field offsets, total sizes, alignments, and padding counts across all native backends (LLVM, Cranelift, and C11).

### Explicit Scope Guardrail
**Automatic interprocedural heap-to-stack escape promotion** is explicitly **out of scope** for this specification and remains a separate optimization pass.

---

## 2. Default ABI-Free Struct Layout (`@repr(ichor)`)

By default, every `.ichor` `struct` without an explicit `@repr(C)` or `@repr(packed)` attribute uses **ABI-free layout** (`ReprKind::Ichor`). The compiler has full freedom to reorder fields to eliminate avoidable internal padding.

### 2.1 Normative Field-Reordering Algorithm

Given a `struct S` with declared fields $f_0, f_1, \dots, f_{k-1}$:

1. Compute each field's natural `(size, align)` via fixed-point iteration (to handle nested value-embedded structs).
2. Sort fields deterministically by the total order key:
   - Primary: `align` **descending** (largest alignment first)
   - Secondary: `size` **descending** (largest footprint first among equal alignments)
   - Tertiary: original declaration index `decl_index` **ascending** (deterministic tie-breaker)
3. Place each field sequentially at `offset = align_up(cursor, field.align)`, advancing `cursor = offset + field.size`.
4. Compute `struct_align = max(max_field_align, explicit_align.unwrap_or(1))`.
5. Compute `total_size = align_up(cursor, struct_align).max(align_up(1, struct_align))`.
6. Compute `padding_bytes = total_size - sum(field.size)`.

### 2.2 Concrete `.ichor` Example & Byte-Level Layout Diagram

Consider a hot simulation record declared in intuitive logical order (poor C alignment order) in a `.ichor` module:

```ichor
// Default ABI-free layout: compiler reorders fields automatically.
struct HotRecord {
    active: bool,    // size 1, align 1
    timestamp: i64,  // size 8, align 8
    flags: bool,     // size 1, align 1
    version: i32,    // size 4, align 4
}

// Explicit C ABI layout: declaration order preserved.
@repr(C)
struct CRecord {
    active: bool,    // size 1, align 1
    timestamp: i64,  // size 8, align 8
    flags: bool,     // size 1, align 1
    version: i32,    // size 4, align 4
}
```

#### Byte-Level Layout Comparison (`x86_64-pc-linux-gnu`)

**`CRecord` (`@repr(C)`) — 24 bytes, align 8, 10 bytes wasted as padding (41.7% overhead):**
```text
Byte:   0    1    2    3    4    5    6    7    8    9   10   11   12   13   14   15
      +----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+
      |act |          7B padding              |             timestamp (i64)           |
      +----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+

Byte:  16   17   18   19   20   21   22   23
      +----+----+----+----+----+----+----+----+
      |flg |  3B pad |      version (i32)     |
      +----+----+----+----+----+----+----+----+
```

**`HotRecord` (Default ABI-free) — 16 bytes, align 8, only 2 bytes tail padding (33.3% smaller):**
```text
Byte:   0    1    2    3    4    5    6    7    8    9   10   11   12   13   14   15
      +----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+
      |             timestamp (i64)           |      version (i32)     |act |flg |2B p|
      +----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+----+
       offset 0                                offset 8                 +12  +13  +14..15
```

---

## 3. Niche Optimization for Enums & Tagged Unions

For algebraic enums and tagged unions without `@repr(C)`, the layout engine MUST exploit **niches** — bit patterns that are invalid for a payload type — to store the enum discriminant inside the payload's unused bit space rather than allocating a separate tag byte and alignment padding.

### 3.1 Valid Niche Sources

| Type | Valid Bit Patterns | Niche Bit Patterns |
| --- | --- | --- |
| `&T`, `&mut T`, `Box<T>` | Non-null aligned addresses | `0x0000_0000_0000_0000` (null pointer) |
| `bool` | `0x00` (`false`), `0x01` (`true`) | `0x02..=0xFF` (254 unused values) |
| `NonZeroU64` / `NonZeroI64` | `1..=u64::MAX` | `0` |
| Nested `enum` with $k < 2^b$ variants | `0..k` | `k..2^b` |

### 3.2 Concrete `.ichor` Syntax & Byte-Level Diagrams

```ichor
// Example 1: Non-null pointer niche (Option<Box<i64>> / Option<&T>)
enum OptionBox {
    Some(Box<i64>),
    None,
}

// Example 2: Boolean niche (Option<bool>)
enum OptionBool {
    Some(bool),
    None,
}

// Example 3: Multi-variant tagged union with niche packing
enum NodeState {
    Active(Box<HotRecord>),
    Pending,
    Retired,
}
```

#### Byte-Level Layout Diagrams (With Niche Optimization)

**`OptionBox` — 8 bytes (instead of 16 bytes), align 8, 0 tag overhead:**
```text
Byte:   0    1    2    3    4    5    6    7
      +----+----+----+----+----+----+----+----+
Some: |         non-null ptr to i64           |   (payload != 0x0)
      +----+----+----+----+----+----+----+----+
None: | 00   00   00   00   00   00   00   00 |   (niche: null bit pattern)
      +----+----+----+----+----+----+----+----+
```

**`OptionBool` — 1 byte (instead of 2 bytes), align 1:**
```text
Byte:   0
      +----+
Some(false): | 0x00 |
Some(true):  | 0x01 |
None:        | 0x02 |   (niche value inside bool's invalid range 0x02..=0xFF)
      +----+
```

**`NodeState` (when pointer alignment $\ge 2$) — 8 bytes using low-bit/null niches or 16 bytes with inline tag:**
- When a single data-carrying variant has a niche with $\ge (N-1)$ unused states (such as `bool` with 254 niches, or non-zero/aligned pointer niches), all unit variants pack directly into the niche values.
- When multiple variants carry payloads, the compiler selects the smallest integer discriminant width (`u8` for $\le 256$ variants) and places it in any available padding/niche slot of the largest payload variant.

---

## 4. Opt-in Layout Attributes

Ichor supports four layout attributes attached directly to `struct` (and future `enum`) declarations using the `@attr(arg)` syntax:

| Attribute | Meaning |
| --- | --- |
| `@repr(C)` | Disables field reordering; enforces C ABI declaration order and alignment rules for FFI. |
| `@repr(packed)` | Disables field reordering and internal padding; sets effective field alignment to `1`. Emits unaligned loads/stores (`align 1` in LLVM IR). |
| `@align(N)` | Raises the type's minimum alignment to `N` (must be a positive power of two) and rounds total size up to a multiple of `N`. Ideal for 64-byte cache-line isolation (`@align(64)`). |
| `@layout(SoA)` | Transforms collections of the record into **Structure of Arrays** (contiguous parallel column buffers) for cache-line density and SIMD auto-vectorization. |

### 4.1 Cache-Line Alignment (`@align(64)`)

```ichor
@align(64)
struct CacheLineCounter {
    count: i64,
    epoch: i64,
}
// size_of(CacheLineCounter) == 64, align_of(CacheLineCounter) == 64
// LLVM IR: %struct.CacheLineCounter = type { i64, i64, [48 x i8] }
```

### 4.2 Unaligned Packed Storage (`@repr(packed)`)

```ichor
@repr(packed)
struct WireHeader {
    version: bool,  // offset 0, size 1
    length: i64,    // offset 1, size 8 (unaligned!)
    crc: i32,       // offset 9, size 4 (unaligned!)
}
// size_of(WireHeader) == 13, align_of(WireHeader) == 1
// LLVM IR: %struct.WireHeader = type <{ i8, i64, i32 }>
// Field loads/stores MUST emit `align 1` to avoid alignment UB.
```

### 4.3 Structure of Arrays (`@layout(SoA)`)

```ichor
@layout(SoA)
@align(64)
struct Particle {
    px: f64,
    py: f64,
    vx: f64,
    vy: f64,
    mass: f64,
}
```

#### AoS vs. `@layout(SoA)` Cache-Line Diagram (4 Particles, `f64` = 8B each)

**Traditional AoS (`[Particle; 4]`) — updating `px += vx` loads unused `py`, `vy`, `mass` into L1 cache (40% bandwidth waste, non-contiguous loads requiring gathers):**
```text
Cache Line 0 (64B):
+--------+--------+--------+--------+--------+--------+--------+--------+
| p0.px  | p0.py  | p0.vx  | p0.vy  |p0.mass | p1.px  | p1.py  | p1.vx  |
+--------+--------+--------+--------+--------+--------+--------+--------+
```

**`@layout(SoA)` + `@align(64)` — contiguous 64-byte-aligned column slices (`px[]`, `vx[]`) enable unit-stride AVX2/AVX-512 `vmovapd` + `vfmadd231pd` with 100% cache-line utilization:**
```text
Column px (align 64): +--------+--------+--------+--------+ ...
                      | p0.px  | p1.px  | p2.px  | p3.px  |  <- 1x 256-bit AVX2 load
                      +--------+--------+--------+--------+
Column py (align 64): +--------+--------+--------+--------+ ...
                      | p0.py  | p1.py  | p2.py  | p3.py  |
                      +--------+--------+--------+--------+
Column vx (align 64): +--------+--------+--------+--------+ ...
                      | p0.vx  | p1.vx  | p2.vx  | p3.vx  |  <- 1x 256-bit AVX2 load
                      +--------+--------+--------+--------+
Column vy (align 64): +--------+--------+--------+--------+ ...
                      | p0.vy  | p1.vy  | p2.vy  | p3.vy  |
                      +--------+--------+--------+--------+
Column mass (align 64):+-------+--------+--------+--------+ ...
                      |p0.mass |p1.mass |p2.mass |p3.mass |
                      +--------+--------+--------+--------+
```

Each column slice passed to an inner simulation kernel receives distinct `noalias` LLVM pointers (proven disjoint by column separation and `ichor-borrowck`), enabling unconditional loop vectorization.

### 4.4 Mandatory Rejection Rules & Diagnostic Codes

The compiler MUST reject invalid layout attribute combinations at compile time:

| Error Code | Rejected Construct | Rationale |
| --- | --- | --- |
| `E0115`–`E0118` | Unknown attribute name/argument or conflicting `@repr(...)` attributes | Syntactic/semantic ambiguity |
| `E0240` | `@layout(SoA)` combined with `@repr(C)` or `@repr(packed)` | SoA splits fields across disjoint buffers, contradicting contiguous C/packed struct memory layout |
| `E0241` | `@layout(SoA)` on a struct containing references (`&T`, `&mut T`), raw self-referential pointers, or recursive self-references (`Box<Self>` / cyclic struct) | Splitting self-referential or borrowed records breaks interior pointer provenance and lifetime soundness |
| `E0242` | `@align(N)` where `N == 0` or `N` is not a power of two | Hardware alignment must be a positive power of two |

---

## 5. Compile-Time Layout Intrinsics & Layout Dump CLI

### 5.1 Intrinsics
Ichor provides three compile-time intrinsics lowered directly to `i64` constants during MIR generation (zero runtime cost on all backends):

- `size_of(Type)` -> `i64`: Total byte size of `Type` (including tail padding).
- `align_of(Type)` -> `i64`: Required byte alignment of `Type`.
- `offset_of(StructType, field_name)` -> `i64`: Byte offset of `field_name` within `StructType`'s computed physical layout.

### 5.2 Compiler Layout Dump Flag
Developers and CI pipelines can inspect all computed `.ichor` type layouts deterministically using:

```bash
ichor build <file.ichor> --emit=layout
```

Example output:
```text
struct HotRecord [repr=ichor (ABI-free), layout=AoS, size=16, align=8, padding=2] {
  +0    timestamp: i64 (size=8, align=8)
  +8    version: i32 (size=4, align=4)
  +12   active: bool (size=1, align=1)
  +13   flags: bool (size=1, align=1)
}
struct Particle [repr=ichor (ABI-free), layout=SoA, size=64, align=64, padding=24] {
  column px: f64 (elem_size=8, col_align=64, aos_offset=0)
  column py: f64 (elem_size=8, col_align=64, aos_offset=8)
  column vx: f64 (elem_size=8, col_align=64, aos_offset=16)
  column vy: f64 (elem_size=8, col_align=64, aos_offset=24)
  column mass: f64 (elem_size=8, col_align=64, aos_offset=32)
}
```

---

## 6. Monomorphization & Zero-Cost Iterator Lowering

### 6.1 Full Monomorphization by Default
- Every generic function `fn foo<T>(...)` and generic type `struct Vec<T>` in `.ichor` MUST be **fully monomorphized** into concrete specialized MIR definitions for each distinct concrete type argument tuple before codegen.
- Dynamic dispatch (vtable indirection) is NEVER inserted implicitly. Developers must explicitly opt into dynamic dispatch via trait objects (`&dyn Trait` / `Box<dyn Trait>`).
- Monomorphized symbols use deterministic mangling so LLVM inlining, SROA, and SIMD vectorization see exact concrete types, sizes, and alignments.

### 6.2 Inline & Zero-Cost Iterator Lowering
Chained iterators and non-escaping closures over `.ichor` slices and arrays (e.g., `slice.iter().map(...).filter(...).sum()`) MUST compile with:
1. **Zero heap allocation**: Iterator adapter structs (`Map`, `Filter`, `Zip`) and closure capture environments are value types allocated strictly on the stack and eliminated by SROA.
2. **Zero virtual dispatch**: Closure environments have unique anonymous concrete types monomorphized into the iterator pipeline.
3. **Aggressive inlining (`inlinehint` / `alwaysinline` for trivial `next()` methods)**: Combined with `!llvm.loop` vectorization metadata, a chained iterator over a contiguous slice or `@layout(SoA)` column MUST lower to the same tight scalar/SIMD loop as a hand-written `while` index loop.

---

## 7. Ownership-to-LLVM IR Aliasing Contract

Ichor's borrow checker (`ichor-borrowck`, error codes `E0301`–`E0309`) statically enforces **aliasing XOR mutability**, **no dangling references**, and **definite initialization**. Because every `.ichor` function reaching MIR lowering has passed borrow checking, the LLVM backend (`ichor-codegen::llvm_backend`) attaches strict pointer metadata without risk of undefined behavior.

### 7.1 Verifiable Parameter & Return Attribute Emission Rules

| Ichor Parameter / Pointer Kind | Required LLVM 18 IR Attributes | Soundness Justification |
| --- | --- | --- |
| `x: &mut T` (exclusive reference) | `ptr noalias noundef nonnull align A dereferenceable(N)` | `E0305`/`E0306` guarantee no other live reference aliases `x` for the duration of the call; `E0309` guarantees `x` points to live initialized memory of size `N = size_of(T)` and alignment `A = align_of(T)`. |
| `x: &T` (shared reference) | `ptr noundef nonnull readonly align A dereferenceable(N)` | `E0304`/`E0306`/`E0307` guarantee no mutation occurs through `x` or any alias during the call; memory is live and initialized (`N` bytes, aligned to `A`). |
| `x: Box<T>` (owned heap pointer) | `ptr noalias noundef nonnull align A dereferenceable(N)` | Unique ownership (`E0301` move semantics) guarantees exclusive access to the heap allocation of `N` bytes. |
| Aggregate return (`%_sret`) | `ptr noalias noundef nonnull align A dereferenceable(N)` | Caller allocates a fresh non-overlapping destination slot for the return value. |
| Aggregate by-value parameter | `ptr noundef nonnull readonly align A dereferenceable(N)` | Callee copies from the caller's live initialized stack slot without mutating it. |
| Scalar parameter (`i64`, `f64`, `i32`, `u64`, `bool`) | `<ll_ty> noundef` | Definite initialization guarantees no undef/poison values cross function boundaries. |

*(Where `N = size_of(T).max(1)` and `A = align_of(T)`.)*

### 7.2 Soundness Guardrails for `noalias`
1. `noalias` MUST NOT be emitted on shared `&T` parameters unless interior mutability is absent AND the parameter is proven not to alias another `&T` or `&mut T` (Ichor conservatively emits `readonly noundef nonnull dereferenceable(N)` on `&T`, and reserves `noalias` for exclusive `&mut T`, owned `Box<T>`, and fresh `_sret` / `malloc` pointers).
2. If future interior-mutability primitives (`UnsafeCell<T>`) are introduced, `readonly` MUST be suppressed for `&T` containing `UnsafeCell`, and `noalias` MUST be suppressed for raw pointers (`*const T`, `*mut T`).
3. Loop back-edges attach `!llvm.loop` vectorization metadata (`llvm.loop.vectorize.enable`, `llvm.loop.interleave.count`, `llvm.loop.vectorize.width`) so LLVM's LoopVectorize pass combines `noalias` proofs with AVX2/FMA codegen.

### 7.3 Example Verified LLVM 18 IR

For the `.ichor` kernel:
```ichor
fn saxpy_step(dst: &mut [f64; 4], src: &[f64; 4], alpha: f64) { ... }
```
The compiler MUST emit:
```llvm
define void @ichor_fn_saxpy_step(
    ptr noalias noundef nonnull align 8 dereferenceable(32) %_p0,
    ptr noundef nonnull readonly align 8 dereferenceable(32) %_p1,
    double noundef %_p2
) nounwind
```

---

## 8. Conformance Test Plan

All conformance fixtures use the `.ichor` extension under `tests/conformance/layout/` and are executed automatically by `crates/ichor-driver/tests/layout_and_aliasing_tests.rs`:

| Fixture / Test | Validated Requirements | Verification Method |
| --- | --- | --- |
| `tests/conformance/layout/struct_layout_compaction.ichor` | Default ABI-free field reordering, `@repr(C)`, `@repr(packed)`, `@align(64)`, `size_of`, `align_of`, `offset_of` | Execute natively on LLVM, Cranelift, C, and Native backends; assert exact `size_of`/`align_of`/`offset_of` output and `--emit=layout` dump. |
| `tests/conformance/layout/soa_particles.ichor` | `@layout(SoA)` + `@align(64)` parsing, validation, layout dump column alignment, and execution | Execute natively and assert `--emit=layout` emits `layout=SoA` with `col_align=64`. |
| `tests/conformance/layout/zero_alloc_iter.ichor` | Zero-allocation slice/array iteration lowering | Execute natively and verify emitted LLVM IR contains zero `@malloc` calls in the iterator loop. |
| `tests/conformance/layout/ir_aliasing.ichor` & `benchmarks/workloads/vec_fma.ichor` | LLVM IR `noalias`, `dereferenceable`, `nonnull`, `noundef`, `readonly` attributes | Compile with `--emit=llvm-ir` and assert exact attribute signatures on `&mut T`, `&T`, `Box<T>`, and `_sret`. |
| Negative compile-time tests in `layout_and_aliasing_tests.rs` | Rejection of `@layout(SoA)` + `@repr(C)` (`E0240`), `@layout(SoA)` with `&T`/self-reference (`E0241`), non-power-of-two `@align(3)` (`E0242`) | Verify `check_source` returns `Err` with the exact diagnostic error code. |
