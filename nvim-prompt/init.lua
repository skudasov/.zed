-- Minimal nvim for writing Claude Code prompts (Ctrl+G), separate from the LazyVim config.
-- `just nvim-prompt` installs it as ~/.config/nvim-prompt/init.lua and aliases
-- claude='NVIM_APPNAME=nvim-prompt claude', so Ctrl+G's plain `nvim` ($EDITOR) loads this.
-- Blends into the terminal: its background, no line numbers, no status line / command line.

vim.o.termguicolors = true
vim.cmd.colorscheme("default")
-- NONE = the terminal's own background (Herdr #303135), so it always matches.
for _, g in ipairs({ "Normal", "NormalNC", "EndOfBuffer", "SignColumn", "MsgArea" }) do
  vim.api.nvim_set_hl(0, g, { bg = "NONE" })
end

vim.o.number = false
vim.o.relativenumber = false
vim.o.signcolumn = "no"
vim.o.fillchars = "eob: " -- no ~ below the text
vim.o.laststatus = 0 -- no status line
vim.o.cmdheight = 0 -- no command line until you type :
vim.o.ruler = false
vim.o.showmode = false
vim.o.showcmd = false
vim.o.shortmess = vim.o.shortmess .. "IWF" -- no intro, "written", file info messages

-- Prose: soft-wrap at word boundaries.
vim.o.wrap = true
vim.o.linebreak = true
