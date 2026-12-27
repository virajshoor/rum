# Blood and Zerolang comparison

## Rum 0.2

[All samples](rum02.json) from the pinned-compiler protocol below. Both workloads passed the output checks. All medians include process startup. The small runtime differences and few workloads do not support a general ranking. Binary sizes were unchanged from the earlier run.

| Operation | Rum 0.2 ms | Blood ms | Zero leaf + C ms |
|---|---:|---:|---:|
| 50M recurrence steps | 50.369 | 50.290 | 50.051 |
| 2M-element f64 dot × 50 | 102.099 | 101.802 | — |
| Warm unchanged recurrence check | 4.825 | 6.636 | — |
| Warm unchanged dot check | 4.929 | 6.786 | — |

## Rum 0.1

Measured on an Apple M1 Max with macOS 27.2.1. The [baseline](baseline.json) and [pinned compiler](pinned.json) files contain all timed observations. Each cell is a median in milliseconds for 12 fresh processes after three warmups per tool, rotating order every round. Both sets include program startup and stdout. The benchmark checks each output. All passed.

| Operation | Rum baseline | Blood baseline | Zero leaf + C baseline | Rum pinned | Blood repeat | Zero leaf + C repeat |
|---|---:|---:|---:|---:|---:|---:|
| 50M recurrence steps | 50.198 | 50.025 | 49.813 | 50.324 | 50.230 | 49.828 |
| 2M-element f64 dot × 50 | 101.457 | 101.604 | — | 101.536 | 101.684 | — |
| Warm unchanged recurrence check | 58.124 | 7.276 | — | 4.753 | 6.621 | — |
| Warm unchanged dot check | 59.136 | 7.333 | — | 4.753 | 6.528 | — |

The cache improved unchanged check latency. With the compiler pinned Rum reuses a previous clean check after validating the source and toolchain fingerprint. Blood checks the corresponding single-entry package with its own cache. This comparison does not measure edit latency. When a source changes, Rum still runs the Rust backend.

The two applications are too few for a general performance ranking. The runtime differences between Rum and Blood are small compared with variation in several cells. The hand-written Zero leaf with a C host had the lowest recurrence median. No comparison was run for unimplemented cells.

| Executable bytes | Rum performance | Blood release | Zero leaf + C |
|---|---:|---:|---:|
| Recurrence | 462,872 | 151,830 | 33,464 |
| Dot | 483,976 | 184,902 | — |

Blood and Rum used level 3 and thin LTO. Native runtimes, libraries, safety checks, output formatting and linker defaults differ. Rum's separate size profile reduced its recurrence binary from 343,088 to 285,936 bytes and dot from 376,640 to 302,624 after enabling whole-program LTO. Both outputs were checked. Size builds abort on panic. These sizes still exceed the Blood release sizes.

## Reproduction

Use the [Blood v0.0.25 macOS ARM64 release](https://github.com/anomalyco/blood/releases/tag/v0.0.25) and [Zerolang v0.18.2 zero-darwin-arm64](https://github.com/vercel-labs/zerolang/releases/tag/v0.18.2). Verify against SHA256SUMS.txt and CHECKSUMS.txt respectively. Put the extracted blood and zero commands on PATH or set BLOOD and ZERO to absolute paths. Run in the repository root with the bootstrapped release tools on PATH.

```sh
unset RUM_RUSTC
python3 benchmarks/peers/compare.py
RUM_RUSTC="$(rustup which rustc)" python3 benchmarks/peers/compare.py
```

The first data file predates the cache and size change. The second uses the updated code. CPU load, temperature and frequency were uncontrolled. The program inputs are fixed. For recurrence, start at 42 and update x to (3x modulo 2⁶⁴) XOR i for i from 0 to 49,999,999. Dot uses the same initialisation and update order as the main suite.

Zerolang verifies machine code. Its available ARM64 leaf target here is linux-aarch64. The initial loop failed its bounded-loop verification. The runner instead verifies a straight-line 196-byte leaf for 16 steps. The same bytes are linked into a macOS C driver using the shared x0 and x1 register convention. The host supplies the remaining loop, process startup and printing. The leaf has no system calls, memory accesses or stack operations. Verification covers only that leaf. This is a hybrid comparison, with no claim about a native Zerolang macOS application runtime.
