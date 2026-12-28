#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/env.sh"
source scripts/arm64-env.sh
target=aarch64-unknown-linux-musl
cargo check --locked --offline --workspace --all-targets --all-features --target "$target"
cargo clippy --locked --offline --workspace --all-targets --all-features --target "$target" -- -D warnings
if [[ -n ${ASCENT_ARM64_RUNNER:-} ]]; then
    scripts/test-arm64-qemu.sh
else
    echo "Cross compilation only. Set ASCENT_ARM64_RUNNER to run target tests."
fi
