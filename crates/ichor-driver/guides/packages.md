# Packages, Workspaces, and Capabilities

Ichor uses `ichor.toml` for package manifests, `ichor.lock` for deterministic SHA-256 lockfiles, and default-deny capability security.

## Single Package Manifest (`ichor.toml`)

```toml
[package]
name = "hello"
version = "0.1.0"
edition = "2026"
entry = "src/main.ichor"

[capabilities]
runtime = []
test = []

[dependencies]

[dev-dependencies]

[grants]

[toolchain]
version = "0.1.0"
```

## Workspaces

```toml
[workspace]
members = ["pkg/**", "apps/*"]
exclude = []

[toolchain]
version = "0.1.0"
```

Run `ichor build --workspace` and `ichor test --workspace` to build and test all workspace members under one shared `ichor.lock`.

## Default-Deny Host Capabilities

Supported host capabilities: `.Fs`, `.Net`, `.Process`, `.Env`, `.Stdio`, `.Tty`, `.Clock`, `.Random`, `.Db`, `.Scheduler`.
Third-party packages receive zero capabilities by default and never inherit grants transitively.

## Package Commands

- `ichor pkg init [dir] [--workspace|--lib|--bin] [--name <name>]`
- `ichor pkg add <spec> [--path <p> | --git <url> | --registry <url>] [--grant <cap,...>]`
- `ichor pkg remove <name>`
- `ichor pkg lock [--locked] [--offline]`
- `ichor pkg audit [--write-lock]`
- `ichor toolchain <pin|install|verify|show>`
