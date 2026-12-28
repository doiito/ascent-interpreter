#!/usr/bin/env bash
# Source after env.sh for local musl cross builds.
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
