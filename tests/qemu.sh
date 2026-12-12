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

ARCH="${ARCH:-$(uname -m)}"
first() { for f in "$@"; do [ -e "$f" ] && echo "$f" && return; done; }
group() { [ -z "${GROUP:-}" ] || [ "$GROUP" = "$1" ]; }
# What psboot and the entries' systems said in a run's log, without the kernel's own lines in the middle of theirs.
said() { t said "$OUT/$1.log"; }
told() { said "$1" | grep -a "${@:2}" > /dev/null; } # <name> <grep arguments>: whether they said it
SKIPPED=()
skipped() { # <runs> <why>
    echo "skipped: $1: $2"
    SKIPPED+=("$1")
    return 1
}
have() { # <runs> <variable>...: whether each is set; the runs are skipped without one
    local v
    for v in "${@:2}"; do [ -n "${!v:-}" ] || skipped "$1" "no $v" || return 1; done
}
finish() {
    [ -z "${CI:-}" ] || [ ${#SKIPPED[@]} = 0 ] || { (IFS=';' && echo "CI: runs were skipped: ${SKIPPED[*]}"); exit 1; }
    exit 0
}
VMLINUZ="$(first "$TREE"/boot/vmlinuz-* "$TREE"/usr/lib/modules/*/vmlinuz)"
KVER="$(basename "$(first "$TREE"/usr/lib/modules/* "$TREE"/lib/modules/*)")"
# GPT partition types.
ESP_TYPE=C12A7328-F81F-11D2-BA4B-00A0C93EC93B BIOS_BOOT_TYPE=21686148-6449-6E6F-744E-656564454649
LINUX_TYPE=0FC63DAF-8483-4772-8E79-3D69D8477DE4 MS_DATA_TYPE=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
# The owner of the test's Secure Boot key in the firmware's lists.
KEY_OWNER=6b6f6f74-0000-4000-8000-000000000001
# KERNEL and PE: what QEMU's -kernel and the firmware start (arm64's Image.gz is no PE, QEMU unpacks no zstd zboot).
KERNEL="$VMLINUZ" PE="$VMLINUZ"
if [ "$ARCH" = aarch64 ]; then
    KERNEL="$W/Image"
    b kernel "$VMLINUZ" "$KERNEL"
    [ "$(dd if="$VMLINUZ" bs=1 skip=4 count=4 status=none | tr -d "\0")" = zimg ] || PE="$KERNEL"
    EFI=aa64 BOOTEFI=BOOTAA64.EFI ROOT_TYPE=B921B045-1DF0-41C3-AF44-4C6F280D3FAE GPU=virtio-gpu-pci CON=ttyAMA0
    # AAVMF 2025.11 hangs on an emulated -cpu max.
    QEMU=(qemu-system-aarch64 -M virt -cpu cortex-a72)
else
    EFI=x64 BOOTEFI=BOOTX64.EFI ROOT_TYPE=4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709 GPU=virtio-vga CON=ttyS0
    QEMU=(qemu-system-x86_64)
fi
[ -n "${KVM:-}" ] && QEMU+=(-enable-kvm -cpu host)
# Newer distributions keep modules in /usr/lib/modules.
MODS="$TREE"
[ -d "$TREE/usr/lib/modules/$KVER" ] && MODS="$TREE/usr"
depmod -b "$MODS" "$KVER"

# Shared by both initrds: busybox and a console.
base() {
    printf '%s\n' "dir /bin 755" "dir /dev 755" "dir /proc 755" "dir /sys 755" "dir /mnt 755" "dir /lib 755" \
        "nod /dev/console 600 c 5 1" "nod /dev/null 666 c 1 3" "file /bin/busybox $BUSYBOX 755" "slink /bin/sh busybox"
}

mods() { # <dir> <module>...: them and what they need, in load order, as <dir>/NN.ko
    local dir="$1" i=0
    shift
    mkdir -p "$dir"
    for m in "$@"; do modprobe -S "$KVER" -d "$MODS" --show-depends "$m" 2>/dev/null || true; done |
        awk '$1 == "insmod" && !seen[$2]++' | while read -r _ ko _; do
        i=$((i + 1))
        case "$ko" in
        *.zst) zstd -q -d -c "$ko" > "$dir/$(printf %02d $i).ko" ;;
        *.xz) xz -d -c "$ko" > "$dir/$(printf %02d $i).ko" ;;
        *) cp "$ko" "$dir/$(printf %02d $i).ko" ;;
        esac
    done
}
# vfat and its iocharset are modules on most distribution kernels; dm-crypt finds its ciphers loaded, not by modprobe.
mods "$W/mods" virtio-gpu virtio_input vfat nls_iso8859-1 dm-crypt xts aesni-intel loop isofs

# Wi-Fi: mac80211_hwsim's wlan1 an access point with DHCP and HTTP; psboot joins it on wlan0 by /psboot/connection.json.
WIFI=()
if [ -n "${HOSTAP:-}" ]; then
    HOSTAP="$(realpath "$HOSTAP")"
    # mac80211 asks for its ciphers (CCMP, BIP) by name.
    mods "$W/wifi" mac80211_hwsim ccm cmac gcm
    ls "$W"/wifi/*.ko > /dev/null || { echo "HOSTAP: no mac80211_hwsim in $MODS"; exit 1; }
    mkdir -p "$W/srv/loader/entries"
    cp "$VMLINUZ" "$W/srv/vmlinuz"
    for v in 1 2; do
        printf '%s\n' "title Wi-Fi entry $v" "linux /vmlinuz" "initrd /final.img" "options console=$CON psboot-test=wifi-$v" \
            > "$W/srv/loader/entries/wifi-$v.conf"
        echo "loader/entries/wifi-$v.conf" >> "$W/srv/entries.txt"
    done
    printf '%s\n' interface=wlan1 driver=nl80211 ssid=psboot-test hw_mode=g channel=6 wpa=2 "wpa_key_mgmt=WPA-PSK SAE" \
        rsn_pairwise=CCMP ieee80211w=1 "wpa_passphrase=psboot wifi 42" > "$W/hostapd.conf"
    printf '%s\n' "start 10.9.0.10" "end 10.9.0.20" "interface wlan1" "lease_file /tmp/leases" \
        "boot_file http://10.9.0.1/entries.txt" > "$W/udhcpd.conf"
    echo '{"version": 2, "devices": [], "networks": [{"ssid": "psboot-test", "psk": "psboot wifi 42"}]}' > "$W/connection.json"
    WIFI=("dir /usr 755" "dir /usr/sbin 755" "dir /etc 755" "dir /etc/psboot 755" "dir /etc/psboot/features 755"
        "dir /tmp 755" "dir /lib/wifi 755" "file /usr/sbin/wpa_supplicant $HOSTAP/wpa_supplicant 755"
        "file /usr/sbin/hostapd $HOSTAP/hostapd 755" "file /etc/hostapd.conf $W/hostapd.conf 644"
        "file /etc/udhcpd.conf $W/udhcpd.conf 644" "dir /psboot 755" "file /psboot/connection.json $W/connection.json 600")
    for m in "$W"/wifi/*.ko; do WIFI+=("file /lib/wifi/${m##*/} $m 644"); done
fi

cat > "$W/init" <<'INIT'
#!/bin/sh
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
for m in /lib/*.ko; do insmod "$m"; done
if grep -q psboot-test.wifi /proc/cmdline; then
    for m in /lib/wifi/*.ko; do insmod "$m"; done
    ip link set lo up
    ip addr add 10.9.0.1/24 dev wlan1
    # Hidden, with a passphrase no disk knows: typed in the menu.
    if grep -q psboot-test.wifi=menu /proc/cmdline; then
        sed -i "s/^wpa_passphrase=.*/wpa_passphrase=psboot menu 42/" /etc/hostapd.conf
        echo ignore_broadcast_ssid=1 >> /etc/hostapd.conf
    fi
    hostapd -B /etc/hostapd.conf > /dev/null
    udhcpd /etc/udhcpd.conf
    httpd -p 10.9.0.1:80 -h /srv
    : > /etc/psboot/features/wifi
fi
for f in /psboot-test-more-*; do [ -e "$f" ] && echo "PSBOOT-QEMU-MORE ${f##*-}"; done
exec /bin/psboot
INIT

cat > "$W/final" <<'INIT'
#!/bin/sh
/bin/busybox mount -t proc proc /proc
# Kernel messages still on their way would split the line.
echo 1 > /proc/sys/kernel/printk
/bin/busybox sleep 1
for k in /etc/cryptsetup-keys.d/*.key; do
    [ -e "$k" ] && echo "PSBOOT-QEMU-KEY ${k##*/}=$(/bin/busybox cat "$k")"
done
[ -e /usr/lib/psboot/efivars ] &&
    echo "PSBOOT-QEMU-EFIVARS $(/bin/busybox grep ExecStart= /etc/systemd/system/psboot-efivars-setup.service)"
[ -e /psboot-test-extra ] && echo PSBOOT-QEMU-EXTRA
[ -e /.extra/credentials/psboot.cred ] && echo "PSBOOT-QEMU-CRED $(/bin/busybox cat /.extra/credentials/psboot.cred)"
for f in os-release tpm2-pcr-signature.json; do [ -e "/.extra/$f" ] && echo "PSBOOT-QEMU-STUB $f"; done
# What the stub and its drivers said, in the Boot Loader Interface's variables.
if [ -d /sys/firmware/efi ] || /bin/busybox mount -t sysfs sys /sys && [ -d /sys/firmware/efi ]; then
    /bin/busybox mount -t efivarfs efivarfs /sys/firmware/efi/efivars
    for v in StubProfile LoaderTpm2ActivePcrBanks LoaderKeyboardLayout PsbootTestDriver StubPcrKernelImage LoaderPcrSMBIOS \
        LoaderEntrySelected LoaderEntries LoaderTimeInitUSec LoaderTimeExecUSec; do
        f=/sys/firmware/efi/efivars/$v-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f
        [ -e "$f" ] && echo "PSBOOT-QEMU-VAR $v=$(/bin/busybox tail -c +5 "$f" | /bin/busybox tr -d '\0')"
    done
    for p in 11 12; do
        f=/sys/class/tpm/tpm0/pcr-sha256/$p
        [ -e "$f" ] && echo "PSBOOT-QEMU-PCR $p=$(/bin/busybox cat "$f")"
    done
fi
[ -e /sys/firmware/devicetree/base/model ] && echo "PSBOOT-QEMU-DT $(/bin/busybox tr -d '\0' < /sys/firmware/devicetree/base/model)"
echo "PSBOOT-QEMU-FINAL $(/bin/busybox cat /proc/cmdline)"
# poweroff -f does not wait for the serial port to send it.
/bin/busybox sleep 1
/bin/busybox poweroff -f
INIT
{
    base
    echo "file /init $W/final 755"
} | t cpio > "$W/final.img"

{
    base
    echo "file /init $W/init 755"
    echo "file /bin/psboot $PSBOOT 755"
    for m in "$W"/mods/*.ko; do echo "file /lib/${m##*/} $m 644"; done
    if [ -n "${PSBOOT_FILES:-}${PSBOOT_WINDOWS:-}" ]; then
        printf '%s\n' "dir /usr 755" "dir /usr/lib 755" "dir /usr/lib/psboot 755" "dir /usr/lib/psboot/plugins 755"
    fi
    [ -z "${PSBOOT_FILES:-}" ] || echo "file /usr/lib/psboot/plugins/files.so $(realpath "$PSBOOT_FILES") 644"
    [ -z "${PSBOOT_WINDOWS:-}" ] || echo "file /usr/lib/psboot/plugins/windows.so $(realpath "$PSBOOT_WINDOWS") 644"
    [ -z "${PSBOOT_WINPE:-}" ] || echo "file /usr/lib/psboot/winpe.exe $(realpath "$PSBOOT_WINPE") 644"
    if [ -n "${HOSTAP:-}" ]; then
        printf '%s\n' "${WIFI[@]}" "dir /srv 755" "dir /srv/loader 755" "dir /srv/loader/entries 755" \
            "file /srv/final.img $W/final.img 644"
        for f in vmlinuz entries.txt loader/entries/wifi-1.conf loader/entries/wifi-2.conf; do echo "file /srv/$f $W/srv/$f 644"; done
    fi
} | t cpio > "$W/psboot.img"

