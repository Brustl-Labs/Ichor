# Ichor CLI Reference

Complete reference for `ichor` subcommands and flags.

## Project Scaffolding & Discovery

- `ichor new <path> [--bin|--lib|--workspace] [--name <pkg>] [--force] [--no-agents]`
  Create a new `.ichor` binary, library, or workspace project.
- `ichor guide [topic|list] [--json]`
  Read embedded offline language and CLI documentation.
- `ichor map [path|std] [--sig] [--json]`
  Inspect module trees, exported items, and type signatures using the compiler frontend.
- `ichor show <symbol> [--docs] [--source] [--path <dir|file>] [--json]`
  Display resolved symbol signatures, doc comments, file locations, and source.

## Build, Run, Check, and Test

- `ichor build [file.ichor | --workspace | --manifest-path <ichor.toml>] [OPTIONS]`
- `ichor run [file.ichor | --manifest-path <ichor.toml>] [OPTIONS]`
- `ichor check [file.ichor | --workspace | --manifest-path <ichor.toml>] [OPTIONS]`
- `ichor test [--workspace | --manifest-path <ichor.toml>] [OPTIONS]`

## Codegen Backends and Optimization Flags

- `--dev` — dev profile (`auto` backend: Native ELF64 when supported or Cranelift, at `-O0`; default for `build`/`run`/`test`)
- `--release` — LLVM IR backend at `-O3 -march=native` (AVX2 + FMA)
- `--backend=auto|native|cranelift|llvm|c` — explicit backend selection (default: `auto`)
- `--opt=0|1|2|3` — optimization level (default: `0`)
- `--emit=tokens|ast|mir|layout|c|llvm-ir|clif` — emit intermediate representations
- `--timings` — print per-phase compilation timings
- `--cache` — enable content-addressed incremental binary cache

## Diagnostics, Packages, and Tooling

- `--format=tty|compact|json|sarif` — structured diagnostic output
- `--max-errors=<N>` — limit reported errors per file
- `ichor pkg <init|add|remove|update|lock|fetch|why|info|audit|publish>`
- `ichor toolchain <pin|install|verify|show>`
- `ichor audit [path/to/ichor.toml] [--write-lock]`
- `ichor lsp` — start LSP 3.17 language server over stdio

## Formatting & Test Discovery

- `ichor fmt [path] [--check]` — formats `.ichor` source files in place or checks formatting in CI.
- `ichor test [file.ichor]` — discovers and runs `@test` / `#[test]` functions in standalone files or `ichor.toml` workspaces.
