# Resource contracts

A budget is a compile-time condition on a top-level free function. For example, this program certifies a checksum with a data-dependent iteration count.

```rum
@budget(heap: 0, io: false, blocking: false)
fn checksum(data: &[u8]) -> u64 {
    let mut sum = 0u64;
    for byte in data {
        sum += *byte as u64;
    }
    sum
}

fn main() {
    assert_eq!(checksum(&[1, 2, 3]), 6);
}
```

The checker runs before native code generation. Failure stops the build. A successful check emits ordinary code with no budget counter, runtime enforcement or advisory optimisation assumption. The language also accepts the attribute spelling `#[budget(heap = 0)]`. The shorthand `@noalloc` means `@budget(heap: 0)`. Use one nonempty budget per top-level free function. Omitted keys impose no limits. Numeric limits are unsigned integer literals up to `u64::MAX`.

| Key | What it bounds for one invocation, including verified direct and inline-module callees |
| --- | --- |
| `heap` | Sum of new payload bytes requested by verified allocations, with no credit for deallocation (cumulative allocations). A repeat allocation such as `let v = ::std::vec![1.0f32; 8];` costs 32 bytes. The element must be a fixed-width suffixed integer, suffixed float, `bool`, byte or `char` literal. The length must be a literal `usize` or unsuffixed integer, or a verified `usize` constant path. Multiplication and addition are checked. |
| `iterations` | Total source-level `for` body entries across all loops, including outer loops. |
| `calls` | Explicit direct calls to verified program functions (including verified inline-module callees). Compiler helpers and primitive operations do not count. |
| `io`, `blocking` | Source-level I/O and blocking operations. Use `false` or zero to forbid them. The current proof subset excludes all such operations, even when given a positive limit. |
| `device` | New device payload bytes. The current proof subset excludes all device operations, even when given a positive limit. |

## What bounds do and do not certify

These contracts are **enforced compile-time limits** inside the proof subset, not advisory hints. They certify only normal source-level execution of the verified subset:

- **Payload bytes vs peak resident memory (RSS):** `heap` counts cumulative requested element payload bytes across allocations with no credit for frees. It does **not** bound peak resident memory, allocator metadata, fragmentation, over-allocation, capacity doubling, externally supplied storage or pre-existing buffers.
- **Machine stack:** Source layout cannot certify target frame size or spilling. Machine stack is **not** bounded, and `stack` limits are rejected with `R3001`.
- **Runtime bounds checks and panic paths:** Array/slice indexing and checked integer arithmetic remain subject to runtime checks. Panic paths, panic hooks (which may print or allocate), unwinding/abort handlers, runtime initialisation, allocator internals, allocator locks, scheduler activity, hardware stalls and compilation costs are **not** bounded. For example, a bounds failure can invoke a panic hook that prints a message, and a heap allocation can block inside the system allocator.
- **Timing and complexity:** Bounds do not certify instructions, execution time, latency, deadlines or asymptotic complexity.

## How to interpret a report

`rum inspect resources` reports a function map covering top-level functions and verified inline-module functions (keyed canonically, such as `math::step`). Each entry includes its declared contract or `null`. A numeric field is a conservative upper bound. A `null` bound means the amount is unknown. An `unknown` message means analysis could not establish the function's effects. An unannotated function may have unknown effects. Any required unknown bound is an error.

The verifier memoises a depth-first traversal of direct calls (unqualified and inline-module qualified) in one source file. It sums operands, statements and both arms of conditionals. It also counts unreachable code. Multiplication by zero yields zero for the loop body, but loop setup expressions (such as range endpoints or array element initialisers) are still counted and all body expressions must still verify. Checked arithmetic overflow yields an unknown (`null`) bound instead of saturating.

### Loop trip counts

A `for` loop contributes a known trip count when its iterable is:

- A closed or half-open range whose endpoints are signed or unsigned integer literals, verified integer constants, or `<fixed-array>.len()`.
- A literal array (`[e1, e2, ...]`) or reference to one (`&[e1, e2, ...]`).
- A repeat array (`[expr; N]`) or reference to one (`&[expr; N]`), where `N` is a literal or verified `usize` constant.
- A parameter or local binding whose verified fixed-size array length is known (`[T; N]`, `&[T; N]`, `&mut [T; N]`, or immutable `let` bindings initialised from fixed-size arrays/repeats, or `let mut` bindings initialised directly from owned fixed-size arrays or given an explicit fixed-array type annotation).

Slices (`&[T]`) **never** have a known trip count. A mutable local with a slice annotation (`let mut s: &[u8] = &[1, 2];`) or a mutable reference local without an explicit fixed-array type annotation (`let mut r = &[1u8, 2];`) does **not** retain a fixed length, because Rust may coerce and reassign it to a slice.

