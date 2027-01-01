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

## 6. Covered Components & Safety Scope

Security and soundness guarantees apply across the following components of `Brustl-Labs/Ichor`:

| Component | Repository Path(s) | In-Scope Security / Soundness Properties |
| :--- | :--- | :--- |
| **Compiler Frontend & Borrow Checker** | `crates/ichor-lexer`, `crates/ichor-parser`, `crates/ichor-typeck`, `crates/ichor-borrowck` | Rejection of use-after-free/use-after-move (`E0301`), mutable aliasing (`E0305`–`E0308`), dangling views (`E0309`–`E0311`), and unguarded `unsafe` operations (`E0401`–`E0405`); parser/lexer crash-freedom on untrusted `.ichor` input. |
| **MIR, Codegen & Native Backends** | `crates/ichor-mir`, `crates/ichor-codegen`, `crates/ichor-driver` | Memory-safe lowering, deterministic RAII drop elaboration, valid aliasing metadata (`noalias`/`restrict`), and absence of miscompilation that breaks safe `.ichor` invariants. |
| **Runtime & Async Executor** | `crates/ichor-driver`, runtime / executor & I/O layers | Absence of data races, use-after-free, buffer overflows, or undefined behavior in runtime scheduling, arenas, and host I/O bridges. |
| **Standard Library** | `std/` (and host test oracle `crates/ichor-std`) | Memory safety and bounds-checked abstractions in UTF-8, numeric parsing, formatting, collections, FFI, and allocators. |
| **Package & Capability Verifier** | `crates/ichor-manifest`, `crates/ichor-cli` (`ichor audit`) | Enforcement of default-deny, non-inheriting third-party package capabilities (`E0501`–`E0503`) and lockfile integrity. |

Out of scope for security advisories:
- Undefined behavior caused inside user-authored `unsafe { ... }` blocks or `extern` FFI code that violates documented safety preconditions.
- Performance regressions that do not cause memory corruption, soundness bypasses, or denial-of-service crashes in the compiler.

For the detailed per-rule ownership verification matrix, see [`.github/SECURITY.md`](.github/SECURITY.md).

---

## 7. Known Pre-Alpha Soundness Gaps

In keeping with transparent compiler security discipline (modeled on `anomalyco/blood`), the following pre-alpha gaps are explicitly tracked until closed and covered by `.ichor` compile-fail tests:

| Gap ID | Area | Current Status | Risk / Tracking Notes |
| :--- | :--- | :--- | :--- |
| `GAP-01` | **Closure captures** | Feature not yet implemented in parser/typeck | Capture-by-view vs capture-by-move and escaping closure origin checks must be enforced in `ichor-borrowck` before stabilization. |
| `GAP-02` | **Generic instantiation & parametric polymorphism** | Full generics not yet implemented in parser/typeck | `Copy` vs move-only bounds and origin propagation through generic `view T` fields must be verified per parametric signature. |
| `GAP-03` | **Views stored inside struct fields and arrays** | **Closed** (enforced in `ichor-borrowck` and `ichor-typeck`) | Origin propagation and borrow-holder transfer through struct literals, array literals/repeats, indirect assignments (`*out`, `s.r`, `arr[i]`), and compound-type escape boundaries (`return`, `static`, `spawn_detached`, `chan_send`) reject dangling views (`E0309`/`E0310`/`E0604`) and NLL aliasing (`E0305`); covered by `tests/compile_fail/` regression fixtures. |
| `GAP-04` | **Partial struct field moves, indexed moves, `Box` deref moves, and non-`Copy` array repeats** | **Closed** (enforced in `ichor-borrowck`, `ichor-typeck`, and MIR drop-flag elaboration) | Per-field and `Box`-deref move tracking (`E0301`), field re-initialization, indexed non-`Copy` move rejection (`E0313`), non-`Copy` array repeat rejection (`E0228`), and runtime MIR drop flags with partial-struct/shallow-`Box` drops across all four backends; covered by `tests/compile_fail/use_after_free_*.ichor`. |
| `GAP-05` | **Stdlib low-level intrinsics (`mem_*` / `sys_*`)** | Enforced via `unsafe` + capability manifests; legacy stdlib audit ongoing | All low-level `std/` intrinsics must remain gated behind `unsafe` blocks and explicit root capability grants (`E0501`–`E0503`). |
| `GAP-06` | **Concurrency marker traits (`Send` / `Sync`)** | `static mut` requires `unsafe` (`E0404`); full `Send`/`Sync` trait checker planned | Safe cross-thread sharing of non-thread-safe types will require formal `Send`/`Sync` trait enforcement before multi-threaded safe APIs stabilize. |
| `GAP-07` | **Disjoint struct field borrows** | Conservative over-approximation (`E0305`) | Borrowing `&mut s.a` and `&mut s.b` simultaneously is rejected conservatively; this is a usability limitation, not a soundness hole. |

