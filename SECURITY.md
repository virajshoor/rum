# Security

This preview has no supported production branch. Report suspected soundness bugs privately to the repository owner, with the smallest source, toolchain versions, invocation and expected behaviour. Avoid disclosing sensitive source or credentials in public issues.

Use trusted checkouts, lockfiles and build directories. The compiler, package manager and editor service provide no sandbox. Macros may read files, linking can consume native libraries, and run, bench and test execute project code. Resource budgets do not confine hostile programs. Avoid simultaneous builds writing the same output. Review lock changes and Git URLs. Barrel audit checks locked content integrity only.

The Metal FFI, SIMD intrinsics, contract verifier, package handling and generated source boundaries require continuing review. Rust diagnostics and passing tests cannot certify those components.
