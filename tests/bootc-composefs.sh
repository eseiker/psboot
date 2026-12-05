#!/bin/bash
# A disk as bootc installs it with the composefs backend and systemd-boot:
# fedora-bootc, whose initramfs has bootc's module (it mounts the composefs
# root), with systemd-boot added, and powering off once up with psboot-test.poweroff.
# Usage: sudo tests/bootc-composefs.sh <out.img>
set -euo pipefail
OUT="$(realpath -m "$1")"
BASE="${BASE:-quay.io/fedora/fedora-bootc:45}"
TAG=localhost/psboot-composefs

podman build -t "$TAG" -f - <<CONTAINERFILE
FROM $BASE
RUN dnf -y install systemd-boot-unsigned && dnf clean all
RUN printf '%s\n' '[Unit]' ConditionKernelCommandLine=psboot-test.poweroff After=multi-user.target '[Service]' \\
        'ExecStart=systemctl --no-block poweroff' '[Install]' WantedBy=multi-user.target \\
        > /usr/lib/systemd/system/psboot-test-poweroff.service && systemctl enable psboot-test-poweroff.service
CONTAINERFILE

podman run --rm "$TAG" sh -c 'bootc --version; rpm -q kernel systemd; lsinitrd /usr/lib/modules/*/initramfs.img | grep -E "initramfs-setup|bootc-root-setup"'
rm -f "$OUT"
truncate -s 12G "$OUT"
podman run --rm --privileged --pid=host --security-opt label=type:unconfined_t \
    -v /var/lib/containers:/var/lib/containers -v /dev:/dev -v "$(dirname "$OUT"):/out" "$TAG" \
    bootc install to-disk --composefs-backend --bootloader systemd --filesystem ext4 \
    --karg console=ttyS0 --via-loopback --wipe "/out/$(basename "$OUT")"
sfdisk -l "$OUT"
