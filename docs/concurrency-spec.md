# Ichor Concurrency & Thread-Safety Specification (`Send`, `Sync`, and Structured `scope`)

**Status:** Normative (Pre-Alpha v0.1)  
**Compiler Passes:** `crates/ichor-typeck` (`Send`/`Sync` auto-derivation & trait enforcement), `crates/ichor-borrowck` (structured `scope` borrow pinning & scope-escape checking), `crates/ichor-mir` (guaranteed `scope` join elaboration), `crates/ichor-manifest` (`unsafe impl` capability auditing)  
**Related Specifications:** [Ownership & Borrowing Specification](ownership-spec.md), [Unsafe & Capability Security](unsafe-and-capabilities.md)

---

## 1. Design Philosophy & Goals

Ichor provides **Rust-level compile-time freedom from data races** for `.ichor` programs **without explicit lifetime parameters** (`'a`) and **without runtime locking on read-only shared data**.

Three orthogonal compile-time mechanisms work together:

1. **Auto-Derived `Send` and `Sync` Marker Traits (`ichor-typeck`)**: Every user-defined composite type automatically inherits thread-safety properties from its constituent fields. Non-thread-safe types (raw pointers, `Rc`, `Cell`, `RefCell`) cannot cross thread boundaries.
2. **Structured Concurrency `scope { ... }` Blocks (`ichor-borrowck` + `ichor-mir`)**: Child tasks spawned via `spawn_scoped(worker_fn, arg)` inside a `scope { ... }` block are guaranteed to join before the `scope` exits—including on early `return`, `break`, or `continue`. Because all child tasks terminate before the parent frame unwinds, read-only stack references (`&T` / `view T` where `T: Sync`) can be shared across threads with zero copies, zero locks, and zero lifetime annotations.
3. **Scope-Escape & Concurrent Aliasing Enforcement (`ichor-borrowck`)**: References borrowed on the stack or inside a `scope` block are statically forbidden from escaping into detached threads (`spawn_detached`), channels (`chan_send`), outer lexical scopes, or global `static` variables. Plain `&mut T` references cannot be shared across multiple concurrent tasks.

---

## 2. Built-In Marker Traits: `Send` and `Sync`

| Marker Trait | Meaning | Equivalent Form |
| --- | --- | --- |
| **`Send`** | Safe to transfer ownership of a value of type `T` across a thread boundary. | Value may be moved into `spawn_scoped`, `spawn_detached`, or `chan_send`. |
| **`Sync`** | Safe to share read-only references (`&T` / `view T`) concurrently across multiple threads. | `T: Sync` if and only if `&T: Send`. |

### 2.1 Auto-Derivation Rules

The type checker automatically derives `Send` and `Sync` structurally with coinductive cycle handling:

| Type | `Send` | `Sync` | Rationale |
| --- | --- | --- | --- |
| Primitives (`i8`..`u64`, `f32`, `f64`, `bool`, `()`) | Yes | Yes | Pure immutable/value scalars with no interior mutability. |
| Portable SIMD (`Simd<T, N>`) | Yes | Yes | Pure value vectors. |
| Raw pointers (`*const T`, `*mut T`) | **No** | **No** | Unchecked aliasing/mutability; requires audited `unsafe impl` wrapper. |
| Heap-owned `Box<T>` | iff `T: Send` | iff `T: Sync` | Sole ownership transfers with the box. |
| Fixed-size array `[T; N]` | iff `T: Send` | iff `T: Sync` | Derived element-wise. |
| Shared view `&T` (`view T`) | iff `T: Sync` | iff `T: Sync` | Sending `&T` to another thread allows concurrent reads of `T`. |
| Exclusive view `&mut T` (`mut view T`) | iff `T: Send` | iff `T: Sync` | Exclusive access allows moving `T` out/in across threads if `T: Send`. |
| User-defined `struct S { f0: T0, ... }` | iff every `Ti: Send` (unless overridden) | iff every `Ti: Sync` (unless overridden) | Auto-derived from all member fields; diagnostics identify the exact offending field path. |
| Future `enum` & tuple `(T0, T1, ...)` types | iff every variant/element `Ti: Send` | iff every variant/element `Ti: Sync` | Same structural auto-derivation rule. |

### 2.2 Explicit Opt-Out and Audited `unsafe impl` Overrides

- **Safe positive overrides are forbidden (`E0605`)**: Safe `.ichor` code must **never** manually write `impl Send for T {}` or `impl Sync for T {}`. The compiler rejects this unconditionally with `E0605`.
- **Safe negative opt-outs are permitted**: Types that rely on single-threaded invariants (such as non-atomic reference counters or unsynchronized interior-mutable cells) explicitly opt out in safe code:
  ```ichor
  impl !Sync for Cell {}
  impl !Sync for RefCell {}
  impl !Send for Rc {}
  impl !Sync for Rc {}
  ```
- **Audited `unsafe impl` overrides**: Low-level synchronization wrappers (such as `Mutex`, `RwLock`, `AtomicI64`, `Channel`, or custom lock-free containers) may assert `Send` or `Sync` via an explicit `unsafe impl`:
  ```ichor
  // SAFETY: All accesses are serialized by `pthread_mutex_t`.
  unsafe impl Send for Mutex {}
  unsafe impl Sync for Mutex {}
  ```
  In third-party packages governed by `ichor.toml`, `unsafe impl Send` and `unsafe impl Sync` require the `unsafe` host capability (`E0501` if undeclared), ensuring a machine-checkable audit trail.

---

## 3. Structured Concurrency: `scope { ... }`

### 3.1 Guaranteed Join Semantics

