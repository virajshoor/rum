# Compiler architecture

1. compiler/lib.rs tokenises with proc_macro2. It normalises Rum attributes before parsing a syn::File. If ordinary parsing fails, compiler/short.rs recognises expression-bodied functions and replaces the equals sign and semicolon with braces. Comments and literals survive lowering. Attribute ranges are blanked in reverse byte order, preserving line counts.
2. compiler/contracts.rs analyses effects on this pre-expansion AST. Unknown required effects stop compilation. Each input package is checked separately. Barrel checks locked files and resolves nested module aliases. Compiler checks restrict root declarations that might replace the standard library used in a proof.
3. compiler/driver.rs appends dependency modules and requested runtime modules, writes a fresh generated unit atomically and invokes stable rustc. Generated files live in SHA-256 directories derived from source and options. This structure groups artifacts. It never authorises reuse of an unchecked executable. Development builds also enable rustc incremental dependency tracking. There is no distributed or whole-project build cache.
4. Rust handles expansion, resolution, type inference, borrow and move checking, MIR lowering, monomorphisation and LLVM optimisation. This reduces the amount of new soundness-critical code. It ties Rum syntax and diagnostics to the Rust toolchain and keeps inferred types and loans mostly opaque. Check uses MIR emission because metadata-only compilation missed a constant out-of-bounds regression.
5. Dev enables debug information. Performance requests level 3, one codegen unit and thin LTO. Size requests z, stripped symbols and abort on panic. Deterministic remaps the workspace path and uses one codegen unit. Linker IDs, embedded paths and external tools can still vary. No bitwise reproducibility claim is made.

## Kernel lowering

compiler/kernel.rs checks the scalar signature and expression before resource analysis. The internal Lane enum has two f32 leaves and three f32 binary operations. Induction on the tree establishes lane type, purity and absence of cross-lane dependencies. The original checked expression remains the scalar function. A generated loop calls it through a concrete function signature so rustc verifies the types and LLVM can inline and vectorise it. The compiler also lowers the tree to a constant compute::Expr for device dispatch. Tests compare the two paths. This specialised IR covers kernels only. General functions still depend on rustc for typed IR.

## Interfaces

The Cargo library rum_compiler exposes normalized(&str), frontend(&str), contracts::analyse, header::generate and barrel::graph. frontend returns Result<Unit, Vec<serde_json::Value>>. Unit carries the contract-stripped source, AST, root function index, kernel map and resource map. Frontend success alone does not imply a type-correct program. Use rum check to invoke the complete checker.

The ast dump is the parsed Rust-compatible tree with budget metadata removed. The hir dump is a JSON index of functions, typed kernel expressions and resource summaries, lacking resolved Rust HIR. The mir dump comes from rustc after type and ownership checks. LLVM IR, assembly and objects use rustc's own emitters. Dumps are version-dependent. The runtime kernel tree has a separate structural validator.

Inspect types returns declared signatures. Ownership and analyse --memory report bindings, lines and mutability. Callgraph records direct call expression syntax before macro expansion. These views omit inferred loans, method dispatch and indirect targets. Dependencies shows absolute project roots and module edges. Analyse --resources and --contracts expose the same conservative summaries.

Check --format json emits an array for compiler diagnostics, with one-based line and column fields, code, message and optional end positions. Rust diagnostics retain detail, including child suggestions and applicability. Operational failures can go to stderr. R0001 indicates lexical errors and R0002 parse failures. R3001–R3003 cover contracts. Backend IDs follow Rust. Locations inside lowered dependencies, macros or a line with an expanded attribute may refer to generated offsets. LSP ranges are approximate for non-ASCII input.

## Optional check cache

Set RUM_RUSTC to the absolute path returned by rustup which rustc to pin a trusted rustup compiler. This selects that binary for backend invocations. For a standalone, portable, dev-profile binary check with no extra link flags or output path, Rum can then reuse a completely clean check. The frontend and contracts still run. No builds, executables, failures, warning-bearing compilations or package checks use this shortcut.

The cache conservatively excludes imports, external modules, includes, environment macros, attributes and other context-dependent tokens. Its receipt fingerprints lowered source, input path, compiler and driver metadata, toolchain library metadata and selected environment variables. This assumes ordinary rustup installations, trusted local caches, stable system configuration and no adversarial timestamp manipulation. Run rum clean after manually changing a sysroot. Unset RUM_RUSTC to force backend checks. The cache is an optimisation and offers no protection from malicious build directories.
