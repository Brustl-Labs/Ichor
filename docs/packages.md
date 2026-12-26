# Ichor Packages, Workspaces, Capabilities, Toolchains & Sparse Registries

This document describes Ichor's unified `ichor.toml` manifest format, SHA-256 `ichor.lock` lockfile, default-deny host capability grants, `ichor pkg` CLI, `ichor toolchain` version pinning, and open sparse registry protocol.

---

## 1. Unified `ichor.toml` Manifest

Both single packages and multi-package workspaces use a single `ichor.toml` schema. Unknown sections and unknown fields are rejected with `E0504` diagnostics citing the exact file path, line, and column.

### Single Package

```toml
[package]
name = "my_app"
version = "0.1.0"
edition = "2026"
entry = "src/main.ichor"

[capabilities]
runtime = [".Stdio", ".Clock"]
test = [".Fs"]

[dependencies]
math_core = { path = "deps/math_core" }
git_util = { git = "https://example.com/ichor/git_util.git", tag = "v1.0.0" }
http-client = "^1.2"

[dev-dependencies]
test_helpers = { path = "deps/test_helpers" }

[grants]
http-client = [".Net", ".Clock"]

[toolchain]
version = "0.1.0"
channel = "stable"

[registries]
default = "https://registry.example.org/index"
```

### Multi-Package Workspace

```toml
[workspace]
members = [
    "pkg/**",
    "apps/*",
]
exclude = ["pkg/experimental"]

[toolchain]
version = "0.1.0"

[grants]
http-client = [".Net", ".Clock"]
```

Workspace commands (`ichor build --workspace`, `ichor check --workspace`, `ichor test --workspace`, `ichor pkg lock`, `ichor pkg audit`) resolve all matching members together and share one root `ichor.lock`.

---

## 2. Host Capability Model (Least Privilege)

Ichor enforces a default-deny capability model covering 10 host capabilities (plus low-level `io` and `sys`):

| Capability | Shorthand | Description |
| :--- | :--- | :--- |
| `.Fs` | `fs` | Filesystem access (`sys_open`, `sys_read`, `sys_write`, `sys_fs_*`) |
| `.Net` | `net` | Networking (`sys_socket`, `sys_connect`, `sys_net_*`) |
| `.Process` | `process` | Process management (`sys_spawn`, `sys_exec`, `sys_process_*`) |
| `.Env` | `env` | Environment variables and arguments (`sys_getenv`, `sys_env_*`) |
| `.Stdio` | `stdio` | Standard I/O streams (`sys_stdin`, `sys_stdout`, `sys_stdio_*`) |
| `.Tty` | `tty` | Terminal control (`sys_isatty`, `sys_tty_*`) |
| `.Clock` | `clock` | Wall/monotonic clocks and timers (`sys_time`, `sys_clock_*`) |
| `.Random` | `random` | Entropy / RNG (`sys_rand`, `sys_random_*`) |
| `.Db` | `db` | Host database handles (`sys_db_*`) |
| `.Scheduler` | `scheduler` | Cooperative/async task scheduler (`sys_yield`, `sys_sched_*`) |

- Third-party dependencies (direct and transitive) receive **zero** host capabilities by default.
- Capabilities are **never inherited** from parent dependencies; only the root `ichor.toml` (`[grants]`, `[grants.<pkg>]`, or `[capabilities.<pkg>]`) can approve them.
- Runtime (`caps` / `runtime`) and test (`test_caps` / `test`) capability sets are tracked separately.

---

## 3. CLI Reference

### `ichor pkg`
- `ichor pkg init [dir] [--workspace] [--name <name>] [--lib|--bin]`
- `ichor pkg add <spec> [--path <p> | --git <url> [--tag <t>|--branch <b>|--rev <sha>] | --registry <url>] [--dev] [--grant <cap,...>] [--offline] [--locked]`
- `ichor pkg remove <name> [--dev]`
- `ichor pkg update [name] [--offline]`
- `ichor pkg lock [--locked] [--offline]`
- `ichor pkg fetch [--locked] [--offline]`
- `ichor pkg why <pkg>`
- `ichor pkg info [pkg]`
- `ichor pkg audit [path/to/ichor.toml] [--write-lock]`
- `ichor pkg publish [--registry <url>] [--dry-run] [--out <dir>]`

### `ichor toolchain`
- `ichor toolchain pin <version> [--channel <ch>]`
- `ichor toolchain install <version> [--offline]`
- `ichor toolchain verify`
- `ichor toolchain show`

### Workspace Build, Check & Test
- `ichor build [--workspace] [--manifest-path <ichor.toml>] [--locked] [--offline]`
- `ichor check [--workspace] [--manifest-path <ichor.toml>] [--locked] [--offline]`
- `ichor test  [--workspace] [--manifest-path <ichor.toml>] [--locked] [--offline]`

---

## 4. Open Sparse Registry Protocol

Ichor does not hardcode a single central registry server. Any HTTP or `file://` sparse index configured under `[registries]` or `--registry` is supported:

- Optional `<index>/config.json`: `{"dl": "<base_or_template>", "api": "<publish_url>"}`
- Package index path: `<index>/1/<n>`, `<index>/2/<n>`, `<index>/3/<c>/<n>`, `<index>/<c1c2>/<c3c4>/<n>` (or `<index>/index/<name>.json`), containing NDJSON version records:
  ```json
  {"name":"http-client","vers":"1.2.3","cksum":"<64-char sha256>","caps":[".Net",".Clock"],"yanked":false}
  ```
- Archive downloads are verified against the expected SHA-256 digest **before** unpacking into `$ICHOR_HOME/cache/registry`.
