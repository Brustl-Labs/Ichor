# Ichor Security Policy & Trust Boundary Model

Ichor is a systems programming language designed to make memory safety, explicit trust boundaries, and least-privilege dependency management the default. Every `.ichor` source file is compiled under the safe subset by default, and every third-party package is compiled under a **default-deny** capability policy unless explicitly approved by the root application's `ichor.toml`.

For the normative grammar, manifest schema, and diagnostic reference, see [`docs/unsafe-and-capabilities.md`](docs/unsafe-and-capabilities.md).

---

## 1. The Safe Subset

Safe Ichor code (`.ichor` files outside `unsafe` contexts) enforces the following guarantees at compile time with **zero runtime overhead**:

- **No raw pointer dereferencing** — safe code cannot dereference `*const T` or `*mut T`.
- **No unchecked pointer/reference casts** — safe code cannot cast integers, references, or pointers across raw pointer types (`*const T`, `*mut T`) or forge references.
- **No unsynchronized global mutable state** — safe code cannot read or write `static mut` items.
- **No unguarded FFI calls** — safe code cannot invoke `extern` foreign functions directly.
- **No unguarded `unsafe fn` calls** — safe code cannot call functions marked `unsafe fn`.
- **Ownership & borrow checking** — `ichor-borrowck` enforces move semantics, exclusive mutable borrows (`&mut T`), and non-mutation through immutable bindings and `*const T`.

All `unsafe` and capability checks are resolved entirely during compilation (`ichor-typeck`, `ichor-borrowck`, `ichor-manifest`). Safe `.ichor` code emits identical MIR and native code with zero runtime check overhead.

---

## 2. `unsafe` Blocks and Invariants

When low-level hardware access, custom allocators, or FFI interop is required, authors must explicitly opt into an `unsafe` context using either an `unsafe { ... }` block or an `unsafe fn` declaration.

The compiler rejects the following five operations outside `unsafe` contexts:

| Diagnostic | Operation | Required Invariant |
| :--- | :--- | :--- |
| `E0401` | Dereferencing a raw pointer (`*const T` / `*mut T`) | Pointer is non-null, properly aligned, points to valid initialized memory, and obeys aliasing rules. |
| `E0402` | Calling an `unsafe fn` | Caller upholds all preconditions documented by the callee. |
| `E0403` | Calling an `extern` FFI function | Foreign symbol ABI, calling convention, pointer lifetimes, and thread-safety match the `extern` signature. |
| `E0404` | Reading or writing a `static mut` variable | Access is properly synchronized (e.g., single-threaded or externally locked) with no aliasing `&mut` references. |
| `E0405` | Unchecked pointer/reference cast (`as *const T`, `as *mut T`, `as &T`, `as &mut T`, or casting from a raw pointer) | Target address/alignment/lifetime is valid for the resulting pointer or reference type. |

Note: Writing through a `*const T` pointer is always rejected (`E0304`) even inside `unsafe` unless explicitly cast to `*mut T`.

---

## 3. FFI Boundary Rules

Foreign functions are declared with `extern` (default ABI `"C"`):

```ichor
extern "C" fn labs(x: i64) -> i64;

extern "C" {
    fn abs(x: i32) -> i32;
}
```

Rules enforced at the FFI boundary:
1. Every call to an `extern` function requires an `unsafe` context (`E0403`).
2. Third-party packages cannot declare `extern` functions or call `extern` functions unless the **root** `ichor.toml` explicitly grants `allow_ffi = true` for that package (`E0502`).
3. `extern` functions are never trusted to preserve Ichor ownership or aliasing invariants; safe wrapper functions must validate inputs and invariants before entering `unsafe`.

---

## 4. Default-Deny Package Capability Model

Third-party packages are **default-deny**. By default, any dependency (direct or transitive) has:

- `unsafe = false` (`allow_unsafe = false`) — cannot use `unsafe { ... }`, `unsafe fn`, `static mut`, or raw pointer casts (`E0501`).
- `allow_ffi = false` — cannot declare or call `extern` foreign functions (`E0502`).
- `caps = []` — cannot invoke host capability intrinsics (`sys_*`) for `fs`, `net`, `env`, `process`, `clock`, `io`, or `sys` (`E0503`).

### Explicit Root-Only Grants

Capabilities for third-party packages are granted **exclusively** in the **root** `ichor.toml`:

```toml
[package]
name = "my_app"
version = "0.1.0"

[dependencies]
# Pure safe dependency (default-deny: no unsafe, no FFI, no host caps)
json_parser = { path = "deps/json_parser" }

# Explicitly granted direct dependency
fast_ffi = { path = "deps/fast_ffi", unsafe = true, allow_ffi = true, caps = ["clock"] }

# Explicit root grant for a transitive dependency
[capabilities.lowlevel_io]
unsafe = true
caps = ["fs", "io"]
```

### Non-Inheriting Transitive Dependencies

**Transitive dependencies never inherit capabilities from their parent packages.**

If root package `app` grants `unsafe = true` to direct dependency `A`, and `A` depends on `C`:
- `C` still starts with `unsafe = false`, `allow_ffi = false`, `caps = []`.
- Even if `A/ichor.toml` writes `c = { path = "../c", unsafe = true }`, the compiler **ignores** capability grants inside non-root manifests.
- If `C` uses `unsafe`, `extern`, or host capabilities (or declares them in `C/ichor.toml`), the build is **rejected** until the **root** `ichor.toml` explicitly adds `[capabilities.c]` with the required grant(s).

---

## 5. Auditing & Lockfiles

Use `ichor audit` to inspect the full capability graph of a project and optionally pin approved grants in `ichor.lock`:

```bash
ichor audit path/to/ichor.toml
ichor audit path/to/ichor.toml --write-lock
```

Every trust-boundary failure produces an actionable diagnostic citing:
- The exact `.ichor` (or `ichor.toml`) file path, line number, and column
- The offending package name (and transitive chain, if applicable)
- The missing capability (`unsafe`, `allow_ffi`, or host capability name)
- The exact root `ichor.toml` stanza required to approve it

---

## 6. Reporting Security Vulnerabilities

If you discover a soundness bug in `ichor-typeck`, `ichor-borrowck`, `ichor-manifest`, or a bypass of the default-deny capability model:

1. **Do not** open a public issue with an active exploit.
2. Report privately to the maintainers with a minimal `.ichor` (and `ichor.toml`, if applicable) reproducer, expected diagnostic code (`E0401`–`E0405` or `E0501`–`E0503`), and observed compiler behavior.
3. Soundness and capability-bypass reports are treated as highest-priority bugs.
