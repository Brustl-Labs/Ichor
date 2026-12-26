# Ichor for Zed

Tree-sitter syntax highlighting, outline navigation, and zero-configuration `ichor lsp` integration for Zed.

## Zero-Config Quick Start

1. Ensure `ichor` is on your `PATH`.
2. Install this directory as a Zed Dev Extension (`zed: install dev extension` -> select `editors/zed`).
3. Open any `.ichor` file — Zed highlights syntax and automatically launches `ichor lsp` without manual `settings.json` configuration.

## Optional Binary Override

```json
{
  "lsp": {
    "ichor-lsp": {
      "binary": {
        "path": "/path/to/ichor",
        "arguments": ["lsp"]
      }
    }
  }
}
```
