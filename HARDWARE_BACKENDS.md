# Hardware backends

The host path delegates code generation to Rust and LLVM. Portable uses the target baseline. Native passes `-Ctarget-cpu=native`, so that binary may require the build machine's features. LLVM may vectorize loops when profitable. No particular SIMD instruction is guaranteed.

### Explicit CPU variants

`simd::checksum(&bytes)` selects an implementation of the wrapping `u64` sum of `u8` values at runtime. AArch64 uses a 4-stream vertical NEON `vpadalq_u8` reduction over 2,048-byte blocks (widening with `vpaddlq_u16` -> `vpadalq_u32` -> a single `vaddvq_u64` per block) if NEON is detected, achieving ~59.3 GB/s on 1 MiB (L2-resident, 2.52× faster than 0.2) and ~38.1 GB/s on 16 MiB (2.10× faster than 0.2) on Apple M1 Max. x86-64 has an AVX2 sum-of-absolute-differences path on 32-byte chunks. Both handle unaligned input, finish tails with `simd::portable`, and fall back to that loop if the feature is absent or under `--safe` (`--cfg rum_safe`). The x86-64 path is exercised in CI on `ubuntu-latest` rather than on Apple Silicon. This specialization is limited to the checksum library routine.

## A small kernel language

`compute::Expr` is a closed typed tree. Its leaves are `A`, `B` (current lane of the two `f32` slices), and `Const(f32)` (an inline finite or bit-exact `f32` constant, preserving `-0.0`). Its operations are unary `Neg` and binary `Add`, `Sub`, and `Mul`. `Neg` flips the IEEE-754 sign bit (`-x`, never `0.0 - x`). A lane writes exactly one `f32` to its own slot. The grammar excludes pointer arithmetic, branches, cross-lane writes, barriers, callbacks, and arbitrary shader text. Borrow checking separates the output from both inputs. Before touching `dst`, dispatch validates equal lengths, complexity, device budget, and workgroup bounds; `dst` is left untouched on every error. At most 63 expanded tree nodes are allowed, counting repeated subexpressions each time (so up to 62 unary `Neg` operations or 31 binary operations).

```rust
fn main() {
    use compute::{dispatch_with, Config, Expr::*, Target};
    let mut out = [0.0; 3];
    let cfg = Config { allow_flush_to_zero: true, ..Default::default() };
    let backend = dispatch_with(cfg, Target::Auto, Add(&A, &Neg(&B)),
        &[1., 2., 3.], &[4., 5., 6.], &mut out).unwrap();
    assert_eq!(out, [-3., -3., -3.]);
    println!("{backend:?}");
}
```

### Source-level `@kernel` ergonomics (Rum 1.0.0)

- `@kernel` accepts finite `f32` literals (unsuffixed floats, `f32`-suffixed floats, and `f32`-suffixed integers such as `2f32`; non-finite floats, unsuffixed integers, and other suffixes fail with `R4002`), unary negation (`-expr`), and immutable local intermediates (`let name = expr;` or `let name: f32 = expr;`) before the final tail expression (`let mut`, patterns, `_`, `ref`, shadowing/duplicates, non-`f32` types, uninitialized or `let-else` bindings, attributes, and statement expressions fail with `R4001`).
- Each `let` initializer is validated within the 63-node budget even if unused, and referencing a binding charges its expanded node count so exponential reuse fails cleanly with `R4003`.
- The original scalar function body stays intact for `@noalloc` verification.
- The generated module `mod <name>` keeps `EXPR`, `#[inline] run(a, b, out)`, and `#[inline] dispatch(target, a, b, out)` (`Auto`/`Cpu` stay on CPU to preserve subnormals; `Metal` delegates to `compute::dispatch`). Instead of routing each lane through a function-pointer variable, `run` uses a zero-cost signature check (`let _: fn(f32, f32) -> f32 = super::<name>;`) and calls `super::<name>(a[i], b[i])` directly over `0..n`. In `rumc --profile performance --emit llvm-ir` on `blend`, LLVM inlined the kernel directly into the loop body with strict IEEE-754 `fsub`/`fmul`/`fadd`/`fneg` instructions and no indirect call (no `fast`, `contract`, `reassoc`, or `@llvm.fma`).

