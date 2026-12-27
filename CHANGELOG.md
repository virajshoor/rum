# Changelog

## 1.0.0 · 2026-12-27

First stable, scoped 1.0 release of the Rum compiler, runtime, Barrel package manager, and `rum-lsp` language server.

### Resource contracts
- Extended static `@budget` / `@noalloc` verification to compositional inline `mod` trees (indexed by canonical path), fixed-size array parameters and local bindings (`[T; N]`, `&[T; N]`, `&mut [T; N]`, while keeping slices strictly non-certified), and checked primitive literal `const` items (for expressions, range endpoints, array lengths, and `::std::vec!` lengths).
- Added bounded AST/module recursion (`MAX_AST_DEPTH = 64`) and transient call-graph depth (`MAX_CALL_DEPTH = 32`) guards so pathological nesting returns clean `R3002` errors without stack overflow or cache poisoning.
- Enriched `R3002` and `R3003` JSON diagnostics with structured `call_path`, `resource`, `limit`, and `bound` fields.

### Pointwise `@kernel`, CPU fusion, SIMD, and Metal runtime
- Expanded `@kernel` to support finite `f32` literals, unary negation (`-expr`), and immutable local `let` intermediates within the 63-node expanded budget, generating zero-overhead direct-call `#[inline] run` loops with `compute::Expr::{Const, Neg}`.
- Upgraded dynamic CPU execution to a last-use liveness scheduler (`MAX_OPS = 62`, slot `0` aliasing `out`, `MAX_SCRATCH = 20`) with greedy single-use 2-op instruction fusion (`FusedL`/`FusedR`) over `TILE = 512` fixed-width tiles and outlined tile kernels (`1.39×–1.88×` faster than 0.2 across nested 1M-lane benchmarks, 100% safe Rust, bit-exact IEEE-754 without FMA contraction).
- Added a bounded, thread-safe 64-entry LRU Metal `MTLComputePipelineState` cache with atomic retain on checkout (`~4.3×` faster warm 1,024-lane Metal dispatch vs 0.2), cleanly omitted under `--safe`.
- Upgraded AArch64 NEON `simd::checksum` to a 4-stream vertical `vpadalq_u8` reduction over 2,048-byte blocks (`2.52×` faster at 1 MiB / `59.35 GB/s`, `2.10×` faster at 16 MiB / `38.12 GB/s`).

### Diagnostics, `rum-lsp`, Barrel, and CLI
- Added per-line `SourceMap` remapping so diagnostics on `@noalloc` / `@budget` / `@kernel` lines report exact `.rum` columns; structured dependency frontend/contract errors now reference dependency `.rum` paths instead of Rust `Debug` text.
- Upgraded `rum-lsp` with incremental document sync (`change: 2`), document version tracking, `$/cancelRequest`, accurate UTF-16 ranges (Unicode & CRLF), `didClose` diagnostic clearing, `textDocument/hover` (signatures, contracts, kernel IR), and same-file `textDocument/definition` (including inline-module paths).
- Hardened `rum new` name validation, defaulted `rumc --emit header` to `--crate-type lib` when omitted, and made check-cache writes atomic.

### Examples, verification, and documentation
- Added flagship multi-package application [`examples/imu_pipeline`](examples/imu_pipeline/README.md) exercising Barrel `Rum.lock` auditing, verified `@budget` inline-module DSP filters, `@kernel @noalloc` CPU/Metal stages with scalar-oracle checks, SIMD checksums, `--safe` fallback, and unit tests.
- Expanded automated test coverage to 90 distinct tests / 195 local executions (including `--safe` zero-unsafe runtime tests and 8-thread Metal cache eviction) plus CI verification of `examples/imu_pipeline` on Ubuntu and macOS.
- Published [1.0 specification & compatibility policy](SPECIFICATION.md), [Editor setup](docs/EDITOR_SETUP.md), [0.2 -> 1.0 migration guide](docs/MIGRATION_0.2_TO_1.0.md), and refreshed [BENCHMARKS.md](BENCHMARKS.md), [HARDWARE_BACKENDS.md](HARDWARE_BACKENDS.md), and [IMPLEMENTATION_STATUS.md](IMPLEMENTATION_STATUS.md).

## 0.2.0 preview · 2026-12-27

- Added expression-bodied functions, @noalloc and typed @kernel declarations. Inspect validated trees with rum inspect kernels.
- Generated specialised CPU loops and Metal expressions from the same scalar source. Batched dynamic trees and shared repeated calculations across a tile. Retuned automatic selection against measured Metal costs.
- Required explicit unsafe blocks in unsafe functions. Added --safe builds with portable CPU paths and compiler enforcement of the unsafe_code lint.
- Extended budget checks to signed ranges, literal arrays, lifetime parameters and fixed-width vector payloads. Reject ambiguous raw names and invalid limits. Limit deep call traversal without caching a failure for unrelated callers.
- Added kernel diagnostics, formatter round trips, device parity checks, boundary regressions, version comparisons and a hand-written performance control.

## 0.1.0 preview · 2026-12-27

- Bootstrapped a Rust 2021 compiler driver, native builds and the Apache 2.0 workspace.
- Added structural resource verification, machine-readable summaries, dependency integrity checks and editor diagnostics.
- Added CPU SIMD and executable Metal dispatch. Restricted automatic Metal use after observing subnormal flushing. Disabled contraction after a numerical regression.
- Hardened proof boundaries against overflowing range literals, crate substitution and stale generated inputs. Switched check to MIR emission after a missed constant index error.
- Added compiler, ABI, package and hardware tests, numerical benchmarks and cross-target object checks.
- Added verified Blood and Zerolang comparisons. Introduced opt-in reuse of clean standalone checks with a pinned toolchain and enabled fat LTO for size builds.
