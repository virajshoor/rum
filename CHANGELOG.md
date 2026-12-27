# Changelog

## 0.1.0 preview · 2026-12-27

- Bootstrapped a Rust 2021 compiler driver, native builds and the Apache 2.0 workspace.
- Added structural resource verification, machine-readable summaries, dependency integrity checks and editor diagnostics.
- Added CPU SIMD and executable Metal dispatch. Restricted automatic Metal use after observing subnormal flushing. Disabled contraction after a numerical regression.
- Hardened proof boundaries against overflowing range literals, crate substitution and stale generated inputs. Switched check to MIR emission after a missed constant index error.
- Added compiler, ABI, package and hardware tests, numerical benchmarks and cross-target object checks.
- Added verified Blood and Zerolang comparisons. Introduced opt-in reuse of clean standalone checks with a pinned toolchain and enabled fat LTO for size builds.
