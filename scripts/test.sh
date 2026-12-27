#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --check
rustfmt --edition 2021 --check runtime/verify.rs runtime/simd.rs runtime/compute.rs runtime/differential.rs benchmarks/compute02.rs
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --release --locked
cargo build --release --locked
rustc --edition=2021 --test runtime/verify.rs -o target/verify-dev
target/verify-dev
rustc --edition=2021 -O --test runtime/verify.rs -o target/verify
target/verify
rustc --edition=2021 -O --cfg rum_safe -Funsafe-code --test runtime/verify.rs -o target/verify-safe
target/verify-safe