# The root: one BLS entry, kernel and initrd under /boot.
mkdir -p "$W/root/boot/loader/entries"
cp "$VMLINUZ" "$W/root/boot/vmlinuz"
cp "$W/final.img" "$W/root/boot/final.img"
cat > "$W/root/boot/loader/entries/test.conf" <<CONF
title psboot test entry
linux /boot/vmlinuz
initrd /boot/final.img
options console=$CON psboot-test=final
CONF
# arm64: an entry with its own DeviceTree, QEMU's with another model.
if [ "$ARCH" = aarch64 ]; then
    "${QEMU[@]}" -m 2048 -smp 2 -machine "dumpdtb=$W/root/boot/test.dtb" -display none 2> /dev/null
    perl -pi -e 's/linux,dummy-virt/psboot,entry-dt!/g' "$W/root/boot/test.dtb"
    printf '%s\n' "title DeviceTree entry" "linux /boot/vmlinuz" "initrd /boot/final.img" "devicetree /boot/test.dtb" \
        "options console=$CON psboot-test=dt" > "$W/root/boot/loader/entries/dt.conf"
fi
# Boot counting without EFI variables, by psboot.count=always.
printf '%s\n' "title counted" "linux /boot/vmlinuz" "initrd /boot/final.img" "options console=$CON psboot-test=counted" \
    > "$W/root/boot/loader/entries/old-counted+3.conf"
# Under Secure Boot: the same kernel unsigned, and signed with the test's own key; "old-" sorts them after test.conf.
if [ -n "${OVMF_SB:-}" ]; then
    openssl req -new -x509 -newkey rsa:2048 -nodes -days 7 -subj /CN=psboot-test \
        -keyout "$W/db.key" -out "$W/db.crt" 2> /dev/null
    cp "$VMLINUZ" "$W/root/boot/vmlinuz-unsigned"
    sbattach --remove "$W/root/boot/vmlinuz-unsigned" > /dev/null
    sbsign --key "$W/db.key" --cert "$W/db.crt" --output "$W/root/boot/vmlinuz-own" "$W/root/boot/vmlinuz-unsigned" 2> /dev/null
    for k in unsigned own; do
        printf '%s\n' "title $k kernel" "linux /boot/vmlinuz-$k" "initrd /boot/final.img" "options console=$CON psboot-test=$k" \
            > "$W/root/boot/loader/entries/old-$k.conf"
    done
fi
# psboot/ on a file system that is not psboot's own: none of it is read.
mkdir -p "$W/root/psboot/plugins" "$W/root/psboot/themes/old"
echo "file etc/psboot-test-old $W/final 644" | t cpio > "$W/root/psboot/plugins/old.psb"
cp "$HERE/../themes/classic/theme.toml" "$W/root/psboot/themes/old/"
echo psboot-test.old=1 > "$W/root/psboot/config"
# An ISO image as a distribution makes one: its GRUB loopback.cfg tells its initrd where the image is; two initrds.
if [ -n "${PSBOOT_FILES:-}" ]; then
    mkdir -p "$W/iso/boot/grub" "$W/iso/casper" "$W/root/isos"
    cp "$VMLINUZ" "$W/iso/casper/vmlinuz"
    cp "$W/final.img" "$W/iso/casper/initrd"
    echo "file /psboot-test-extra $W/final 644" | t cpio > "$W/iso/casper/extra"
    printf '%s\n' 'menuentry "Try psboot test" --class ubuntu {' \
        "    linux /casper/vmlinuz console=$CON psboot-test=iso iso-scan/filename=\${iso_path} --- quiet" \
        '    initrd /casper/initrd /casper/extra' '}' > "$W/iso/boot/grub/loopback.cfg"
    xorriso -as mkisofs -quiet -R -V PSBOOT_TEST -o "$W/root/isos/test.iso" "$W/iso"
    # One written to a disk (dd): its grub.cfg, nothing about where an image is.
    rm "$W/iso/boot/grub/loopback.cfg" "$W/iso/casper/extra"
    printf '%s\n' 'menuentry "Live from disk" {' "    linux /casper/vmlinuz console=$CON psboot-test=written boot=casper" \
        '    initrd /casper/initrd' '}' > "$W/iso/boot/grub/grub.cfg"
    xorriso -as mkisofs -quiet -R -V PSBOOT_DD -o "$W/written.iso" "$W/iso"
fi
truncate -s 128M "$W/root.img"
mkfs.ext4 -q -L kroot -d "$W/root" "$W/root.img"

test_uki() { # <out> <psboot-test value> [<ukify arguments>]: the entries' kernel and initrd as a UKI
    ukify build --efi-arch $EFI --linux "$PE" --initrd "$W/final.img" --cmdline "console=$CON psboot-test=$2" "${@:3}" \
        --output "$1" > /dev/null
}

fat_disk() { # <image> <MiB> <label> [<type>]: one FAT partition at 1 MiB (TABLE=dos: on an MBR disk)
    local n=$(($2 * 2048))
    rm -f "$1"
    truncate -s $(($2 + 2))M "$1"
    printf 'label: %s\nstart=2048, size=%s, type=%s\n' "${TABLE:-gpt}" $n "${4:-uefi}" | sfdisk -q "$1"
    mformat -i "$1@@1M" -T $n -v "$3" ::
}

# The ESP as bootc's composefs backend fills it for systemd-boot: a type 1 entry naming a UKI, and a type 2 UKI.
uki() { # <out> <name> <version> <psboot-test value> [<ukify's arguments>]
    printf '%s\n' ID=psboottest "PRETTY_NAME=\"$2\"" "VERSION_ID=$3" > "$W/osrel"
    test_uki "$1" "$4" --os-release "@$W/osrel" "${@:5}"
}
addon() { # <out> <psboot-test.addon value> [<ukify's arguments>]: a systemd-stub addon with that kernel argument
    ukify build --stub "/usr/lib/systemd/boot/efi/addon$EFI.efi.stub" --cmdline "psboot-test.addon=$2" "${@:3}" --output "$1" > /dev/null
}
uki "$W/entry.efi" "psboot UKI entry" 1 uki-entry
# With a signature of its PCRs, which systemd-stub hands the system in /.extra (no key made this one).
echo '{}' > "$W/pcrsig"
uki "$W/type2.efi" "psboot UKI type 2" 2 uki-type2 --section ".pcrsig:@$W/pcrsig"
cat > "$W/bootc.conf" <<CONF
uki /EFI/bootc/entry.efi
sort-key bootc-psboottest-0
version 1
CONF
truncate -s 256M "$W/esp.img"
mkfs.vfat -n KESP "$W/esp.img" > /dev/null
mmd -i "$W/esp.img" ::/EFI ::/EFI/Linux ::/EFI/bootc ::/loader ::/loader/entries
mcopy -i "$W/esp.img" "$W/entry.efi" ::/EFI/bootc/entry.efi
mcopy -i "$W/esp.img" "$W/type2.efi" ::/EFI/Linux/test.efi
# A credential beside it, which psboot hands over in /.extra as systemd-stub does, and an addon.
echo beside > "$W/psboot.cred"
addon "$W/beside.addon.efi" beside
mmd -i "$W/esp.img" ::/EFI/Linux/test.efi.extra.d
mcopy -i "$W/esp.img" "$W/psboot.cred" "$W/beside.addon.efi" ::/EFI/Linux/test.efi.extra.d/
mcopy -i "$W/esp.img" "$W/bootc.conf" ::/loader/entries/bootc_psboottest-1-0.conf
# Plugins: one to unpack, one for another kernel to leave out (the runs name the ESP psboot's own with psboot.dir=).
printf '%s\n' "dir etc 755" "dir etc/psboot 755" "dir etc/psboot/features 755" \
    "file etc/psboot/features/qemu $W/osrel 644" | t cpio | zstd -q > "$W/test.psb"
echo "file lib/modules/0.0-other/x.ko $W/osrel 644" | t cpio > "$W/other.psb"
mmd -i "$W/esp.img" ::/psboot ::/psboot/plugins ::/psboot/themes ::/psboot/themes/classic
mcopy -i "$W/esp.img" "$W/test.psb" "$W/other.psb" ::/psboot/plugins/
# Under Secure Boot, one with a program loads signed with a key in db or the MOK list, and not unsigned.
if [ -n "${OVMF_SB:-}" ]; then
    for k in signed unsigned; do
        printf '%s\n' "dir usr 755" "dir usr/sbin 755" "file usr/sbin/psboot-test-$k $W/osrel 755" | t cpio > "$W/$k.psb"
    done
    b sign "$W/db.key" "$W/signed.psb" > /dev/null
    # And a UKI boots signed with such a key, not once its command line is changed. Their entries sort last.
    ukify build --efi-arch $EFI --linux "$W/root/boot/vmlinuz-own" --initrd "$W/final.img" --cmdline "console=$CON psboot-test=uki-own" \
        --secureboot-private-key "$W/db.key" --secureboot-certificate "$W/db.crt" --output "$W/own.efi" > /dev/null
    LC_ALL=C sed "s/psboot-test=uki-own/psboot-test=uki-bad/" "$W/own.efi" > "$W/bad.efi"
    for k in own bad; do
        echo "uki /EFI/bootc/$k.efi" > "$W/uki-$k.conf"
        mcopy -i "$W/esp.img" "$W/$k.efi" ::/EFI/bootc/
    done
    # Of the addons beside the signed one, only the one signed with such a key adds to its command line.
    addon "$W/signed.addon.efi" signed --secureboot-private-key "$W/db.key" --secureboot-certificate "$W/db.crt"
    addon "$W/unsigned.addon.efi" unsigned
    mmd -i "$W/esp.img" ::/EFI/bootc/own.efi.extra.d
    mcopy -i "$W/esp.img" "$W/signed.addon.efi" "$W/unsigned.addon.efi" ::/EFI/bootc/own.efi.extra.d/
    # The signed one's entry counts its boots.
    mcopy -i "$W/esp.img" "$W/uki-own.conf" "::/loader/entries/uki-own+3.conf"
    mcopy -i "$W/esp.img" "$W/uki-bad.conf" ::/loader/entries/
fi
mcopy -i "$W/esp.img" "$HERE/../themes/classic/theme.toml" ::/psboot/themes/classic/

# LVM in LUKS2 on a GPT disk: a root LV of two segments with another LV between them.
PASS="psboot test 42"
if [ -n "${CRYPT:-}" ]; then
    SUDO=
    [ "$(id -u)" = 0 ] || SUDO=sudo
    vg="psbootvg$$"
    mkdir -p "$W/croot/boot/loader/entries"
    cp "$VMLINUZ" "$W/final.img" "$W/croot/boot/"
    truncate -s 192M "$W/crypt.img"
    printf 'label: gpt\nstart=2048, type=%s\n' $LINUX_TYPE | sfdisk -q "$W/crypt.img"
    # The partition, by its offset: containers may have no partition nodes.
    loop="$($SUDO losetup -f --show -o $((2048 * 512)) "$W/crypt.img")"
    printf %s "$PASS" | $SUDO cryptsetup luksFormat -q --type luks2 --pbkdf argon2id --pbkdf-memory 65536 \
        --iter-time 200 --label kcrypt --key-file - "$loop"
    uuid="$($SUDO cryptsetup luksUUID "$loop")"
    printf '%s\n' "title psboot encrypted entry" "linux /boot/${VMLINUZ##*/}" "initrd /boot/final.img" \
        "options console=$CON psboot-test=crypt rd.luks.uuid=$uuid" > "$W/croot/boot/loader/entries/crypt.conf"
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

