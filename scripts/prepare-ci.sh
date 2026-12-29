#!/usr/bin/env bash
# Prepare the hosted Ubuntu runner. Keep all build outputs in this checkout.
set -euo pipefail
mode=${1:?expected native, arm64, or asan}
mkdir -p target/tmp
export TMPDIR="$PWD/target/tmp" CARGO_TARGET_DIR="$PWD/target"
{
    echo "TMPDIR=$TMPDIR"
    echo "CARGO_TARGET_DIR=$CARGO_TARGET_DIR"
    echo "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=gcc-14"
} >> "$GITHUB_ENV"
packages=(gcc-14 g++-14)
compilers=(gcc-14 g++-14)
rust=(--profile minimal)
toolchain=1.98.1
case "$mode" in
    native) rust+=(--target wasm32-wasip1 --component rustfmt,clippy) ;;
    arm64)
        rust+=(--target aarch64-unknown-linux-musl --component clippy)
        packages+=(qemu-user-static gcc-14-aarch64-linux-gnu g++-14-aarch64-linux-gnu)
        compilers+=(aarch64-linux-gnu-gcc-14 aarch64-linux-gnu-g++-14)
        ;;
    asan) toolchain=nightly ;;
    *) exit 2 ;;
esac
sudo apt-get update
sudo apt-get install -y --no-install-recommends "${packages[@]}"
for compiler in "${compilers[@]}"; do
    echo "$compiler $("$compiler" -dumpmachine) $("$compiler" -dumpfullversion)"
    [[ $("$compiler" -dumpfullversion) == 14.2.0 ]]
done
if [[ $mode == arm64 ]]; then
    # The cross driver calls GNU ld. Rust supplies the target musl CRT and libc.
    runner=$(command -v qemu-aarch64-static)
    echo "ASCENT_ARM64_RUNNER=$runner" >> "$GITHUB_ENV"
fi
rustup toolchain install "$toolchain" "${rust[@]}"
rustc +"$toolchain" -vV
cargo +"$toolchain" fetch --locked
if [[ $mode == native ]]; then
    cargo +"$toolchain" fetch --locked --manifest-path fuzz/Cargo.toml
fi
