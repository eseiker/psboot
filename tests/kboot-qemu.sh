#!/bin/bash
# The kboot binary as a boot loader in QEMU: its menu as a picture on a
# virtio GPU (fb0, then KMS), then a kexec into a BLS entry whose initrd
# only says it got there; then the same from an ESP with unified kernel
# images (a type 1 entry with `uki`, and one in EFI/Linux). Screenshots of
# the menu land in <out>. BOOTC_DISK=<disk image> also boots that (bootc's
# composefs backend with systemd-boot, from tests/bootc-composefs.sh) to
# its root, and powers it off there. OVMF=<OVMF_CODE.fd> adds runs where
# the firmware starts kboot as a UKI from an ESP, as on a UEFI PC.
# SYSLINUX=<dir with mbr/mbr.bin> adds one where SeaBIOS starts it through
# SYSLINUX from an MBR disk, as on a BIOS PC. CRYPT=1 adds a disk with LUKS2
# and LVM in it (made with sudo); the passphrase is typed on the menu's
# screen. OVMF_SB=<OVMF_CODE secboot.fd> adds Secure Boot runs, with a key
# of its own enrolled: kboot's UKI and one entry signed with it, one not;
# SHIM=<shimx64.efi> one more with that key in shim's MOK list. The
# pointer run picks an entry with a click of QEMU's virtio tablet.
# Usage: tests/kboot-qemu.sh <kboot, static> <dir with boot/vmlinuz-* and (usr/)lib/modules/*> <out>
# KVM=1 uses /dev/kvm.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KBOOT="$(realpath "$1")"
TREE="$(realpath "$2")"
OUT="$(realpath -m "$3")"
BUSYBOX="${BUSYBOX:-$(command -v busybox)}"
W="$(mktemp -d)"
trap 'kill "$(cat "$W/pid" 2>/dev/null)" 2>/dev/null || true; rm -rf "$W"' EXIT
mkdir -p "$OUT"

VMLINUZ="$(ls "$TREE"/boot/vmlinuz-* | head -1)"
KVER="${VMLINUZ##*/vmlinuz-}"
# Newer distributions keep modules in /usr/lib/modules.
MODS="$TREE"
[ -d "$TREE/usr/lib/modules/$KVER" ] && MODS="$TREE/usr"
depmod -b "$MODS" "$KVER"

# Shared by both initrds: busybox and a console.
base() {
    printf '%s\n' "dir /bin 755" "dir /dev 755" "dir /proc 755" "dir /sys 755" "dir /mnt 755" "dir /lib 755" \
        "nod /dev/console 600 c 5 1" "nod /dev/null 666 c 1 3" "file /bin/busybox $BUSYBOX 755" "slink /bin/sh busybox"
}

mkdir -p "$W/mods"
i=0
# vfat's default iocharset is a module on most distribution kernels.
# dm-crypt finds its ciphers by name, which needs no modprobe when they are loaded.
for m in virtio-gpu virtio_input nls_iso8859-1 dm-crypt xts aesni-intel; do modprobe -S "$KVER" -d "$MODS" --show-depends $m 2>/dev/null; done |
    awk '$1 == "insmod" && !seen[$2]++' | while read -r _ ko _; do
    i=$((i + 1))
    case "$ko" in
    *.zst) zstd -q -d -c "$ko" > "$W/mods/$(printf %02d $i).ko" ;;
    *.xz) xz -d -c "$ko" > "$W/mods/$(printf %02d $i).ko" ;;
    *) cp "$ko" "$W/mods/$(printf %02d $i).ko" ;;
    esac
done

cat > "$W/init" <<'INIT'
#!/bin/sh
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
for m in /lib/*.ko; do insmod "$m"; done
exec /bin/kboot
INIT
{
    base
    echo "file /init $W/init 755"
    echo "file /bin/kboot $KBOOT 755"
    for m in "$W"/mods/*.ko; do echo "file /lib/${m##*/} $m 644"; done
} | python3 "$HERE/cpio.py" > "$W/kboot.img"

cat > "$W/final" <<'INIT'
#!/bin/sh
/bin/busybox mount -t proc proc /proc
# Kernel messages still on their way would split the line.
echo 1 > /proc/sys/kernel/printk
/bin/busybox sleep 1
for k in /etc/cryptsetup-keys.d/*.key; do
    [ -e "$k" ] && echo "KBOOT-QEMU-KEY ${k##*/}=$(/bin/busybox cat "$k")"
