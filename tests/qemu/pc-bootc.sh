# A PC, a board and the network by psboot-build's files; bootc's composefs disk.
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
