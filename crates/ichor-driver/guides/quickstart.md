# Ichor Quickstart

Create, test, and run a new Ichor project in seconds.

## Create a Project

```sh
# Binary project (default)
ichor new hello
cd hello
ichor test
ichor run

# Library project
ichor new --lib mylib

# Multi-package workspace
ichor new --workspace myws
```

## Project Layout

A binary project contains:

- `ichor.toml` — package manifest, dependencies, and capability grants
- `src/main.ichor` — executable entry point (`fn main() -> i64`)
- `tests/basic_test.ichor` — starter test executed by `ichor test`
- `AGENTS.md` — coding agent guidelines for the project

## Everyday Commands

- `ichor check` — fast type, borrow, and capability check without codegen
- `ichor test` — type-check package and run all `tests/*.ichor` tests (default `-O0` dev profile)
- `ichor run` — compile and execute the package binary (or a specific `.ichor` file) using the default `-O0` `auto` backend (Native ELF64 or Cranelift)
- `ichor build` — build a binary in the default `-O0` `auto` dev profile (`--dev` selects the same profile explicitly)
- `ichor build --release` — optimized LLVM IR native build (`-O3 -march=native`)
- `ichor map --sig` — inspect module structure and function signatures
- `ichor show <symbol> --docs` — inspect a symbol's signature, docs, and source
- `ichor guide <topic>` — read offline language and CLI documentation
