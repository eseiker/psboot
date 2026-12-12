#!/bin/sh
# Rust on a runner that has none: rustup-init checked against its sha256, and the release rust-toolchain.toml in
# the current directory names (fetched alone, stable). rustup-init is bumped by hand, with the sha256 next to it in
# static.rust-lang.org/rustup/archive/<version>/<host>/.
set -eu
! command -v cargo > /dev/null || exit 0
RUSTUP=1.29.3
rust=stable
[ ! -e rust-toolchain.toml ] || rust="$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"
case "$(uname -m)" in
aarch64) host=aarch64-unknown-linux-gnu sum=9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282 ;;
x86_64) host=x86_64-unknown-linux-gnu sum=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55 ;;
*) exit 1 ;;
esac
curl -sSf --retry 3 --max-time 120 -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/$RUSTUP/$host/rustup-init"
echo "$sum  /tmp/rustup-init" | sha256sum -c > /dev/null
chmod +x /tmp/rustup-init
/tmp/rustup-init -y -q --profile minimal --default-toolchain "$rust"
echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