A `scope { ... }` block establishes a structured concurrency boundary:

```ichor
scope {
    spawn_scoped(worker_a, &buf);
    spawn_scoped(worker_b, &buf);
} // Parent thread blocks here until BOTH worker_a and worker_b have joined.
```

1. **All exit paths join**: `ichor-mir` emits a `sync_scope_join` barrier on normal block exit **and** on every `return`, `break`, or `continue` that exits the `scope` block—strictly **before** any local variables or RAII `Drop`s are executed.
2. **Nested scopes join LIFO**: Inner `scope` blocks always join their child tasks before outer `scope` blocks join theirs.
3. **Scoped spawn restriction (`E0603`)**: `spawn_scoped(worker_fn, arg)` may only be called inside a `scope { ... }` block.
4. **Zero lifetime annotations**: Because borrows passed to `spawn_scoped` are pinned to the enclosing `scope` block's synthetic borrow holder (`__scope_tasks_N`), Ichor verifies safety in O(N) linear time without `'a` lifetime syntax.

### 3.2 Concurrent Borrowing & Aliasing Rules

Inside a `scope { ... }` block:
- **Shared read-only borrows (`&T`)**: Multiple `spawn_scoped` calls may borrow `&x` concurrently provided `T: Sync` (`E0602` otherwise). Zero copies and zero locks are required.
- **No concurrent mutable sharing (`E0606`)**: Passing `&mut x` to more than one `spawn_scoped` task in the same `scope` is statically rejected with `E0606`, directing the developer to wrap shared mutable state in `Mutex`, `RwLock`, or `AtomicI64`.
- **Freeze while scoped tasks run (`E0307` / `E0308`)**: While a `scope` has active `spawn_scoped` borrows on `x`, the parent thread cannot mutate or move `x` until the `scope` block exits and all child tasks have joined.

---

## 4. Scope-Escape & Ownership Transfer Rules

1. **Detached tasks (`spawn_detached(worker_fn, arg)`)**:
   - Require `arg: Send` (`E0601` if `!Send`, `E0602` if `&T` where `T: !Sync`).
   - Reject any borrowed reference (`&T`, `&mut T`, or cast derived from a local borrow) with **`E0604`** because detached threads may outlive the current stack frame or `scope`.
   - Move non-`Copy` owned values into the detached thread, invalidating the sender's binding (`E0301` on subsequent use).
2. **Typed channels (`chan_send(ch, val)`)**:
   - Require `val: Send` (`E0601` if `!Send`).
   - Reject borrowed references escaping through channels with **`E0604`**.
   - Move non-`Copy` owned values on send, preventing aliasing after transfer (`E0301` on subsequent use).
3. **Global `static` / `static mut` escape (`E0604`)**:
   - Assigning any stack-borrowed or `scope`-borrowed reference (including raw-pointer casts of local borrows) to a `static` / `static mut` variable is rejected with **`E0604`**.
4. **Outer-variable escape (`E0310`)**:
   - Assigning a reference borrowed from a variable declared inside a `scope` block to a variable declared outside the `scope` block is rejected with **`E0310`**.

---

## 5. Standard Library Synchronization Primitives (`std/sync/`)

| Primitive | Module | `Send` / `Sync` | Purpose |
| --- | --- | --- | --- |
| `Mutex` | `std::sync::mutex` | `unsafe impl Send + Sync` | Cache-line-aligned mutual exclusion lock (`pthread_mutex_t`). |
| `RwLock` | `std::sync::rwlock` | `unsafe impl Send + Sync` | Cache-line-aligned reader-writer lock (`pthread_rwlock_t`). |
| `AtomicI64` | `std::sync::atomic` | `unsafe impl Send + Sync` | Lock-free C11 `_Atomic int64_t` with explicit memory orderings. |
| `Channel` | `std::sync::channel` | `unsafe impl Send + Sync` | Bounded and unbounded MPMC/MPSC synchronized channels. |
| `Cell` / `RefCell` | `std::sync::cell` | `Send`, **`!Sync`** | Single-threaded interior mutability; rejected across `&` thread shares. |
| `Rc` | `std::sync::cell` | **`!Send`**, **`!Sync`** | Non-atomic reference counter; rejected across all thread boundaries. |

---

## 6. Concurrency Diagnostic Error Codes

Every concurrency diagnostic reports the exact source file & line number, the offending field path (when inside a struct), the non-`Send`/`Sync` type, the thread boundary, and an actionable fix note:

| Code | Name | Trigger |
| --- | --- | --- |
| **`E0601`** | Non-`Send` value across thread boundary | Passing a `!Send` value (e.g. raw pointer, `Rc`, or struct containing one) to `spawn_scoped`, `spawn_detached`, or `chan_send`. |
| **`E0602`** | Non-`Sync` reference across thread boundary | Sharing `&T` where `T: !Sync` (e.g. `Cell`, `RefCell`, `Rc`, raw pointer, or struct containing one) across `spawn_scoped`, `spawn_detached`, or `chan_send`. |
| **`E0603`** | `spawn_scoped` outside `scope` | Calling `spawn_scoped` outside a structured `scope { ... }` block. |
| **`E0604`** | Reference escapes concurrency scope | Passing a borrowed reference to `spawn_detached`, `chan_send`, or assigning it to a global `static` / `static mut`. |
| **`E0605`** | Safe manual `Send`/`Sync` impl forbidden | Writing `impl Send for T {}` or `impl Sync for T {}` without `unsafe`. |
| **`E0606`** | Concurrent mutable reference aliasing | Passing `&mut x` to multiple `spawn_scoped` tasks in the same `scope`. |
