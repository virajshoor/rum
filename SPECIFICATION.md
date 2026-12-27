# Rum 1.0 language specification

## Source and semantics

A translation unit is a UTF-8 `.rum` file. Rum adopts the [Rust 2021 grammar and semantics](https://doc.rust-lang.org/reference/) as accepted by `syn` and the installed stable `rustc`, with the extensions and restrictions below. End statements with semicolons. A block's final expression can provide its result. Binaries have a Rust-compatible `main` function. Use `println!` for formatted output.

```text
budget     = "@" "budget" "(" limit { "," limit } [ "," ] ")"
limit      = key ":" integer-literal | ("blocking" | "io") ":" "false"
key        = "heap" | "iterations" | "calls" | "device" | "blocking" | "io"
contracted = budget free-function
```

The equivalent attribute spelling, inline module support, fixed-size array loop bounds, checked primitive literal `const` items, and depth limits are specified in [Resource contracts](RESOURCE_CONTRACTS.md). Contracts bind to top-level free functions in the file being checked and verify transitive calls into top-level and inline-module (`mod name { ... }`) callees. Macro-generated declarations are outside the language extension. Use inline modules or [Barrel packages](docs/BARREL.md). Each dependency's `src/lib.rum` becomes a public module under its alias, with nested dependencies inside it. Use relative module paths. Out-of-line Rust module (`mod foo;`) and include paths resolve against generated files and are unsupported as a package mechanism. The names `compute` and `simd` are reserved for runtime modules in hosted programs.

## Expression bodies

A top-level function may replace its block with `= expression;`. For example, `fn square(x: i32) -> i32 = x * x;` returns the product. The expression has the same type and move rules as a block tail. Nested functions and methods require braces. `@noalloc` is shorthand for `@budget(heap: 0)` and uses the same conservative verifier.

## Pointwise kernels

`@kernel` or `#[kernel]` on a top-level hosted function declares a scalar operation and a same-named module. Give it two distinct, immutable `f32` arguments and an `f32` result. The body is either an expression or a block containing zero or more immutable local intermediates (`let name = expr;` or `let name: f32 = expr;`) followed by a final tail expression over those arguments and intermediates using parentheses, finite `f32` literals (unsuffixed floats, `f32`-suffixed floats, or `f32`-suffixed integers such as `2f32`), unary negation (`-expr`), addition (`+`), subtraction (`-`), and multiplication (`*`). The compiler validates each `let` initializer and counts expanded expression nodes (counting repeated subexpressions and references to intermediates each time), rejecting more than 63 nodes. Calls, non-finite floats, unsuffixed integers, division, `let mut`, shadowing, statements, generics, conditionally compiled bodies, and `unsafe` functions are excluded. Diagnostics `R4001`, `R4002`, and `R4003` cover declaration/binding, expression, and complexity errors respectively.

For the [energy example](examples/kernel.rum), `energy(x, y)` runs one lane. `energy::run(a, b, out)` takes two shared slices and one exclusive slice. Unequal lengths return `Err(compute::Error::Length)` before any write. Success returns `Ok(compute::Target::Cpu)`. The generated loop calls `super::energy` directly with a zero-cost signature check, using O(n) time for a fixed formula, constant auxiliary space, and no temporary arrays. The scalar budget applies to each scalar call; it does not certify the dispatch runtime or device memory.

`energy::dispatch(target, a, b, out)` accepts `Cpu`, `Auto`, or `Metal` from `compute::Target`. `Auto` uses the CPU by default to preserve subnormals. Explicit `Metal` opts into device floating-point behaviour. Use `energy::EXPR` with `compute::dispatch_with` for a device payload limit or explicit permission to flush subnormals during automatic selection. Inspect the typed expression with `rum inspect kernels examples/kernel.rum`.

## Values

Bindings default to immutable. Type inference operates on locals and expressions. Functions declare their parameter and result types. Numeric types use explicit casts. Integer overflow checks stay enabled in all build profiles. Choose wrapping, saturating, or checked operations explicitly where needed. Floating-point expressions inherit Rust semantics. No global fast-math or FMA contraction mode is enabled.

Structs, enum variants, exhaustive `match`, tuple destructuring, trait bounds, operator traits, monomorphised generics, closures, iterators, `const` functions, and `Result` propagation use Rust rules. Only the restricted numeric subset carries static resource proofs. Unsafe Rust operations and foreign code have their ordinary safety obligations.

## Rum 1.0 compatibility policy

Within the 1.x release series, Rum preserves compatibility for:

- Core `.rum` syntax (`@budget(...)`, `@noalloc`, `@kernel`, `#[budget(...)]`, `#[kernel]`, and top-level expression-bodied functions).
- Diagnostic code meanings (`R0001`–`R0003`, `R0100`, `R3001`–`R3003`, `R4001`–`R4003`) and required `--format json` fields (`code`, `message`, `line`, `column`, `end_line`, `end_column`); additive optional fields may be introduced in minor releases.
- Public CLI subcommands (`rum`, `rumc`, `barrel`, `rum-lsp`), `--safe` enforcement semantics, `Rum.toml` / `Rum.lock` (format 1) schema, and the `compute` / `simd` hosted runtime module APIs.

The following are explicitly **outside** Rum 1.0's compatibility or proof guarantees:

- Generated intermediate `.rs` layout, internal cache directory formats (`.rum/build`), and raw compiler dump formats (`ast`, `hir`, `mir`, `llvm-ir`, `asm`).
- Unannotated or non-subset Rust code under resource contracts (contracts remain closed-world per compilation unit and fail closed on unsupported constructs).
- Cross-device bit-identical floating-point equality on Metal when subnormals or device-specific rounding apply.

## Library and examples

The hosted library is the installed Rust standard library plus Rum's `compute` and `simd` modules. Use `core`, `std::io`, `std::fs`, `std::collections`, `std::mem`, `std::alloc`, `std::time`, `std::thread`, `std::sync`, `std::net`, `std::process`, and `std::ffi`. Use numeric methods, `std::f32`, and `std::f64` for math. Tests use `#[test]` and `assert!` macros. A dedicated random API is deferred past 1.0. A `#![no_std]` library can use `core` without the hosted modules. Embedded linking and platform startup are the caller's responsibility.

| Example | Behaviour |
|---|---|
| `hello.rum` | Writes a line to stdout, which may lock or allocate |
| `structures.rum` | `Vec`, `HashMap`, `HashSet`, and `VecDeque` own heap storage. Insertions can grow capacity. Hash lookup takes expected constant time. In-place unstable sort takes O(n log n) worst case |
| `language.rum` | Enum, trait, generic fold over an array, linear time without a collection allocation |
| `ownership.rum` | Moves an owned buffer into a function and runs `Drop` on exit |
| `threads.rum` | Disjoint mutable chunks, scoped joins, and OS thread creation |
| `checksum.rum` | Linear traversal, no payload allocation, tested empty input |
| `simd.rum` | Compares every prefix of an unaligned input against the portable implementation |
| `kernel.rum` | Expression-bodied CPU kernel with a zero-heap scalar budget |
| `add.rum` | Typed pointwise expression with automatic backend selection |
| `ffi.rum` | Calls libc `abs` and exposes a C symbol |
| [`imu_pipeline/`](examples/imu_pipeline/README.md) | Multi-package Barrel app with locked `dsp` dependency, verified `@budget` filters, `@kernel @noalloc` CPU/Metal stages, scalar-oracle checks, SIMD checksum, and `--safe` fallback |

Run any single-file example with `rum run examples/NAME.rum`, or `(cd examples/imu_pipeline && barrel audit && rum run && rum test)`. Library behaviour descriptions apply to the indicated operations. Printing and harness setup are outside the checksum budget.

## Toolchain

With no file argument the driver uses the current project's `src/main.rum` or `src/lib.rum`. Explicit files compile standalone. Run `rum --help` for the command list. Use `--` to pass program or test harness arguments. `build` prints the artifact path unless machine output is selected. Set `-o` to choose a destination. Use `--crate-type staticlib` or `cdylib` to export functions (`rumc --emit header` defaults to `lib` when `--crate-type` is omitted). Link additional system libraries via `-L` and `-l`. Use `#[repr(C)]` for shared layouts. Header generation accepts simple `#[no_mangle] extern "C"` functions using fixed-width integer or floating-point scalars, plus function-only foreign declarations. Check symbol names for C compatibility.

```sh
rumc examples/ffi.rum --crate-type staticlib -o target/librum.a
rumc examples/ffi.rum --emit header -o target/rum.h
rum check examples/threads.rum --format json
rum test examples/checksum.rum
rum inspect callgraph examples/checksum.rum
rum analyse --contracts examples/checksum.rum
```

`fmt` rewrites the chosen source using `rustfmt`, expanding expression bodies to blocks and restoring simple Rum annotations. `lint` denies `rustc` warnings. `fix --safe` removes compiler-identified unused `mut` keywords on untransformed files. `doc` runs `rustdoc` on lowered code. `bench` runs one optimized executable and times the process. For statistical measurement use [the suite](BENCHMARKS.md). `clean` removes marked `.rum/build` artifacts and leaves package sources and locks alone. Start `rum-lsp` over stdio for incremental or full-text document sync, live UTF-16 diagnostics, document symbols, hover (signatures, contracts, and kernel IR), and same-file go-to-definition (see [Editor setup](docs/EDITOR_SETUP.md)). Editor checks use isolated scratch files, so package imports require a project CLI check.
