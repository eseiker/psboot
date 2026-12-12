# run: one boot in QEMU and what its log must show, and the checks runs share.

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