### Dynamic CPU and Metal execution (Rum 1.0.0)

- `dispatch(target, expr, a, b, dst)` uses the default configuration. Empty arrays return `Cpu`.
- The dynamic CPU path uses allocation-free slice loops for copies, `Const`, `Neg` of a leaf/constant, and simple `A op B` trees, a scalar evaluator for other expressions below 16 lanes, and a compact `SMALL_TILE = 64` path (`exec_small`) for 16–511 lanes.
- Larger nested expressions run in fixed-width 512-lane tiles (`TILE = 512`, processed with `chunks_exact(512)` over `[f32; 512]` arrays via outlined `#[inline(never)]` tile kernels, plus a short slice tail loop). `schedule()` supports up to `MAX_OPS = 62` operations, deduplicates identical subexpressions (comparing `Const` by `f32::to_bits()` so `+0.0` and `-0.0` stay distinct), fuses greedy single-use 2-op binary chains (`InstKind::FusedL`: `op2(op1(a, b), c)` and `InstKind::FusedR`: `op2(c, op1(a, b))`, halving L1 scratch traffic on deep DAGs while remaining 100% safe Rust and strictly bit-exact IEEE-754 with no FMA contraction), and assigns reusable scratch slots via last-use liveness. Slot `0` aliases `out`, so chains and single-live-value DAGs touch zero stack scratch rows, and the 63-node bound guarantees at most `MAX_SCRATCH = 20` scratch rows (with fallback to unfused scheduling if fusion would exceed `MAX_SCRATCH`). `tiled_with::<S>` allocates stack depth across `0`, `1`, `4`, `8`, and `20` rows and forwards to a single shared `exec_tiled` driver, keeping generated LLVM IR compact. Fast-math, FMA contraction, and reassociation remain disabled.
- Explicit Metal requests accept Metal arithmetic, including flushing subnormal values to zero on arithmetic (a hardware probe multiplying `f32::MIN_POSITIVE` by `0.5` produced zero on the tested GPU). Constants emit `as_type<float>(0x{:08x}u)` and `Neg` emits `as_type<float>(as_type<uint>(...)^0x80000000u)` so constant bit patterns (including `-0.0`) and sign-bit flips match IEEE-754 bitwise even on zeros and subnormals. Fast math and contraction remain disabled (`#pragma clang fp contract(off)` and `setFastMathEnabled: 0`). Exact equality on arbitrary inputs across devices is not guaranteed.
- `Auto` preserves host arithmetic by default. With explicit `allow_flush_to_zero: true`, it attempts Metal when `unique_operations * lanes > 12_000_000 + 20 * lanes` (unchanged from 0.2). It falls back to CPU on returned errors. Explicit `Metal` returns errors for nonempty work if unavailable.
- `Config.max_device_bytes` bounds the three payloads together at runtime, excluding allocator padding, host memory, compilation, queue, and driver overhead. `Config.workgroup` overrides the default pipeline execution width, subject to the pipeline limit (`0` or `> maxTotalThreadsPerThreadgroup` returns `Capacity`).
- `dispatch_async(scope, target, expr, a, b, dst)` starts a scoped host thread with default configuration. Join to obtain the result. Output remains exclusively borrowed through scope exit.

## Metal implementation and limits

On macOS (when compiled without `--cfg rum_safe`), the runtime generates Metal Shading Language from the checked tree, looks up or compiles a `MTLComputePipelineState`, stages two input buffers and one output buffer, guards the rounded-up grid with a `u32` lane count, waits for completion, and copies results back only after command buffer status `4` (Completed).

