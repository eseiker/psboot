#!/bin/sh
# psbootctl as small as it goes (it is in every UKI): static, std built with it for size, a panic an abort at once.
# Usage: build/psbootctl.sh x86_64|aarch64 -> target/<arch>-unknown-linux-musl/release/psbootctl
set -eu
t=$1-unknown-linux-musl
rustup component add rust-src
rustup target add "$t"
RUSTC_BOOTSTRAP=1 RUSTFLAGS="-Zunstable-options -Cpanic=immediate-abort" CARGO_PROFILE_RELEASE_PANIC=immediate-abort \
    cargo build --locked --release -p psbootctl --target "$t" \
    -Z build-std=std,panic_abort -Z build-std-features=optimize_for_size -Z panic-immediate-abort
