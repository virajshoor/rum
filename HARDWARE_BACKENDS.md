# Hardware backends

The host path delegates code generation to Rust and LLVM. Portable uses the target baseline. Native passes `-Ctarget-cpu=native`, so that binary may require the build machine's features. LLVM may vectorize the loops when profitable. No particular SIMD instruction is guaranteed.

### Explicit CPU variants

`simd::checksum(&bytes)` selects an implementation of the wrapping u64 sum of u8 values at runtime. AArch64 uses NEON widening reductions on 16-byte chunks if detected. x86-64 has an AVX2 sum-of-absolute-differences path on 32-byte chunks. Both handle unaligned input, finish tails with `simd::portable`, and fall back to that loop if the feature is absent. The x86-64 path has not been exercised on this Mac. This specialization is limited to the checksum library routine.

## A small kernel language

`compute::Expr` is a closed typed tree. Its leaves A and B load the current lane of two f32 slices. Its binary operations are Add, Sub and Mul. A lane writes exactly one f32 to its own slot. The grammar excludes pointer arithmetic, branches, cross-lane writes, barriers, callbacks and arbitrary shader text. Borrow checking separates the output from both inputs. Before touching the output, dispatch checks equal lengths and a maximum of 63 expanded tree nodes, counting repeated subexpressions each time.

```rust
fn main() {
    use compute::{dispatch_with, Config, Expr::*, Target};
    let mut out = [0.0; 3];
    let cfg = Config { allow_flush_to_zero: true, ..Default::default() };
    let backend = dispatch_with(cfg, Target::Auto, Add(&A, &B),
        &[1., 2., 3.], &[4., 5., 6.], &mut out).unwrap();
    assert_eq!(out, [5., 7., 9.]);
    println!("{backend:?}");
}
```

- `dispatch(target, expr, a, b, dst)` uses the default configuration. Empty arrays return Cpu. The CPU uses allocation-free slice loops for copies and simple A op B trees, and a scalar evaluator for other expressions below 16 lanes. Larger nested expressions use 64-lane tiles with 31 scratch rows (7,936 bytes of f32 payload). An ordered graph computes repeated subexpressions once per tile. Stack frames and other bookkeeping require additional space. No temporary heap array is needed. A source-level @kernel can also produce a dedicated fused CPU loop without this scratch space.
- Explicit Metal requests accept Metal arithmetic, including flushing subnormal values to zero. A hardware probe multiplying f32::MIN_POSITIVE by 0.5 produced zero on the tested GPU. Fast math and contraction are disabled. The parity suite caught a multiply/subtract rounding difference before we disabled contraction. Exact equality on arbitrary inputs across devices is not guaranteed.
- Auto preserves host arithmetic by default. With explicit flush permission, it attempts Metal when `unique_operations * lanes > 12_000_000 + 20 * lanes`. This heuristic charges for pipeline setup and three transfers. It checks for a system device, available recommended working set and maximum buffer length. Auto falls back to CPU on returned errors. Explicit Metal returns errors for nonempty work if unavailable.
- `Config.max_device_bytes` bounds the three payloads together to the configured bytes at runtime. This excludes allocator padding, host memory, compilation, queue and driver overhead. No static proof covers compute calls. `Config.workgroup` overrides the default pipeline execution width, subject to the pipeline limit.
- `dispatch_async(scope, target, expr, a, b, dst)` starts a scoped host thread with default configuration. Join to obtain the result. Output remains exclusively borrowed through scope exit. This adds thread overhead and allows overlap with other host work.

## Metal implementation and limits

On macOS the runtime generates Metal Shading Language from the checked tree, compiles a pipeline through the system Metal framework and submits a command buffer. It stages two input buffers and one output buffer, guards the rounded-up grid with a u32 lane count, waits for completion and copies results back. Objective-C message sends and pointer copies are trusted unsafe code. An autorelease pool and owned handles release resources after dispatch. The driver can still fail, and exceptions outside the normal Metal error path can terminate the process.

There is no pipeline cache, persistent device array, device-side asynchronous API, CUDA, ROCm or Vulkan implementation. Only macOS on Apple M1 Max was tested here. Other operating systems compile the CPU path and return Unavailable for explicit nonempty Metal dispatch with valid default settings.

## Reproduction

Run from the repository root on a Mac with Metal access.

```sh
rustc --edition=2021 -O --test runtime/verify.rs -o /tmp/rum-verify
REQUIRE_METAL=1 /tmp/rum-verify
rustc --edition=2021 -O runtime/bench.rs -o /tmp/rum-compute-bench
/usr/bin/time -l /tmp/rum-compute-bench
wc -c /tmp/rum-compute-bench
```

All 13 tests passed, including 30 CPU/Metal comparisons across five expressions and six sizes. Without REQUIRE_METAL, the parity test returns early when the device is unavailable.

### Dispatch measurements for 0.2

On the same M1 Max with the methodology below, the 0.2 dispatcher chose CPU for all four cases. Timings include dispatch, per-call setup and any transfers. The heuristic uses approximate M1 Max costs for setup and per-lane work. It does not predict individual runtimes on other devices.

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
