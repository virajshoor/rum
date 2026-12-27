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

The checker runs before native code generation. Failure stops the build. A successful check emits ordinary code with no budget counter, runtime enforcement or optimisation assumption. The language also accepts the attribute spelling `#[budget(heap = 0)]`. The shorthand `@noalloc` means `@budget(heap: 0)`. Use one nonempty budget per function. Omitted keys impose no limits. Numeric limits are unsigned integer literals up to `u64::MAX`.

| Key | What it bounds for one invocation, including direct callees |
| --- | --- |
| `heap` | Sum of new payload bytes requested, with no credit for deallocation. A repeat allocation such as `let v = ::std::vec![1.0f32; 8];` costs 32 bytes. The element must be a fixed-width suffixed integer, suffixed float, bool, byte or char literal. The length must be a literal usize or unsuffixed integer. Multiplication is checked. |
| `iterations` | Total source-level `for` body entries across all loops, including outer loops. |
| `calls` | Explicit direct calls to program functions. Compiler helpers and primitive operations do not count. |
| `io`, `blocking` | Source-level I/O and blocking operations. Use `false` or zero to forbid them. The current proof subset excludes all such operations, even when given a positive limit. |
| `device` | New device payload bytes. The current proof subset excludes all device operations. |

These bounds describe normal source-level execution. They exclude panic paths, runtime initialisation, allocator internals, allocator locks, scheduler activity, hardware stalls, externally supplied storage and compilation costs. They do not bound resident memory, machine stack, instructions, execution time or deadlines. For example, a bounds failure can invoke a panic hook that prints a message. A heap allocation can block inside the system allocator.

## How to interpret a report

`rum inspect resources` reports a function map. Each entry includes its declared contract or null. A numeric field is a conservative upper bound. A null bound means the amount is unknown. An `unknown` message means analysis could not establish the function's effects. An unannotated function may have unknown effects. Any required unknown bound is an error.

The verifier memoises a depth-first traversal of unqualified direct calls in one source file. It sums operands, statements and both arms of conditionals. It also counts unreachable code. A direct literal array or repeat array contributes its element count. A signed or unsigned literal half-open range contributes the positive difference between its endpoints, and a nonempty inclusive range adds one. Loop body costs multiply by this count. Three iterations each calling a function with two iterations count as nine iterations and three calls. Slice loops and computed endpoints have unknown trip counts, but multiplying zero by an unknown count still gives zero. Arithmetic overflow yields an unknown bound.

## Proof boundary

Use primitive parameters and results, references, slices, literal-sized arrays and tuples. Lifetime parameters, simple and tuple bindings, indexing, arithmetic, casts between supported types, `.len()`, `.is_empty()`, blocks, conditionals, returns and `for` loops are supported. Native type and borrow checking must also succeed.

Unsupported signatures, recursive call cycles, unresolved or indirect calls, closures, custom destructors, user-defined parameter types, most macros, arbitrary methods, unsafe blocks and most attributes cause conservative rejection in the checked call graph. The traversal limits active graph depth to 32 uncached functions to limit compiler stack usage. Imports, traits, impls, item macros, primitive type shadowing and ambiguous definitions can prevent verification across the entire file. Keep a contracted module self-contained and put unrelated code in a separate module. Calls across module boundaries and generic specialisation are outside the current verifier.

- `R3001` indicates a malformed, misplaced or unsupported contract. Stack limits are rejected because source layout cannot certify target frame size.
- `R3002` identifies an unsupported operation or environment. Follow the call chain to the first unverified expression.
- `R3003` reports the required limit and computed upper bound. For unknown loop costs, use literal bounds where possible.

The checker uses structural bounds and a restricted effect set. It does not infer interval invariants, prove asymptotic complexity, invoke an SMT solver or certify termination outside its subset.

## Embedding checks

A project root that incorporates Barrel dependencies must preserve the standard library's absolute path. Rum rejects item macros, explicit `extern crate` aliases, and crate-level attributes other than documentation and lint settings in that root. Rust's `extern crate self as std` would otherwise let a parent define a different `::std::vec!` for a checked dependency.

Literal lower range endpoints and negative upper endpoints must fit the integer type. When neither endpoint has a suffix the verifier uses the i8 range for those endpoints. Target-dependent endpoints use a conservative 16-bit range. This prevents a wrapped lower bound from making an apparently empty loop execute. Resource checks assume the stable toolchain, intact generated source, standard library and ABI, with no unsafe substitution of compiler or linker symbols.
