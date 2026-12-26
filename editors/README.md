# Ichor Editor Extensions & Syntax Grammars

This directory contains the canonical syntax grammars for `.ichor` source files and first-class, zero-configuration editor extensions wired directly to `ichor lsp`.

## Packages

| Package | Path | Syntax | LSP Integration | Setup Required |
| --- | --- | --- | --- | --- |
| **Tree-sitter** | `editors/tree-sitter-ichor/` | Canonical Tree-sitter grammar + queries + corpus tests | — | — |
| **TextMate** | `editors/textmate/` | Canonical `ichor.tmLanguage.json` + language config | — | — |
| **VS Code** | `editors/vscode/` | Bundled TextMate grammar | Auto-launches `ichor lsp` via `vscode-languageclient` | **Zero-config** when `ichor` is on `PATH` |
| **Zed** | `editors/zed/` | Bundled Tree-sitter queries (`highlights`, `outline`, `indents`) | Auto-launches `ichor lsp` via `worktree.which("ichor")` | **Zero-config** when `ichor` is on `PATH` |
| **Neovim** | `editors/neovim/` | Tree-sitter queries + Vim fallback syntax + `ftdetect` | Auto-attaches `ichor lsp` via `vim.lsp.start` in `ftplugin/ichor.lua` | **Zero-config** when `ichor` is on `PATH` |

## Supported LSP 3.17 Features (`ichor lsp`)

- **Incremental document sync** (`TextDocumentSyncKind.Incremental` with full-sync fallback)
- **Live compiler diagnostics** (`textDocument/publishDiagnostics` sharing Ichor's lexer, parser, type checker, and borrow checker)
- **Hover** (`textDocument/hover` for functions, structs, fields, inferred local types, imports, and built-ins)
- **Go to definition** (`textDocument/definition` across workspace files and imported modules)
- **Document & workspace symbols** (`textDocument/documentSymbol`, `workspace/symbol`)
- **Folding ranges** (`textDocument/foldingRange`)
- **Context-aware completion** (`textDocument/completion` with dot-member struct fields, import paths, and lexical scope)
- **Find references** (`textDocument/references` across multi-file workspaces with lexical shadowing isolation)
- **Safe rename** (`textDocument/prepareRename` & `textDocument/rename` producing atomic `WorkspaceEdit`s while rejecting invalid identifiers and external dependency symbols)
- **Quick-fix code actions** (`textDocument/codeAction` for missing `mut`, missing `;`, missing struct fields, and auto-imports)
- **Request cancellation & stale-snapshot preemption** (`$/cancelRequest`)

## Testing the Tree-sitter Grammar

```bash
cd editors/tree-sitter-ichor
npx tree-sitter-cli generate
npx tree-sitter-cli test
```
