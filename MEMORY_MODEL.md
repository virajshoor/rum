# Memory model

Rum delegates safe-code checking to rustc on the lowered translation unit. Every build goes through borrow checking. The compiler does not offer a switch to bypass it.

- Assigning or passing an owned value moves it unless its type implements Copy. A moved place must be reinitialised before reuse. Partial moves restrict later use of the whole object. Clone is explicit and can allocate.
- Shared borrows allow reads. An exclusive borrow permits mutation and excludes conflicting accesses for the duration inferred by Rust. Interior mutability follows the rules of Cell, RefCell, atomics and locks. RefCell violations panic dynamically. Borrowed results must remain valid for their inferred or declared lifetimes.
- Initialisation and ordinary reference validity are statically checked. Dynamic slice indexing checks bounds at runtime and can panic. get returns an Option. Raw pointers, external allocators, unsafe trait implementations and FFI require independent safety arguments.
- Initialised owned locals normally drop in reverse declaration order at scope exit. Fields drop in declaration order after the type's Drop implementation. Early returns and unwinding run applicable destructors. Abort, process exit, reference cycles and deliberate leaks can skip reclamation. Determinism of scope exit does not bound destructor costs.
- Thread transfer uses Send and shared references use Sync. Scoped workers may borrow until joined. The thread example partitions one array into disjoint mutable slices. Safe Rust excludes data races under sound library implementations. Deadlocks, resource exhaustion and logical races remain possible.
- Compute dispatch borrows input and output slices, validates shape and stages Metal buffers for a single call. The scoped async wrapper keeps the destination borrowed until scope exit. Objective-C calls and SIMD loads are trusted unsafe implementations.

This model assumes correct dependencies, compiler, ABI and hardware. It offers no proof about arbitrary unsafe code. Region inference is inherited from Rust. Dedicated arenas, capability types and a new escape analysis remain open work.

## 1.0 safety controls

Unsafe operations inside an unsafe function require an explicit `unsafe` block. The driver forbids relaxing the `unsafe_op_in_unsafe_fn` and `unconditional_panic` lints. The latter catches certain statically evident failures. Dynamic indexing remains checked at runtime.

Use `rum check --safe`, `rum run --safe`, or `rumc FILE.rum --safe` to apply `rustc`'s `forbid(unsafe_code)` policy to the compiled unit, including embedded Barrel modules. This also excludes some ABI attributes. Rum sets `cfg(rum_safe)`, omits Metal FFI completely, and selects the portable checksum implementation. Generated CPU loops and tiled CPU expression execution remain available with zero `unsafe` code. The flag does not audit the precompiled standard library, enforce a sandbox, or guarantee panic freedom. Check the same configuration you intend to ship. For `rum fix`, `--safe` continues to select machine-applicable edits.
