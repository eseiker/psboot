#!/bin/bash
# The kboot binary as a boot loader in QEMU: its menu as a picture on a
# virtio GPU (fb0, then KMS), then a kexec into a BLS entry whose initrd
# only says it got there. Screenshots of the menu land in <out>.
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
modprobe -S "$KVER" -d "$MODS" --show-depends virtio-gpu | while read -r _ ko _; do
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
echo "KBOOT-QEMU-FINAL $(/bin/busybox cat /proc/cmdline)"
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
truncate -s 64M "$W/root.img"
mkfs.ext4 -q -L kroot -d "$W/root" "$W/root.img"

run() { # <name> <extra kernel arguments>
    local name="$1" args="$2"
    rm -f "$W/serial" "$W/qmp"
    qemu-system-x86_64 -m 1024 -smp 2 ${KVM:+-enable-kvm -cpu host} -no-reboot -display none \
        -device virtio-vga -drive "file=$W/root.img,format=raw,if=virtio" \
        -kernel "$VMLINUZ" -initrd "$W/kboot.img" \
        -append "console=ttyS0 panic=-1 kboot.root=LABEL=kroot kboot.menu=6 $args" \
        -serial "file:$W/serial" -qmp "unix:$W/qmp,server,nowait" -pidfile "$W/pid" -daemonize
    local ok=0
    python3 "$HERE/qemu-shots.py" "$W/qmp" "$W/serial" "$OUT/$name" || ok=$?
    while kill -0 "$(cat "$W/pid" 2>/dev/null)" 2>/dev/null; do sleep 1; done
    cp "$W/serial" "$OUT/$name.log"
    [ $ok = 0 ] || { grep -E "kboot|init|panic" "$W/serial" | tail -20; return 1; }
    grep -q "kboot: menu through $name" "$W/serial" || { echo "$name: the menu did not use $name"; return 1; }
    grep -q "KBOOT-QEMU-FINAL.*kboot-test=final" "$W/serial" || { echo "$name: the entry did not start"; tail -30 "$W/serial"; return 1; }
    echo "$name: menu on the screen ($OUT/$name.png), entry started"
}

run fb ""
run kms "kboot.ui=kms"
