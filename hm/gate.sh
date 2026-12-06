#!/bin/sh
# The gate for hm's own repository: format, lints, tests.
set -e
cd "$(dirname "$0")"
cargo fmt --check
cargo clippy --all-targets --quiet -- -D warnings
cargo test --quiet
