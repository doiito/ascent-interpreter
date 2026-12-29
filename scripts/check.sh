#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/env.sh"

test_matrix() {
    local mode=$1
    shift
    local log="$CARGO_TARGET_DIR/check-$mode.log"
    cargo test --color never --locked --offline --workspace "$@" 2>&1 | tee "$log"
    python3 -B scripts/guard.py "$mode" "$log"
}

check_local() {
    python3 -B scripts/guard.py
    python3 -B -m unittest discover -s scripts/tests
    cargo fmt --all -- --check
    cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings
    cargo clippy --locked --offline --workspace --all-targets --no-default-features -- -D warnings
    for feature in jit specialized; do
        cargo clippy --locked --offline --workspace --all-targets --no-default-features --features "$feature" -- -D warnings
    done
    test_matrix full --all-features
    test_matrix minimal --no-default-features
}

case ${1:-local} in
    local) check_local ;;
    feature)
        case ${2:-} in
            F01) suite=(--test jit --test internal) ;;
            F02) suite=(--test cli --test incremental) ;;
            F03) suite=(--test production) ;;
            F04)
                python3 -B scripts/guard.py
                suite=(--test ascent_v081 --test ascent_compat --test comparison --test macro_parity
                       --test syntax_parity --test engine --test internal --test cli)
                test_matrix F04-full --all-features "${suite[@]}"
                test_matrix F04-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F05)
                python3 -B scripts/guard.py
                suite=(--test runtime --test cli --test optimization --test segments --test incremental --test production)
                test_matrix F05-full --all-features "${suite[@]}"
                test_matrix F05-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F06)
                : "${ASCENT_ARM64_RUNNER:?F06 requires an ARM64 QEMU runner}"
                exec scripts/check-arm64-cross.sh
                ;;
            F07)
                python3 -B scripts/guard.py
                python3 -B -m unittest discover -s scripts/tests
                suite=(--test optimization --test cli --test jit --test production --test incremental)
                test_matrix F07-full --all-features "${suite[@]}"
                test_matrix F07-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F08)
                python3 -B scripts/guard.py
                python3 -B -m unittest discover -s scripts/tests
                suite=(--test optimization --test cli --test runtime --test production --test incremental --test internal)
                test_matrix F08-full --all-features "${suite[@]}"
                test_matrix F08-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F09)
                python3 -B scripts/guard.py
                python3 -B -m unittest discover -s scripts/tests
                : "${ASCENT_ARM64_RUNNER:?F09 requires an ARM64 QEMU runner}"
                export QEMU_RESERVED_VA="${QEMU_RESERVED_VA:-16G}"
                source scripts/arm64-env.sh
                for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-musl; do
                    cargo build --release --locked --offline --target "$target" --bin ascent-interpreter
                done
                python3 -B scripts/release.py rehearse
                exit 0
                ;;
            F10)
                python3 -B scripts/guard.py
                suite=(--test optimization --test cli --test incremental --test production)
                test_matrix F10-full --all-features "${suite[@]}"
                test_matrix F10-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F11)
                python3 -B scripts/guard.py
                python3 -B -m unittest discover -s scripts/tests
                cargo check --manifest-path fuzz/Cargo.toml --locked --offline --bins
                exit 0
                ;;
            F12)
                python3 -B scripts/guard.py
                python3 -B -m unittest discover -s scripts/tests
                cargo clippy --locked --offline --lib --all-features -- -D warnings
                suite=(--test review --test cli --test fuzz_pipeline --test unit_ast --test unit_desugar --test unit_ir
                       --test engine --test internal --test runtime --test incremental --test optimization --test jit --test production)
                test_matrix F12-full --all-features "${suite[@]}"
                test_matrix F12-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F13)
                python3 -B scripts/guard.py
                python3 -B -m unittest discover -s scripts/tests
                suite=(--test extensions --test cli --test review --test optimization --test incremental)
                test_matrix F13-full --all-features "${suite[@]}"
                test_matrix F13-minimal --no-default-features "${suite[@]}"
                exec scripts/check-wasi.sh
                ;;
            F14)
                python3 -B scripts/guard.py
                suite=(--test internal --test optimization --test incremental --test jit --test production --test extensions)
                test_matrix F14-full --all-features "${suite[@]}"
                test_matrix F14-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            F15)
                python3 -B scripts/guard.py
                suite=(--test internal --test optimization --test incremental --test jit --test production --test extensions --test cli)
                test_matrix F15-full --all-features "${suite[@]}"
                test_matrix F15-minimal --no-default-features "${suite[@]}"
                exit 0
                ;;
            *) echo "expected F01 through F15" >&2; exit 2 ;;
        esac
        cargo test --locked --offline --all-features "${suite[@]}"
        ;;
    verified)
        check_local
        cargo build --locked --offline --workspace --release
        test_matrix full --release --all-features
        RUSTDOCFLAGS="-D warnings" cargo doc --locked --offline --workspace --all-features --no-deps
        ;;
    perf)
        shift
        python3 -B scripts/performance.py "$@"
        ;;
    production)
        : "${ASCENT_PERF_BASELINE:?set a reviewed, machine-specific performance baseline}"
        : "${ASCENT_PERF_CPU:?set a fixed logical CPU}"
        "$0" verified
        ASCENT_ASAN_LEAKS=1 scripts/check-asan.sh
        "$0" perf --require-stable --require-quiet --cpu "$ASCENT_PERF_CPU" --baseline "$ASCENT_PERF_BASELINE"
        python3 -B scripts/segments.py --production-cpu "$ASCENT_PERF_CPU"
        ;;
    *) echo "usage: $0 local | feature F01..F15 | verified | perf [--baseline FILE] | production" >&2; exit 2 ;;
esac
