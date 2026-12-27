# Contributing

Follow the [bootstrap instructions](README.md), then run ./scripts/test.sh. The script checks formatting, denies Clippy warnings, tests debug and release builds and runs the compute suite. On a Metal-capable Mac also run REQUIRE_METAL=1 target/verify. A native C compiler is required. Use CARGO_NET_OFFLINE=true after fetching dependencies.

Include a minimal reproducer and regression test with compiler fixes. For contract changes, cover unknown effects, overflow and name resolution. For unsafe code, explain lifetimes, alignment, aliasing and platform assumptions. Keep measurements reproducible and record failed comparisons. See [Security](SECURITY.md) for sensitive reports.
