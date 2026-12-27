#!/usr/bin/env bash
# Build the generic Linux x64 release addon inside the pinned wheel builder.
set -euo pipefail
export PATH="/root/.cargo/bin:$PATH" CARGO_TARGET_DIR=/tmp/target
export RUSTFLAGS="-C target-cpu=x86-64"
curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o /tmp/rustup-init.sh
sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain 1.94.0
cd /io/bindings/node
rustc -Vv
cargo -V
cargo build --release --locked
strip --strip-unneeded -o /out/iresiphi.node "$CARGO_TARGET_DIR/release/libiresiphi_node.so"
chmod 755 /out/iresiphi.node
