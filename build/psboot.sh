#!/bin/bash
# psboot for PCs and boards: a distribution's kernel, and an initramfs with
# psboot, busybox and the modules for disks, USB, input, file systems,
# Bluetooth and dm. psboot loads them as devices show up, the kernel the
# rest. Writes to <out>:
#   psboot-<arch>.efi     one unified kernel image, for UEFI firmware
#   psboot-<arch>.linux   the kernel (arm64: a plain Image), and
#   psboot-<arch>.initrd  the initramfs, for SYSLINUX, U-Boot and the like
# Usage: build/psboot.sh <psboot, static> <tree with (usr/)lib/modules/<kver>> <out> [<kernel arguments>]
# ARCH=x86_64|aarch64 (default: this machine's); BUSYBOX=<static busybox>;
# UKIFY_ARGS: more ukify arguments (signing).
set -euo pipefail

PSBOOT="$(realpath "$1")"
TREE="$(realpath "$2")"
OUT="$(realpath -m "$3")"
ARCH="${ARCH:-$(uname -m)}"
BUSYBOX="${BUSYBOX:-$(command -v busybox)}"
for MODS in "$TREE"/usr/lib/modules/* "$TREE"/lib/modules/*; do [ -d "$MODS" ] && break; done
KVER="${MODS##*/}"
VMLINUZ="$MODS/vmlinuz"
[ -f "$VMLINUZ" ] || VMLINUZ="$TREE/boot/vmlinuz-$KVER"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
mkdir -p "$OUT"

[ -f "$MODS/modules.dep" ] || depmod -b "${MODS%/lib/modules/*}" "$KVER"
R="$W/root"
M="$R/lib/modules/$KVER"
mkdir -p "$R/bin" "$R/dev" "$R/proc" "$R/sys" "$R/mnt" "$R/tmp" "$M"
# The kernel asks /sbin/modprobe for file systems, nls and crypto.
ln -s bin "$R/sbin"
cp "$BUSYBOX" "$R/bin/busybox"
install -m 0755 "$PSBOOT" "$R/bin/psboot"
cat > "$R/init" <<'INIT'
#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
exec </dev/console >/dev/console 2>&1
psboot
echo "psboot: dropping to a shell"
exec setsid cttyhack sh
INIT
chmod 0755 "$R/init"

# The directories, then what their modules depend on; uncompressed for busybox.
dirs=(ata block bluetooth hid input/keyboard input/serio md mmc nvme pci/controller thunderbolt usb/host usb/storage virtio)
case "$ARCH" in
# Laptop touchpads: PS/2 and I2C HID behind the SoC's I2C.
x86_64) arch=(kernel/arch/x86/crypto) dirs+=(i2c/busses input/mouse) ;;
# Boards: their USB, PHYs, clocks, power and buses.
aarch64) arch=(kernel/arch/arm64/crypto) dirs+=(clk gpio i2c mfd phy pinctrl power regulator reset soc
    usb/chipidea usb/dwc2 usb/dwc3 usb/musb usb/phy) ;;
*) echo "no $ARCH" >&2 && exit 1 ;;
esac
cd "$MODS"
{
    find "${dirs[@]/#/kernel/drivers/}" kernel/fs/{btrfs,ext4,fat,nls,xfs} kernel/net/bluetooth kernel/crypto "${arch[@]}" \
        -name '*.ko*'
    find kernel/drivers/scsi -maxdepth 1 -name '*.ko*'
    # The firmware's framebuffer, for the menu.
    find kernel/drivers/gpu/drm -regex '.*/\(efi\|simple\|vesa\|of\)drm\.ko.*'
} 2>/dev/null | sort > "$W/want" || true
awk -F'[: ]+' 'NR == FNR { want[$1] = 1; next } $1 in want { for (i = 1; i <= NF; i++) if ($i != "") print $i }' \
    "$W/want" modules.dep | sort -u | while read -r ko; do
    mkdir -p "$M/${ko%/*}"
    case "$ko" in
    *.zst) zstd -q -d -c "$ko" > "$M/${ko%.zst}" ;;
    *.xz) xz -d -c "$ko" > "$M/${ko%.xz}" ;;
    *.gz) gzip -d -c "$ko" > "$M/${ko%.gz}" ;;
    *) cp "$ko" "$M/$ko" ;;
    esac
done
cp modules.builtin modules.builtin.modinfo modules.order "$M/" 2>/dev/null || true
cd - > /dev/null
depmod -b "$R" "$KVER"
# Features it has modules for (crates/psboot-core/src/addon.rs): Bluetooth, and HID over it, which no device loads.
mkdir -p "$R/etc/psboot/features"
echo hidp > "$R/etc/psboot/features/bt"
echo "psboot: $(find "$M" -name '*.ko' | wc -l) modules, $(du -sh "$M" | cut -f1)"
(cd "$R" && find . | sort | cpio -o -H newc -R 0:0 --quiet) | zstd -q -19 -T0 > "$OUT/psboot-$ARCH.initrd"

# arm64: U-Boot's booti wants an Image, not Image.gz or an EFI zboot image;
# the UEFI firmware (systemd-stub) takes zboot.
linux="$OUT/psboot-$ARCH.linux"
if [ "$ARCH" = aarch64 ]; then
    bash "$(dirname "$0")/unpack-kernel.sh" "$VMLINUZ" > "$linux"
    [ "$(dd if="$VMLINUZ" bs=1 skip=4 count=4 status=none | tr -d "\0")" != zimg ] || linux="$VMLINUZ"
else
    cp "$VMLINUZ" "$linux"
fi
chmod 0644 "$OUT/psboot-$ARCH.linux"

efi=x64
[ "$ARCH" = aarch64 ] && efi=aa64
# Under Secure Boot, systemd-stub ignores load options when the UKI has a command line; a signed one needs its own.
cmdline="${4:-}"
[[ "${UKIFY_ARGS:-}" == *--secureboot-* && -z "$cmdline" ]] && cmdline="psboot.menu=8"
# shellcheck disable=SC2086 # UKIFY_ARGS is words
ukify build --efi-arch "$efi" --linux "$linux" --initrd "$OUT/psboot-$ARCH.initrd" ${cmdline:+--cmdline "$cmdline"} \
    --os-release "$(printf 'ID=psboot\nNAME=psboot\nPRETTY_NAME="psboot (%s)"\n' "$KVER")" \
    ${UKIFY_ARGS:-} --output "$OUT/psboot-$ARCH.efi" > /dev/null
ls -lh "$OUT"/psboot-"$ARCH".*