done
echo "KBOOT-QEMU-FINAL $(/bin/busybox cat /proc/cmdline)"
# poweroff -f does not wait for the serial port to send it.
/bin/busybox sleep 1
/bin/busybox poweroff -f
INIT
{
    base
    echo "file /init $W/final 755"
} | python3 "$HERE/cpio.py" > "$W/final.img"

# The root: one BLS entry, kernel and initrd under /boot.
mkdir -p "$W/root/boot/loader/entries"
cp "$VMLINUZ" "$W/root/boot/vmlinuz"
cp "$W/final.img" "$W/root/boot/final.img"
cat > "$W/root/boot/loader/entries/test.conf" <<CONF
title kboot test entry
linux /boot/vmlinuz
initrd /boot/final.img
options console=ttyS0 kboot-test=final
CONF
# Under Secure Boot: the same kernel unsigned, and signed with the test's
# own key. Their names sort after test.conf.
if [ -n "${OVMF_SB:-}" ]; then
    openssl req -new -x509 -newkey rsa:2048 -nodes -days 7 -subj /CN=kboot-test \
        -keyout "$W/db.key" -out "$W/db.crt" 2> /dev/null
    cp "$VMLINUZ" "$W/root/boot/vmlinuz-unsigned"
    sbattach --remove "$W/root/boot/vmlinuz-unsigned" > /dev/null
    sbsign --key "$W/db.key" --cert "$W/db.crt" --output "$W/root/boot/vmlinuz-own" "$W/root/boot/vmlinuz-unsigned" 2> /dev/null
    for k in unsigned own; do
        printf '%s\n' "title $k kernel" "linux /boot/vmlinuz-$k" "initrd /boot/final.img" "options console=ttyS0 kboot-test=$k" \
            > "$W/root/boot/loader/entries/0-$k.conf"
    done
fi
truncate -s 96M "$W/root.img"
mkfs.ext4 -q -L kroot -d "$W/root" "$W/root.img"

# The ESP, as bootc's composefs backend fills it for systemd-boot: a type 1
# entry naming a UKI and giving no options, and a UKI of its own (type 2).
uki() { # <out> <name> <version> <kboot-test value>
    printf '%s\n' ID=kboottest "PRETTY_NAME=\"$2\"" "VERSION_ID=$3" > "$W/osrel"
    ukify build --linux "$VMLINUZ" --initrd "$W/final.img" --os-release "@$W/osrel" \
        --cmdline "console=ttyS0 kboot-test=$4" --output "$1" > /dev/null
}
uki "$W/entry.efi" "kboot UKI entry" 1 uki-entry
uki "$W/type2.efi" "kboot UKI type 2" 2 uki-type2
cat > "$W/bootc.conf" <<CONF
uki /EFI/bootc/entry.efi
sort-key bootc-kboottest-0
version 1
CONF
truncate -s 96M "$W/esp.img"
mkfs.vfat -n KESP "$W/esp.img" > /dev/null
mmd -i "$W/esp.img" ::/EFI ::/EFI/Linux ::/EFI/bootc ::/loader ::/loader/entries
mcopy -i "$W/esp.img" "$W/entry.efi" ::/EFI/bootc/entry.efi
mcopy -i "$W/esp.img" "$W/type2.efi" ::/EFI/Linux/test.efi
mcopy -i "$W/esp.img" "$W/bootc.conf" ::/loader/entries/bootc_kboottest-1-0.conf

