#!/bin/bash
# psboot's own kernel: kernel.org's release named in kernel/version, with
# kernel/<arch>.config (make savedefconfig's output). Little is built in
# (EFI stub, kexec_file, the firmware's framebuffer, serial console, evdev);
# disks, USB, input and file systems are modules for the base initramfs,
# Bluetooth, wired network and Wi-Fi modules for the plugins. <out> becomes a
# tree for psboot-build: lib/modules/<kver>/ with the kernel as vmlinuz.
# Usage: build/kernel.sh <out>
#        build/kernel.sh update [<version>]: kernel/<arch>.config through
#        olddefconfig for that release (default: kernel/version's), then saved
#        back with savedefconfig, and kernel/version set to it.
# ARCH=x86_64|aarch64 (default: this machine's); KERNEL_SRC=<dir to keep the
# unpacked source in> (default: a temporary one).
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
[ "${1:-}" = update ] && V="${2:-$V}"

if [ -n "${KERNEL_SRC:-}" ]; then
    SRC="$(realpath -m "$KERNEL_SRC")"
else
    SRC="$(mktemp -d)"
    trap 'rm -rf "$SRC"' EXIT
fi
if [ "$(cat "$SRC/.psboot-version" 2>/dev/null)" != "$V" ]; then
    rm -rf "$SRC" && mkdir -p "$SRC"
    url="https://cdn.kernel.org/pub/linux/kernel/v${V%%.*}.x"
    curl -sSfL "$url/linux-$V.tar.xz" -o "$SRC.tar.xz"
    curl -sSfL "$url/sha256sums.asc" | grep " linux-$V.tar.xz$" | sed "s|linux-$V.tar.xz|$SRC.tar.xz|" | sha256sum -c --quiet
    tar -xJf "$SRC.tar.xz" -C "$SRC" --strip-components=1
    rm "$SRC.tar.xz"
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
OUT="$(realpath -m "$1")"
rm -rf "$OUT/lib/modules"
k INSTALL_MOD_PATH="$OUT" INSTALL_MOD_STRIP=1 modules_install
KVER="$(k kernelrelease)"
rm -f "$OUT/lib/modules/$KVER/build" "$OUT/lib/modules/$KVER/source"
cp "$SRC/$IMAGE" "$OUT/lib/modules/$KVER/vmlinuz"
cp "$SRC/.config" "$OUT/lib/modules/$KVER/config"
ls -l "$OUT/lib/modules/$KVER/vmlinuz"
