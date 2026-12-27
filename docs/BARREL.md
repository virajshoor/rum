# Barrel

Run Barrel from a Rum package directory (`barrel --version` reports the toolchain version). Dependencies are lowered as public child modules under the alias chosen in the consuming package; see [`examples/imu_pipeline`](../examples/imu_pipeline/README.md) for a complete multi-package example combining Barrel locking, static resource budgets, and `@kernel` stages. The resolver walks relative paths from each declaring package and detects cycles. This supports sibling packages in one checkout. Each root maintains its own lock. There is no virtual workspace manifest or hosted registry.

## Two local packages

In an empty directory with Rum installed, create an application and a library.

```sh
rum new app
mkdir -p math/src
cat > math/Rum.toml <<'TOML'
[package]
name = "math"
version = "1.1.0"
TOML
echo 'pub fn twice(x: i32) -> i32 { x * 2 }' > math/src/lib.rum
cd app
barrel add math --path ../math --version '^1.0'
echo 'fn main() { assert_eq!(math::twice(21), 42); }' > src/main.rum
barrel tree
barrel audit
rum run
```

The resulting dependency declaration is equivalent to

```toml
[dependencies]
math = { path = "../math", version = "^1.0" }
```

`barrel add math` defaults to the directory `./math`. A string value in the dependencies table is also a path. Aliases must be ASCII module identifiers. Version requirements use the Rust semver crate's syntax. Barrel checks the package at the given path or commit against the requirement. It does not search registries or tags for matching releases.

## Reproducibility and trust

- Commit both Rum.toml and Rum.lock. Entries are sorted by qualified alias and record source, package name, version and SHA-256 of the manifest length (eight bytes, big endian), manifest bytes and src/lib.rum bytes in that order.
- Resolution is offline. A missing lock is initialized on first resolution of dependencies. Review changes before trusting new packages. `barrel audit` requires an existing lock for a nonempty graph and verifies integrity offline. It does no vulnerability scanning. A mismatch blocks resolution until the original bytes are restored or changes accepted with `barrel update`.
- For Git use `barrel add NAME --git URL --rev HASH` with a full 40-digit commit identifier and a credential-free HTTPS URL or absolute local repository path. The Git CLI fetches the pinned commit and extracts only Rum.toml and src/lib.rum into .rum/barrel. Git packages can only declare HTTPS Git dependencies. Use `barrel fetch` on fresh machines or after deleting the cache. Fetch verifies existing pins. Update fetches and accepts checksums for the declared revisions. Change the manifest explicitly to upgrade a revision.
- `barrel remove NAME` drops an edge. Add and remove rewrite TOML and discard comments. Avoid concurrent manifest edits. Resolution limits are 64 levels including the root and 4096 dependency paths.
- Use trusted projects and caches. Checksums cannot protect against a replaced lockfile, concurrent edits, files read by macros outside the two covered files or malicious dependencies. Check URLs, paths and code before fetching, compiling or executing packages.
