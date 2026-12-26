if vim.b.did_ftplugin then
  return
end
vim.b.did_ftplugin = 1

vim.bo.commentstring = "// %s"
vim.bo.comments = "s1:/*,mb:*,ex:*/,://"
vim.bo.shiftwidth = 4
vim.bo.tabstop = 4
vim.bo.expandtab = true

-- Zero-config auto-attach of `ichor lsp` whenever `ichor` is discoverable on PATH
local ok, ichor = pcall(require, "ichor")
if ok then
  ichor.attach(vim.api.nvim_get_current_buf())
end
