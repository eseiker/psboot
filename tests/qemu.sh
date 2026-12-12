#!/bin/bash
# psboot as a boot loader in QEMU: its menu (fb0, KMS), then a kexec into BLS entries and UKIs whose initrd says it got
# there. Screenshots and serial logs land in <out>.
# Usage: tests/qemu.sh <psboot, static> <dir with boot/vmlinuz-* or (usr/)lib/modules/*/vmlinuz, and the modules> <out>
# More runs, by what is set:
#   ARCH=aarch64                          default: this machine's; no BIOS, Secure Boot, LUKS, Wi-Fi or bootc disk runs
#   KVM=1                                 /dev/kvm
#   OVMF=<OVMF_CODE.fd>                   the firmware starts psboot as a UKI from an ESP
#   OVMF_SB=<OVMF_CODE secboot.fd>        Secure Boot with the test's key: signed and unsigned kernels, UKIs, plugins
#   SHIM=<shimx64.efi>                    the same through shim, the key in its MOK list
#   SYSLINUX=<dir with mbr/mbr.bin>       SeaBIOS starts it through SYSLINUX from an MBR disk
#   CRYPT=1                               a root on LVM in LUKS2 (made with sudo), the passphrase typed in the menu
#   BOOTC_DISK=<disk image>               tests/bootc-install.sh's composefs disk, booted to its root
#   PSBOOT_OUT=<psboot-build's out>       its files on a PC (OVMF), a board (no UEFI), network and bootc runs; with
#                                         psbootctl-<arch>, psboot installed from Linux by the UKI as a script
#   HOSTAP=<build/hostap.sh's out>        network boot over Wi-Fi (mac80211_hwsim, hostapd, WPA3)
#   UBOOT_SHIM=<uefi/build.sh's out>      through U-Boot's UEFI; with PSBOOT_OUT, a BIOS PC's disk
#   PSBOOT_FILES=<libpsboot_files.so>     the Advanced menu's file browser and ISO images
#   PSBOOT_WINDOWS=<libpsboot_windows.so> with OVMF, Windows by BootNext (its boot manager a UKI of the test's)
#   PSBOOT_WINPE=<psboot-winpe.exe>       with PSBOOT_FILES and STUB, Windows Setup from an installer ISO
#   STUB=<psboot-stub.efi>                psboot's UKIs on it, with systemd-stub's addons and profiles
#   DRIVER=<EFI driver>                   tests/driver's, a drop-in driver the stub starts
#   GROUP=menu|uefi|misc|pc|bootc         only that group of runs (CI runs them side by side); default: all
# A run left out for what is not set is named ("skipped: ..."); with CI set that fails at the end.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PSBOOT="$(realpath "$1")"
TREE="$(realpath "$2")"
OUT="$(realpath -m "$3")"
BUSYBOX="${BUSYBOX:-$(command -v busybox)}"
t() { cargo run -q --locked --manifest-path "$HERE/../Cargo.toml" -p psboot-test -- "$@"; }
b() { cargo run -q --locked --manifest-path "$HERE/../Cargo.toml" -p psboot-build -- "$@"; }
W="$(mktemp -d)"
# QEMU (its pidfile) and the HTTP servers in the background.
BG=()
trap 'kill "$(cat "$W/pid" 2>/dev/null)" "${BG[@]}" 2>/dev/null || true; rm -rf "$W"' EXIT
mkdir -p "$OUT"

. "$HERE/qemu/setup.sh"
. "$HERE/qemu/images.sh"
. "$HERE/qemu/disks.sh"
. "$HERE/qemu/run.sh"
. "$HERE/qemu/menu-uefi.sh"
. "$HERE/qemu/firmware.sh"
. "$HERE/qemu/pc-bootc.sh"
finish
