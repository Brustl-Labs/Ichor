# Ichor Ownership & Borrowing Specification (Lifetime-Free with Inferred Origins)

**Status:** Normative (Pre-Alpha v0.1)  
**Compiler Pass:** `crates/ichor-borrowck` (integrated in `ichor-driver` between `ichor-typeck` and `ichor-mir`)  
**Security & Soundness Tracking:** See [`.github/SECURITY.md`](../.github/SECURITY.md)

---

## 1. Design Philosophy & Goals

Ichor provides **Rust-level compile-time memory safety** for `.ichor` programs **without explicit lifetime parameters** (`'a`), **without whole-program pointer analysis**, and **without silent runtime reference counting or garbage collection**.

To achieve sub-millisecond incremental compilation while preventing use-after-free, double-free, data races from mutable aliasing, and dangling pointers, Ichor enforces:

1. **Single Ownership with Deterministic RAII Drops**: Every heap allocation (`Box<T>`) and owning struct has a single lexical owner. When the owner goes out of scope (or is reassigned), `ichor-mir` deterministically emits a `Drop`—never deferred to a GC or hidden RC.
2. **Lifetime-Free Views (`view T` and `mut view T`)**: Borrowed references are written `view T` (immutable shared borrow; `&T` is an equivalent shorthand) and `mut view T` (exclusive mutable borrow; `&mut T` is an equivalent shorthand). Users never write lifetime parameters.
3. **Deterministic Local Origin Inference**: Within each function body and across function call boundaries, the compiler infers a deterministic **Origin Set** (`Param`, `Local`, or `Arena`) for every view using only local lexical bindings and callee signatures—O(N) linear time per function and parallelizable per module/function via `std::thread::scope`.
4. **Scope-Escape & Arena-Escape Enforcement**: Views may never outlive their owning lexical block, function frame, or owning arena.
5. **Explicit Safety Boundary**: Safe `.ichor` code forbids raw pointer dereferencing (`E0215`); unchecked low-level memory primitives are isolated to explicit `unsafe` / runtime allocator boundaries.

> **Scope note:** This specification governs memory ownership, borrowing, aliasing, and escape safety. Thread-safety marker traits (`Send`/`Sync`) and FFI capability policies are specified separately.

---

## 2. Type Ownership Categories

| Category | Types | Semantics |
| --- | --- | --- |
| **`Copy` types** | `i8`..`u64`, `f32`, `f64`, `bool`, `()`, `Simd<T, N>`, `view T` (`&T`), `[T; N]` where `T: Copy` | Bitwise copy on assignment/pass; source remains initialized. |
| **Move-only owned types** | `Box<T>`, `struct` types, `[T; N]` where `T: !Copy` | Ownership transfers on assignment/pass; source becomes `Moved`. |
| **Move-only exclusive view** | `mut view T` (`&mut T`) | Affine/move-only so two variables can never simultaneously hold the same exclusive view. |
| **Arena owners** | Structs named `Arena` or `*Arena` (e.g., `BumpArena`, `RegionArena`) | Owned region allocators whose derived views carry `Origin::Arena` and cannot escape the arena's scope or survive arena reset/move. |

---

## 3. Origin Inference Model

Every `view T` or `mut view T` binding tracks an inferred, deterministic `OriginSet`:

```text
Origin ::= Param(name, is_arena)
         | Local(name, scope_depth, decl_span)
         | Arena(name, scope_depth, decl_span)
```

### Local Propagation Rules
1. **Direct borrow (`&x`, `&mut x`)**:
   - If `x` is a local variable at depth `d`, origin is `{ Local(x, d) }` (or `{ Arena(x, d) }` if `x` is an arena type).
   - If `x` is a function parameter, origin is `{ Param(x) }` (depth `0`).
2. **Reborrow (`&*r`, `&mut *r`, `&r.field`)**:
   - Transitively inherits `r`'s `OriginSet` while locking `r` for the duration of the reborrow.
