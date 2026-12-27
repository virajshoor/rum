# Measurements

## Rum 1.0.0 measurements

All local measurements were collected on **Apple M1 Max** (10 logical CPUs, 64 GB RAM, 32-core GPU with Metal 4), **macOS 27.2.1** (`macOS-27.2.1-arm64`), **`rustc 1.101.0 (4fe83d837 2026-12-22)`** (LLVM 23.1.8), and **Apple Clang 21.0.0**, with uncontrolled thermals and background load.

### Pointwise kernel and dynamic fused execution (`benchmarks/kernel.py`)

Evaluating `(x - y) * (x + y) + x * y` on `1,048,576` `f32` pairs (`--profile performance --target native`, 3 warmups, 15 measured samples, scalar reference verification outside timing):

| Path | 0.1 baseline (ms) | 0.2 baseline (ms) | 1.0.0 (ms, median ± SD) | vs 0.2 |
|---|---:|---:|---:|---:|
| Dynamic `compute::Expr` | 20.940 ± 0.277 | 0.570 ± 0.053 | **0.423 ± 0.045** (tail 0.363) | **1.35× faster** (~49× vs 0.1) |
| Hand-written `zip` control | 0.147 ± 0.022 | 0.161 ± 0.012 | **0.187 ± 0.020** | ~parity |
| Generated `@kernel` (`energy::run`) | — | 0.163 ± 0.013 | **0.173 ± 0.024** | matches direct loop |

