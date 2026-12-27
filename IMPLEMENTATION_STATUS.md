# Implementation status · 0.2.0 preview

Rum is a working research compiler with a Rust-compatible language core. It is not production-ready. The complete proposed language and ecosystem remain unfinished.

## 0.2 verification

The release adds expression bodies, @noalloc, typed two-input f32 kernels, rum inspect kernels, generated serial CPU loops, tiled dynamic expressions and --safe builds. [Measured timings](BENCHMARKS.md) cover both API paths and a direct loop control. [Peer data](benchmarks/peers/README.md) includes slower general application runtime medians than Blood and faster pinned unchanged checks.

On the M1 Max, `CARGO_NET_OFFLINE=true REQUIRE_METAL=1 ./scripts/test.sh` passed 47 Cargo tests and 13 runtime tests in each of debug and release (120 executions, zero failed or ignored). Formatting, Clippy and the locked release build passed. The suite includes deep call graphs, float literal payloads and randomized differential checks.

The generated kernel ran in development and performance profiles with explicit Metal enabled. All 13 runtime tests passed with REQUIRE_METAL=1, including 30 CPU/Metal comparisons. Offline bootstrap installed version 0.2.0. The --safe example ran natively and emitted objects for Linux x86-64, Linux ARM64, Linux RISC-V and WebAssembly. Cross-target results cover compilation only.

## Evidence by milestone

| Milestone | Implemented and exercised | Remaining scope |
|---|---|---|
| Native | Stable Rust driver, parsed .rum sources, structured diagnostics, native executables, static library, C caller and callee, scalar headers, MIR, LLVM IR, assembly and objects | General independent typed IR, compiler-wide IR validation, optimisation reports, dynamic-link test matrix |
| Safety | Rust type and borrow checking, moves, Drop, scoped threads, compile failures for invalid mutation, borrows and thread transfer | Rum-specific capabilities, arenas and lifetime inference beyond rustc. Dynamic bounds checks can panic |
| Contracts | Direct call summaries, literal loop bounds, allocation payload, restricted I/O and blocking, conservative unknowns | Stack proofs, bounded recursion, generic and inter-package summaries, asymptotic constraints, full effect inference |
| Hardware | Host profiles, LLVM optimisations, feature-dispatched NEON checksum, AVX2 cross-compilation | AVX2 execution, explicit SVE and AVX-512, general multiversioning, PGO, cache tuning and reproducible linking |
| Accelerators | Typed kernel declarations, checked expression trees, Metal compilation and execution, CPU fallback, scoped async wrapper and runtime device payload limit | General kernels, persistent buffers, CUDA, Vulkan, ROCm and static device analysis |
| Ecosystem | Rust std, local and pinned Git packages, integrity locks, formatter, lint, docs, LSP, limited safe fix and JSON reports | Full workspace LSP, resolved ownership and type graphs, semantic refactoring, general package solver, dedicated random module |
| Validation | Debug and release tests, generated parser inputs, differential numerical checks, CI, independent reviews and native benchmarks | Long-running fuzzing, Rust sanitizer coverage, external audit and full comparative workload suite |

## Historical 0.1 runs

- Apple M1 Max, macOS 27.2.1, stable Rust 1.101.0 and Apple Clang 21.0.0. An independent test worker ran scripts/test.sh. Formatting, Clippy with denied warnings, release build, 32 debug and 32 release tests passed. The 32 cases comprise 11 contract tests, one cache eligibility test, 6 Barrel tests, 6 LSP tests and 8 integration tests. The integration tests include 16 negative compiler cases and 5,000 deterministic parser inputs. The same tests run in two profiles.
- Six runtime tests passed. The separate REQUIRE_METAL=1 run exercised hardware including 30 CPU/Metal comparisons. A generated Rum binary ran on Metal. C caller instrumentation with AddressSanitizer and UndefinedBehaviorSanitizer passed. This did not instrument Rust code.
- Offline bootstrap installed rum, rumc, barrel and rum-lsp. A fresh application printed Hello from Rum! The package regression compiled a local dependency, detected changed content and refused an invalid budget. Git fetch used a local repository. Remote HTTPS package fetch remains untested.
- [GitHub Actions](https://github.com/virajshoor/rum/actions/runs/52099864335) passed the test jobs on macOS and Ubuntu. Linux ARM64, Linux x86-64, RISC-V and WebAssembly objects were also emitted on the Mac. Only CI exercised Linux execution. Windows and embedded execution remain unverified.
- [Benchmark data](BENCHMARKS.md) includes all 12 numerical comparisons, CLI timings and binary sizes. [Peer measurements](benchmarks/peers/README.md) found faster warm unchanged checks with the opt-in cache, larger binaries than Blood and mixed execution times. No overall superiority is established. The [hardware report](HARDWARE_BACKENDS.md) covers workload-dependent GPU cost, transfer time included, and precision differences.

## Known limitations

An unknown proof may reject valid programs. Resource accounting excludes panic and allocator internals. Metal can flush subnormals. Automatic dispatch requires explicit permission for that numerical change. Tiled CPU dispatch needs bounded stack scratch. Expression bodies expand to blocks during formatting. Generated module offsets and non-ASCII editor positions can be imprecise. A project's generated artifacts can grow until rum clean. Use separate build directories for concurrent writers. IDE checks on standalone scratch files lack project imports. No safety guarantee covers untrusted unsafe implementations or malicious build environments.

See [installation](README.md), [architecture and trade-offs](ARCHITECTURE.md), [memory guarantees](MEMORY_MODEL.md), [resource definitions](RESOURCE_CONTRACTS.md) and [remaining work](ROADMAP.md).
