#!/bin/sh
# Usage: uefi/build.sh <out> [x86_64|aarch64]
#   UBOOT=<U-Boot tree, used as it is>, SHIM=<a machine's crate in place of pc/, with its u-boot.config>
#   KEPT=<directory: its u-boot.bin is used, else it gets the one built here; one for each u-boot.rev, patch and config>
set -eu
out=$(realpath "$1")
cfg=psboot cross= bin=u-boot.bin
case "${2:-x86_64}" in
aarch64) cfg=psboot_arm64 ;;
esac
[ "$cfg" = psboot ] || [ "$(uname -m)" = aarch64 ] || cross=aarch64-linux-gnu-
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# CONFIG_<$1> from the U-Boot script $2: its lines joined into one, @NAME@ (@NAME+8@) the address of bda::NAME (+8).
script() {
    bda=$(sed -n 's/^pub const \([A-Z_]*\): u64 = 0x\([0-9a-f]*\);$/\1 \2/p' "$here/src/bda.rs" |
        while read -r n v; do printf 's/@%s@/%x/g; s/@%s+8@/%x/g; ' "$n" $((0x$v)) "$n" $((0x$v + 8)); done)
    line=$(sed -e 's/^[[:space:]]*//' -e '/^#/d' -e '/^$/d' -e "$bda" "$here/$2" |
        awk '{ printf "%s%s", sep, $0; sep = /(then|else|do)$/ ? " " : "; " }')
    case $line in *@*) echo "$2: $line" >&2; exit 1 ;; esac
    printf 'CONFIG_%s="%s"\n' "$1" "$(printf '%s' "$line" | sed 's/[\\"]/\\&/g')"
}
[ -n "${UBOOT:-}" ] || [ ! -f "${KEPT:-}/$bin" ] || UBOOT=$KEPT
if [ -z "${UBOOT:-}" ]; then
    UBOOT=$work/u-boot
    git init -q "$UBOOT"
    git -C "$UBOOT" fetch -q --depth 1 https://github.com/u-boot/u-boot "$(cat "$here/u-boot.rev")"
    git -C "$UBOOT" checkout -q FETCH_HEAD
    git -C "$UBOOT" apply "$here/u-boot.patch"
    cp "$here/${cfg}_defconfig" "$UBOOT/configs/"
    [ "$cfg" != psboot ] || { script BOOTCOMMAND bootcmd.cmd && script PREBOOT preboot.cmd; } >> "$UBOOT/configs/${cfg}_defconfig"
    [ ! -f "${SHIM:-}/u-boot.config" ] || cat "$SHIM/u-boot.config" >> "$UBOOT/configs/${cfg}_defconfig"
    make -s -C "$UBOOT" ${cross:+CROSS_COMPILE=$cross} "${cfg}_defconfig"
    make -s -C "$UBOOT" ${cross:+CROSS_COMPILE=$cross} -j"$(nproc)" "$bin"
    [ -z "${KEPT:-}" ] || { mkdir -p "$KEPT" && cp "$UBOOT/$bin" "$KEPT/"; }
fi
if [ "$cfg" != psboot ]; then
    cp "$UBOOT/$bin" "$out"
    exit
fi
UBOOT_BIN=$(realpath "$UBOOT/u-boot.bin") cargo build -q --release --locked --target x86_64-unknown-none \
    --manifest-path "${SHIM:-$here/pc}/Cargo.toml" --target-dir "$work/target"
cd "$work"
ld -T "$here/shim.ld" -static -z noexecstack --no-warn-rwx-segments --gc-sections -u _start \
    target/x86_64-unknown-none/release/*.a -o shim.elf
# Linked at 0 and loaded anywhere: only the GOT (head.s fixes it) may hold addresses.
# Drop the "[ N]" column first: it is two awk fields below 10.
bad=$(readelf -SW shim.elf | sed -n 's/^ *\[ *[0-9]*\] //p' | awk '$7 ~ /A/ && $1 !~ /^\.(text|rodata|got|bss)$/ {print $1}')
[ -z "$bad" ] || { echo "shim.elf: unexpected $bad" >&2; exit 1; }
# The hook runs copied elsewhere (hook()): no calls (a memset through the GOT) or %rip addressing.
sym() { nm shim.elf | awk -v s="$1" '$3 == s {print "0x" $1}'; }
start=$(sym hook_start) stop=$(sym hook_end)
if [ "$start" != "$stop" ] && objdump -d --start-address="$start" --stop-address="$stop" shim.elf | grep -E 'call|%rip'; then
    echo "shim.elf: the hook reaches outside itself" >&2
    exit 1
fi
# hook() copies it to FREE, where SCRATCH follows 64 KiB on (src/lib.rs).
[ $((stop - start)) -le $((0x10000)) ] || { echo "shim.elf: the hook is over 64 KiB" >&2; exit 1; }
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
