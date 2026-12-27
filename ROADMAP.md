# Post-1.0 roadmap

Rum 1.0.0 stabilizes the core language, closed-world resource contracts, pointwise `@kernel` lowering, Barrel package locking, C ABI scalar headers, `--safe` builds, and `rum-lsp`. The items below outline planned work for the 1.x and future major series.

## 1.x (compatible improvements)

1. **Workspace-aware `rum-lsp`**: resolve Barrel project dependencies inside editor checks, add cross-file go-to-definition, and enrich hover with resolved expression types.
2. **Broader contract ergonomics**: support cross-package verified call summaries for locked Barrel dependencies and interval bounds on simple index expressions while keeping the proof subset fail-closed.
3. **Kernel & CPU performance**: extend pointwise `@kernel` arity and unary math ops (within explicit precision contracts), add explicit AVX-512 / SVE checksum paths, and validate native execution on Linux ARM64 and Windows.
4. **Build caching & tooling**: key compiled artifacts by target, compiler, and complete dependency graph; add reproducible linking investigations and PGO workflows.
5. **Continuous hardening**: expand long-running coverage fuzzing on the parser, contract checker, and kernel planner; run Rust sanitizer campaigns on nightly toolchains; expand comparative benchmarks (collections, I/O, threading, allocator workloads).

## Future major exploration

1. **Compiler-owned typed IR**: track resolved symbols, types, drop glue, and source spans through lowering so resource verification and optimization reports do not rely solely on pre-expansion AST checks.
2. **Stack and bounded-recursion proofs**: verify machine stack bounds from post-optimisation frame/call metadata and prove bounded recursion with explicit decreasing measures.
3. **General GPU & accelerator backends**: define persistent device buffer ownership and async command queues before adding multi-input/reduction kernels or Vulkan / CUDA / ROCm backends.
