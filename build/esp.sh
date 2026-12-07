#!/bin/sh
# psboot-<arch>.zip in psboot-build's <out>: what goes on an ESP, to unpack at its top. The UKI where UEFI looks
# for a boot loader, in psboot/plugins the plugins that are not in it (WITH, as psboot-build's), and for
# machines without UEFI psboot/uboot-shim.
# Usage: [WITH=<set>,...] build/esp.sh <out> x86_64|aarch64 [<uboot-shim>]
set -eu
out=$(realpath "$1") arch=$2 shim=${3:-}
case "$arch" in
x86_64) efi=BOOTX64.EFI ;;
aarch64) efi=BOOTAA64.EFI ;;
*) echo "no $arch" >&2 && exit 1 ;;
esac
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
mkdir -p "$t/EFI/BOOT" "$t/psboot/plugins"
cp "$out/psboot-$arch.efi" "$t/EFI/BOOT/$efi"
for p in "$out/psboot-$arch"-*.psb; do
    [ -e "$p" ] || continue
    set=${p##*/psboot-"$arch"-}
    case ",${WITH:-}," in
    *",${set%.psb},"*) ;;
    *) cp "$p" "$t/psboot/plugins/" ;;
    esac
done
[ -z "$shim" ] || cp "$shim" "$t/psboot/uboot-shim"
rm -f "$out/psboot-$arch.zip"
(cd "$t" && find EFI psboot -type f | LC_ALL=C sort | zip -q -X "$out/psboot-$arch.zip" -@)
