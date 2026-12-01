#!/bin/bash
# An arm64 kernel as a plain Image, which U-Boot's booti and QEMU's -kernel
# take: from Image.gz, or from an EFI zboot image (gzip or zstd).
# Usage: build/unpack-kernel.sh <vmlinuz> > Image
set -euo pipefail
k="$1"
if [ "$(od -An -tx1 -N2 "$k" | tr -d ' ')" = 1f8b ]; then
    gzip -d -c "$k"
elif [ "$(dd if="$k" bs=1 skip=4 count=4 status=none | tr -d "\0")" = zimg ]; then
    at="$(od -An -tu4 -j8 -N4 "$k")" size="$(od -An -tu4 -j12 -N4 "$k")"
    comp="$(dd if="$k" bs=1 skip=24 count=8 status=none | tr -d '\0')"
    tail -c +$((at + 1)) "$k" | head -c "$size" | case "$comp" in
    gzip) gzip -d -c ;;
    zstd*) zstd -q -d -c ;;
    *) echo "zboot: $comp" >&2 && exit 1 ;;
    esac
else
    cat "$k"
fi
