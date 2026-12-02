#!/bin/bash
# Alpine for arm64 with its own kernel (linux-virt) and initramfs and a BLS
# entry, as <out>/root.ext4 (and its version in <out>/release): in psboot's
# page, unkernel's kernel boots in its kernel's place. Root has no password;
# the console is hvc0. Needs podman and arm64 emulation (qemu-user-static).
# Usage: web/alpine-arm64.sh <out>
set -euo pipefail
OUT="$(realpath "$1")"
podman run --rm --arch arm64 -v "$OUT:/out" docker.io/library/alpine:3.24 sh -euc '
R=/root/fs
apk add -q e2fsprogs
apk add -q --root $R --initdb --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories alpine-base linux-virt
for s in devfs dmesg mdev; do chroot $R rc-update -q add $s sysinit; done
for s in hostname bootmisc; do chroot $R rc-update -q add $s boot; done
sed -i "s/^tty[0-9]/#&/" $R/etc/inittab
echo "hvc0::respawn:/sbin/getty -L 0 hvc0 vt100" >> $R/etc/inittab
echo hvc0 >> $R/etc/securetty
sed -i "s/^root:[^:]*:/root::/" $R/etc/shadow
echo alpine-arm64 > $R/etc/hostname
kver=$(ls $R/lib/modules)
mkdir -p $R/boot/loader/entries
printf "title Alpine Linux\nversion %s\nlinux /boot/vmlinuz-virt\ninitrd /boot/initramfs-virt\noptions root=LABEL=alpine-arm64 rootfstype=ext4 modules=ext4 console=hvc0 quiet\n" "$kver" > $R/boot/loader/entries/alpine.conf
# unkernel loads no modules; the initramfs keeps those it needs.
rm -rf $R/lib/modules $R/lib/firmware $R/var/cache/apk/*
file -b $R/boot/vmlinuz-virt 2>/dev/null || od -An -c -N4 $R/boot/vmlinuz-virt
mkfs.ext4 -q -L alpine-arm64 -d $R /out/root.ext4 "$(( $(du -sm $R | cut -f1) * 5 / 4 + 16 ))M"
cat $R/etc/alpine-release > /out/release
'
