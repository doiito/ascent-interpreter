#!/usr/bin/env bash
# Build and actually execute the interpreter module. No JIT, no native threads.
set -euo pipefail
# Hosted CI already verified versioned GCC executables in prepare-ci.sh.
if [[ ${GITHUB_ACTIONS:-} != true ]]; then
    source "$(dirname "$0")/env.sh"
fi
cargo build --target wasm32-wasip1 --release --locked --offline --no-default-features --bin ascent-interpreter
python3 -B scripts/wasi.py
