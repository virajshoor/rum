# Rum

**Write once. Run at the hardware's limit.**

Rum 1.0.0 is a compiled systems language built on Rust 2021 and LLVM. Its compiler statically verifies closed-world resource contracts before native code generation and lowers typed pointwise `@kernel` functions to specialized CPU loops and Apple's Metal backend. There is no mandatory garbage collector or runtime service.

Read [implementation status](IMPLEMENTATION_STATUS.md) and the [1.0 specification](SPECIFICATION.md) for the exact scope of 1.0 guarantees and explicit boundaries.

## Get started

Install stable Rust through rustup, the rustfmt and Clippy components, Git and a native C toolchain. On macOS use the Xcode command line tools. Run the following in the checkout.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
rustup component add rustfmt clippy
./scripts/bootstrap.sh
export PATH="$PWD/target/install/bin:$PATH"
rum --version
rum new hello
cd hello
rum run
```

The first build downloads the crates pinned in `Cargo.lock`. Use `CARGO_NET_OFFLINE=true ./scripts/bootstrap.sh` after caching them. Set `PREFIX` to change the installation prefix. The installed compiler invokes `rustc`; compiled native programs run independently of Rum. Bash completions are in `scripts/rum.bash`, and editor integration (`rum-lsp`) is documented in [Editor setup](docs/EDITOR_SETUP.md).

## Pointwise kernels and hardware dispatch

Write a scalar formula with `f32` literals, unary negation, and immutable `let` intermediates, then apply it across whole slices. The compiler verifies the two-input kernel, generates a specialized CPU loop, and builds a matching typed expression tree for CPU tiled fusion or Apple Metal. Use `--safe` for a CPU-only build that enforces `forbid(unsafe_code)` across the compiled unit.

```rum
@kernel
@noalloc
fn energy(x: f32, y: f32) -> f32 = x * x + y * y;

fn main() {
    let mut out = [0.0; 3];
    energy::run(&[3., 5., 8.], &[4., 12., 15.], &mut out).unwrap();
    assert_eq!(out, [25., 169., 289.]);
    println!("{out:?}");
}
```

```sh
rum run examples/kernel.rum --safe --profile performance --target native
rum inspect kernels examples/kernel.rum
```

The output is `[25.0, 169.0, 289.0]`. See [kernel semantics](SPECIFICATION.md#pointwise-kernels) and [1.0 measurements](BENCHMARKS.md).

## Give a function a budget

```rum
@budget(heap: 0, io: false, blocking: false)
fn checksum(data: &[u8]) -> u64 {
    let mut sum: u64 = 0;
    for byte in data {
        sum += *byte as u64;
    }
    sum
}

fn main() {
    println!("{}", checksum(b"Rum"));
}
```

Try these commands from the repository root.

```sh
rum run examples/checksum.rum
rum analyse --resources examples/checksum.rum
rum inspect symbol checksum examples/checksum.rum
rumc examples/checksum.rum --emit llvm-ir -o target/checksum.ll
rum run examples/add.rum
rum run examples/simd.rum --profile performance --target native
./scripts/test.sh
```

The checksum prints `308`. Its heap bound is zero, while its iteration count depends on the input slice length; fixed-size arrays (`[T; N]`), checked literal `const` items, and inline `mod` callees carry static iteration and call bounds.

## Flagship multi-package example

[`examples/imu_pipeline`](examples/imu_pipeline/README.md) combines a Barrel-locked DSP dependency (`Rum.lock`), verified `@budget` filters across inline modules, two `@kernel @noalloc` stages with scalar-oracle verification, NEON/SIMD checksums, optional Metal dispatch, `--safe` fallback, and unit tests:

```sh
(cd examples/imu_pipeline && barrel audit && rum run && rum test)
```

For faster repeated checks of unchanged standalone files, try the [optional check cache](ARCHITECTURE.md#optional-check-cache) with a pinned toolchain.

```sh
RUM_RUSTC="$(rustup which rustc)" rum check examples/hello.rum
```

See [the peer benchmarks](benchmarks/peers/README.md) for timings against Blood and a Zerolang-verified function.

## Explore

| Topic | Guide |
|---|---|
| Grammar, examples and 1.0 compatibility | [Specification](SPECIFICATION.md) |
| Static bounds and limitations | [Contracts](RESOURCE_CONTRACTS.md) |
| Ownership, concurrency and unsafe code | [Memory model](MEMORY_MODEL.md) |
| Backend and library API | [Architecture](ARCHITECTURE.md) |
| Metal, SIMD and dispatch costs | [Hardware](HARDWARE_BACKENDS.md) |
| Local packages, pinned Git and locks | [Barrel](docs/BARREL.md) |
| Editor & LSP integration (`rum-lsp`) | [Editor setup](docs/EDITOR_SETUP.md) |
| Upgrading from 0.2 to 1.0 | [Migration guide](docs/MIGRATION_0.2_TO_1.0.md) |
| Flagship IMU telemetry pipeline | [IMU pipeline example](examples/imu_pipeline/README.md) |
| Measurements and methodology | [Benchmarks](BENCHMARKS.md) |
| Language comparisons and design choices | [Research](docs/RESEARCH.md) |
| Post-1.0 roadmap | [Roadmap](ROADMAP.md) |

[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changes](CHANGELOG.md) · [Apache 2.0](LICENSE)
