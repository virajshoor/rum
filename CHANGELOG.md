# Changelog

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
