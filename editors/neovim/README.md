# Ichor for Neovim

Filetype detection, Tree-sitter queries, fallback Vim syntax, and zero-configuration `ichor lsp` attachment for Neovim 0.10+.

## Zero-Config Installation (lazy.nvim)

```lua
{
  dir = "/path/to/Ichor/editors/neovim",
  ft = "ichor",
}
```

When you open any `.ichor` file with `ichor` on your `PATH`, `ftplugin/ichor.lua` automatically starts `ichor lsp` via `vim.lsp.start` — no manual `nvim-lspconfig` boilerplate required.

## Optional Configuration

```lua
require("ichor").setup({
  cmd = { "/custom/path/to/ichor", "lsp" },
  on_attach = function(client, bufnr)
    -- custom keymaps
  end,
})
```