- **Bounded thread-safe pipeline cache**: A `Mutex`-guarded cache retains the system `MTLDevice`, `MTLCommandQueue`, and up to `MAX_CACHE_ENTRIES = 64` compiled `MTLComputePipelineState` entries keyed by exact MSL source string with LRU eviction. Handles (`dev`, `queue`, and `state`) are retained into caller `Owned` wrappers before releasing the mutex, so concurrent `dispatch_async` calls and cache eviction cannot leak or use-after-free. `CString` allocation happens only on a cache miss. `--safe` builds (`--cfg rum_safe -Funsafe-code`) omit `mod metal` completely and return `Err(Error::Unavailable)` for nonempty Metal requests.
- **Trusted unsafe boundary & honest limits**: Objective-C message sends, cache handle sharing, and pointer copies remain trusted `unsafe` code (written with explicit `unsafe` blocks for edition 2024 `-F unsafe-op-in-unsafe-fn`). Driver failures or exceptions outside the normal Metal error path can still terminate the process. There are **no** persistent device arrays, **no** device-side asynchronous command queue API, and **no** CUDA, ROCm, or Vulkan backends. Only macOS on Apple M1 Max (32-core GPU, macOS 27.2.1) was tested here. Other operating systems compile the CPU path only and return `Unavailable` for explicit nonempty Metal dispatch.

## Reproduction

Run from the repository root on a Mac with Metal access.

```sh
rustc --edition=2021 --test runtime/verify.rs -o target/verify-dev && REQUIRE_METAL=1 target/verify-dev
rustc --edition=2021 -O --test runtime/verify.rs -o target/verify && REQUIRE_METAL=1 target/verify
rustc --edition=2021 -O --cfg rum_safe -Funsafe-code --test runtime/verify.rs -o target/verify-safe && target/verify-safe
rustc --edition=2021 -O benchmarks/compute02.rs -o target/compute02 && target/compute02
rustc --edition=2021 -O runtime/bench.rs -o target/bench && /usr/bin/time -l target/bench
```

All 16 tests passed in both dev and `-O` builds with `REQUIRE_METAL=1` (15 passed under `--cfg rum_safe -Funsafe-code`, which excludes the macOS Metal pipeline cache concurrency test), covering `Const`/`Neg` differential checks, edge sizes, randomized trees/DAGs, subnormal preservation, no FMA/contraction, `dst` untouched on errors, Metal parity across 11 expressions and 10 sizes, cache hits, and 8-thread concurrent eviction across 80 distinct shaders. Without `REQUIRE_METAL`, Metal parity tests return early when the device is unavailable.

### CPU tiled-planner measurements for 1.0.0 (`benchmarks/compute02.rs`)

Apple M1 Max, macOS 27.2.1 (`macOS-27.2.1-arm64`), `rustc 1.101.0 (4fe83d837 2026-12-22)`, `-O`. Compare `8fe29d3` (0.2 baseline: 64-lane dynamic slices, 31 fixed scratch rows) vs final 1.0.0 (`TILE = 512`, greedy single-use 2-op fusion `FusedL`/`FusedR`, outlined tile kernels, last-use slot reuse with slot `0` aliasing `out`).

