# BIOS, GRUB's entries, U-Boot, the TPM, LUKS and Secure Boot.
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
