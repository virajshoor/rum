# Engineering roadmap

1. Track resolved symbols, types, drop glue and source spans through package lowering. Add differential tests for macro expansion, cfg, aliasing and trait dispatch before widening the proof subset.
2. Introduce checked per-instantiation effect summaries and interval bounds across modules. Verify stack from post-optimisation frame and call data. Keep recursion unknown until a bound is proved.
3. Separate cached objects by target, compiler and complete dependency graph. Measure parallelism, PGO and deterministic linking on independent build hosts.
4. Validate Windows and Linux ARM64 execution. Extend CPU multiversioning beyond checksums. Expand the pointwise kernel grammar and cache Metal pipelines. Define persistent device ownership before expanding GPU APIs.
5. Add workspace-aware editor queries and semantic rename. Expand benchmarks to collections, file workloads, threading and allocator pressure. Run sustained fuzzing, sanitizer campaigns and external review before considering a release.
