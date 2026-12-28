#!/usr/bin/env bash
# Separate diagnostics build. Never ship sanitizer binaries.
set -euo pipefail
source "$(dirname "$0")/env.sh"
triple=$(rustc -vV | sed -n 's/^host: //p')
export CARGO_TARGET_DIR="$CARGO_TARGET_DIR/asan"
export RUSTFLAGS="-Zsanitizer=address"
export ASAN_OPTIONS="detect_leaks=${ASCENT_ASAN_LEAKS:-1}:halt_on_error=1"
cargo +"${ASCENT_ASAN_TOOLCHAIN:-nightly}" test --locked --offline --target "$triple" \
    --all-features --test jit --test production --test ascent_v081 --test internal -- --test-threads=1
