# The menu's runs, Wi-Fi and UEFI.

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