### Inline modules

Inline modules (`mod math { pub fn step(...) { ... } }`, including nested `a::b::step(...)` and `self::...`) are validated recursively under the same closed-world rules as the root file and indexed by canonical normalised path (stripping `r#`). Unknown effects and resource contributions inside module callees propagate soundly into callers.

Out-of-line modules (`mod foo;`), `unsafe mod`, `super::` paths, `crate::` paths (which escape a Barrel dependency's module), shadowed module or function names, duplicate value or type/module definitions, primitive type shadowing, and modules containing `use`, `impl`, `trait`, `extern crate`, item macros or non-`doc` attributes are rejected.

### Checked primitive constants

File-scope and inline-module `const` items with no generics, no non-`doc` attributes, a scalar primitive type (`u8`–`u128`, `usize`, `i8`–`i128`, `isize`, `f32`, `f64`, `bool`, `char`), and a validated literal initialiser (optional single unary `-` on signed/float literals, finite floats, in-range integers, matching literal suffix) may be referenced in expressions, range endpoints, `[T; N]` types/repeats, and `::std::vec![<lit>; N]` lengths (requiring `usize`).

`usize` constants are checked against the conservative 16-bit bound `0..=u16::MAX` and `isize` constants against `i16::MIN..=i16::MAX`. Non-literal, out-of-range, overflowing, generic, attributed or locally shadowed constants are not accepted as verified constants and fail closed when referenced.

## Diagnostics

Existing diagnostic JSON fields (`code`, `message`, `line`, `column`, `end_line`, `end_column`) remain stable:

- `R3001` indicates a malformed, duplicate, misplaced or unsupported contract (such as `stack` limits, non-top-level `@budget`, inner `#![budget(...)]`, or out-of-range limit literals).
- `R3002` identifies an unsupported operation, disallowed environment or depth limit. Follow the call chain to the first unverified expression.
- `R3003` reports a required limit whose computed upper bound exceeds the limit or is unknown (`null`).

`R3002` and `R3003` also include structured fields:

- `call_path`: array of `{ "function", "line", "column", "end_line", "end_column", "contribution" }` tracing from the contracted entry function through each call site to the failing operation or callee (`contribution` is `u64` or `null`).
- `resource` (`R3003` only): budget key name (`"heap"`, `"iterations"`, `"calls"`, `"io"`, `"blocking"`, `"device"`).
- `limit` (`R3003` only): declared `u64` budget limit.
- `bound` (`R3003` only): computed `u64` upper bound, or `null` when unknown or overflowing.

## Proof boundary

Use primitive parameters and results, references, slices, literal- or constant-sized arrays and tuples. Lifetime parameters, simple and tuple bindings, indexing, arithmetic, casts between supported types, `.len()`, `.is_empty()`, blocks, conditionals, returns and `for` loops are supported. Native type and borrow checking must also succeed.

Unsupported signatures, recursive call cycles, unresolved or indirect calls, closures, custom destructors, user-defined parameter types, most macros, arbitrary methods, `unsafe` blocks and most attributes cause conservative rejection in the checked call graph. Active call-graph traversal depth is limited to 32 uncached functions (depth-limit errors are transient and do not poison cache entries for shallower callers), and AST/module nesting is limited to 64 levels so pathological inputs return clean `R3002` errors instead of overflowing the compiler stack.

Imports, traits, impls, item macros, out-of-line modules, primitive type shadowing, ambiguous value or type/module definitions, and non-`doc` item attributes (except bare `#[test]` on uncalled root functions) prevent verification across the entire file. Keep a contracted module self-contained and put unrelated code in a separate module.

The checker uses structural bounds and a restricted effect set. It does not infer interval invariants, prove asymptotic complexity, invoke an SMT solver or certify termination outside its subset.

## Embedding checks

A project root that incorporates Barrel dependencies must preserve the standard library's absolute path. Rum rejects item macros, explicit `extern crate` aliases, and crate-level attributes other than documentation and lint settings in that root. Rust's `extern crate self as std` would otherwise let a parent define a different `::std::vec!` for a checked dependency. Because dependencies are lowered as child modules, verified code also rejects `crate::` and `super::` paths.

Literal lower range endpoints and negative upper endpoints must fit the integer type. When neither endpoint has a suffix the verifier uses the `i8` range for those endpoints. Target-dependent endpoints (`usize`/`isize`) use a conservative 16-bit range. This prevents a wrapped lower bound from making an apparently empty loop execute. Resource checks assume the stable toolchain, intact generated source, standard library and ABI, with no unsafe substitution of compiler or linker symbols.
