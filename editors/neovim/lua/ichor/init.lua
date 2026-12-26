local M = {}

M.config = {
  cmd = nil,
  root_markers = { "Cargo.toml", ".git", "ichor.toml" },
  on_attach = nil,
  capabilities = nil,
  auto_start = true,
}

local function find_ichor_cmd()
  if M.config.cmd then
    return M.config.cmd
  end
  if vim.fn.executable("ichor") == 1 then
    return { "ichor", "lsp" }
  end
  local cwd = vim.fn.getcwd()
  for _, rel in ipairs({ "target/release/ichor", "target/debug/ichor" }) do
    local candidate = cwd .. "/" .. rel
    if vim.fn.executable(candidate) == 1 then
      return { candidate, "lsp" }
    end
  end
  return nil
end

local function find_root_dir(bufnr)
  local fname = vim.api.nvim_buf_get_name(bufnr)
  if vim.fs and vim.fs.root then
    local root = vim.fs.root(bufnr, M.config.root_markers)
    if root then
      return root
    end
  end
  if fname ~= "" then
    return vim.fn.fnamemodify(fname, ":p:h")
  end
  return vim.fn.getcwd()
end

function M.setup(opts)
  M.config = vim.tbl_deep_extend("force", M.config, opts or {})
end

function M.attach(bufnr)
  if not M.config.auto_start then
    return
  end
  if not vim.lsp or not vim.lsp.start then
    return
  end
  local cmd = find_ichor_cmd()
  if not cmd then
    return
  end

  vim.lsp.start({
    name = "ichor-lsp",
    cmd = cmd,
    root_dir = find_root_dir(bufnr),
    on_attach = M.config.on_attach,
    capabilities = M.config.capabilities,
  }, { bufnr = bufnr })
end

return M
