# The machine, the helpers the runs use, and the two initrds: psboot's and the entries'.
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
