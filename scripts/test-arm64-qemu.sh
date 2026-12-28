#!/usr/bin/env bash
# Run both inventories on the target, including the CLI's nested processes.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${ASCENT_ARM64_RUNNER:?Set the path to qemu-aarch64 or qemu-aarch64-static}"
[[ -x "$ASCENT_ARM64_RUNNER" ]] || exit 2
export QEMU_RESERVED_VA="${QEMU_RESERVED_VA:-16G}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
mkdir -p "$CARGO_TARGET_DIR"
target=aarch64-unknown-linux-musl
version=$("$ASCENT_ARM64_RUNNER" --version)
echo "$version"
[[ $version == qemu-aarch64*" version "* ]] || { echo "Expected QEMU for AArch64" >&2; exit 2; }
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUNNER="$ASCENT_ARM64_RUNNER"
for mode in full minimal; do
    flag=--all-features
    if [[ $mode == minimal ]]; then flag=--no-default-features; fi
    log="$CARGO_TARGET_DIR/check-arm64-$mode.log"
    cargo test --color never --locked --offline --workspace "$flag" --tests --target "$target" 2>&1 | tee "$log"
    python3 -B scripts/guard.py "$mode" "$log"
done
