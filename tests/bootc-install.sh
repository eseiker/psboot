#!/bin/bash
# bootc installs <image> to a new ext4 disk. composefs: with systemd-boot, and a unit that powers off once up when
# psboot-test.poweroff is on the kernel command line.
# Usage: sudo tests/bootc-install.sh <image> <ostree|composefs> <out.img> [<karg>, default console=ttyS0]
set -euo pipefail
IMG=$1 OUT=$(realpath -m "$3")
args=(--filesystem ext4 --karg "${4:-console=ttyS0}" --via-loopback --wipe)
if [ "$2" = composefs ]; then
    podman build -t localhost/psboot-bootc -f - <<CONTAINERFILE
FROM $IMG
RUN dnf -y install systemd-boot-unsigned && dnf clean all
RUN printf '%s\n' '[Unit]' ConditionKernelCommandLine=psboot-test.poweroff After=multi-user.target '[Service]' \\
        'ExecStart=systemctl --no-block poweroff' '[Install]' WantedBy=multi-user.target \\
        > /usr/lib/systemd/system/psboot-test-poweroff.service && systemctl enable psboot-test-poweroff.service
CONTAINERFILE
    IMG=localhost/psboot-bootc args+=(--composefs-backend --bootloader systemd)
    # Its initramfs has bootc's module, which mounts the composefs root.
    podman run --rm "$IMG" sh -c 'bootc --version; rpm -q kernel systemd; lsinitrd /usr/lib/modules/*/initramfs.img | grep -E "initramfs-setup|bootc-root-setup"'
else
    podman pull -q "$IMG" > /dev/null
fi
rm -f "$OUT"
truncate -s 12G "$OUT"
podman run --rm --privileged --pid=host --security-opt label=type:unconfined_t \
    -v /var/lib/containers:/var/lib/containers -v /dev:/dev -v "$(dirname "$OUT"):/out" "$IMG" \
    bootc install to-disk "${args[@]}" "/out/$(basename "$OUT")"
sfdisk -l "$OUT"