# A GPT disk, a LUKS2 volume on it, LVM in that: a root LV of two segments
# with another LV between them, so that reading it crosses from one to the other.
PASS="kboot test 42"
if [ -n "${CRYPT:-}" ]; then
    SUDO=
    [ "$(id -u)" = 0 ] || SUDO=sudo
    vg="kbootvg$$"
    mkdir -p "$W/croot/boot/loader/entries"
    cp "$VMLINUZ" "$W/final.img" "$W/croot/boot/"
    truncate -s 192M "$W/crypt.img"
    printf 'label: gpt\nstart=2048, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4\n' | sfdisk -q "$W/crypt.img"
    # The partition, by its offset: containers may have no partition nodes.
    loop="$($SUDO losetup -f --show -o $((2048 * 512)) "$W/crypt.img")"
    printf %s "$PASS" | $SUDO cryptsetup luksFormat -q --type luks2 --pbkdf argon2id --pbkdf-memory 65536 \
        --iter-time 200 --label kcrypt --key-file - "$loop"
    uuid="$($SUDO cryptsetup luksUUID "$loop")"
    printf '%s\n' "title kboot encrypted entry" "linux /boot/${VMLINUZ##*/}" "initrd /boot/final.img" \
        "options console=ttyS0 kboot-test=crypt rd.luks.uuid=$uuid" > "$W/croot/boot/loader/entries/crypt.conf"
    printf %s "$PASS" | $SUDO cryptsetup open --key-file - "$loop" "$vg-crypt"
    $SUDO pvcreate -q "/dev/mapper/$vg-crypt"
    $SUDO vgcreate -q "$vg" "/dev/mapper/$vg-crypt"
    $SUDO lvcreate -q -y -L 32M -n root "$vg"
    $SUDO lvcreate -q -y -L 8M -n other "$vg"
    $SUDO lvextend -q -L +32M "$vg/root"
    $SUDO mkfs.ext4 -q -L croot -d "$W/croot" "/dev/$vg/root"
    $SUDO vgchange -q -an "$vg"
    $SUDO cryptsetup close "$vg-crypt"
    $SUDO losetup -d "$loop"
fi

# kboot as a UKI on an ESP of its own, the firmware's default boot file;
# with SB=1 signed with the test's key.
uefi_disk() { # <kernel arguments>
    local sign=()
    [ -z "${SB:-}" ] || sign=(--secureboot-private-key "$W/db.key" --secureboot-certificate "$W/db.crt")
    ukify build --linux "$VMLINUZ" --initrd "$W/kboot.img" --cmdline "$1" "${sign[@]}" --output "$W/kboot.efi" > /dev/null
    rm -f "$W/boot.img"
    truncate -s 64M "$W/boot.img"
    mkfs.vfat -n KBOOT "$W/boot.img" > /dev/null
    mmd -i "$W/boot.img" ::/EFI ::/EFI/BOOT
    local vars="${OVMF_VARS:-${OVMF%/*}/OVMF_VARS_4M.fd}" g=6b6f6f74-0000-4000-8000-000000000001
    if [ "${SB:-}" = shim ]; then
        # Microsoft's keys start the distribution's shim, which starts kboot
        # by the test's key in its MOK list.
        mcopy -i "$W/boot.img" "$SHIM" ::/EFI/BOOT/BOOTX64.EFI
        mcopy -i "$W/boot.img" "$W/kboot.efi" ::/EFI/BOOT/grubx64.efi
        virt-fw-vars -i "${OVMF%/*}/OVMF_VARS_4M.ms.fd" -o "$W/vars.fd" --add-mok $g "$W/db.crt" > /dev/null 2>&1
        return
    fi
    mcopy -i "$W/boot.img" "$W/kboot.efi" ::/EFI/BOOT/BOOTX64.EFI
    if [ -n "${SB:-}" ]; then
        virt-fw-vars -i "$vars" -o "$W/vars.fd" --set-pk $g "$W/db.crt" --add-kek $g "$W/db.crt" --add-db $g "$W/db.crt" \
            --sb > /dev/null 2>&1
    else
        cp "$vars" "$W/vars.fd"
    fi
}

# kboot on a FAT partition of an MBR disk, started by SYSLINUX.
bios_disk() { # <kernel arguments>
    rm -f "$W/fat.img" "$W/boot.img"
    truncate -s 63M "$W/fat.img"
    mkfs.vfat -n KBOOT -h 2048 "$W/fat.img" > /dev/null
    syslinux --install "$W/fat.img"
    printf '%s\n' "DEFAULT kboot" "LABEL kboot" "  LINUX /vmlinuz" "  INITRD /kboot.img" "  APPEND $1" > "$W/syslinux.cfg"
    mcopy -i "$W/fat.img" "$VMLINUZ" ::/vmlinuz
    mcopy -i "$W/fat.img" "$W/kboot.img" "$W/syslinux.cfg" ::/
    truncate -s 64M "$W/boot.img"
    printf 'label: dos\nstart=2048, type=c, bootable\n' | sfdisk -q "$W/boot.img"
    dd if="$W/fat.img" of="$W/boot.img" bs=512 seek=2048 conv=notrunc status=none
    dd if="$SYSLINUX/mbr/mbr.bin" of="$W/boot.img" bs=440 count=1 conv=notrunc status=none
}

