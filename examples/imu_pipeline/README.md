# IMU Telemetry Pipeline (`examples/imu_pipeline`)

A self-contained, multi-package Rum 1.0 example demonstrating static resource contracts, `@kernel` GPU/CPU dispatch with scalar-oracle verification, NEON/SIMD checksums, deterministic `Rum.lock` auditing, `--safe` fallback mode, and `rum test`.

## Project Layout

```text
examples/imu_pipeline/
├── Rum.toml               # Root package depending on local `dsp` package (^1.0)
├── Rum.lock               # Pinned SHA-256 lockfile audited by `barrel audit`
├── src/main.rum           # CSV parser, dispatch driver, oracle checks, unit tests
├── data/
│   ├── imu_samples.csv    # 32-sample IMU frame (accel, gyro, temperature)
│   └── expected_output.txt# Exact deterministic stdout for `rum run`
└── dsp/
    ├── Rum.toml           # Local dependency package (`dsp` 1.0.0)
    └── src/lib.rum        # Statically verified `@budget` filters + `@kernel` stages
```

## What It Demonstrates

1. **Statically verified resource budgets (`dsp/src/lib.rum`)**:
   - `calibrate_and_smooth` enforces `@budget(heap: 0, iterations: 192, calls: 33, io: false, blocking: false, device: 0)` across inline module `filter::{smooth_channel, fir4_weighted}` with fixed-size `[f32; 32]` / `[f32; 4]` arrays and compile-time `const` bounds (`32 + 32 + 32 * 4 = 192` iterations, `1 + 32 = 33` calls).
   - `frame_energy` enforces `@budget(heap: 0, iterations: 32, calls: 1, io: false, blocking: false, device: 0)` over `filter::sum_of_squares`.
2. **Data-parallel `@kernel @noalloc` stages (`dsp/src/lib.rum`)**:
   - `compensate_accel` and `fuse_tilt_metric` use `f32` literals, immutable `let` intermediates, and unary negation `-expr`, compiled to a fused tiled CPU executor and (on Apple Silicon macOS) Metal compute shaders with identical semantics.
   - Every stage verifies its output against the scalar oracle (`oracle_max_abs_err=0.000000`).
3. **SIMD checksum (`simd::checksum`)**:
   - Computes an architecture-accelerated checksum over the quantized tilt frame and checks parity with `simd::portable`.
4. **Offline lockfile verification (`barrel audit`)**:
   - Verifies the local `dsp` package contents match the SHA-256 digest pinned in `Rum.lock`.

## Quick Start

From `examples/imu_pipeline/`:

```bash
# Verify locked dependency hashes offline
barrel audit

# Inspect exact verified resource bounds on the DSP library
rum inspect resources dsp/src/lib.rum

# Run the pipeline (deterministic CPU execution on 32-sample frame)
rum run

# Run the unit test suite (including malformed CSV checks and Metal/CPU parity)
rum test

# Force Metal dispatch on macOS (falls back cleanly to CPU on non-Metal hosts)
rum run -- --metal

# Build & run with zero unsafe runtime code (`--safe` disables Metal/SIMD unsafe paths)
rum run --safe
rum run --safe -- --metal
```

## Verifying Compile-Time Budget Enforcement

Lower `iterations: 192` to `iterations: 100` on `calibrate_and_smooth` in `dsp/src/lib.rum` and run:

```bash
# Direct file check (or run `barrel update && rum check --format json` for the full workspace)
rum check dsp/src/lib.rum --format json
```

The compiler rejects the build with error `R3003`, reporting `resource: "iterations"`, `limit: 100`, `bound: 192`, and the exact `call_path` through `calibrate_and_smooth -> filter::smooth_channel -> filter::fir4_weighted`. If you run `barrel audit` without updating `Rum.lock`, Barrel also catches the unreviewed dependency edit offline.
