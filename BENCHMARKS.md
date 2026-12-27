# Measurements

## Rum 0.2 pointwise execution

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