run() { # <name> <what the serial log must show at the end> <extra kernel arguments>; FW=uefi|bios: from a disk
    local name="$1" want="$2" args="$3" ok=0 ui=fb n=0 boot
    local cmdline="console=ttyS0 panic=-1 kboot.menu=6 $args"
    [[ "$args" == *kboot.ui=kms* ]] && ui=kms
    rm -f "$W/serial" "$W/qmp"
    if [ -n "${FW:-}" ]; then
        boot=(-drive "file=$W/boot.img,format=raw,if=none,id=boot" -device "virtio-blk-pci,drive=boot,bootindex=0")
        if [ "$FW" = uefi ]; then
            uefi_disk "$cmdline"
            # Secure Boot's firmware keeps its variables in SMM.
            [ -z "${SB:-}" ] || boot+=(-machine q35,smm=on -global driver=cfi.pflash01,property=secure,value=on)
            local code="$OVMF"
            [ -z "${SB:-}" ] || code="$OVMF_SB"
            boot+=(-drive "if=pflash,format=raw,unit=0,readonly=on,file=$code" -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd")
        else
            bios_disk "$cmdline"
        fi
    else
        boot=(-kernel "$VMLINUZ" -initrd "$W/kboot.img" -append "$cmdline")
    fi
    qemu-system-x86_64 -m 2048 -smp 2 ${KVM:+-enable-kvm -cpu host} -no-reboot -display none -device virtio-vga \
        -device virtio-tablet-pci \
        -drive "file=$W/root.img,format=raw,if=virtio" -drive "file=$W/esp.img,format=raw,if=virtio" \
        ${BOOTC_DISK:+-drive "file=$BOOTC_DISK,format=raw,if=virtio,snapshot=on"} \
        ${CRYPT:+-drive "file=$W/crypt.img,format=raw,if=virtio,snapshot=on"} "${boot[@]}" \
        -serial "file:$W/serial" -qmp "unix:$W/qmp,server,nowait" -pidfile "$W/pid" -daemonize
    # An entry given on the command line skips the menu.
    [[ "$args" == *kboot.entry=* ]] || TYPE="${TYPE:-}" POINT="${POINT:-}" python3 "$HERE/qemu-shots.py" "$W/qmp" "$W/serial" "$OUT/$name" || ok=$?
    while kill -0 "$(cat "$W/pid" 2>/dev/null)" 2>/dev/null; do
        [ $((n += 1)) -lt 300 ] || { kill "$(cat "$W/pid")"; ok=timeout; }
        sleep 1
    done
    cp "$W/serial" "$OUT/$name.log"
    [ $ok = 0 ] || { echo "$name: $ok"; sed "s/\x1b\[[0-9;]*[a-zA-Z]//g" "$W/serial" | grep -aE "kboot|Command line|panic|Failed|Timed out|root|composefs" | tail -40; return 1; }
    [[ "$args" == *kboot.entry=* ]] || grep -q "kboot: menu through $ui" "$W/serial" ||
        { echo "$name: the menu did not use $ui"; return 1; }
    grep -qE "$want" "$W/serial" || { echo "$name: no '$want'"; grep -a "kboot:" "$W/serial"; tail -40 "$W/serial"; return 1; }
    echo "$name: $(grep -oE "$want" "$W/serial" | tail -1)"
}

run fb "KBOOT-QEMU-FINAL.*kboot-test=final" "kboot.root=LABEL=kroot"
run kms "KBOOT-QEMU-FINAL.*kboot-test=final" "kboot.root=LABEL=kroot kboot.ui=kms"
run uki "KBOOT-QEMU-FINAL.*kboot-test=uki-entry" "kboot.root=LABEL=KESP"
# Any entry but the highlighted one.
POINT=1 run pointer "KBOOT-QEMU-FINAL.*kboot-test=(own|unsigned|uki-entry|uki-type2)" "kboot.root=LABEL=kroot"
run uki-type2 "KBOOT-QEMU-FINAL.*kboot-test=uki-type2" "kboot.root=LABEL=KESP kboot.entry=2"
if [ -n "${OVMF:-}" ]; then
    # fb0 and KMS both find virtio-gpu's output unlit after it took over from the firmware's.
    FW=uefi run uefi "KBOOT-QEMU-FINAL.*kboot-test=final" "kboot.root=LABEL=kroot"
    FW=uefi run uefi-kms "KBOOT-QEMU-FINAL.*kboot-test=final" "kboot.root=LABEL=kroot kboot.ui=kms"
    # The entry's kernel still has EFI runtime services after the kexec.
    grep -aE "^\[ +[0-9.]+\] efi: EFI v" "$OUT/uefi.log" | tail -1
    [ "$(grep -acE "^\[ +[0-9.]+\] efi: EFI v" "$OUT/uefi.log")" -ge 2 ] || { echo "uefi: no EFI after the kexec"; exit 1; }
fi
[ -n "${SYSLINUX:-}" ] && FW=bios run bios "KBOOT-QEMU-FINAL.*kboot-test=final" "kboot.root=LABEL=kroot"
if [ -n "${CRYPT:-}" ]; then
    # The root is in the LUKS volume: kboot asks for its passphrase, opens
    # it and the LVs, and hands the passphrase to the entry's initrd.
    TYPE="$PASS" run luks "KBOOT-QEMU-FINAL.*kboot-test=crypt" "kboot.root=LABEL=croot"
    grep -q "KBOOT-QEMU-KEY luks-$uuid.key=$PASS" "$OUT/luks.log" || { echo "luks: no passphrase in the entry's initrd"; exit 1; }
fi
if [ -n "${OVMF_SB:-}" ] && [ -n "${OVMF:-}" ]; then
    # Locked down: kexec takes a kernel signed with a key in the firmware's
    # db and refuses an unsigned one. (Ubuntu's own kernel needs its CA from
    # shim's MOK list, which this firmware does not have.)
    SB=1 FW=uefi run sb-own "KBOOT-QEMU-FINAL.*kboot-test=own" "kboot.root=LABEL=kroot kboot.entry=0-own"
    grep -q "kboot: locked down" "$OUT/sb-own.log" || { echo "sb-own: not locked down"; exit 1; }
    # Kernel messages printed from their own thread would split kboot's line.
    SB=1 FW=uefi run sb-unsigned "kexec refused [^ ]*vmlinuz-unsigned" \
        "kboot.root=LABEL=kroot kboot.entry=0-unsigned loglevel=1"
    # SHIM=<shimx64.efi signed by Microsoft>: started through it, kboot
    # boots the distribution's kernel, whose CA shim hands on.
    [ -z "${SHIM:-}" ] || SB=shim FW=uefi run sb-shim "KBOOT-QEMU-FINAL.*kboot-test=final" "kboot.root=LABEL=kroot"
fi
[ -z "${BOOTC_DISK:-}" ] && exit
# kboot passes arguments it does not know on to the entry; the entry has
# no root=, kboot adds the one gpt-auto would find.
bootc() { # <name>
    run "$1" "Welcome to .*Fedora" "kboot.root=LABEL=EFI-SYSTEM systemd.unit=poweroff.target"
    local log
    log="$(sed 's/\x1b\[[0-9;]*[a-zA-Z]//g' "$OUT/$1.log")"
    grep -aE "kboot: extra|Command line:|bootc-root-setup|EXT4-fs|erofs|Power down" <<<"$log" | sed 's/digest=[^ ]*/digest=.../' | tail -12
    grep -aqE "Command line:.*root=PARTUUID=.*composefs.digest=|Command line:.*composefs.digest=.*root=PARTUUID=" <<<"$log" ||
        { echo "$1: no composefs.digest= and root= after the kexec"; return 1; }
    grep -aq "Finished bootc-root-setup" <<<"$log" || { echo "$1: bootc-root-setup did not finish"; return 1; }
}
bootc bootc
[ -z "${OVMF:-}" ] || FW=uefi bootc uefi-bootc
