#!/bin/sh
# build.sh <out> [aarch64]: uboot-shim, U-Boot (coreboot64 payload, UEFI) behind a
# bzImage header, so anything that boots a Linux kernel on x86_64 boots it.
# aarch64: U-Boot alone (board/psboot/arm64 from u-boot.patch), itself an arm64
# Linux Image that runs on the DeviceTree its firmware gives and boots the initrd.
# UBOOT=<U-Boot tree> uses that tree as it is; else U-Boot at u-boot.rev,
# with u-boot.patch, is fetched into a temporary directory. SHIM=<crate> builds a
# machine's own final crate in place of pc/, and adds its u-boot.config, if any, to
# U-Boot's options. Needs Rust's x86_64-unknown-none target.
set -eu
out=$(realpath "$1")
cfg=psboot cross=
if [ "${2:-x86_64}" = aarch64 ]; then
  cfg=psboot_arm64
  [ "$(uname -m)" = aarch64 ] || cross=aarch64-linux-gnu-
fi
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ -z "${UBOOT:-}" ]; then
  UBOOT=$work/u-boot
  git init -q "$UBOOT"
  git -C "$UBOOT" fetch -q --depth 1 https://github.com/u-boot/u-boot "$(cat "$here/u-boot.rev")"
  git -C "$UBOOT" checkout -q FETCH_HEAD
  git -C "$UBOOT" apply "$here/u-boot.patch"
  cp "$here/${cfg}_defconfig" "$UBOOT/configs/"
  [ ! -f "${SHIM:-}/u-boot.config" ] || cat "$SHIM/u-boot.config" >> "$UBOOT/configs/${cfg}_defconfig"
  make -s -C "$UBOOT" ${cross:+CROSS_COMPILE=$cross} "${cfg}_defconfig"
  make -s -C "$UBOOT" ${cross:+CROSS_COMPILE=$cross} -j"$(nproc)" u-boot.bin
fi
if [ "$cfg" = psboot_arm64 ]; then
  cp "$UBOOT/u-boot.bin" "$out"
  exit
fi
UBOOT_BIN=$(realpath "$UBOOT/u-boot.bin") cargo build -q --release --locked --target x86_64-unknown-none \
  --manifest-path "${SHIM:-$here/pc}/Cargo.toml" --target-dir "$work/target"
cd "$work"
ld -T "$here/shim.ld" -static -z noexecstack --no-warn-rwx-segments --gc-sections -u _start \
  target/x86_64-unknown-none/release/*.a -o shim.elf
# Linked at 0 and loaded anywhere: only the GOT (head.s fixes it) may hold addresses.
bad=$(readelf -SW shim.elf | awk '$8 ~ /A/ && $2 !~ /^\.(text|rodata|got|bss)$/ {print $2}')
[ -z "$bad" ] || { echo "shim.elf: unexpected $bad" >&2; exit 1; }
# The hook runs copied elsewhere (hook()): no calls (a memset through the GOT) or %rip addressing.
sym() { nm shim.elf | awk -v s="$1" '$3 == s {print "0x" $1}'; }
! objdump -d --start-address="$(sym hook_start)" --stop-address="$(sym hook_end)" shim.elf | grep -E 'call|%rip' ||
  { echo "shim.elf: the hook reaches outside itself" >&2; exit 1; }
objcopy -O binary shim.elf shim.bin
gcc -c "$here/setup.S" -o setup.o
ld -Ttext=0 -static setup.o -o setup.elf
objcopy -O binary -j .text setup.elf setup.bin
end=$((0x$(nm shim.elf | awk '$3=="_end"{print $1}')))
# Loaded at 0x100000 (BIOS loaders) or 0x200000 (kexec): stay below RESV.
[ $((0x200000 + end)) -le $((0x800000)) ] || { echo "shim too big: overlaps RESV" >&2; exit 1; }
# The header's syssize (16-byte units) and init_size, little-endian.
le32() {
  printf "$(printf '\\%03o\\%03o\\%03o\\%03o' $(($2 & 255)) $(($2 >> 8 & 255)) $(($2 >> 16 & 255)) $(($2 >> 24 & 255)))" |
    dd of=setup.bin bs=1 seek=$(($1)) conv=notrunc status=none
}
sects=$(od -An -tu1 -j $((0x1f1)) -N1 setup.bin | tr -d ' ')
[ "$(stat -c %s setup.bin)" = $(((sects + 1) * 512)) ] || { echo "setup.bin: size does not match setup_sects" >&2; exit 1; }
# The MBR reads the first 16 sectors: the boot sector and setup.
[ "$sects" -lt 16 ] || { echo "setup.bin: more than the MBR reads" >&2; exit 1; }
le32 0x1f4 $((($(stat -c %s shim.bin) + 15) / 16))
le32 0x260 $(((end + 0xfff) & ~0xfff))
cat setup.bin shim.bin > "$out"
