# Rum

**Write once. Run at the hardware's limit.**

Rum is an experimental compiled systems language built on Rust 2021 and LLVM. Its compiler checks resource budgets before native code generation. A typed array expression can run on a CPU or Apple's Metal backend. There is no mandatory garbage collector or model service.

This is a research preview. Read [implementation status](IMPLEMENTATION_STATUS.md) before adopting it. The tagline describes a goal.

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

The first build downloads the crates pinned in Cargo.lock. Use `CARGO_NET_OFFLINE=true ./scripts/bootstrap.sh` after caching them. Set PREFIX to change the installation prefix. The installed compiler still invokes rustc. Compiled native programs run independently of Rum. Bash completions are in scripts/rum.bash.

## New in the 0.2 preview

Write a scalar formula and apply it to whole slices. The compiler verifies the two-input kernel, generates a specialised CPU loop and builds a matching expression for Metal. Use `--safe` for a CPU-only build that forbids unsafe code in the compiled unit.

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

The output is `[25.0, 169.0, 289.0]`. See [kernel semantics](SPECIFICATION.md#pointwise-kernels) and [measurements](BENCHMARKS.md).

## Give a function a budget

```rust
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

The checksum prints 308. Its heap bound is zero, and the number of iterations depends on the input. The report distinguishes those facts. A direct call to an unverified allocator fails compilation inside this function.

For faster repeated checks of unchanged standalone files, try the [optional check cache](ARCHITECTURE.md#optional-check-cache) with a pinned toolchain.

```sh
RUM_RUSTC="$(rustup which rustc)" rum check examples/hello.rum
```

See [the peer benchmarks](benchmarks/peers/README.md) for timings against Blood and a Zerolang-verified function.

## Explore

| Topic | Guide |
|---|---|
| Grammar, examples and commands | [Specification](SPECIFICATION.md) |
| Static bounds and limitations | [Contracts](RESOURCE_CONTRACTS.md) |
| Ownership, concurrency and unsafe code | [Memory model](MEMORY_MODEL.md) |
| Backend and library API | [Architecture](ARCHITECTURE.md) |
| Metal, SIMD and dispatch costs | [Hardware](HARDWARE_BACKENDS.md) |
| Local packages, pinned Git and locks | [Barrel](docs/BARREL.md) |
| Measurements and methodology | [Benchmarks](BENCHMARKS.md) |
| Language comparisons and design choices | [Research](docs/RESEARCH.md) |
| Work remaining | [Roadmap](ROADMAP.md) |

[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changes](CHANGELOG.md) · [Apache 2.0](LICENSE)