The 1.0.0 harness binary size is `555,256` bytes. Detailed 7-shape CPU tiled-fusion results (`benchmarks/compute02.rs`) and Metal cold/warm/cached dispatch timings (`runtime/bench.rs`) are recorded in [Hardware backends](HARDWARE_BACKENDS.md#cpu-tiled-planner-measurements-for-100-benchmarkscompute02rs): at `1,048,576` lanes, 1.0.0's 2-op fusion and `TILE = 512` tiled executor run **1.39×–1.88× faster** than 0.2 across all six nested shapes (`tree` 605.21 -> **321.08 µs**, `comb31` 2,838.88 -> **1,658.58 µs**, `balanced31` 2,434.42 -> **1,631.58 µs**), and warm cached Metal dispatch at `1,024` lanes drops from ~911–956 µs (0.2) to **213–223 µs** (~4.3× faster).

### Native numerics: Rum 1.0.0 vs Rust vs C (`benchmarks/run.py --native-cpu --no-save`)

2 warmups, 7 child-process runs per executable, all 12 checksum checks passed. Rum and Rust use level 3, thin LTO, one codegen unit, checked integer overflow, and native CPU targeting; C uses C11, `-O3`, `-flto=thin`, `-ffp-contract=off`, and native CPU targeting.

| Workload | Rum (ms, median ± SD) | Rust (ms, median ± SD) | C (ms, median ± SD) | Rum vs C | Rum / C binary size |
|---|---:|---:|---:|---:|---|
| Dot, 2M elements × 50 | **107.18** ± 1.48 | 107.52 ± 0.74 | 107.01 ± 0.68 | 1.00× | 472.5 KiB / 32.8 KiB |
| Matrix multiply, 576², i-k-j | **36.48** ± 0.62 | 37.10 ± 0.19 | 36.18 ± 0.80 | 1.01× | 472.5 KiB / 32.9 KiB |
| N-body, 512 bodies × 120 | **48.95** ± 0.40 | 49.36 ± 0.39 | 48.77 ± 0.43 | 1.00× | 472.5 KiB / 32.8 KiB |
| Jacobi 2D, 512² × 600 | **55.58** ± 0.48 | 55.64 ± 0.25 | 55.78 ± 0.73 | 1.00× | 472.6 KiB / 32.9 KiB |

### SIMD checksum (`simd::checksum`)

| Input size | Portable median | 0.2 NEON median | 1.0.0 NEON (4-stream `vpadalq_u8`) | Speedup vs 0.2 NEON |
|---|---:|---:|---:|---:|
| 1 MiB (`benchmarks/simd.rum`, 21 runs) | 89.13 µs (89.04–89.21) | 44.54 µs | **17.67 µs** (17.54–17.88, **59.35 GB/s**) | **2.52×** (5.04× vs portable) |
| 16 MiB (DRAM-bound microbenchmark) | — | 926.21 µs (18.11 GB/s) | **440.12 µs** (**38.12 GB/s**) | **2.10×** |

### CLI and multi-package project latency

Measured with pinned `RUM_RUSTC="$(rustup which rustc)"` on `examples/checksum.rum` and the multi-package [`examples/imu_pipeline`](examples/imu_pipeline/README.md):

| Operation | Median [min, max] |
|---|---:|
| `rum check examples/checksum.rum` (cold) | **62.14 ms** [60.08, 136.65] |
| `rum check examples/checksum.rum` (warm unchanged, cache hit) | **6.60 ms** [6.07, 7.74] |
| `rum check examples/checksum.rum` (warm changed) | **61.48 ms** [60.16, 63.46] |
| `examples/imu_pipeline` cold build | **665.84 ms** |
| `examples/imu_pipeline` warm `rum run` | **570.69 ms** [555.71, 818.09] |

## Historical Rum 0.2 pointwise execution

[All observations](benchmarks/kernel-m1.json) on Apple M1 Max, macOS 27.2.1, rustc 1.101.0. The [harness](benchmarks/kernel.rum) evaluates `(x - y) * (x + y) + x * y` on 1,048,576 f32 pairs with performance profile and native CPU targeting. The first run alternated the two paths each round with three warmups and 15 measured samples per path. Every output vector is checked against a scalar reference outside the timed region. Inputs and outputs are reused. Launch, allocation and compilation are excluded. Versions run sequentially with uncontrolled thermals and background load.

| CPU path | Median ms | Sample standard deviation ms |
|---|---:|---:|
| 0.1 expression | 20.329 | 0.080 |
| 0.1 expression repeat | 20.678 | 0.207 |
| 0.2 expression | 0.505 | 0.031 |
| 0.2 compiled kernel | 0.148 | 0.009 |

The dynamic API was about 40 times faster here. The generated kernel took about one third of the new dynamic API time. These ratios compare specific implementations of one formula. Ordinary hand-written arithmetic loops in 0.1 already had access to LLVM optimisation. This experiment measures neither language-wide speedup nor a lead over other compilers. The two-path harness grew from 503,192 to 503,272 bytes.

### Hand-written control

The [follow-up run](benchmarks/kernel-control-m1.json) adds a direct zip loop to the same harness. It rotates three cases and otherwise uses the same procedure. This is the version now in the repository. Each cell gives median ± sample standard deviation in milliseconds.

| Version | Dynamic tree | Hand-written loop | Generated kernel |
|---|---:|---:|---:|
| 0.1 | 20.940 ± 0.277 | 0.147 ± 0.022 | Unavailable, repeated tree 20.861 ± 0.262 |
| 0.2 | 0.570 ± 0.053 | 0.161 ± 0.012 | 0.163 ± 0.013 |

The 0.2 kernel ran close to the hand-written 0.2 loop and both had higher medians than the direct 0.1 loop in this run. The dynamic API improved by about 37× in this comparison.

Run `python3 benchmarks/kernel.py` with rumc on PATH. To include the old measurement, build commit 9f854fe separately and set RUMC_01 to its rumc path. The script substitutes the equivalent runtime tree for the generated kernel on 0.1. The broader dynamic tree microbenchmark checks seven expression shapes at four sizes against an independent recursive evaluator.

```sh
rustc --edition=2021 -O benchmarks/compute02.rs -o target/compute02
target/compute02
```

## Historical 0.1 measurements


Apple M1 Max, 10 logical CPUs, macOS 27.2.1 arm64, rumc 0.1.0, rustc 1.101.0, Apple Clang 21.0.0, Python 3.9.6. One development-machine run. System load, clock speed and thermals were uncontrolled.

```sh
./scripts/bootstrap.sh
export PATH="$PWD/target/install/bin:$HOME/.cargo/bin:$PATH"
python3 benchmarks/run.py
python3 benchmarks/check.py
rum run --profile performance benchmarks/simd.rum
```

The Python runner records flags, build times, executable sizes, checksums, individual samples and summary statistics under benchmarks/results. The [recorded run](benchmarks/apple-m1-max.json) has local paths and hostname redacted. Each timed sample starts a fresh child process and includes setup, execution and output. Two warmups precede seven samples per executable. All 12 checksums passed. Checksum agreement is a regression signal and cannot establish equivalence on every input.

Rum and Rust used the same numerical source, level 3, thin LTO, one codegen unit and checked integer overflow. C used C11, -O3, -flto=thin and -ffp-contract=off. All used the host baseline. The shared Rust backend makes similar performance unsurprising. Values are median milliseconds with sample standard deviation in parentheses.

| Workload | Rum | Rust | C |
|---|---:|---:|---:|
| Dot, 2M elements × 50 | 101.48 (0.15) | 101.43 (0.66) | 101.33 (0.77) |
| Matrix multiply, 576², i-k-j | 33.79 (0.14) | 34.21 (0.07) | 33.54 (0.16) |
| N-body, 512 bodies × 120 | 46.53 (0.17) | 46.30 (0.20) | 45.74 (0.35) |
| Jacobi, 512² × 600 | 52.14 (0.34) | 52.20 (0.22) | 51.73 (0.86) |

Rum and Rust executables were 472.5–472.6 KiB. C executables were 32.8–32.9 KiB. These file sizes include different runtime and linking choices. No language-wide performance ranking follows.

## Compiler and dispatch

After two warmups, 11 release CLI launches gave median (sample SD) of 3.22 (0.30) ms for --version, 58.88 (0.68) ms for repeated checksum checks and 57.72 (0.62) ms for hello checks. The cumulative child peak RSS reported by getrusage reached 105,955,328 bytes on macOS. These are warm unchanged-source checks on tiny programs.

For 1 MiB of repeating bytes, 21 in-process samples after two warmups measured the portable checksum at 112.291 µs median (99.333–119.959) and dispatched NEON at 44.542 µs (44.334–45.250). Both produced 133693440. See [CPU and Metal results](HARDWARE_BACKENDS.md) for transfer-inclusive measurements and the limitations of comparing a recursive evaluator with a compiled shader.

The [follow-up comparison](benchmarks/peers/README.md) measures Blood on two workloads and a verified Zerolang leaf with a C driver on one. Zig was unavailable. Sorting, hash maps, allocator, JSON, file processing, multithreaded comparisons, per-kernel peak RSS and controlled cold builds remain unmeasured.
