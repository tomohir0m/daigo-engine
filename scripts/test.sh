#!/bin/sh
# 単体テストとエンドツーエンドテスト（引数は cargo に渡す）
set -e
cd "$(dirname "$0")/.."
cargo build --release "$@"
cargo test --release "$@"
DAIGO=${CARGO_TARGET_DIR:-target}/release/daigo python3 tests/run_tests.py
