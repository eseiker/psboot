#!/bin/sh
# psbootctl small (it is in every UKI): static, std built with it for size.
# Usage: build/psbootctl.sh x86_64|aarch64 -> target/<arch>-unknown-linux-musl/release/psbootctl
set -eu
t=$1-unknown-linux-musl
rustup component add rust-src
rustup target add "$t"
RUSTC_BOOTSTRAP=1 cargo build --locked --release -p psbootctl --target "$t" \
    -Z build-std=std,panic_abort -Z build-std-features=optimize_for_size