| Kernel | Lanes | 0.2 baseline µs | 1.0.0 (fused `TILE=512`) µs | Change |
|---|---:|---:|---:|---:|
| `add` | 63 | 0.04 | 0.04 | 0.0% |
| `tree` | 63 | 0.38 | 0.88 | +131.6% |
| `shared31` | 63 | 0.50 | 1.12 | +124.0% |
| `horner15` | 63 | 0.46 | 1.17 | +154.3% |
| `balanced15` | 63 | 0.46 | 1.29 | +180.4% |
| `comb31` | 63 | 1.04 | 2.50 | +140.4% |
| `balanced31` | 63 | 0.88 | 2.29 | +160.2% |
| `add` | 1,024 | 0.08 | 0.12 | +50.0% |
| `tree` | 1,024 | 0.83 | 1.17 | +41.0% |
| `shared31` | 1,024 | 0.92 | 1.50 | +63.0% |
| `horner15` | 1,024 | 1.58 | 2.17 | +37.3% |
| `balanced15` | 1,024 | 1.54 | 2.46 | +59.7% |
| `comb31` | 1,024 | 3.38 | 4.38 | +29.6% |
| `balanced31` | 1,024 | 2.83 | 4.38 | +54.8% |
| `add` | 65,536 | 8.21 | 13.12 | +59.8% |
| `tree` | 65,536 | 36.67 | **29.62** | **-19.2%** |
| `shared31` | 65,536 | 31.42 | 32.54 | +3.6% |
| `horner15` | 65,536 | 86.46 | **76.67** | **-11.3%** |
| `balanced15` | 65,536 | 85.29 | **75.33** | **-11.7%** |
| `comb31` | 65,536 | 179.04 | **111.38** | **-37.8% (1.61×)** |
| `balanced31` | 65,536 | 148.58 | **101.29** | **-31.8% (1.47×)** |
| `add` | 1,048,576 | 133.92 | **114.17** | **-14.7%** |
| `tree` | 1,048,576 | 605.21 | **321.08** | **-46.9% (1.88×)** |
| `shared31` | 1,048,576 | 526.00 | **377.92** | **-28.2% (1.39×)** |
| `horner15` | 1,048,576 | 1,414.42 | **894.38** | **-36.8% (1.58×)** |
| `balanced15` | 1,048,576 | 1,345.42 | **938.46** | **-30.2% (1.43×)** |
| `comb31` | 1,048,576 | 2,838.88 | **1,658.58** | **-41.6% (1.71×)** |
| `balanced31` | 1,048,576 | 2,434.42 | **1,631.58** | **-33.0% (1.49×)** |

Note on small arrays (`n <= 1,024`): the richer fusion/liveness planner (`MAX_OPS = 62`) adds ~0.3–1.5 µs of one-time planning overhead per dispatch. At `65,536` and `1,048,576` lanes, 2-op fusion plus `TILE = 512` outlined tile kernels cut memory traffic nearly in half, yielding **1.39×–1.88×** speedups over 0.2 across all six nested shapes at 1M lanes while keeping LLVM IR compact (`~6.7×` smaller than full per-depth monomorphization).

### Metal cold vs warm dispatch measurements for 1.0.0

Same M1 Max, `rustc 1.101.0 -O`.

1. **Cold first call in a fresh process** (`MTLCreateSystemDefaultDevice` + command queue + Metal compiler startup + first shader compile + dispatch):
   - `add`, 1,024 lanes: **38,754.75 µs** (38.75 ms)
   - `add`, 1,048,576 lanes: **31,759.62 µs** (31.76 ms)
   - `tree`, 1,024 lanes: **27,800.62 µs** (27.80 ms)
   - `tree`, 1,048,576 lanes: **39,020.21 µs** (39.02 ms)
2. **Warm device/queue, uncached distinct shaders** (9 distinct `Const` shaders at 1,024 lanes): **7,940.62 µs [7,476.12, 62,385.12]** median (~7.9 ms to compile a new MSL shader on cache miss).
3. **Warm cached pipeline dispatch** (`runtime/bench.rs`, median [min, max] µs over 9 calls after 2 warmups; pipeline cache hit avoids recompiling, leaving buffer allocation/staging, command encoding, sync, and writeback):

| Kernel | Lanes | CPU µs | Metal µs (cached) | Auto µs |
|---|---:|---:|---:|---:|
| `Add` | 1,024 | 0.08 [0.08, 0.12] | **223.38** [164.54, 483.42] | CPU 0.12 [0.08, 0.12] |
| `Tree` | 1,024 | 0.88 [0.79, 0.96] | **212.71** [175.21, 297.50] | CPU 0.88 [0.83, 0.92] |
| `Add` | 1,048,576 | 188.62 [154.08, 278.42] | 2,433.42 [2,210.17, 4,907.67] | CPU 153.29 [142.46, 198.46] |
| `Tree` | 1,048,576 | **342.21** [308.88, 403.58] | 2,293.08 [1,901.92, 2,751.96] | CPU **305.00** [301.71, 339.88] |

