#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
[[ $(rustc --version) == 'rustc 1.98.1 '* && $(cargo --version) == 'cargo 1.98.1 '* ]] || {
    echo "Rust 1.98.1 required" >&2
    exit 2
}
host=$(uname -m)
[[ $host == x86_64 || $host == aarch64 ]] || exit 2
gcc_bin=${ASCENT_GCC_BIN:-$(dirname "$(command -v gcc)")}
for compiler in gcc g++; do
    [[ $("$gcc_bin/$compiler" -dumpfullversion) == 14.2.0 &&
       $("$gcc_bin/$compiler" -dumpmachine) == "$host"-* ]] || {
        echo "Native GCC and G++ 14.2.0 required" >&2
        exit 2
    }
done
export CC="$gcc_bin/gcc" CXX="$gcc_bin/g++" AR="$gcc_bin/gcc-ar"
export HOST_CC="$CC" HOST_CXX="$CXX" HOST_AR="$AR"
export "CARGO_TARGET_${host^^}_UNKNOWN_LINUX_GNU_LINKER=$CC"
export CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" TMPDIR="$PWD/target/tmp"
mkdir -p "$TMPDIR"
[[ $(stat -f -c %T "$TMPDIR") != tmpfs && $(stat -f -c %T "$TMPDIR") != ramfs ]] || exit 2
available=$(df -B1 --output=avail "$TMPDIR" | tail -1)
(( available >= 20*1024*1024*1024 )) || { echo "At least 20 GiB required" >&2; exit 2; }
if [[ -f target/offline-home/.ready ]]; then
    export CARGO_HOME="$PWD/target/offline-home"
fi