# psboot's UKI as the default boot file on an ESP partition, a plugin in its psboot/; SB=1: signed, and two plugins.
uefi_disk() { # <kernel arguments>
    local sign=() esp="$W/boot.img@@1M"
    [ -z "${SB:-}" ] || [ "$SB" = setup ] || sign=(--secureboot-private-key "$W/db.key" --secureboot-certificate "$W/db.crt")
    ukify build --efi-arch $EFI ${STUB:+--stub "$STUB"} --linux "$PE" --initrd "$W/psboot.img" --cmdline "$1" "${sign[@]}" --output "$W/psboot.efi" > /dev/null
    [ -z "${STUB:-}" ] || grep -qa "#### LoaderInfo: psboot-stub [0-9.]* ####" "$W/psboot.efi" ||
        { echo "uefi: no version for bootctl in psboot.efi"; exit 1; }
    fat_disk "$W/boot.img" 160 PSBOOT
    mmd -i "$esp" ::/EFI ::/EFI/BOOT ::/psboot ::/psboot/plugins
    mcopy -i "$esp" "$W/test.psb" ::/psboot/plugins/boot.psb
    [ -z "${SB:-}" ] || mcopy -i "$esp" "$W/signed.psb" "$W/unsigned.psb" ::/psboot/plugins/
    if [ -n "${STUB:-}" ]; then
        addon "$W/a.addon.efi" signed "${sign[@]}"
        addon "$W/b.addon.efi" unsigned
        mmd -i "$esp" ::/loader ::/loader/addons
        mcopy -i "$esp" "$W/a.addon.efi" "$W/b.addon.efi" ::/loader/addons/
    fi
    # CONSOLE_MODE: loader.conf's console-mode, which the stub sets before the kernel starts.
    if [ -n "${STUB:-}" ] && [ -n "${CONSOLE_MODE:-}" ]; then
        echo "console-mode $CONSOLE_MODE" > "$W/loader.conf"
        mcopy -i "$esp" "$W/loader.conf" ::/loader/loader.conf
    fi
    # EFI_SHELL=1: a file by the EFI shell's name at the top, which is all systemd-boot asks of one.
    [ -z "${EFI_SHELL:-}" ] || mcopy -i "$esp" "$W/test.psb" "::/shell$EFI.efi"
    # A drop-in driver, which the stub starts as the boot loader.
    if [ -n "${DRIVER:-}" ]; then
        mmd -i "$esp" ::/EFI/systemd ::/EFI/systemd/drivers
        mcopy -i "$esp" "$DRIVER" "::/EFI/systemd/drivers/test$EFI.efi"
    fi
    if [ "${SB:-}" = shim ]; then
        # Microsoft's keys start the distribution's shim, which starts psboot by the test's key in its MOK list.
        mcopy -i "$esp" "$SHIM" ::/EFI/BOOT/BOOTX64.EFI
        mcopy -i "$esp" "$W/psboot.efi" ::/EFI/BOOT/grubx64.efi
        virt-fw-vars -i "${OVMF%/*}/OVMF_VARS_4M.ms.fd" -o "$W/vars.fd" --add-mok $KEY_OWNER "$W/db.crt" > /dev/null 2>&1
        return
    fi
    mcopy -i "$esp" "$W/psboot.efi" "::/EFI/BOOT/$BOOTEFI"
    if [ -n "${SB:-}" ] && [ "$SB" != setup ]; then
        virt-fw-vars -i "$(vars_in)" -o "$W/vars.fd" --set-pk $KEY_OWNER "$W/db.crt" --add-kek $KEY_OWNER "$W/db.crt" \
            --add-db $KEY_OWNER "$W/db.crt" --sb > /dev/null 2>&1
    else
        vars
    fi
}

vars_in() {
    echo "${OVMF_VARS:-$(first "${OVMF%/*}"/OVMF_VARS_4M.fd "${OVMF%/*}"/AAVMF_VARS.fd)}"
}

vars() {
    cp "$(vars_in)" "$W/vars.fd"
    # BOOT_VARS=<virt-fw-vars' JSON>: with those.
    [ -z "${BOOT_VARS:-}" ] || virt-fw-vars -i "$(vars_in)" -o "$W/vars.fd" --set-json "$BOOT_VARS" > /dev/null 2>&1
}

# Windows as the windows plugin finds it: an ESP with EFI/Microsoft/Boot/bootmgfw.efi, here a UKI of the test's, and
# win.json, the boot option Windows makes for it in the firmware's variables (outside BootOrder, where OVMF leaves it be).
win_disk() {
    local esp="$W/win.img@@1M" guid=a1a1a1a1-b2b2-c3c3-d4d4-e5e5e5e5e5e5 file path
    utf16() { printf '%s\0' "$1" | iconv -t UTF-16LE | od -An -v -tx1 | tr -d ' \n'; }
    test_uki "$W/bootmgfw.efi" windows
    fat_disk "$W/win.img" 64 WIN
    mmd -i "$esp" ::/EFI ::/EFI/Microsoft ::/EFI/Microsoft/Boot
    mcopy -i "$esp" "$W/bootmgfw.efi" ::/EFI/Microsoft/Boot/bootmgfw.efi
    sfdisk -q --part-uuid "$W/win.img" 1 $guid
    # A hard drive node (partition 1 at 2048, of 64 MiB, by its GUID), the file's, the end.
    file="$(utf16 '\EFI\Microsoft\Boot\bootmgfw.efi')"
    path="04012a000100000000080000000000000000020000000000${guid//-/}0202"
    path+="0404$(printf '%02x00' $((${#file} / 2 + 4)))${file}7fff0400"
    printf '{"version":2,"variables":[{"name":"Boot0077","guid":"8be4df61-93ca-11d2-aa0d-00e098032b8c","attr":7,"data":"%s"}]}\n' \
        "01000000$(printf '%02x00' $((${#path} / 2)))$(utf16 'Windows Boot Manager')$path" > "$W/win.json"
}

# An EFI image psboot cannot boot itself in isos/ on FAT: its EFI/BOOT loader, and El Torito's that is not to start.
efi_iso_disk() {
    local esp="$W/isodisk.img@@1M" e
    rm -rf "$W/efiiso" "$W/eltorito.img"
    mkdir -p "$W/efiiso/EFI/BOOT"
    for e in chain eltorito; do test_uki "$W/$e.efi" $e; done
    mv "$W/chain.efi" "$W/efiiso/EFI/BOOT/$BOOTEFI"
    mformat -i "$W/eltorito.img" -C -T $(($(stat -c %s "$W/eltorito.efi") / 512 + 2048)) ::
    mmd -i "$W/eltorito.img" ::/EFI ::/EFI/BOOT
    mcopy -i "$W/eltorito.img" "$W/eltorito.efi" "::/EFI/BOOT/$BOOTEFI"
    cp "$W/eltorito.img" "$W/efiiso/efiboot.img"
    xorriso -as mkisofs -quiet -R -V PSBOOT_EFI -e efiboot.img -no-emul-boot -o "$W/win.iso" "$W/efiiso"
    fat_disk "$W/isodisk.img" 158 ISOS $MS_DATA_TYPE
    mmd -i "$esp" ::/isos
    mcopy -i "$esp" "$W/win.iso" ::/isos/win.iso
}

# Windows' installer ISO in isos/ on FAT: boot.wim (LZX), install.wim, boot.sdi; its boot manager a UKI of the test's.
setup_iso_disk() {
    local esp="$W/setupdisk.img@@1M"
    rm -rf "$W/setupiso" "$W/winpe"
    mkdir -p "$W/setupiso/EFI/BOOT" "$W/setupiso/sources" "$W/setupiso/boot" "$W/winpe/Windows/System32"
    test_uki "$W/setupiso/EFI/BOOT/$BOOTEFI" setup
    head -c 200000 "$PE" > "$W/winpe/Windows/System32/winpeshl.exe"
    seq 1 20000 > "$W/winpe/Windows/System32/setup.txt"
    wimlib-imagex capture "$W/winpe" "$W/setupiso/sources/boot.wim" "Windows Setup" --compress=LZX --boot > /dev/null
    head -c 1048576 /dev/urandom > "$W/setupiso/sources/install.wim"
    head -c 3170304 /dev/zero > "$W/setupiso/boot/boot.sdi"
    xorriso -as mkisofs -quiet -R -V PSBOOT_SETUP -o "$W/setup.iso" "$W/setupiso"
    fat_disk "$W/setupdisk.img" 94 SETUP $MS_DATA_TYPE
    mmd -i "$esp" ::/isos
    mcopy -i "$esp" "$W/setup.iso" ::/isos/setup.iso
}

# psboot on a FAT partition of an MBR disk, started by SYSLINUX.
bios_disk() { # <kernel arguments>
    rm -f "$W/fat.img" "$W/boot.img"
    truncate -s 127M "$W/fat.img"
    mkfs.vfat -n PSBOOT -h 2048 "$W/fat.img" > /dev/null
    syslinux --install "$W/fat.img"
    printf '%s\n' "DEFAULT psboot" "LABEL psboot" "  LINUX /vmlinuz" "  INITRD /psboot.img" "  APPEND $1" > "$W/syslinux.cfg"
    mcopy -i "$W/fat.img" "$VMLINUZ" ::/vmlinuz
    mcopy -i "$W/fat.img" "$W/psboot.img" "$W/syslinux.cfg" ::/
    truncate -s 128M "$W/boot.img"
    printf 'label: dos\nstart=2048, type=c, bootable\n' | sfdisk -q "$W/boot.img"
    dd if="$W/fat.img" of="$W/boot.img" bs=512 seek=2048 conv=notrunc status=none
    dd if="$SYSLINUX/mbr/mbr.bin" of="$W/boot.img" bs=440 count=1 conv=notrunc status=none
}

# A PC's disk: a btrfs root partition, its entries and plugins in subvolume root (Fedora's layout).
pc_disk() {
    local P="$W/pc/root"
    mkdir -p "$P/boot/loader/entries" "$P/psboot/plugins"
    cp "$PSBOOT_OUT/psboot-$ARCH-bt.psb" "$PSBOOT_OUT/psboot-$ARCH-net.psb" "$P/psboot/plugins/"
    [ ! -e "$PSBOOT_OUT/psboot-$ARCH-bootc.psb" ] || cp "$PSBOOT_OUT/psboot-$ARCH-bootc.psb" "$P/psboot/plugins/"
    # With the https plugin, a certificate of the test's own for its server.
    if [ -e "$PSBOOT_OUT/psboot-$ARCH-https.psb" ]; then
        cp "$PSBOOT_OUT/psboot-$ARCH-https.psb" "$P/psboot/plugins/"
        openssl req -x509 -newkey rsa:2048 -nodes -days 7 -subj /CN=psboot-test-ca -keyout "$W/ca.key" -out "$W/ca.crt" 2> /dev/null
        openssl req -newkey rsa:2048 -nodes -subj /CN=psboot-test -keyout "$W/https.key" 2> /dev/null |
            openssl x509 -req -CA "$W/ca.crt" -CAkey "$W/ca.key" -days 7 -out "$W/https.crt" \
                -extfile <(printf 'subjectAltName=IP:10.0.2.2\nextendedKeyUsage=serverAuth\n') 2> /dev/null
        printf '%s\n' "dir etc 755" "dir etc/psboot 755" "dir etc/psboot/certs 755" "file etc/psboot/certs/test.pem $W/ca.crt 644" |
            t cpio > "$P/psboot/plugins/certs.psb"
    fi
    cp "$VMLINUZ" "$P/boot/vmlinuz"
    cp "$W/final.img" "$P/boot/final.img"
    for v in 1 2; do
        printf '%s\n' "title psboot PC entry $v" "version $v" "linux /boot/vmlinuz" "initrd /boot/final.img" \
            "options console=$CON psboot-test=pc-$v" > "$P/boot/loader/entries/pc-$v.conf"
    done
    # No timeout: the run without psboot.menu= (board-locked) has systemd-boot's hidden menu.
    printf '%s\n' "beep yes" > "$P/boot/loader/loader.conf"
    truncate -s 200M "$W/pcroot.img"
    mkfs.btrfs -q -L pcroot --rootdir "$W/pc" --subvol root "$W/pcroot.img"
    truncate -s 256M "$W/pc.img"
    printf 'label: gpt\nstart=2048, size=409600, type=%s\n' "$ROOT_TYPE" | sfdisk -q "$W/pc.img"
    dd if="$W/pcroot.img" of="$W/pc.img" bs=512 seek=2048 conv=notrunc status=none
}

# An OCI image as files at <dir>/v2/test/: a gzip layer with kernel and busybox, a zstd one with whiteouts and kargs.d.
registry() { # <dir>
    local r="$1/v2/test" i="$W/image" a=amd64 l=() d m
    [ "$ARCH" = aarch64 ] && a=arm64
    mkdir -p "$r/manifests" "$r/blobs" "$i/1/bin" "$i/1/etc/opaque" "$i/1/usr/lib/modules/$KVER" "$i/2/sbin" \
        "$i/2/etc/opaque" "$i/2/usr/lib/bootc/kargs.d"
    cp "$BUSYBOX" "$i/1/bin/busybox"
    ln -s busybox "$i/1/bin/sh"
    cp "$VMLINUZ" "$i/1/usr/lib/modules/$KVER/vmlinuz"
    cp "$MODS/lib/modules/$KVER/modules.dep" "$i/1/usr/lib/modules/$KVER/"
    for m in loop squashfs overlay; do modprobe -S "$KVER" -d "$MODS" --show-depends "$m" 2>/dev/null || true; done |
        awk '$1 == "insmod" {print $2}' | while read -r m; do
        d="$i/1/usr/lib/modules/$KVER/${m#*/lib/modules/"$KVER"/}"
        mkdir -p "${d%/*}"
        cp "$m" "$d"
    done
    touch "$i/1/etc/gone" "$i/1/etc/opaque/old" "$i/2/etc/.wh.gone" "$i/2/etc/opaque/.wh..wh..opq" "$i/2/etc/opaque/new"
    mkdir -p "$i/1/etc/skel"
    echo root:x:0:0::/root:/bin/sh > "$i/1/etc/passwd"
    printf '%s\n' root:x:0: wheel:x:10: > "$i/1/etc/group"
    echo 'root:!::0:99999:7:::' > "$i/1/etc/shadow"
    touch "$i/1/etc/skel/.profile"
    echo 'kargs = ["psboot-test=bootc"]' > "$i/2/usr/lib/bootc/kargs.d/10-test.toml"
    cat > "$i/2/sbin/init" <<'INIT'
#!/bin/sh
echo 1 > /proc/sys/kernel/printk
w=
[ -e /etc/gone ] || w=$w-gone
[ -e /etc/opaque/old ] || w=$w-opaque
[ -e /etc/opaque/new ] && w=$w-new
touch /written && w=$w-rw
grep -q "^psboot:x:1000:1000::/home/psboot:/bin/sh$" /etc/passwd && grep -q "^wheel:x:10:psboot$" /etc/group &&
    grep -q '^psboot:\$6\$' /etc/shadow && [ "$(stat -c %u /home/psboot/.profile)" = 1000 ] && w=$w-user
echo "PSBOOT-QEMU-BOOTC $(grep " / " /proc/mounts | cut -d" " -f3) $w $(cat /proc/cmdline)"
sleep 1
poweroff -f
INIT
    chmod 755 "$i/2/sbin/init"
    tar -C "$i/1" --owner=0 --group=0 --format=gnu -cf - . | gzip -n > "$W/layer1"
    tar -C "$i/2" --owner=0 --group=0 --format=pax -cf - . | zstd -q > "$W/layer2"
    blob() { # <file> <media type>: its descriptor
        local d
        d="sha256:$(sha256sum "$1" | cut -d" " -f1)"
        cp "$1" "$r/blobs/$d"
        printf '{"mediaType": "%s", "digest": "%s", "size": %s%s}' "$2" "$d" "$(stat -c %s "$1")" "${3:-}"
    }
    l+=("$(blob "$W/layer1" application/vnd.oci.image.layer.v1.tar+gzip)")
    l+=("$(blob "$W/layer2" application/vnd.oci.image.layer.v1.tar+zstd)")
    echo "{\"architecture\": \"$a\", \"os\": \"linux\"}" > "$W/config"
    d="$(blob "$W/config" application/vnd.oci.image.config.v1+json)"
    m=application/vnd.oci.image.manifest.v1+json
    echo "{\"schemaVersion\": 2, \"mediaType\": \"$m\", \"config\": $d, \"layers\": [${l[0]}, ${l[1]}]}" > "$W/manifest"
    d="$(blob "$W/manifest" "$m" ", \"platform\": {\"architecture\": \"$a\", \"os\": \"linux\"}")"
    mv "$r/blobs/$(echo "$d" | grep -o "sha256:[0-9a-f]*")" "$r/manifests/"
    echo "{\"schemaVersion\": 2, \"mediaType\": \"application/vnd.oci.image.index.v1+json\", \"manifests\": [$d]}" \
        > "$r/manifests/latest"
}

