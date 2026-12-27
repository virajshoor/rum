# Design evidence

This is a design comparison based on public documentation and repositories. Implementation claims from project authors are attributed to those projects. Only the languages in [the measurements](../BENCHMARKS.md) were benchmarked here.

| System | Evidence and implication for Rum |
|---|---|
| C | The [C11 committee draft](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), especially §§6.2.4 and 7.22.3, defines storage durations and explicit allocation. A stable C boundary is useful for existing software. Pointer validity still depends on caller obligations. Keep it behind unsafe calls. |
| Rust | [Drop scopes](https://doc.rust-lang.org/reference/destructors.html) and [borrow checking](https://rustc-dev-guide.rust-lang.org/borrow_check.html) provide a practical ownership implementation. A destructor can allocate. A proof about allocation therefore needs restrictions beyond successful type checking. Reuse rustc and reject unknown drops. |
| Zig | The [language reference](https://ziglang.org/documentation/master/) documents explicit allocator parameters and comptime. Passing an allocator makes costs visible but does not by itself sum requested bytes through nested loops. Rum adds source-level bounds and rejects unknown calls. |
| Mojo | [Device transfers](https://docs.modular.com/stable/max/api/kernels/builtin_kernels/kernels/InplaceMemcpy/) distinguish host and device buffers. The [Modular repository](https://github.com/modular/modular) exposes a broader compute stack. Rum starts with a closed expression language and includes transfers and pipeline creation in measurements. |
| Odin | The [overview](https://odin-lang.org/docs/overview/) describes implicit context and replaceable allocators. This is useful for tracing. Rum uses lexical budgets to decide whether a build can proceed without depending on a runtime allocator choice. |
| Jai | [Community notes](https://github.com/Jai-Community/Jai-Community-Library) discuss compile-time execution. An [independent implementation](https://github.com/janpaul123/jai) demonstrates source lowering. Neither is an authoritative specification of the official compiler. Avoid depending on undocumented behaviour or executing arbitrary compile-time code in the verifier. |
| Blood | [anomalyco/blood](https://github.com/anomalyco/blood) describes typed effects, ownership and a self-hosted toolchain. The public claims do not establish quantitative allocation bounds for our test cases. The later [peer run](../benchmarks/peers/README.md) tested v0.0.25 on the same host. Keep qualitative effects and byte counts distinct. |
| Zerolang | [vercel-labs/zerolang](https://github.com/vercel-labs/zerolang) describes tools and conventions for agent-written machine code. Its inspection and verification workflows informed the machine-readable CLI. We tested a verified ARM64 arithmetic leaf using a separate C host. |
| Julia | [Performance tips](https://docs.julialang.org/en/v1/manual/performance-tips/) explain type specialisation, allocation measurement and function boundaries. Rum uses ahead-of-time monomorphisation. Observed allocations remain separate from static proofs. |

## Decisions

A Rust-compatible source backend makes a working native compiler, standard library, C linkage and borrow checker available together. The cost is reliance on a host compiler and limited access to its typed IR. [rustc_codegen_cranelift](https://github.com/rust-lang/rustc_codegen_cranelift) is a potential development backend. Its additional setup and target differences need separate validation. LLVM remains the sole tested backend.

Whole-program numerical bounds over arbitrary recursion, dynamic dispatch, macros and user destructors would require much more evidence. Start with structural induction over a restricted expression set. Unknown trip counts preserve zero effects. Positive costs require finite bounds. Adding interval facts for checked ranges is a smaller next step than invoking a solver on every build. Machine stack verification would need per-target frame data plus a validated call graph after optimisation.
