#!/bin/sh
# psboot's programs small, as they go in every UKI and plugin: std (or core and alloc) built with them for size,
# no unwind tables (a panic aborts); psboot, psboot-live and psbootctl static on musl, not PIE.
# Usage: build/rust.sh x86_64|aarch64 -> target/<arch>-unknown-linux-musl/release/{psboot,psboot-live,psbootctl},
#        plugins/target/<arch>-unknown-linux-gnu/release/*.so
set -eu
m=$1-unknown-linux-musl g=$1-unknown-linux-gnu
rustup component add rust-src
rustup target add "$m" "$g"
export RUSTC_BOOTSTRAP=1
RUSTFLAGS="-C force-unwind-tables=no -C relocation-model=static" \
    cargo build --locked --release -p psboot -p psboot-live -p psbootctl --target "$m" \
    -Z build-std=std,panic_abort -Z build-std-features=optimize_for_size
RUSTFLAGS="-C force-unwind-tables=no" cargo build --locked --release --manifest-path plugins/Cargo.toml --target "$g" \
    -Z build-std=core,alloc -Z build-std-features=optimize_for_size