3. **Copy / Move of a view (`let r2 = r1;`)**:
   - `r2` inherits `r1`'s `OriginSet`.
   - For `mut view T`, active borrow ownership transfers from `r1` to `r2`; for `view T`, `r2` registers shared borrows on each origin in `r1`'s `OriginSet`.
4. **Control-flow branch merge (`if` / `else`, `while`)**:
   - At join points, a variable's `OriginSet` is the deterministic union of its origins across all non-diverging paths.
5. **Inter-procedural signature rule (zero whole-program analysis)**:
   - When calling `fn f(p0: T0, ..., pk: Tk) -> view R` (or `-> mut view R`), the returned view's inferred `OriginSet` is the union of the `OriginSet`s of all arguments passed to view-typed parameters of `f`.
   - Active borrows for those contributing arguments are promoted to the caller's receiving binding until its last use.

---

## 4. The 16 Compile-Time Ownership Rules

| Rule ID | Name | Error Code(s) | Summary |
| --- | --- | --- | --- |
| `OWN-01` | Single Ownership & RAII Drop | — | Every owned value has one owner and is deterministically dropped on scope exit or overwrite. |
| `OWN-02` | Move Semantics (Use-After-Move) | `E0301` | Reading, moving, or borrowing a non-`Copy` value after ownership was moved is rejected. |
| `OWN-03` | Definite Initialization & Branch Moves | `E0301` | Conditional moves produce `MaybeMoved` unless re-initialized or the moving branch diverges. |
| `OWN-04` | Loop-Carried Move Safety | `E0301` | Moving an outer non-`Copy` variable inside a `while` loop without re-initializing it is rejected on the 2nd-iteration check. |
| `OWN-05` | Immutability by Default | `E0302`, `E0303` | Reassigning, mutating contents of, or taking `mut view` of a non-`mut` binding is rejected. |
| `OWN-06` | Immutable `view T` Access | `E0304` | Mutating through a shared `view T` (`&T`) is rejected. |
| `OWN-07` | Exclusive `mut view T` Access | `E0303`, `E0305` | Creating `mut view T` requires a mutable owner and zero overlapping borrows. |
| `OWN-08` | Aliasing XOR Mutability | `E0305`, `E0306` | A `mut view T` may never overlap with any other `view T`, `mut view T`, or direct read of the same origin (including call arguments). |
| `OWN-09` | Freeze While Borrowed | `E0307`, `E0308` | While any `view T` or `mut view T` is active, mutating or moving the owner is rejected. |
| `OWN-10` | Non-Lexical Release & Borrow Transfer | `E0305`, `E0306`, `E0307` | Views release their borrows after their last use (NLL-lite); moving/copying a view transfers/preserves its borrow until the new holder's last use. |
| `OWN-11` | Transitive Reborrow Safety | `E0306`, `E0307`, `E0309` | Reborrowing `&*r` / `&mut *r` locks `r` until the reborrow ends and preserves `r`'s root origins. |
| `OWN-12` | Signature-Local Origin Propagation | `E0309`, `E0311` | Calls returning `view R` / `mut view R` propagate argument origins deterministically from the callee signature. |
| `OWN-13` | No Escaping Local Return Views | `E0309` | Returning any view whose `OriginSet` contains a `Local` origin (direct, indirect, branch-merged, reborrowed, or call-propagated) is rejected. |
| `OWN-14` | Lexical Scope-Escape Prevention | `E0310` | Assigning a view with `origin.scope_depth > target.scope_depth` into an outer-scope binding is rejected. |
| `OWN-15` | Arena-Escape & Arena-Reset Safety | `E0311`, `E0305`, `E0308` | Views derived from an `Arena` cannot escape the arena's lexical scope or survive an arena reset/move. |
| `OWN-16` | No Move Out of Borrowed View & Safe Pointer Boundary | `E0313`, `E0215` | Moving a non-`Copy` value out of `*v` or `v.field` on a view is rejected (`E0313`); raw integer/pointer dereference is rejected in safe code (`E0215`). |

