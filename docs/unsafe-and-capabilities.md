# Ichor Specification: `unsafe` Blocks, FFI, and Capability Manifests

This document is the normative specification for Ichor's `unsafe` language constructs, `extern` FFI declarations, raw pointers, `static mut` items, and default-deny package capability manifests (`ichor.toml` / `ichor.lock`).

---

## 1. Language Constructs (`.ichor`)

### 1.1 Grammar Summary

```ebnf
item           ::= fn_def
                 | "unsafe" fn_def
                 | extern_item
                 | static_def
                 | struct_def
                 | import_decl

extern_item    ::= "extern" [ STRING_LIT ] fn_sig ";"
                 | "extern" [ STRING_LIT ] "{" { fn_sig ";" } "}"

static_def     ::= "static" [ "mut" ] IDENT ":" type_expr "=" expr ";"

type_expr      ::= ...
                 | "*" "const" type_expr
                 | "*" "mut" type_expr

expr           ::= ...
                 | "unsafe" block
```

- All Ichor source files use the `.ichor` extension.
- The default ABI string for `extern` declarations when omitted is `"C"`.
- `unsafe { ... }` is valid both as an expression (evaluating to its tail expression's type, or `()`) and as a statement without a trailing semicolon.

### 1.2 Semantic Rules (`ichor-typeck` & `ichor-borrowck`)

Every function body begins with `unsafe_depth = 0`, except functions declared `unsafe fn`, which begin with `unsafe_depth = 1`. Entering an `unsafe { ... }` block increments `unsafe_depth` by 1 for the duration of the block.

When `unsafe_depth == 0`, the compiler rejects:

- **`E0401` — Raw pointer dereference outside `unsafe`**:
  Dereferencing an expression of type `*const T` or `*mut T` via `*ptr`.
- **`E0402` — Call to `unsafe fn` outside `unsafe`**:
  Calling any function declared with `unsafe fn`.
- **`E0403` — Call to `extern` FFI function outside `unsafe`**:
  Calling any function declared via `extern fn` or `extern "C" { ... }`.
- **`E0404` — Access to `static mut` outside `unsafe`**:
  Reading or writing any `static mut` item. (Immutable `static` items may be read safely, and assignment to an immutable `static` is rejected with `E0302`.)
- **`E0405` — Unchecked pointer/reference cast outside `unsafe`**:
  Any `expr as TargetTy` cast where either the source type or target type is `*const T` or `*mut T`, or where the target type is `&T` or `&mut T`.

Additionally, `ichor-borrowck` enforces:
- **`E0304` — Mutation through `*const T`**:
  Assigning to `*p` where `p: *const T` is rejected even inside `unsafe`.

### 1.3 Zero Runtime Overhead

`unsafe` blocks lower directly to their constituent MIR statements with no wrapper frames, tags, or runtime checks. Safe `.ichor` programs incur zero runtime cost from `unsafe` checking and capability verification.

---

## 2. Package Capability Manifest (`ichor.toml`)

### 2.1 Schema

```toml
[package]
name = "my_app"           # Required package identifier
version = "0.1.0"         # Optional, defaults to "0.1.0"
edition = "2026"          # Optional
entry = "src/main.ichor"  # Optional; defaults to src/main.ichor (root) or src/lib.ichor (dep)

# Optional for dependencies (declares capabilities requested by this package)
# Optional for root (restricts root package if set to false or explicit cap subset)
unsafe = false            # Alias: allow_unsafe = false
allow_ffi = false
caps = []                 # Subset of: "fs", "net", "env", "process", "clock", "io", "sys"

[dependencies]
# Default-deny dependency (no unsafe, no FFI, no host capabilities)
pure_math = { path = "deps/pure_math" }

# Direct dependency with explicit root grants
native_helper = { path = "deps/native_helper", unsafe = true, allow_ffi = true, caps = ["clock"] }

# Subtable form for direct dependencies
[dependencies.net_client]
path = "deps/net_client"
caps = ["net"]

# Explicit root grants for direct OR transitive dependencies
[capabilities.deep_dep]
unsafe = true
allow_ffi = false
caps = ["fs", "io"]
```

### 2.2 Host Capabilities

| Capability | Gated Intrinsics (`sys_*`) |
| :--- | :--- |
| `fs` | `sys_open`, `sys_read`, `sys_write`, `sys_close`, `sys_stat`, `sys_unlink`, `sys_mkdir`, `sys_fs_*` |
| `net` | `sys_socket`, `sys_connect`, `sys_bind`, `sys_listen`, `sys_accept`, `sys_send`, `sys_recv`, `sys_net_*` |
| `env` | `sys_getenv`, `sys_setenv`, `sys_args`, `sys_env_*` |
| `process` | `sys_spawn`, `sys_exec`, `sys_kill`, `sys_exit`, `sys_process_*` |
| `clock` | `sys_time`, `sys_sleep`, `sys_clock_*` |
| `io` | `sys_uring_*`, `sys_poll_*`, `sys_epoll_*`, `sys_kqueue_*`, `sys_io_*` |
| `sys` | Any other `sys_*` host syscall intrinsic |

Unknown capability names in `caps = [...]` are rejected at manifest parse time with `E0504`.

### 2.3 Default-Deny & Non-Inheritance Rules

1. **Default-Deny for Third-Party Packages**: Every non-root package starts with `allow_unsafe = false`, `allow_ffi = false`, `caps = {}`.
2. **No Self-Granting**: Declaring `unsafe = true`, `allow_ffi = true`, or `caps = [...]` in a dependency's own `[package]` section is treated as a *request* that is checked against the root manifest; it never grants capabilities to itself.
3. **No Transitive Inheritance**: Capabilities granted by the root manifest to direct dependency `A` are **never** inherited by `A`'s dependency `C`. Likewise, any capability grants written inside `A/ichor.toml` for `C` are **ignored**. Only the **root** `ichor.toml` (`[capabilities.C]`) can grant capabilities to `C`.
4. **Sibling Isolation**: Granting capabilities to direct dependency `A` does not grant them to sibling dependency `B`.

### 2.4 Capability Diagnostics (`ichor-manifest`)

| Code | Meaning |
| :--- | :--- |
| `E0501` | Package uses `unsafe` (`unsafe { ... }`, `unsafe fn`, `static mut`, raw pointer cast) or requests `unsafe = true` without root grant `unsafe = true`. |
| `E0502` | Package declares or calls an `extern` FFI function or requests `allow_ffi = true` without root grant `allow_ffi = true`. |
| `E0503` | Package invokes a `sys_*` host intrinsic or requests a host capability in `caps` without root grant. |
| `E0504` | Manifest syntax, schema, missing path, unknown capability, or circular dependency error. |

Every diagnostic records the offending `.ichor` or `ichor.toml` file path, line/column span, package name (with transitive parent chain if applicable), missing capability, and a remediation note referencing the root `ichor.toml`.

---

## 3. Lockfile (`ichor.lock`) & Auditing

Running `ichor audit [path/to/ichor.toml] --write-lock` resolves the full package graph, prints a capability audit table, verifies all package sources against their granted capabilities, and writes a deterministic `ichor.lock` pinning each package's version, relative source path, content checksum, and approved capability grants:

```toml
[[package]]
name = "my_app"
version = "0.1.0"
is_root = true
source = "."
checksum = "0123456789abcdef"
granted_unsafe = true
granted_ffi = true
granted_caps = ["fs", "net", "env", "process", "clock", "io", "sys"]
```