# A BIOS PC's disk: the MBR starts the shim in the BIOS boot partition, whose U-Boot boots the ESP's psboot.efi.
bios_pc_disk() { # <kernel arguments>
    rm -f "$W/pcesp.img" "$W/biospc.img"
    truncate -s 64M "$W/pcesp.img"
    mkfs.vfat -n PCESP "$W/pcesp.img" > /dev/null
    if [ -e "$PSBOOT_OUT/psboot-$ARCH.zip" ] || skipped "bios-pc: from the release's archive" "no psboot-$ARCH.zip in PSBOOT_OUT"; then
        # As the release says: the archive (build/esp.sh) unpacked at the ESP's top.
        rm -rf "$W/zip"
        unzip -q "$PSBOOT_OUT/psboot-$ARCH.zip" -d "$W/zip"
        cmp "$W/zip/EFI/BOOT/$BOOTEFI" "$PSBOOT_OUT/psboot-$ARCH.efi"
        mcopy -s -i "$W/pcesp.img" "$W/zip"/* ::/
    else
        mmd -i "$W/pcesp.img" ::/EFI ::/EFI/BOOT
        mcopy -i "$W/pcesp.img" "$PSBOOT_OUT/psboot-$ARCH.efi" "::/EFI/BOOT/$BOOTEFI"
    fi
    truncate -s 336M "$W/biospc.img"
    printf 'label: gpt\nstart=2048, size=4096, type=%s\nstart=6144, size=131072, type=uefi\nstart=137216, size=409600, type=%s\n' \
        $BIOS_BOOT_TYPE "$ROOT_TYPE" | sfdisk -q "$W/biospc.img"
    dd if="$W/pcesp.img" of="$W/biospc.img" bs=512 seek=6144 conv=notrunc status=none
    dd if="$W/pcroot.img" of="$W/biospc.img" bs=512 seek=137216 conv=notrunc status=none
    b bios "$W/biospc.img" "$UBOOT_SHIM" "$1"
}

# psbootctl as the UKI's shell script puts it in place: here, then in Linux under UEFI (psboot's kernel and minimal
# initramfs, another /init), where it installs psboot on an ESP with a boot entry, which the firmware then boots.
psbootctl_runs() {
    local d="$W/ctl" n=0
    rm -rf "$d" && mkdir -p "$d"
    PSBOOTCTL_DIR="$d/bin" sh "$PSBOOT_OUT/psboot-$ARCH.efi" --help > /dev/null
    cmp "$d/bin/psbootctl" "$PSBOOT_OUT/psbootctl-$ARCH" || { echo "psbootctl: not the UKI's"; exit 1; }
    truncate -s 64M "$d/disk.img" && truncate -s 32M "$d/esp.img"
    printf 'label: gpt\nstart=2048, size=65536, type=uefi\n' | sfdisk -q "$d/disk.img"
    mkfs.vfat "$d/esp.img" > /dev/null && mmd -i "$d/esp.img" ::/EFI
    dd if="$d/esp.img" of="$d/disk.img" bs=512 seek=2048 conv=notrunc status=none
    cat > "$d/init" <<'EOF'
#!/bin/busybox sh
/bin/busybox --install -s /bin
mount -t proc proc /proc && mount -t sysfs sys /sys && mount -t devtmpfs dev /dev
for m in virtio_pci virtio_blk vfat nls_cp437 nls_iso8859_1 efivarfs; do modprobe $m 2> /dev/null; done
mount -t efivarfs efivarfs /sys/firmware/efi/efivars
mkdir /efi && mount -t vfat /dev/vda1 /efi && sh /psboot.efi install && /usr/local/bin/psbootctl status && echo PSBOOTCTL-INSTALLED
umount /efi
poweroff -f
EOF
    printf '%s\n' "file init $d/init 755" "file psboot.efi $PSBOOT_OUT/psboot-$ARCH.efi 644" | t cpio > "$d/ctl.cpio"
    # The kernel takes a cpio after a compressed one only at a multiple of 4.
    cp "$PSBOOT_OUT/$MINIMAL.initrd" "$d/initrd" && truncate -s %4 "$d/initrd" && cat "$d/ctl.cpio" >> "$d/initrd"
    vars
    local fw=(-drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF" -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd")
    timeout 300 "${QEMU[@]}" -m 2048 -smp 2 -no-reboot -display none -drive "file=$d/disk.img,format=raw,if=virtio" "${fw[@]}" \
        -kernel "$PSBOOT_OUT/psboot-$ARCH.linux" -initrd "$d/initrd" -append "console=$CON" -serial "file:$OUT/psbootctl.log" || :
    grep -aq PSBOOTCTL-INSTALLED "$OUT/psbootctl.log" || { echo "psbootctl: not installed"; tail -30 "$OUT/psbootctl.log"; exit 1; }
    grep -aE "^(Boot[0-9A-F]{4}|  /efi)" "$OUT/psbootctl.log" | tr -d '\r'
    "${QEMU[@]}" -m 2048 -smp 2 -display none -drive "file=$d/disk.img,format=raw,if=virtio" "${fw[@]}" \
        -serial "file:$OUT/psbootctl-boot.log" -pidfile "$d/pid" -daemonize
    until grep -aq 'starting Boot[0-9A-F]* "psboot" from HD(1,GPT,' "$OUT/psbootctl-boot.log"; do
        [ $((n += 1)) -lt 60 ] || { kill "$(cat "$d/pid")"; echo "psbootctl: the firmware did not start it"; grep -a BdsDxe "$OUT/psbootctl-boot.log"; exit 1; }
        sleep 1
    done
    kill "$(cat "$d/pid")"
    echo "psbootctl: $(grep -ao 'starting Boot[0-9A-F]* "psboot" from [^ ]*' "$OUT/psbootctl-boot.log" | head -1)"
}

run() { # <name> <what the serial log must show at the end> <extra kernel arguments>; FW=uefi|bios: from a disk, FW=pc|board: PSBOOT_OUT; WIN=<disk>: that one only, EXTRA=<disk>: that one too; both restart; MENU=: no psboot.menu=6
    local name="$1" want="$2" args="$3" ok=0 ui=fb n=0 boot keys="${KEYS:-}" gpu=(-device "$GPU") serial=(-serial "file:$W/serial")
    # printk.time=1: psboot's kernel has no timestamps, and said() knows the kernel's lines by theirs.
    local cmdline="${PROFILE:-}console=$CON panic=-1 printk.time=1 ${MENU-psboot.menu=6} $args"
    local disks=(-drive "file=$W/root.img,format=raw,if=virtio" -drive "file=$W/esp.img,format=raw,if=virtio"
        ${BOOTC_DISK:+-drive "file=$BOOTC_DISK,format=raw,if=virtio,snapshot=${SNAPSHOT:-on}"}
        ${CRYPT:+-drive "file=$W/crypt.img,format=raw,if=virtio,snapshot=on"}
        ${WRITTEN:+-drive "file=$WRITTEN,format=raw,if=virtio,readonly=on"})
    local reboot=(-no-reboot)
    [ -z "${WIN:-}" ] || { disks=(-drive "file=$WIN,format=raw,if=virtio"); reboot=(); }
    [ -z "${EXTRA:-}" ] || { disks+=(-drive "file=$EXTRA,format=raw,if=virtio,readonly=on"); reboot=(); }
    [[ "$args" == *psboot.ui=kms* ]] && ui=kms
    rm -f "$W/serial" "$W/qmp" "$W/console"
    if [[ "${FW:-}" = pc || "${FW:-}" = board ]]; then
        disks=(-drive "file=$W/pc.img,format=raw,if=none,id=pc" -device "nvme,drive=pc,serial=psboot")
    fi
    if [ "${FW:-}" = pc ]; then
        vars
        boot=(-kernel "$PSBOOT_OUT/psboot-$ARCH.efi" -append "$cmdline"
            -drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF" -drive "if=pflash,format=raw,unit=1,file=$W/vars.fd")
        # No PS/2 keyboard: the keys go to the USB one. AAVMF's virtio-gpu has no framebuffer for the OS; ramfb has.
        if [ "$ARCH" = aarch64 ]; then gpu=(-device ramfb); else disks+=(-machine i8042=off); fi
        disks+=(-device qemu-xhci -device usb-kbd)
        keys=d,right,ret
    elif [ "${FW:-}" = bios-pc ]; then
        bios_pc_disk "$cmdline"
        disks=(-drive "file=$W/biospc.img,format=raw,if=none,id=pc" -device "nvme,drive=pc,serial=psboot")
        boot=()
    elif [ "${FW:-}" = board ]; then
        boot=(-kernel "$PSBOOT_OUT/psboot-$ARCH.linux" -initrd "$PSBOOT_OUT/$MINIMAL.initrd" -append "$cmdline")
        gpu=() ui=serial
        serial=(-chardev "socket,id=con,path=$W/console,server=on,wait=off,logfile=$W/serial" -serial chardev:con)
    elif [ -n "${FW:-}" ]; then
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
        boot=(-kernel "$KERNEL" -initrd "${INITRD:-$W/psboot.img}" -append "$cmdline")
    fi
    # NET=<URL>: a NIC whose DHCP server gives that as the boot file; the wifi run has no NIC.
    [ -z "${NET:-}" ] || disks+=(-nic "user,model=virtio-net-pci,bootfile=$NET${TFTP:+,tftp=$TFTP}")
    [[ "$args" != *psboot-test.wifi* ]] || disks+=(-nic none)
    # TPM=1: a TPM 2.0 (swtpm), cleared each run.
    if [ -n "${TPM:-}" ]; then
        rm -rf "$W/tpm" && mkdir "$W/tpm"
        swtpm socket --tpm2 --tpmstate "dir=$W/tpm" --ctrl "type=unixio,path=$W/tpm/sock" --terminate --daemon
        disks+=(-chardev "socket,id=tpm,path=$W/tpm/sock" -tpmdev emulator,id=tpm,chardev=tpm -device tpm-tis,tpmdev=tpm)
    fi
    "${QEMU[@]}" -m 2048 -smp 2 "${reboot[@]}" -display none "${gpu[@]}" -device virtio-tablet-pci "${disks[@]}" "${boot[@]}" \
        ${SMBIOS:+-smbios "$SMBIOS"} "${serial[@]}" -qmp "unix:$W/qmp,server,nowait" -pidfile "$W/pid" -daemonize
    # An entry given on the command line skips the menu.
    if [[ "$args" == *psboot.entry=* ]]; then
        # LOGO=1: the screen psboot leaves to the entry's kernel.
        [ -z "${LOGO:-}" ] || t qemu-logo "$W/qmp" "$W/serial" "$OUT/$name" || ok=$?
    elif [ "$ui" = serial ]; then
        local sk
        IFS='|' read -ra sk <<<"${SERIAL_KEYS:-\x1b[B\r}"
        t serial-keys "$W/console" "${sk[@]}" || { ok=$?; kill "$(cat "$W/pid")"; }
    else
        TYPE="${TYPE:-}" POINT="${POINT:-}" STEPS="${STEPS:-}" t qemu-shots "$W/qmp" "$W/serial" "$OUT/$name" $keys || ok=$?
    fi
    while kill -0 "$(cat "$W/pid" 2>/dev/null)" 2>/dev/null; do
        [ $((n += 1)) -lt 300 ] || { kill "$(cat "$W/pid")"; ok=timeout; }
        sleep 1
    done
    cp "$W/serial" "$OUT/$name.log"
    [ $ok = 0 ] || { echo "$name: $ok"; grep -a "psboot: " "$W/serial" | tail -30 || :; echo "--- the serial port's end:"; tail -c 3000 "$W/serial" | tr -cd "\11\12\40-\176" || :; echo; sed "s/\x1b\[[0-9;]*[a-zA-Z]//g" "$W/serial" | grep -aE "psboot|Command line|EFI|Bds|panic|Failed|Timed out|root|composefs|drm|fb" | tail -40 || :; return 1; }
    local menu="psboot: menu through $ui"
    [ "$ui" = serial ] && menu="psboot: no screen; the boot menu on the serial console"
    # Kernels without FB_DEVICE (Fedora's) have no /dev/fb0.
    told "$name" "psboot: no fb menu: No such file" && [ "$ui" = fb ] && menu="psboot: menu through kms"
    # simpledrm and the like: through KMS, at once.
    told "$name" "KMS first" && [ "$ui" = fb ] && menu="psboot: menu through kms"
    [[ "$args" == *psboot.entry=* ]] || told "$name" "$menu" ||
        { echo "$name: the menu did not use $ui"; grep -a "psboot: \(no \|menu\)" "$W/serial"; return 1; }
    told "$name" -E "$want" || { echo "$name: no '$want'"; grep -aE "psboot(-stub)?:|BdsDxe" "$W/serial"; tail -40 "$W/serial"; return 1; }
    echo "$name: $(said "$name" | grep -aoE "$want" | tail -1)"
}

# With STUB, psboot's command line ends with what the stub's addons add.
addons() { # <name> <the end>
    [ -z "${STUB:-}" ] || grep -aqE "Command line: .*$2[[:space:]]*\$" "$OUT/$1.log" ||
        { echo "$1: not '$2' from the addons"; grep -a "Command line:" "$OUT/$1.log"; exit 1; }
}

# Nothing from the root's psboot/: a plugin, a theme, config.
other() { # <name>
    ! told "$1" -E "psboot: plugin old\.psb|psboot: themes: old|psboot-test\.old" ||
        { echo "$1: read what is not psboot's own"; grep -aE "psboot: (plugin|themes)|psboot-test\.old" "$OUT/$1.log"; exit 1; }
}

# The PCR 11 (SHA-256) systemd-stub makes of a UKI's sections, as systemd-measure has it.
pcr11() { # <UKI>
    local f="$1" d="$W/sections" pe n opt at name virt raw args=()
    u32() { od -An -tu4 -j "$1" -N4 "$f" | tr -d ' '; }
    u16() { od -An -tu2 -j "$1" -N2 "$f" | tr -d ' '; }
    rm -rf "$d" && mkdir "$d"
    pe=$(u32 60) && n=$(u16 $((pe + 6))) && opt=$(u16 $((pe + 20)))
    for ((i = 0; i < n; i++)); do
        at=$((pe + 24 + opt + i * 40))
        name=$(dd if="$f" bs=1 skip=$at count=8 status=none | tr -d '\0')
        case "$name" in .linux | .osrel | .cmdline | .initrd | .splash | .dtb | .uname | .sbat | .pcrpkey) ;; *) continue ;; esac
        virt=$(u32 $((at + 8))) && raw=$(u32 $((at + 16)))
        dd if="$f" of="$d/${name#.}" bs=1M iflag=skip_bytes,count_bytes skip="$(u32 $((at + 20)))" \
            count=$((virt < raw ? virt : raw)) status=none
        truncate -s "$virt" "$d/${name#.}"
        args+=("--${name#.}=$d/${name#.}")
    done
    /usr/lib/systemd/systemd-measure calculate --bank=sha256 --phase= "${args[@]}" | sed -n 's/^11:sha256=//p'
}

signed() { # <name>
    told "$1" -E "psboot: plugin signed\.psb.?$" && told "$1" "psboot: plugin unsigned.psb left out" ||
        { echo "$1: not only the signed plugin"; grep -a "psboot: plugin" "$OUT/$1.log"; exit 1; }
}

# arm64 (emulated, slow) runs only what differs by architecture: uki, dt, and the pc and board runs.
if group menu; then
    run uki "PSBOOT-QEMU-FINAL.*psboot-test=uki-entry" "psboot.root=LABEL=KESP psboot.dir=LABEL=KESP"
    told uki "psboot: plugin test.psb" && told uki "psboot: plugin other.psb left out: its modules are for 0.0-other" ||
        { echo "uki: plugins"; grep -a "psboot: plugin" "$OUT/uki.log"; exit 1; }
    other uki
fi
if [ "$ARCH" = aarch64 ]; then
    # The entry's own DeviceTree, through kexec_load: not the running kernel's.
    run dt "PSBOOT-QEMU-FINAL.*psboot-test=dt" "psboot.root=LABEL=kroot psboot.entry=dt"
    told dt "PSBOOT-QEMU-DT psboot,entry-dt!" ||
        { echo "dt: not the entry's DeviceTree"; grep -a "PSBOOT-QEMU-DT\|DeviceTree\|kexec" "$OUT/dt.log"; exit 1; }
fi
if [ "$ARCH" != aarch64 ] && group menu; then
    # No EFI variables: counted for psboot.count=always, and the system told which file it is now.
    run counted "PSBOOT-QEMU-FINAL.*psboot-test=counted" "psboot.root=LABEL=kroot psboot.entry=old-counted psboot.count=always"
    told counted -E "PSBOOT-QEMU-FINAL.* psboot.counted=$(blkid -s UUID -o value "$W/root.img"):/boot/loader/entries/old-counted\+2-1.conf" ||
        { echo "counted: no psboot.counted="; grep -a "count\|PSBOOT-QEMU-FINAL" "$OUT/counted.log"; exit 1; }
    # The command line: Tab completes, sh runs other lines, Up brings one back, output scrolls; Esc back to the menu.
    KEYS=c STEPS='psboot: Command?:=lsm,tab,ret,=uname,ret;psboot: $ uname:up,ret,=hel,tab,ret,pgup,pgdn,esc;psboot: $ help:ret' \
        run fb "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
    told fb -E 'psboot: \$ lsmod.?$' && [ "$(said fb | grep -acE 'psboot: \$ uname.?$')" = 2 ] ||
        { echo "fb: no commands, completed and brought back"; grep -a 'psboot: \$' "$OUT/fb.log"; exit 1; }
    # The editor: an argument after the kernel's path, another at the end of the linux line; Ctrl-x boots it.
    KEYS=e STEPS="psboot: editing :home,ctrl-right,ctrl-right,= psboot-test.first=1,down,up,end,= psboot-test.edited=1,ctrl-x" \
        run kms "PSBOOT-QEMU-FINAL psboot-test.first=1 .*psboot-test=final.* psboot-test.edited=1" \
        "psboot.root=LABEL=kroot psboot.ui=kms"
    # The power button (ACPI's here; a platform's own driver sends the same key) shuts down from the menu: QEMU quits.
    KEYS=powerdown run power "psboot: power button: shutting down" "psboot.root=LABEL=kroot"
    # Any entry but the highlighted one (the ESP psboot came from is listed first); the theme from the ESP, whose tile it looks for.
    POINT=1 run pointer "PSBOOT-QEMU-FINAL.*psboot-test=(own|unsigned|counted|uki-entry|uki-type2|uki-own|uki-bad)" \
        "psboot.root=LABEL=kroot psboot.theme=classic psboot.dir=LABEL=KESP"
    told pointer "psboot: themes: classic" || { echo "pointer: no theme from the ESP"; exit 1; }
    # As systemd-stub: the credential beside the UKI, the SMBIOS command line, the ESP's random seed.
    SMBIOS="type=11,value=io.systemd.stub.kernel-cmdline-extra=psboot-test.smbios=1" \
        run uki-type2 "PSBOOT-QEMU-FINAL.*psboot-test=uki-type2 psboot-test.addon=beside psboot-test.smbios=1" "psboot.root=LABEL=KESP psboot.entry=test.efi"
    told uki-type2 "PSBOOT-QEMU-CRED beside" && told uki-type2 -E "psboot: random seed (made|used and replaced)" ||
        { echo "uki-type2: no credential or random seed"; grep -a "CRED\|seed" "$OUT/uki-type2.log"; exit 1; }
    told uki-type2 "PSBOOT-QEMU-STUB os-release" && told uki-type2 "PSBOOT-QEMU-STUB tpm2-pcr-signature.json" ||
        { echo "uki-type2: not its os-release and PCR signature in /.extra"; grep -a "PSBOOT-QEMU-STUB\|passed on" "$OUT/uki-type2.log"; exit 1; }
    # Advanced, File systems, the root, /boot, its kernel, its initrd, more kernel arguments.
    if have "files, iso, written" PSBOOT_FILES; then
        KEYS=end,left,ret STEPS="psboot: Advanced:ret;psboot: File systems:ret;psboot: kroot: /:ret;psboot: kroot: /boot:right,right,ret;psboot: Initrd for vmlinuz:ret;psboot: Kernel arguments for vmlinuz?:= psboot-test=files,ret" \
            run files "PSBOOT-QEMU-FINAL console=$CON psboot-test=files" "psboot.root=LABEL=kroot"
        # Advanced, ISO images, the image, its entry, its arguments.
        KEYS=end,left,ret STEPS="psboot: Advanced:down,ret;psboot: ISO images:ret;psboot: test.iso:ret;psboot: Kernel arguments for Try psboot test?:ret" \
            run iso "PSBOOT-QEMU-FINAL console=$CON psboot-test=iso iso-scan/filename=/isos/test.iso --- quiet" "psboot.root=LABEL=kroot"
        told iso PSBOOT-QEMU-EXTRA || { echo "iso: not both initrds"; exit 1; }
        # The disk an image was written to, after the image file.
        WRITTEN="$W/written.iso" KEYS=end,left,ret STEPS="psboot: Advanced:down,ret;psboot: ISO images:down,ret;psboot: PSBOOT_DD:ret;psboot: Kernel arguments for Live from disk?:ret" \
            run written "PSBOOT-QEMU-FINAL console=$CON psboot-test=written boot=casper" "psboot.root=LABEL=kroot"
    fi
    # psboot.quiet=1: its lines only in the kernel's log, each one record there (ignore_loglevel has them here).
    run quiet "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot psboot.entry=test psboot.quiet=1 ignore_loglevel"
    grep -aqE "^\[ *[0-9]+\.[0-9]+\] psboot: booting " "$OUT/quiet.log" && ! grep -aq "^psboot: " "$OUT/quiet.log" ||
        { echo "quiet: psboot's lines are not each a record of the kernel's log"; grep -a "psboot" "$OUT/quiet.log" | head -30; exit 1; }
    # psboot-build for another's initramfs (a stage-1): no kernel, a tree without modules, a set's own /init in
    # place of psboot's, its program 0755 however it was given, and only the plugin that is asked for.
    mkdir -p "$W/sets/own/files" "$W/no-modules"
    printf '%s\n' '#!/bin/busybox sh' '/bin/busybox --install -s /bin' 'mount -t proc proc /proc' 'mount -t sysfs sys /sys' \
        'mount -t devtmpfs dev /dev' 'echo "PSBOOT-QEMU-INIT own $(stat -c %a /usr/sbin/psboot-test-tool)"' \
        'exec /bin/psboot' > "$W/sets/own/files/init"
    chmod 755 "$W/sets/own/files/init"
    echo "bin PSBOOT_TEST_TOOL usr/sbin/psboot-test-tool" > "$W/sets/own/set"
    echo tool > "$W/tool"
    (
        # Not the programs of the other sets, which would be plugins.
        unset PSBOOT_FILES PSBOOT_HTTPS PSBOOT_BOOTC PSBOOT_LIVE PSBOOT_WINDOWS PSBOOT_WINPE UBOOT_SHIM WPA_SUPPLICANT KVER
        SETS="$W/sets" WITH=own PLUGINS=keymap INITRD_ONLY=1 NAME=only BUSYBOX="$BUSYBOX" PSBOOT_TEST_TOOL="$W/tool" \
            b "$PSBOOT" "$W/no-modules" "$W/only" > /dev/null
    )
    [ "$(ls "$W/only" | tr '\n' ' ')" = "only.initrd psboot-$ARCH-keymap.psb " ] &&
        [ "$(zstd -dc "$W/only/only.initrd" | cpio -tv --quiet | grep -cE "^-rwxr-xr-x .* (init|usr/sbin/psboot-test-tool)\$")" = 2 ] ||
        { echo "initrd-only: not an initramfs with the set's init and program, and the keymap plugin"; ls -l "$W/only"; exit 1; }
    INITRD="$W/only/only.initrd" run initrd-only "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot psboot.entry=test"
    told initrd-only "PSBOOT-QEMU-INIT own 755" ||
        { echo "initrd-only: not the set's own /init"; grep -a "PSBOOT-QEMU-INIT" "$OUT/initrd-only.log"; exit 1; }
fi
if [ "$ARCH" != aarch64 ] && group misc && have "wifi, wifi-menu" HOSTAP; then
    # Wi-Fi: the entries, kernel and initrd from the access point's HTTP server, named by its DHCP's boot file.
    run wifi "PSBOOT-QEMU-FINAL.*psboot-test=wifi-2" "psboot.root=net psboot.entry=wifi-2 psboot-test.wifi"
    said wifi | grep -aE "psboot: (Wi-Fi|network)"
    # A hidden network with a passphrase typed in the menu (Wi-Fi icon, Other network), then Network's first entry.
    wifi="psboot: menu through:end;psboot: Wi-Fi: wlan0, 1 networks known:end,left,ret;psboot: Wi-Fi networks:end,left,ret"
    wifi+=";psboot: Network name?:=psboot-test,ret;psboot: network: entries from:end,left,left,ret;psboot: Advanced:end,ret"
    TYPE="psboot menu 42" STEPS="$wifi;psboot: Network: 2 entries:ret;psboot: Boot Wi-Fi entry:ret" \
        run wifi-menu "PSBOOT-QEMU-FINAL.*psboot-test=wifi-[12]" "psboot.root=LABEL=kroot psboot-test.wifi=menu"
    said wifi-menu | grep -aE "psboot: (Wi-Fi|network|Passphrase)"
fi
if [ "$ARCH" != aarch64 ] && group uefi && have "uefi, uefi-kms, efi, windows, wim, chain, setup" OVMF; then
    # fb0 and KMS both find virtio-gpu's output unlit after it took over from the firmware's.
    EFI_SHELL=1 FW=uefi run uefi "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
    addons uefi "psboot-test.addon=signed psboot-test.addon=unsigned"
    # As systemd-boot: the drop-in driver started, the TPM's banks (none here) reported, the first profile.
    if have "uefi: psboot-stub's addons, variables and plugin" STUB; then
        for v in "PsbootTestDriver=started" "LoaderTpm2ActivePcrBanks=0x00000000" "StubProfile=0"; do
            [ "$v" = PsbootTestDriver=started ] && ! have "uefi: the drop-in driver" DRIVER && continue
            told uefi "PSBOOT-QEMU-VAR $v" || { echo "uefi: no $v"; grep -a "PSBOOT-QEMU-VAR" "$OUT/uefi.log"; exit 1; }
        done
        # As the boot loader: the entry booted and what there is, its own items by systemd-boot's ids last: the EFI
        # shell on its ESP, and not the default loader, which is psboot.
        told uefi "PSBOOT-QEMU-VAR LoaderEntrySelected=test.conf" &&
            told uefi -E "PSBOOT-QEMU-VAR LoaderEntries=test\.conf.*auto-efi-shell.*auto-rebootauto-poweroff" &&
            ! told uefi -E "PSBOOT-QEMU-VAR LoaderEntries=.*auto-efi-default" ||
            { echo "uefi: no entries or entry booted in the variables"; grep -a "PSBOOT-QEMU-VAR\|cannot set" "$OUT/uefi.log"; exit 1; }
    fi
    # Its own is psboot/ on the partition the firmware started it from, not another disk's (the ESP's here).
    told uefi "psboot: plugin boot.psb" && ! told uefi -E "psboot: (plugin test\.psb|themes: classic)" ||
        { echo "uefi: not the plugin in its psboot/"; grep -aE "psboot: (plugin|themes|its directory|no )" "$OUT/uefi.log"; exit 1; }
    other uefi
    # On an MBR disk only psboot's stub names the partition. With loader.conf's console-mode (80x50, or the mode after
    # it where there is none): OVMF's are all one resolution, so the run shows no more than that the boot goes on.
    CONSOLE_MODE=1 TABLE=dos FW=uefi run uefi-kms "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot psboot.ui=kms"
    [ -z "${STUB:-}" ] || told uefi-kms "psboot: plugin boot.psb" ||
        { echo "uefi-kms: not the plugin in its psboot/"; grep -aE "psboot: (plugin|its directory|no )" "$OUT/uefi-kms.log"; exit 1; }
    # A Type #1 entry's `efi` that is no UKI, here the kernel as the EFI program it is: BootNext to a Boot#### psboot
    # makes, the entry's options its load options, then a restart.
    fat_disk "$W/efi.img" 64 EFIPROG
    printf '%s\n' "title EFI program" "efi /kernel.efi" "options initrd=\\final.img console=$CON psboot-test=efi" > "$W/program.conf"
    mmd -i "$W/efi.img@@1M" ::/loader ::/loader/entries
    mcopy -i "$W/efi.img@@1M" "$W/program.conf" ::/loader/entries/program.conf
    mcopy -i "$W/efi.img@@1M" "$PE" ::/kernel.efi
    mcopy -i "$W/efi.img@@1M" "$W/final.img" ::/final.img
    WIN="$W/efi.img" KEYS=ret FW=uefi run efi "PSBOOT-QEMU-FINAL initrd=.final\.img console=$CON psboot-test=efi" "psboot.root=LABEL=EFIPROG"
    told efi -E "psboot: booting EFI program on /dev/vd[a-z]1: Boot[0-9A-F]{4} next" ||
        { echo "efi: not by BootNext"; grep -a "psboot: \(booting\|EFI\|Cannot\)" "$OUT/efi.log"; exit 1; }
    # Windows, the menu's first with no entries: BootNext to the Boot#### Windows made for itself, then a restart.
    if have windows PSBOOT_WINDOWS; then
        win_disk
        BOOT_VARS="$W/win.json" WIN="$W/win.img" KEYS=ret FW=uefi run windows "PSBOOT-QEMU-FINAL console=$CON psboot-test=windows" "psboot.root=LABEL=WIN"
        told windows "psboot: booting Windows on /dev/vd[a-z]1: Boot0077 (Windows Boot Manager) next" ||
            { echo "windows: not by its own boot option"; grep -a "psboot: \(windows\|booting\)" "$OUT/windows.log"; exit 1; }
        # A WIM in the file browser: after a restart psboot-stub serves boot manager, BCD, boot.sdi and WIM on FAT.
        if have wim PSBOOT_FILES STUB; then
            head -c 3170304 /dev/zero > "$W/boot.sdi"
            head -c 1048576 /dev/urandom > "$W/boot.wim"
            mcopy -i "$W/win.img@@1M" "$W/boot.sdi" "$W/boot.wim" ::/
            WIN="$W/win.img" KEYS=end,left,ret STEPS="psboot: Advanced:ret;psboot: File systems:end,ret;psboot: WIN: /:end,ret" \
                FW=uefi run wim "PSBOOT-QEMU-FINAL console=$CON psboot-test=windows" "psboot.root=LABEL=WIN"
            told wim "psboot: booting .*/boot.wim through Windows' boot manager" ||
                { echo "wim: not by psboot"; grep -a "psboot: \(windows\|booting\|Cannot\)" "$OUT/wim.log"; exit 1; }
        fi
    fi
    # An ISO psboot cannot boot: after a restart psboot-stub starts its EFI/BOOT loader from a CD made of the file.
    if have "chain, setup" PSBOOT_FILES STUB; then
        efi_iso_disk
        EXTRA="$W/isodisk.img" KEYS=end,left,ret STEPS="psboot: Advanced:down,ret;psboot: ISO images:down,ret;psboot: win.iso:ret" \
            FW=uefi run chain "PSBOOT-QEMU-FINAL console=$CON psboot-test=chain" "psboot.root=LABEL=kroot"
        told chain "psboot: booting win.iso through the firmware" || { echo "chain: not by psboot"; exit 1; }
        # Install Windows: psboot-stub serves boot.wim with the helper as its winpeshl.exe.
        if have setup PSBOOT_WINDOWS PSBOOT_WINPE; then
            setup_iso_disk
            EXTRA="$W/setupdisk.img" KEYS=end,left,ret STEPS="psboot: Advanced:down,ret;psboot: ISO images:down,ret;psboot: setup.iso:ret" \
                FW=uefi run setup "PSBOOT-QEMU-FINAL console=$CON psboot-test=setup" "psboot.root=LABEL=kroot"
            told setup "psboot: booting .*/setup.iso through its Windows Setup" ||
                { echo "setup: not by psboot"; grep -a "psboot: \(windows\|booting\|Cannot\)" "$OUT/setup.log"; exit 1; }
        fi
    fi
    # The entry's kernel still has EFI runtime services after the kexec.
    grep -aE "^\[ +[0-9.]+\] efi: EFI v" "$OUT/uefi.log" | tail -1
    [ "$(grep -acE "^\[ +[0-9.]+\] efi: EFI v" "$OUT/uefi.log")" -ge 2 ] || { echo "uefi: no EFI after the kexec"; exit 1; }
fi
if [ "$ARCH" != aarch64 ] && group misc && have bios SYSLINUX; then
    FW=bios run bios "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
fi
# A root without BLS entries, as Debian has it with GRUB: its grub.cfg's entries, by the ids psboot gives them.
# The first is the submenu's again, and another system's entry (os-prober's) is not this root's: recovery is @2.
if [ "$ARCH" != aarch64 ] && group misc; then
    D="$W/deb" U=5e0f7a1c-22d3-4a35-9c42-0d6a8f3b71e9 K=6.1.0-18-amd64
    mkdir -p "$D/boot/grub" "$D/etc"
    echo 'PRETTY_NAME="psboot test GNU/Linux"' > "$D/etc/os-release"
    cp "$VMLINUZ" "$D/boot/vmlinuz-$K"
    cp "$W/final.img" "$D/boot/initrd.img-$K"
    deb_entry() { # <title> <file system> <kernel arguments>
        printf "menuentry '%s' --class debian {\n\tsearch --no-floppy --fs-uuid --set=root %s\n" "$1" "$2"
        printf '\tlinux\t/boot/vmlinuz-%s root=UUID=%s ro %s\n\tinitrd\t/boot/initrd.img-%s\n}\n' "$K" "$2" "$3" "$K"
    }
    {
        deb_entry "Debian GNU/Linux" "$U" "console=$CON psboot-test=unlisted-1"
        echo "submenu 'Advanced options for Debian GNU/Linux' {"
        deb_entry "Debian GNU/Linux, with Linux $K" "$U" "console=$CON psboot-test=unlisted-1"
        deb_entry "Another system (on /dev/vdz1)" 00000000-0000-4000-8000-000000000000 "console=$CON psboot-test=other"
        deb_entry "Debian GNU/Linux, with Linux $K (recovery mode)" "$U" "console=$CON psboot-test=unlisted-2 single"
        echo "}"
    } > "$D/boot/grub/grub.cfg"
    truncate -s 64M "$W/deb.img"
    mkfs.ext4 -q -L kdeb -U "$U" -d "$D" "$W/deb.img"
    WRITTEN="$W/deb.img" run unlisted "PSBOOT-QEMU-FINAL.* root=UUID=$U ro .*psboot-test=unlisted-2 single" \
        "psboot.root=LABEL=kdeb psboot.entry=auto-linux-vmlinuz-$K@2"
fi
# The boot's times as systemd-analyze reads them where there is no ACPI FPDT: psboot-stub's start, then the entry's
# kernel's, which psboot sets.
loader_times() { # <name>
    local x y
    x=$(said "$1" | sed -n "s/.*PSBOOT-QEMU-VAR LoaderTimeInitUSec=\([0-9]*\).*/\1/p")
    y=$(said "$1" | sed -n "s/.*PSBOOT-QEMU-VAR LoaderTimeExecUSec=\([0-9]*\).*/\1/p")
    [ -n "$x" ] && [ -n "$y" ] && [ "$y" -gt "$x" ] ||
        { echo "$1: no LoaderTimeInitUSec and later LoaderTimeExecUSec"; grep -a "LoaderTime" "$OUT/$1.log"; exit 1; }
}
if [ -n "${UBOOT_SHIM:-}" ] && [ "$ARCH" != aarch64 ]; then
    # Without UEFI, with the uefi plugin: U-Boot gives the entry UEFI, its initrd the unit that keeps the variables.
    UEFI_FILES=("dir /usr 755" "dir /usr/lib 755" "dir /usr/lib/psboot 755" "file /usr/lib/psboot/uboot-shim $UBOOT_SHIM 644"
        "file /usr/lib/psboot/efivars $HERE/../crates/psboot-build/sets/uefi/files/usr/lib/psboot/efivars 644")
    printf '%s\n' "${UEFI_FILES[@]}" | t cpio > "$W/uefi.cpio"
    cat "$W/psboot.img" "$W/uefi.cpio" > "$W/psboot-uefi.img"
fi
if [ "$ARCH" != aarch64 ] && group misc && have "uboot, wrap, wrap-uki, wrap-more" UBOOT_SHIM; then
    INITRD="$W/psboot-uefi.img" run uboot "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
    told uboot -E "PSBOOT-QEMU-EFIVARS ExecStart=/bin/sh /usr/lib/psboot/efivars setup boot/psboot UUID=[0-9a-f-]{36}" &&
        ! told uboot "PSBOOT-QEMU-FINAL.* init=" || { echo "uboot: no efivars unit in the initrd"; exit 1; }
    grep -aE "efi: EFI v.* by Das U-Boot" "$OUT/uboot.log" || { echo "uboot: no UEFI from U-Boot"; exit 1; }
    # The shim first, psboot (kernel and initramfs, then a UKI) as its initrd; the entry keeps U-Boot's UEFI.
    wrap() { # <name> <initrd>
        KERNEL="$UBOOT_SHIM" INITRD="$2" run "$1" "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
        [ "$(grep -acE "efi: EFI v.* by Das U-Boot" "$OUT/$1.log")" -ge 2 ] && ! told "$1" "booting through UEFI" &&
            told "$1" "PSBOOT-QEMU-EFIVARS ExecStart=" || { echo "$1: not booted by psboot under U-Boot's UEFI"; exit 1; }
    }
    cat "$KERNEL" "$W/psboot-uefi.img" > "$W/wrap.rd"
    wrap wrap "$W/wrap.rd"
    if [ -n "${STUB:-}" ]; then
        # Two profiles: "@1" before U-Boot's arguments boots the second, as systemd-stub's.
        ukify build --efi-arch $EFI --profile "ID=second" --output "$W/second.efi" > /dev/null
        ukify build --efi-arch $EFI --stub "$STUB" --linux "$PE" --initrd "$W/psboot.img" --profile "ID=first" \
            --join-profile "$W/second.efi" --output "$W/wrap.efi" > /dev/null
        cat "$W/uefi.cpio" "$W/wrap.efi" > "$W/wrap-uki.rd"
    else
        ukify build --efi-arch $EFI --linux "$PE" --initrd "$W/psboot-uefi.img" --output "$W/wrap-uki.rd" > /dev/null
    fi
    PROFILE="${STUB:+@1 }" wrap wrap-uki "$W/wrap-uki.rd"
    [ -z "${STUB:-}" ] || told wrap-uki "PSBOOT-QEMU-VAR StubProfile=1" && ! grep -aq "Command line: @1" "$OUT/wrap-uki.log" ||
        { echo "wrap-uki: not its second profile"; grep -a "PSBOOT-QEMU-VAR\|Command line:" "$OUT/wrap-uki.log"; exit 1; }
    [ -z "${STUB:-}" ] || loader_times wrap-uki
    if have wrap-more STUB; then
        # An archive, the UKI, then a compressed archive with zeros to a multiple of 4: the shim moves the first
        # behind the rest, and the UKI's kernel unpacks both after its own initrd.
        ukify build --efi-arch $EFI --stub "$STUB" --linux "$PE" --initrd "$W/psboot.img" --output "$W/more.efi" > /dev/null
        echo "file /psboot-test-more-cpio $W/init 644" | t cpio > "$W/more.cpio"
        printf '%s\n' "${UEFI_FILES[@]}" "file /psboot-test-more-zstd $W/init 644" | t cpio | zstd -q > "$W/more.zst"
        truncate -s $((($(stat -c %s "$W/more.zst") + 3) / 4 * 4)) "$W/more.zst"
        cat "$W/more.cpio" "$W/more.efi" "$W/more.zst" > "$W/wrap-more.rd"
        wrap wrap-more "$W/wrap-more.rd"
        told wrap-more "PSBOOT-QEMU-MORE cpio" && told wrap-more "PSBOOT-QEMU-MORE zstd" ||
            { echo "wrap-more: not both archives around the UKI"; grep -a "PSBOOT-QEMU-MORE\|Initramfs\|junk" "$OUT/wrap-more.log"; exit 1; }
    fi
fi
if [ "$ARCH" != aarch64 ] && group uefi && have tpm OVMF STUB; then
    # A TPM: psboot measures the UKI it boots as systemd-stub does, so PCR 11 is what systemd-measure predicts.
    TPM=1 FW=uefi run tpm "PSBOOT-QEMU-FINAL.*psboot-test=uki-type2" "psboot.root=LABEL=KESP psboot.entry=test.efi"
    want=$(pcr11 "$W/type2.efi")
    told tpm -i "PSBOOT-QEMU-PCR 11=$want" && told tpm "PSBOOT-QEMU-VAR StubPcrKernelImage=11" ||
        { echo "tpm: PCR 11 is not $want"; grep -a "PSBOOT-QEMU-PCR\|PSBOOT-QEMU-VAR\|TPM\|measure" "$OUT/tpm.log"; exit 1; }
    # A UKI whose boot is counted has a new name by then, and is measured the same.
    mcopy -i "$W/esp.img" "$W/type2.efi" "::/EFI/Linux/counted+3.efi"
    TPM=1 FW=uefi run tpm-counted "PSBOOT-QEMU-FINAL.*psboot-test=uki-type2" "psboot.root=LABEL=KESP psboot.entry=counted.efi"
    told tpm-counted -F 'counting this boot of counted+3.efi' && grep -aqi "PSBOOT-QEMU-PCR 11=$want" "$OUT/tpm-counted.log" ||
        { echo "tpm-counted: not counted, or PCR 11 is not $want"; grep -a "PSBOOT-QEMU-PCR\|count\|measure" "$OUT/tpm-counted.log"; exit 1; }
    mdel -i "$W/esp.img" "::/EFI/Linux/counted+2-1.efi"
fi
if [ "$ARCH" = aarch64 ] && group misc && have uboot-board UBOOT_SHIM; then
    # A board that boots a Linux kernel: the shim's U-Boot boots its initrd, psboot's UKI, and the entry keeps UEFI.
    ukify build --efi-arch $EFI ${STUB:+--stub "$STUB"} --linux "$PE" --initrd "$W/psboot.img" --output "$W/board.efi" > /dev/null
    KERNEL="$UBOOT_SHIM" INITRD="$W/board.efi" run uboot-board "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
    [ "$(grep -acE "efi: EFI v.* by Das U-Boot" "$OUT/uboot-board.log")" -ge 2 ] ||
        { echo "uboot-board: not booted by psboot under U-Boot's UEFI"; exit 1; }
    [ -z "${STUB:-}" ] || loader_times uboot-board
fi
if [ "$ARCH" != aarch64 ] && group uefi && have logo OVMF; then
    # By default the firmware's logo stays as OVMF drew it, the log over it from the top left, for the entry's kernel.
    LOGO=1 FW=uefi run logo "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot psboot.entry=test"
fi
if [ "$ARCH" != aarch64 ] && group misc && have luks CRYPT; then
    # The root in LUKS: the passphrase typed in the menu goes on to the entry's initrd.
    TYPE="$PASS" run luks "PSBOOT-QEMU-FINAL.*psboot-test=crypt" "psboot.root=LABEL=croot"
    told luks "PSBOOT-QEMU-KEY luks-$uuid.key=$PASS" || { echo "luks: no passphrase in the entry's initrd"; exit 1; }
fi
if [ "$ARCH" != aarch64 ] && group uefi && have "sb-own, sb-unsigned, sb-uki, sb-uki-changed, sb-enroll" OVMF_SB OVMF; then
    # Locked down: kexec takes a kernel signed with a key in db and refuses an unsigned one.
    SB=1 FW=uefi run sb-own "PSBOOT-QEMU-FINAL.*psboot-test=own" "psboot.root=LABEL=kroot psboot.entry=old-own"
    addons sb-own psboot-test.addon=signed
    signed sb-own
    told sb-own "psboot: locked down" || { echo "sb-own: not locked down"; exit 1; }
    # Kernel messages printed from their own thread would split psboot's line.
    SB=1 FW=uefi run sb-unsigned "kexec refused [^ ]*vmlinuz-unsigned" \
        "psboot.root=LABEL=kroot psboot.entry=old-unsigned loglevel=1"
    # A UKI is checked as the firmware checks one: all of it, by its own signature.
    SB=1 FW=uefi run sb-uki "PSBOOT-QEMU-FINAL.*psboot-test=uki-own psboot-test.addon=signed" "psboot.root=LABEL=KESP psboot.entry=uki-own"
    told sb-uki -F 'counting this boot of uki-own+3.conf: \loader\entries\uki-own+2-1.conf' ||
        { echo "sb-uki: boot not counted"; grep -a "count" "$OUT/sb-uki.log"; exit 1; }
    told sb-uki -E "psboot: Secure Boot refused [^ ]*unsigned.addon.efi" && ! told sb-uki "PSBOOT-QEMU-FINAL.*psboot-test.addon=unsigned" ||
        { echo "sb-uki: the unsigned addon was not refused"; grep -a "addon" "$OUT/sb-uki.log"; exit 1; }
    SB=1 FW=uefi run sb-uki-changed "Secure Boot refused [^ ]*bad.efi: it is not what was signed" \
        "psboot.root=LABEL=KESP psboot.entry=uki-bad loglevel=1"
    # Through shim, psboot boots the distribution's kernel, whose CA shim hands on.
    if have sb-shim SHIM; then
        SB=shim FW=uefi run sb-shim "PSBOOT-QEMU-FINAL.*psboot-test=final" "psboot.root=LABEL=kroot"
        addons sb-shim psboot-test.addon=signed
        signed sb-shim
    fi
    # In setup mode the keys in loader/keys/auto are enrolled (by efitools: OVMF refuses a PK sbvarsign signed).
    cert-to-efi-sig-list -g $KEY_OWNER "$W/db.crt" "$W/db.esl"
    mmd -i "$W/esp.img" ::/loader/keys ::/loader/keys/auto
    for v in PK KEK db; do
        sign-efi-sig-list -k "$W/db.key" -c "$W/db.crt" $v "$W/db.esl" "$W/$v.auth" > /dev/null
        mcopy -i "$W/esp.img" "$W/$v.auth" ::/loader/keys/auto/
    done
    SB=setup FW=uefi run sb-enroll "psboot: Secure Boot keys of auto enrolled; restarting" "psboot.root=LABEL=KESP psboot.entry=test.efi"
fi
if group pc && have "pc, psbootctl, bios-pc, board, board-locked, net, net-menu, pxe, https, bootc" PSBOOT_OUT; then
    MINIMAL=psboot-$ARCH-minimal
    [ -e "$PSBOOT_OUT/$MINIMAL.initrd" ] || MINIMAL=psboot-$ARCH
    pc_disk
    if have pc OVMF; then
        FW=pc run pc "PSBOOT-QEMU-FINAL.*psboot-test=pc-1" ""
        # d on the menu's first entry, as in systemd-boot.
        told pc "psboot: Preferred boot entry selected: pc-2.conf" ||
            { echo "pc: d kept no entry"; grep -a "psboot: .*boot entry\|Cannot keep" "$OUT/pc.log"; exit 1; }
        if [ -e "$PSBOOT_OUT/psbootctl-$ARCH" ] || skipped psbootctl "no psbootctl-$ARCH in PSBOOT_OUT"; then
            psbootctl_runs
        fi
    fi
    if [ "$ARCH" != aarch64 ] && have bios-pc UBOOT_SHIM; then
        # A BIOS PC: the MBR starts the shim, whose U-Boot boots the ESP's psboot.efi, which keeps its UEFI.
        FW=bios-pc run bios-pc "PSBOOT-QEMU-FINAL.*psboot-test=pc-1" "psboot.entry=pc-1"
        grep -aq "Booting /\\\\EFI\\\\BOOT\\\\$BOOTEFI" "$OUT/bios-pc.log" &&
            [ "$(grep -acE "efi: EFI v.* by Das U-Boot" "$OUT/bios-pc.log")" -ge 2 ] || { echo "bios-pc: not booted through U-Boot from the ESP"; exit 1; }
        # The archive's plugins are its own: in psboot/plugins of the partition it was started from.
        [ ! -e "$W/zip" ] || told bios-pc "psboot: plugin psboot-$ARCH-files.psb" ||
            { echo "bios-pc: not the archive's plugins"; grep -aE "psboot: (plugin|its directory|no )" "$OUT/bios-pc.log"; exit 1; }
    fi
    # The serial console's editor and command line: sh, set and save (for the net run), then GRUB's commands boot.
    # SERIAL_KEYS: keys, then the text to wait for and the keys, and so on. First systemd-boot's d, with no EFI
    # variables to keep it in, and its 2 for the second entry; Ctrl-c once the editor is up and reads the keys.
    SERIAL_KEYS="d|No EFI variables|2e|Ctrl-x: boot|\\x03|Command|exit\\n|: discard|\\x1b|Arrows:|"
    SERIAL_KEYS+="c|Command|echo psboot \$((6 * 7))\\n|psboot 42|sh\\n|dropping|exit\\n|Arrows:|c|Command|"
    SERIAL_KEYS+="set wait=1 psboot-test.config=1\\n|psboot: \$ set|sav\\x09\\n|psboot: \$ save|"
    SERIAL_KEYS+="root LABEL=pcroot\\n|psboot: \$ root|\\x1b[A\\x01\\x0bls\\n|the root, on /mnt|"
    SERIAL_KEYS+="linux /boot/vmlinuz console=$CON psboot-test=typed\\n|"
    SERIAL_KEYS+="psboot: \$ linux|initrd /boot/final.img\\n|psboot: \$ initrd|boot\\n"
    FW=board run board "PSBOOT-QEMU-FINAL console=$CON psboot-test=typed" "psboot.dir=LABEL=pcroot:psboot"
    unset SERIAL_KEYS
    told board "psboot: dropping to a shell" || { echo "board: no shell"; exit 1; }
    told board "psboot: editing psboot PC entry 1" || { echo "board: 2 is not the second entry"; exit 1; }
    told board "psboot/config on .*: psboot.wait=1 psboot-test.config=1" ||
        { echo "board: not saved"; grep -a "psboot/config\|psboot: \\$ save" "$OUT/board.log"; exit 1; }
    told board "psboot: plugin psboot-$ARCH-bt.psb" ||
        { echo "board: no Bluetooth plugin"; grep -a "psboot: plugin" "$OUT/board.log"; exit 1; }
    # Locked down: no shell from the menu or the command line; halt ends it. And systemd-boot's hidden menu
    # (nothing sets a timeout): a key typed as the kernel starts its init brings it, here w, Windows' own, as there
    # is no Windows; it waits; after the entry that did not start it is there again.
    SERIAL_KEYS="|Arrows:|\\r|no shell; the menu again||Arrows:|c|Command|sh\\n|only psboot's commands|uname\\n|psboot: \$ uname|halt\\n"
    MENU="" SERIAL_EARLY="w" FW=board run board-locked "Secure Boot: no shell, only psboot's commands" "lockdown=integrity psboot.dir=LABEL=pcroot:psboot"
    unset SERIAL_KEYS
    told board-locked "psboot: an entry's own key is held: that entry, else the boot menu" ||
        { echo "board-locked: no hidden menu for a key"; grep -a "psboot: " "$OUT/board-locked.log" | head -20; exit 1; }
    told board-locked "psboot: Secure Boot: no shell; the menu again" &&
        ! told board-locked "psboot: dropping to a shell" || { echo "board-locked: a shell"; exit 1; }
    # Network boot: the wired drivers from the plugin on the disk, entries, kernel and initrd over HTTP.
    mkdir -p "$W/http/loader/entries"
    cp "$VMLINUZ" "$W/http/vmlinuz"
    cp "$W/final.img" "$W/http/final.img"
    for v in 1 2 3; do
        printf '%s\n' "title Network entry $v" "linux /vmlinuz" "initrd /final.img" "options console=$CON psboot-test=net-$v" \
            > "$W/http/loader/entries/net-$v.conf"
    done
    printf '%s\n' loader/entries/net-1.conf loader/entries/net-2.conf > "$W/http/entries.txt"
    echo loader/entries/net-3.conf > "$W/http/other.txt"
    "$BUSYBOX" httpd -f -p 127.0.0.1:8088 -h "$W/http" &
    BG+=("$!")
    NET=http://10.0.2.2:8088/entries.txt FW=board run net "PSBOOT-QEMU-FINAL.*psboot-test=net-2.* psboot-test.config=1" \
        "psboot.root=net psboot.entry=net-2 psboot.dir=LABEL=pcroot:psboot"
    # In the menu: an http:// entry asks first; Esc, Advanced, Network, Other takes another list's address.
    SERIAL_KEYS="\\x1b[B\\r|Boot Network entry 1?|\\x1b|Arrows:|\\r|psboot: Advanced|\\x1b[F\\r|Network: 2 entries|"
    SERIAL_KEYS+="\\x1b[F\\r|Address:|"
    SERIAL_KEYS+="http://10.0.2.2:8088/other.txt\\n|Network: 3 entries|\\x1b[B\\x1b[B\\r|Boot Network entry 3?|\\r"
    NET=http://10.0.2.2:8088/entries.txt FW=board run net-menu "PSBOOT-QEMU-FINAL.*psboot-test=net-3" \
        "psboot.root=net psboot.dir=LABEL=pcroot:psboot"
    unset SERIAL_KEYS
    kill $!
    told net "psboot: network: entries from http://10.0.2.2:8088/entries.txt" ||
        { echo "net: no entries from the network"; grep -a "psboot: \(plugin\|network\)" "$OUT/net.log"; exit 1; }
    # PXE: PXELINUX's configuration beside the boot file, the default entry's files by TFTP from QEMU's server.
    mkdir -p "$W/tftp/pxe/pxelinux.cfg"
    cp "$VMLINUZ" "$W/tftp/pxe/vmlinuz"
    cp "$W/final.img" "$W/tftp/final.img"
    printf '%s\n' "DEFAULT vesamenu.c32" "LABEL other" "  KERNEL vmlinuz" "  APPEND console=$CON psboot-test=pxe-other" \
        "LABEL linux" "  MENU LABEL PXE entry" "  MENU DEFAULT" "  KERNEL vmlinuz" \
        "  APPEND initrd=/final.img console=$CON psboot-test=pxe-linux" "  IPAPPEND 2" > "$W/tftp/pxe/pxelinux.cfg/default"
    TFTP="$W/tftp" NET=pxe/pxelinux.0 FW=board run pxe "PSBOOT-QEMU-FINAL.*psboot-test=pxe-linux.*BOOTIF=01-52-54-00" \
        "psboot.root=net psboot.entry=pxe-linux psboot.dir=LABEL=pcroot:psboot"
    told pxe "psboot: network: entries from tftp://10.0.2.2/pxe/pxelinux.cfg/default" ||
        { echo "pxe: no entries by PXE"; grep -a "psboot: \(plugin\|network\)" "$OUT/pxe.log"; exit 1; }
    # The same over HTTPS, by the plugin.
    if [ -e "$W/https.crt" ] || skipped https "no psboot-$ARCH-https.psb in PSBOOT_OUT"; then
        (cd "$W/http" && exec timeout 600 openssl s_server -quiet -WWW -accept 8443 -cert "$W/https.crt" -key "$W/https.key") &
        BG+=("$!")
        NET=https://10.0.2.2:8443/entries.txt FW=board run https "PSBOOT-QEMU-FINAL.*psboot-test=net-1" \
            "psboot.root=net psboot.entry=net-1 psboot.dir=LABEL=pcroot:psboot"
        kill $!
        told https "psboot: network: entries from https://10.0.2.2:8443/entries.txt" ||
            { echo "https: no entries"; grep -a "psboot: \(plugin\|network\|https\)" "$OUT/https.log"; exit 1; }
    fi
    # A bootc image from a registry, run in memory: Advanced, Container image, its name, its kernel arguments.
    if [ -e "$PSBOOT_OUT/psboot-$ARCH-bootc.psb" ] || skipped bootc "no psboot-$ARCH-bootc.psb in PSBOOT_OUT"; then
        # Advanced, Network (no entries), Container image, then a user with a password and SELinux as the image has it.
        registry "$W/registry"
        "$BUSYBOX" httpd -f -p 127.0.0.1:8089 -h "$W/registry" &
        BG+=("$!")
        SERIAL_KEYS="\x1b[H|10.0.2.15|\x1b[H\x1b[B\x1b[B\r|psboot: Advanced|\x1b[F\r|Network: 0 entries|"
        SERIAL_KEYS+="\x1b[H\r|Container image?|"
        SERIAL_KEYS+="http://10.0.2.2:8089/test:latest\r|psboot: Log in|\x1b[B\r|User name?|psboot\r|"
        SERIAL_KEYS+="Password for psboot?|psboot 42\r|again?|psboot 42\r|psboot: SELinux|\r|Kernel arguments for|\r"
        NET=http://10.0.2.2:8089/none FW=board run bootc \
            "PSBOOT-QEMU-BOOTC overlay -gone-opaque-new-rw-user psboot-test=bootc console=$CON" \
            "psboot.dir=LABEL=pcroot:psboot"
        ! told bootc "PSBOOT-QEMU-BOOTC .*enforcing=" || { echo "bootc: enforcing= for an image without SELinux"; exit 1; }
        unset SERIAL_KEYS
        kill $!
    fi
fi
[ "$ARCH" != aarch64 ] && group bootc && have "bootc, uefi-bootc, uboot-bootc" BOOTC_DISK || finish
# Arguments psboot does not know go on to the entry; with no root= in it, psboot adds the one gpt-auto would find.
bootc() { # <name> [<kernel arguments>]
    run "$1" "Welcome to .*Fedora" "psboot.root=LABEL=EFI-SYSTEM ${2:-systemd.unit=poweroff.target}"
    local log
    log="$(sed 's/\x1b\[[0-9;]*[a-zA-Z]//g' "$OUT/$1.log")"
    grep -aE "psboot: extra|Command line:|bootc-root-setup|EXT4-fs|erofs|Power down" <<<"$log" | sed 's/digest=[^ ]*/digest=.../' | tail -12
    grep -aqE "Command line:.*root=PARTUUID=.*composefs.digest=|Command line:.*composefs.digest=.*root=PARTUUID=" <<<"$log" ||
        { echo "$1: no composefs.digest= and root= after the kexec"; return 1; }
    grep -aq "Finished bootc-root-setup" <<<"$log" || { echo "$1: bootc-root-setup did not finish"; return 1; }
}
bootc bootc
! have uefi-bootc OVMF || FW=uefi bootc uefi-bootc
if have uboot-bootc UBOOT_SHIM; then
    # Through U-Boot's UEFI: at shutdown the system saves U-Boot's variables in psboot/ on its ESP.
    cp --sparse=always "$BOOTC_DISK" "$W/bootc.img"
    BOOTC_DISK="$W/bootc.img" SNAPSHOT=off INITRD="$W/psboot-uefi.img" bootc uboot-bootc psboot-test.poweroff
    grep -aE "efi: EFI v.* by Das U-Boot" "$OUT/uboot-bootc.log" || { echo "uboot-bootc: no UEFI from U-Boot"; exit 1; }
    esp_field() { sfdisk -d "$W/bootc.img" | awk -F'[ ,=]+' -v t=$ESP_TYPE -v k="$1" \
        '$0 ~ t {for (i = 1; i < NF; i++) if ($i == k) print $(i + 1)}'; }
    esp=$(esp_field start)
    mdir -i "$W/bootc.img@@$((esp * 512))" ::/psboot/ubootefi.var ||
        { echo "uboot-bootc: no ubootefi.var on the ESP"; grep -a "psboot-efivars\|efivars" "$OUT/uboot-bootc.log"; exit 1; }
    # psboot named that ESP in LoaderDevicePartUUID, which was saved with the rest.
    uuid=$(esp_field uuid)
    mcopy -i "$W/bootc.img@@$((esp * 512))" ::/psboot/ubootefi.var "$W/vars"
    tr -d '\0' < "$W/vars" | grep -aqi "LoaderDevicePartUUID$uuid" ||
        { echo "uboot-bootc: LoaderDevicePartUUID is not $uuid"; grep -a LoaderDevicePartUUID "$OUT/uboot-bootc.log"; exit 1; }
    rm -f "$W/bootc.img" "$W/vars"
fi
finish
