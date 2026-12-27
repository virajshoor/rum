# Rum 0.1 language specification

## Source and semantics

A translation unit is a UTF-8 .rum file. Rum adopts the [Rust 2021 grammar and semantics](https://doc.rust-lang.org/reference/) as accepted by syn and the installed stable rustc, with the extensions and restrictions below. End statements with semicolons. A block's final expression can provide its result. Binaries have a Rust-compatible main function. Use println! for formatted output.

```text
budget     = "@" "budget" "(" limit { "," limit } [ "," ] ")"
limit      = key ":" integer-literal | ("blocking" | "io") ":" "false"
key        = "heap" | "iterations" | "calls" | "device" | "blocking" | "io"
contracted = budget free-function
```

The equivalent attribute spelling is specified in [Resource contracts](RESOURCE_CONTRACTS.md). Contracts bind only to top-level functions in the file being checked. Keep budget annotations on their own lines for source mapping. Macro-generated declarations are outside the language extension. Use inline modules or [Barrel packages](docs/BARREL.md). Each dependency's src/lib.rum becomes a public module under its alias, with nested dependencies inside it. Use relative module paths. Out-of-line Rust module and include paths resolve against generated files and are unsupported as a package mechanism. The names compute and simd are reserved for runtime modules in hosted programs.

## Values

Bindings default to immutable. Type inference operates on locals and expressions. Functions declare their parameter and result types. Numeric types use explicit casts. Integer overflow checks stay enabled in all build profiles. Choose wrapping, saturating or checked operations explicitly where needed. Floating-point expressions inherit Rust semantics. No global fast-math mode is enabled.

Structs, enum variants, exhaustive match, tuple destructuring, trait bounds, operator traits, monomorphised generics, closures, iterators, const functions and Result propagation use Rust rules. Only the restricted numeric subset carries resource proofs. Unsafe Rust operations and foreign code have their ordinary safety obligations.

## Library and examples

The hosted library is the installed Rust standard library plus Rum's compute and simd modules. Use core, std::io, std::fs, std::collections, std::mem, std::alloc, std::time, std::thread, std::sync, std::net, std::process and std::ffi. Use numeric methods, std::f32 and std::f64 for math. Tests use #[test] and assert! macros. A dedicated random API is pending. A #![no_std] library can use core without the hosted modules. Embedded linking and platform startup are the caller's responsibility.

| Example | Behaviour |
|---|---|
| hello.rum | Writes a line to stdout, which may lock or allocate |
| structures.rum | Vec, HashMap, HashSet and VecDeque own heap storage. Insertions can grow capacity. Hash lookup takes expected constant time. The in-place unstable sort takes O(n log n) worst case |
| language.rum | Enum, trait, generic fold over an array, linear time without a collection allocation |
| ownership.rum | Moves an owned buffer into a function and runs Drop on exit |
| threads.rum | Disjoint mutable chunks, scoped joins and OS thread creation |
| checksum.rum | Linear traversal, no payload allocation, tested empty input |
| simd.rum | Compares every prefix of an unaligned input against the portable implementation |
| add.rum | Typed pointwise expression with automatic backend selection |
| ffi.rum | Calls libc abs and exposes a C symbol |

Run any row with `rum run examples/NAME.rum`. Library behaviour descriptions apply to the indicated operations. Printing and harness setup are outside the checksum budget.

## Toolchain

With no file argument the driver uses the current project's src/main.rum or src/lib.rum. Explicit files compile standalone. Run `rum --help` for the command list. Use -- to pass program or test harness arguments. Build prints the artifact path unless machine output is selected. Set -o to choose a destination. Use --crate-type staticlib or cdylib to export functions. Link additional system libraries via -L and -l. Use #[repr(C)] for shared layouts. Header generation currently accepts only simple #[no_mangle] extern "C" functions using fixed-width integer or floating-point scalars, plus function-only foreign declarations. Check symbol names for C compatibility.

```sh
rumc examples/ffi.rum --crate-type staticlib -o target/librum.a
rumc examples/ffi.rum --emit header -o target/rum.h
rum check examples/threads.rum --format json
rum test examples/checksum.rum
rum inspect callgraph examples/checksum.rum
rum analyse --contracts examples/checksum.rum
```

fmt rewrites the chosen source using rustfmt and canonical attribute syntax. lint denies rustc warnings. fix --safe removes compiler-identified unused mut keywords on untransformed files. doc runs rustdoc on lowered code. bench runs one optimized executable and times the process. For statistical measurement use [the suite](BENCHMARKS.md). clean removes marked .rum/build artifacts and leaves package sources and locks alone. Start rum-lsp over stdio for full-text document updates, diagnostics and document symbols. Editor checks use isolated source files, so package imports may need a project CLI check.
