# Measurements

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
