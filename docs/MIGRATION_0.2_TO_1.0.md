# Upgrading from Rum 0.2 to Rum 1.0

Rum 1.0 stabilizes the 0.2 core compiler, resource contracts, pointwise `@kernel` lowering, Barrel package locking, C ABI header export, and `rum-lsp` editor protocol.

## What is stable in Rum 1.0

- **Language core**: Rust 2021 semantics lowered through stable `rustc`, expression-bodied top-level functions (`fn f(x: i32) -> i32 = x * x;`), `@noalloc`, `@budget(...)`, and `@kernel`.
- **Diagnostic contract**:
  - `R0001` — lexical error
  - `R0002` — syntax / parse error
  - `R0003` — unsupported `@budget` / `@noalloc` / `@kernel` location
  - `R0100` — uncoded backend diagnostic fallback
  - `R3001` — malformed resource contract
  - `R3002` — unprovable or unknown resource effect (fail-closed)
  - `R3003` — declared resource budget exceeded
  - `R4001` — malformed `@kernel` declaration or unsupported body statement
  - `R4002` — unsupported `@kernel` expression
  - `R4003` — `@kernel` expression exceeds the 63-node limit
  - `--format json` preserves the required fields (`code`, `message`, `line`, `column`, `end_line`, `end_column`) and adds optional structured fields (`file`, `hint`, `resource`, `limit`, `bound`, `call_path`).
- **CLI & tooling**: `rum new|init|build|run|check|test|bench|fmt|fix --safe|lint|doc|clean|inspect|analyse`, `rumc`, `barrel` (`Rum.toml` + `Rum.lock` format 1), and `rum-lsp` over stdio JSON-RPC.
- **Safety flags**: `--safe` enforces `forbid(unsafe_code)` across the compiled unit (including embedded Barrel modules) and selects CPU-only portable paths.

## Breaking or behavioral changes from 0.2

1. **Exact `.rum` column mapping for expanded attributes**:
   - Diagnostics on the same line as `@noalloc`, `@budget(...)`, or `@kernel` now report original `.rum` column numbers rather than the expanded `#[budget(heap=0)]` offsets.
   - `rum-lsp` diagnostic and symbol ranges now use UTF-16 code units accurately for Unicode and CRLF files and populate true `end_line` / `end_column` spans.
2. **Structured dependency diagnostics**:
   - Frontend and contract errors inside Barrel dependencies now emit structured diagnostics (including under `--format json`) referencing the dependency's `.rum` path, instead of Rust `Debug` text.
3. **Expanded `@kernel` body grammar**:
   - `@kernel` functions now accept immutable local `let` intermediates (`let name = expr;` / `let name: f32 = expr;`), finite `f32` literals, and unary negation (`-expr`), in addition to `+`, `-`, `*`, and parentheses.
   - Code previously relying on `let` inside `@kernel` being rejected with `R4001` will now compile if it is a valid immutable `f32` intermediate; `let mut`, non-`f32` annotations, shadowing, and statement expressions remain rejected with `R4001`.
4. **Expanded resource contract coverage**:
   - Compositional inline `mod` functions, validated fixed-size array parameter/local loop lengths, and checked primitive literal `const` items are now supported by `@budget` / `@noalloc` verification.
   - Contract soundness checks remain strictly fail-closed: out-of-line `mod m;`, `#[macro_use]`, and unrecognized non-`doc` item attributes continue to fail closed.
5. **Stricter project name validation in `rum new`**:
   - `rum new NAME` now rejects empty names, path separators, `.`/`..`, and names not starting with an ASCII letter or underscore.
6. **`rumc --emit header` default crate type**:
   - When `--crate-type` is omitted with `--emit header`, `rumc` now defaults to `lib` rather than `bin`, allowing library `.rum` files without `fn main()` to export headers directly.

## Explicit 1.0 boundaries (deferred to post-1.0)

- Resource contracts remain closed-world per compilation unit and do not prove stack frame sizes, dynamic/unbounded recursion, cross-package call summaries, or general trait dispatch.
- `@kernel` covers two-input pointwise `f32` expressions up to 63 nodes on CPU and Apple Metal (with explicit opt-in for Metal subnormal flushing via `compute::Target::Metal` or `compute::dispatch_with`). CUDA, Vulkan, ROCm, and persistent device buffers remain post-1.0.
- `rum-lsp` checks isolated scratch files (project-wide dependency resolution and full expression type inference remain post-1.0).
- Barrel uses explicit local paths and pinned 40-digit Git commits without a hosted package registry.
