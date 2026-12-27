# Editor Setup (`rum-lsp`)

`rum-lsp` is Rum's built-in stdio Language Server Protocol (LSP) server, installed alongside `rum`, `rumc`, and `barrel`.

## Capabilities (Rum 1.0)

- **Live diagnostics (`textDocument/publishDiagnostics`)**: runs `rum check <scratch.rum> --format json` on unsaved buffers without touching the user's file on disk, mapping source columns accurately back across `@noalloc` / `@budget(...)` / `@kernel` rewrites and converting spans to UTF-16 code units.
- **Incremental document sync**: supports both incremental (`change: 2`) and full-document updates, tracks document versions (ignoring stale versions), handles `$/cancelRequest`, and clears diagnostics on `textDocument/didClose`.
- **Document outline (`textDocument/documentSymbol`)**: lists functions, structs, fields, enums, variants, traits, impls, inline modules, constants, statics, and type aliases.
- **Hover (`textDocument/hover`)**: reports the declared item signature together with verified `@budget` / `@noalloc` resource summaries and `@kernel` IR node counts when available. Hover performs syntactic declaration and contract inspection rather than full expression type inference.
- **Go to definition (`textDocument/definition`)**: jumps to declarations in the active document, including qualified paths into inline modules (`module::item`).

## Quick check

Verify `rum-lsp` is on `PATH`:

```sh
rum-lsp --version
```

`rum-lsp` resolves the sibling `rum` executable in the same directory first and falls back to `rum` on `PATH`.

## Neovim (`nvim-lspconfig` / built-in `vim.lsp`)

Add to your `init.lua`:

```lua
vim.filetype.add({ extension = { rum = "rum" } })

vim.api.nvim_create_autocmd("FileType", {
  pattern = "rum",
  callback = function(ev)
    vim.lsp.start({
      name = "rum-lsp",
      cmd = { "rum-lsp" },
      root_dir = vim.fs.root(ev.buf, { "Rum.toml", ".git" }),
    })
  end,
})
```

## Helix

Add to `~/.config/helix/languages.toml`:

```toml
[[language]]
name = "rum"
scope = "source.rum"
file-types = ["rum"]
roots = ["Rum.toml"]
comment-token = "//"
language-servers = ["rum-lsp"]

[language-server.rum-lsp]
command = "rum-lsp"
```

## VS Code (Generic LSP client)

Install any generic LSP client extension (or configure a workspace client) pointing to:

- **Command**: `rum-lsp` (stdio)
- **File glob**: `**/*.rum`
- **Language ID**: `rum`
- **Formatter**: run `rum fmt <file>` (or wire it via a format-on-save task)

## Troubleshooting

- If diagnostics are empty, verify `rum check <file> --format json` works from the same shell environment and that `~/.cargo/env` (providing `rustc`) is loaded in the editor's PATH.
- `rum-lsp` writes temporary scratch buffers to the OS temp directory (`rum-lsp-<pid>-<seq>.rum`) and removes them immediately after each check.
