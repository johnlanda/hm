#!/bin/sh
# The gate for hm's own repository: format, lints, tests, panel syntax.
set -e
cd "$(dirname "$0")"
cargo fmt --check
cargo clippy --all-targets --quiet -- -D warnings
cargo test --quiet
# The panel is JavaScript that cargo does not parse. Builders cannot run node,
# so the syntax check lives here. main.js is an ES module, hence the .mjs copy.
if command -v node >/dev/null 2>&1; then
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    cp herdr/mod/main.js "$tmp/main.mjs"
    node --check "$tmp/main.mjs"
else
    echo "gate: node is not on PATH; the panel syntax check was skipped" >&2
fi
