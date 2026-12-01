#!/bin/bash
# A disk as bootc installs it with the composefs backend and systemd-boot:
# fedora-bootc, whose initramfs has bootc's module (it mounts the composefs
# root), with systemd-boot added.
# Usage: sudo tests/bootc-composefs.sh <out.img>
set -euo pipefail
OUT="$(realpath -m "$1")"
BASE="${BASE:-quay.io/fedora/fedora-bootc:45}"
TAG=localhost/psboot-composefs

podman build -t "$TAG" -f - <<CONTAINERFILE
FROM $BASE
RUN dnf -y install systemd-boot-unsigned && dnf clean all
CONTAINERFILE

podman run --rm "$TAG" sh -c 'bootc --version; rpm -q kernel systemd; lsinitrd /usr/lib/modules/*/initramfs.img | grep -E "initramfs-setup|bootc-root-setup"'
rm -f "$OUT"
truncate -s 12G "$OUT"
podman run --rm --privileged --pid=host --security-opt label=type:unconfined_t \
    -v /var/lib/containers:/var/lib/containers -v /dev:/dev -v "$(dirname "$OUT"):/out" "$TAG" \
    bootc install to-disk --composefs-backend --bootloader systemd --filesystem ext4 \
    --karg console=ttyS0 --via-loopback --wipe "/out/$(basename "$OUT")"
sfdisk -l "$OUT"
LOOP="$(losetup -P --show -f "$OUT")"
trap 'umount "$W" 2>/dev/null; losetup -d "$LOOP"; rm -rf "$W"' EXIT
W="$(mktemp -d)"
udevadm settle 2>/dev/null || sleep 1
blkid "$LOOP"p*
esp="$(blkid -o device -t TYPE=vfat "$LOOP"p* | head -1)"
mount -o ro "$esp" "$W"
find "$W" -type f | sort
for f in "$W"/loader/entries/*.conf; do echo "== $f"; cat "$f"; done
