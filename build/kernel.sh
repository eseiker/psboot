#!/bin/bash
# Usage: build/kernel.sh <out>                psboot's kernel as <out>/lib/modules/<kver>/ (vmlinuz, modules)
#        build/kernel.sh update [<version>]  kernel/<arch>.config and kernel/version brought to that release
# ARCH=x86_64|aarch64 (default: this machine's), KERNEL_SRC=<dir to keep the unpacked source in>
set -euo pipefail

HERE="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="${ARCH:-$(uname -m)}"
case "$ARCH" in
x86_64) KARCH=x86_64 IMAGE=arch/x86/boot/bzImage TARGET=bzImage ;;
aarch64) KARCH=arm64 IMAGE=arch/arm64/boot/vmlinuz.efi TARGET=vmlinuz.efi ;;
*) echo "no $ARCH" >&2 && exit 1 ;;
esac
CONFIG="$HERE/kernel/$ARCH.config"
V="$(cat "$HERE/kernel/version")"
case "${1:-}" in
update) V="${2:-$V}" ;;
"") sed -n '2,4s/^# //p' "$0" >&2 && exit 2 ;;
*) OUT="$(realpath -m "$1")" && mkdir -p "$OUT" ;;
esac

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
SRC="$TMP/src"
[ -z "${KERNEL_SRC:-}" ] || SRC="$(realpath -m "$KERNEL_SRC")"
if [ "$(cat "$SRC/.psboot-version" 2>/dev/null)" != "$V" ]; then
    if [ -n "$(ls -A "$SRC" 2>/dev/null)" ] && [ ! -e "$SRC/.psboot-version" ]; then
        echo "$SRC: not empty, and not a source this script unpacked" >&2 && exit 1
    fi
    rm -rf "$SRC" && mkdir -p "$SRC"
    url="https://cdn.kernel.org/pub/linux/kernel/v${V%%.*}.x"
    curl -sSfL "$url/linux-$V.tar.xz" -o "$TMP/linux.tar.xz"
    # kernel.org's checksum autosigner signs sha256sums.asc.
    gpg -q --dearmor < "$HERE/kernel/kernel.org-autosigner.asc" > "$TMP/keyring.gpg"
    curl -sSfL "$url/sha256sums.asc" | gpgv -q --keyring "$TMP/keyring.gpg" --output - | grep " linux-$V.tar.xz$" |
        sed "s|linux-$V.tar.xz|$TMP/linux.tar.xz|" | sha256sum -c --quiet
    tar -xJf "$TMP/linux.tar.xz" -C "$SRC" --strip-components=1
    rm "$TMP/linux.tar.xz"
    echo "$V" > "$SRC/.psboot-version"
fi
k() { make -s -C "$SRC" ARCH="$KARCH" "$@"; }

cp "$CONFIG" "$SRC/.config"
k olddefconfig
if [ "${1:-}" = update ]; then
    k savedefconfig
    cp "$SRC/defconfig" "$CONFIG"
    echo "$V" > "$HERE/kernel/version"
    exit
fi
# Every line kept: a release that drops or renames an option fails here, not on a machine.
lost="$(grep -vxFf "$SRC/.config" "$CONFIG" | grep -v '^# CONFIG_.* is not set$' || true)"
for o in $(grep -oE '^# CONFIG_[A-Za-z0-9_]+ is not set$' "$CONFIG" | cut -d' ' -f2); do
    grep -qE "^$o=" "$SRC/.config" && lost+=$'\n'"# $o is not set"
done
[ -z "${lost//$'\n'/}" ] || { printf "kernel/%s.config, not in %s's .config:\n%s\n" "$ARCH" "$V" "$lost" >&2; exit 1; }

k -j"$(nproc)" "$TARGET" modules
rm -rf "$OUT/lib/modules"
k INSTALL_MOD_PATH="$OUT" INSTALL_MOD_STRIP=1 modules_install
KVER="$(k kernelrelease)"
rm -f "$OUT/lib/modules/$KVER/build" "$OUT/lib/modules/$KVER/source"
cp "$SRC/$IMAGE" "$OUT/lib/modules/$KVER/vmlinuz"
cp "$SRC/.config" "$OUT/lib/modules/$KVER/config"
ls -l "$OUT/lib/modules/$KVER/vmlinuz"
