# Ichor for Visual Studio Code

First-class syntax highlighting and zero-configuration incremental LSP 3.17 support for `.ichor` source files.

## Zero-Config Quick Start

1. Ensure `ichor` is built and available on your `PATH` (or in `target/release/ichor` / `target/debug/ichor` inside your workspace).
2. Open any `.ichor` file in VS Code — syntax highlighting activates immediately and the extension automatically spawns `ichor lsp`.
3. Optionally override the binary path via `"ichor.server.path"` in VS Code settings.

## Building Locally

```bash
cd editors/vscode
npm install
npm run compile
```
