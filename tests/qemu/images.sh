# The disks every run has: the root, the ESP as bootc fills it, and LUKS.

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
