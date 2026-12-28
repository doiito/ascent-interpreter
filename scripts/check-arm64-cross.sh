#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/env.sh"
prefix=${ASCENT_ARM64_PREFIX:-}
if [[ -z $prefix ]]; then
    compiler=$(command -v aarch64-linux-musl-gcc)
    prefix=${compiler%-gcc}
fi
for compiler in gcc g++; do
    [[ $("$prefix-$compiler" -dumpmachine) == aarch64-linux-musl &&
       $("$prefix-$compiler" -dumpfullversion) == 14.2.0 ]] || exit 2
done
[[ -x $prefix-ar ]] || exit 2
export CC_aarch64_unknown_linux_musl="$prefix-gcc" CXX_aarch64_unknown_linux_musl="$prefix-g++"
export AR_aarch64_unknown_linux_musl="$prefix-ar" CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$prefix-gcc"
target=aarch64-unknown-linux-musl
cargo check --locked --offline --workspace --all-targets --all-features --target "$target"
cargo clippy --locked --offline --workspace --all-targets --all-features --target "$target" -- -D warnings
if [[ -n ${ASCENT_ARM64_RUNNER:-} ]]; then
    scripts/test-arm64-qemu.sh
else
    echo "Cross compilation only. Set ASCENT_ARM64_RUNNER to run target tests."
fi
