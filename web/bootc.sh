#!/bin/bash
# bootc installs <image> (arm64) to an ext4 disk; psboot in unkernel boots
# its default entry (bootc.mjs). Run on an arm64 host, after `npm ci`.
# Usage: sudo web/bootc.sh <image> <ostree|composefs> <psboot> <minutes>
set -euo pipefail
IMG=$1 BACKEND=$2 PSBOOT=$(realpath "$3") MIN=$4
W=$(mktemp -d)
args=(--filesystem ext4 --karg console=hvc0 --via-loopback --wipe)
if [ "$BACKEND" = composefs ]; then
    podman build -q -t localhost/exp -f - <<CONTAINERFILE
FROM $IMG
RUN dnf -y install systemd-boot-unsigned && dnf clean all
CONTAINERFILE
    IMG=localhost/exp args+=(--composefs-backend --bootloader systemd)
else
    podman pull -q "$IMG" >/dev/null
fi
truncate -s 10G "$W/disk.img"
podman run --rm --privileged --pid=host --security-opt label=type:unconfined_t \
    -v /var/lib/containers:/var/lib/containers -v /dev:/dev -v "$W:/out" "$IMG" \
    bootc install to-disk "${args[@]}" /out/disk.img
sfdisk -l "$W/disk.img"
du -h --apparent-size "$W/disk.img"; du -h "$W/disk.img"
cd "$(dirname "$0")"
node bootc.mjs "$PSBOOT" "$W/disk.img" "$MIN"
