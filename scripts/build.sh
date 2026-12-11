#!/bin/sh
# daigo ディストリビューションの中でビルドする（成果物は WSL 側の /root/daigo-target）
set -e
export PATH=/root/.cargo/bin:$PATH
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/root/daigo-target}
cd "$(dirname "$0")/.."
cargo build --release "$@"