---

## 5. Normative `.ichor` Examples

### 5.1 Lifetime-Free `view T` and `mut view T` (`OWN-06`, `OWN-07`, `OWN-12`)

```ichor
struct Account {
    id: i64,
    balance: i64,
}

// No lifetime parameters needed: return origin is deterministically inferred from `a` and `b`.
fn richer(a: view Account, b: view Account) -> view i64 {
    if a.balance >= b.balance {
        return &a.balance;
    }
    return &b.balance;
}

fn deposit(acc: mut view Account, amount: i64) {
    acc.balance = acc.balance + amount;
}
```

### 5.2 Use-After-Move & Loop-Carried Move Rejection (`OWN-02`, `OWN-04` -> `E0301`)

```ichor
fn bad_loop_move() {
    let b = box_new(42);
    let mut i = 0;
    while i < 3 {
        let moved = b; // ERROR[E0301]: use of moved value `b` across loop iterations
        println_i64(*moved);
        i = i + 1;
    }
}
```

### 5.3 Simultaneous Mutable Aliasing & Borrow Transfer (`OWN-08`, `OWN-10` -> `E0305`)

```ichor
fn bad_transfer_alias() {
    let mut x = 10;
    let r1: mut view i64 = &mut x;
    let r2: mut view i64 = r1;     // exclusive borrow on `x` transfers to `r2`
    let r3: mut view i64 = &mut x; // ERROR[E0305]: `x` is still exclusively borrowed by `r2`
    *r2 = 20;
    *r3 = 30;
}
```

### 5.4 Lexical Scope-Escape Rejection (`OWN-14` -> `E0310`)

```ichor
fn bad_scope_escape() -> i64 {
    let outer = 1;
    let mut r: view i64 = &outer;
    if true {
        let inner = 42;
        r = &inner; // ERROR[E0310]: `inner` does not live long enough; escapes inner scope into `r`
    }
    return *r;
}
```

### 5.5 Signature-Local Origin Propagation Catching Dangling Return (`OWN-12`, `OWN-13` -> `E0309`)

```ichor
fn pick(a: view i64, b: view i64) -> view i64 {
    return a;
}

fn bad_call_escape(p: view i64) -> view i64 {
    let local = 99;
    let r = pick(&local, p); // inferred origins(r) = { Local(local), Param(p) }
    return r;                // ERROR[E0309]: cannot return reference to local variable `local`
}
```

### 5.6 Arena-Escape & Arena-Reset Safety (`OWN-15` -> `E0311`, `E0305`)

```ichor
struct BumpArena {
    cursor: i64,
    slot: i64,
}

fn arena_alloc_slot(a: view BumpArena) -> view i64 {
    return &a.slot;
}

fn arena_reset(a: mut view BumpArena) {
    a.cursor = 0;
}

fn bad_arena_escape() -> view i64 {
    let arena = BumpArena { cursor: 0, slot: 7 };
    let v = arena_alloc_slot(&arena);
    return v; // ERROR[E0311]: cannot return view derived from local arena `arena`
}
```

---

## 6. Complexity & Parallelism Guarantees

- **Per-Function Linear Time**: Each statement and expression is visited once (`O(N)`), with `while` loops bounded to at most 2 passes when an outer binding is moved. No global constraint solver or unification graph is constructed.
- **Parallel Module Checking**: Because inter-procedural origin inference depends solely on callee signatures (`TypedProgram::functions`), `ichor-borrowck` checks functions independently and automatically dispatches chunks across CPU cores via `std::thread::scope` when a module contains 32 or more functions.
- **Zero Runtime Overhead**: All ownership, origin, aliasing, and escape checks are erased completely after `ichor-borrowck`; MIR and native/LLVM/Cranelift/C backends emit direct unboxed accesses and `noalias` / `restrict` qualifiers for `mut view T`.