---

## 8. Reporting Security Vulnerabilities (Private Disclosure)

If you discover a memory-safety soundness bug in safe `.ichor` code, a capability-model bypass (`E0501`–`E0503`), a compiler/runtime memory error, or a crash on untrusted input:

1. **Do not** open a public GitHub issue, discussion, or pull request containing an active exploit or unpatched soundness bypass.
2. **Submit a private report via GitHub Security Advisories**:
   - Navigate to **[Brustl-Labs/Ichor Security Advisories](https://github.com/Brustl-Labs/Ichor/security/advisories/new)** and select **"Report a vulnerability"**.
3. **Include in your report**:
   - A minimal `.ichor` reproducer (and `ichor.toml`, if capability-related).
   - The compiler command, target platform, and backend (`--backend=native`, `--backend=cranelift`, `--backend=llvm`, or `--backend=c`).
   - The expected compile-time diagnostic (`E03XX`, `E04XX`, or `E05XX`) versus the observed compiler or runtime behavior.
   - Any sanitizer trace (ASan/UBSan/TSan) or minimized fuzzer input, if applicable.

### Triage & Response Timelines

| Milestone | Target SLA | Details |
| :--- | :--- | :--- |
| **Initial Acknowledgment** | Within **48 hours** | Maintainers confirm receipt of the private advisory and assign a triage owner. |
| **Initial Triage & Severity Assessment** | Within **5 business days** | Maintainers reproduce the issue, confirm scope, assign severity (Critical / High / Medium / Low), and share a preliminary remediation plan. |
| **Critical / High Soundness Fix** | Target **14–30 days** | High-priority fix developed privately with a regression `.ichor` compile-fail test in `tests/compile_fail/` (or minimized fuzz regression). |
| **Coordinated Public Disclosure** | Up to **90 days** (or upon patch release) | Advisory published with credit to the reporter (unless anonymity is requested) once a fix is merged to `main`. |

---

## 9. Continuous Safety Verification & Branch Protection

`Brustl-Labs/Ichor` protects `main` using a two-tier verification pipeline:

- **Fast PR Safety Gate (`.github/workflows/safety-pr.yml`)**: Runs on every pull request and push to `main` in under 5 minutes. Verifies `SECURITY.md` integrity, executes the `.ichor` compile-fail suite (`tests/compile_fail/` via `scripts/run_compile_fail.py`), and enforces the CI safety ratchet (`scripts/check_safety_ratchet.py`) blocking removed compile-fail fixtures and unannotated safety bypasses.
- **Nightly Sanitizers & Bounded Fuzzing (`.github/workflows/safety-nightly.yml`)**: Runs daily (and on manual dispatch) with ASan, UBSan, TSan, and time-bounded `.ichor` lexer/parser fuzzing, uploading minimized crash artifacts and filing automated failure reports.

For instructions on configuring GitHub branch protection rules to require the `safety-pr` status check on `main`, see [`docs/branch-protection.md`](docs/branch-protection.md).

