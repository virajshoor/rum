#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || { echo "Install Rust stable with rustup first" >&2; exit 1; }
cargo build --release --locked
dest="${PREFIX:-$PWD/target/install}/bin"
mkdir -p "$dest"
for tool in rum rumc rum-lsp barrel; do
  install -m 755 "target/release/$tool" "$dest/$tool"
done
printf 'Add the tools to your shell with\nexport PATH="%s:$HOME/.cargo/bin:$PATH"\n' "$dest"
"$dest/rum" --version
