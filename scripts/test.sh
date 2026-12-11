#!/bin/sh
# 単体テストとエンドツーエンドテスト
set -e
export PATH=/root/.cargo/bin:$PATH
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/root/daigo-target}
cd "$(dirname "$0")/.."
cargo test --release "$@"
DAIGO=$CARGO_TARGET_DIR/release/daigo python3 tests/run_tests.py