For 1,024-lane warm calls, pipeline caching cuts Metal dispatch time from ~911–956 µs (0.2) to **213–223 µs** (~4.3× faster on repeated shaders, and ~36× faster than compiling a fresh distinct shader at ~7.9 ms). CPU still wins on all four `runtime/bench.rs` cases (with `Tree` at 1M lanes dropping from 584.75 µs in 0.2 to **305–342 µs**), so `Auto` selects CPU.

### Historical dispatch measurements for 0.2

On the same M1 Max with the methodology above (no pipeline cache), the 0.2 dispatcher chose CPU for all four cases. Timings include dispatch, per-call setup, and any transfers.

| Kernel | Lanes | CPU µs | Metal µs | Auto µs |
|---|---:|---:|---:|---:|
| Add | 1,024 | 0.12 [0.08, 0.12] | 955.92 [897.92, 1024.88] | 0.08 [0.08, 0.08] |
| Tree | 1,024 | 0.88 [0.88, 0.92] | 911.33 [903.42, 938.88] | 0.83 [0.83, 0.88] |
| Add | 1,048,576 | 145.33 [143.71, 156.21] | 2561.08 [2430.17, 3605.88] | 139.33 [133.42, 147.08] |
| Tree | 1,048,576 | 584.75 [576.04, 597.25] | 2627.00 [2524.17, 3352.71] | 580.46 [574.17, 595.46] |

### Historical dispatch measurements for 0.1

Apple M1 Max, macOS 27.2.1, rustc 1.101.0. Each cell gives median [minimum, maximum] microseconds over nine calls after two warmups. Each call includes validation, setup, any transfers, synchronization and output writeback. Host vector initialization and equality checks are outside the timer. Sub-microsecond values are sensitive to timer granularity. The process reached 42,795,008 bytes maximum RSS. The harness executable occupied 532,864 bytes.

| Kernel | Lanes | CPU | Metal | Auto with flush permission |
|---|---:|---:|---:|---:|
| Add | 1,024 | 0.12 [0.12, 0.17] | 969.75 [931.58, 999.71] | CPU 0.08 [0.08, 0.12] |
| Tree | 1,024 | 74.29 [74.04, 74.50] | 994.12 [980.42, 1074.75] | CPU 68.38 [68.29, 68.42] |
| Add | 1,048,576 | 155.38 [146.96, 171.17] | 2593.79 [2488.62, 3450.17] | CPU 140.62 [136.58, 171.12] |
| Tree | 1,048,576 | 63725.21 [63430.58, 65645.92] | 2875.12 [2708.54, 5129.50] | Metal 2708.62 [2488.88, 4850.00] |

Tree expands to 18 operations with repeated subexpressions. The GPU compiler can eliminate common subexpressions while the recursive CPU path recomputes them. This measured the 0.1 dispatch implementations. It cannot establish a GPU advantage over optimized native arithmetic.

## CPU multiversioning and cross-compilation

simd::checksum selects a NEON byte sum on capable AArch64 CPUs or AVX2 on capable x86-64 CPUs. Other targets use the portable wrapping sum. Vector implementations handle unaligned full chunks and a scalar tail. This is a library specialisation for byte slices. LLVM separately decides whether to vectorise ordinary code. Explicit SSE, AVX-512 and SVE variants remain future work.

Install target libraries via rustup target add. These cross-compilation checks produced object files on the Mac.

```sh
rustup target add wasm32-unknown-unknown x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu riscv64gc-unknown-linux-gnu
for t in wasm aarch64 riscv64 x86_64-unknown-linux-gnu; do
    rumc examples/simd.rum --emit obj --target "$t" -o "target/$t.o"
done
```

The aliases map to the corresponding triples above. Cross-linking requires the destination linker, libraries and sysroot. Use --target portable for the host baseline, including on macOS ARM64.
