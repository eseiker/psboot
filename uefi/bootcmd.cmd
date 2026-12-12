# U-Boot's bootcmd for uboot-shim: build.sh joins its lines into CONFIG_BOOTCOMMAND.
if test ${hook} != 0; then go ${hook} 2; fi
setenv args 'setexpr.q cl *@CMDLINE@
    setexpr.q cln *@CMDLINE+8@
    if test ${cln} != 0; then
        setexpr ba ${cl} - 9
        setexpr basz ${cln} + 9
        env import -t ${ba} ${basz} bootargs
    fi'
setexpr.q xa *@MORE@
setexpr.q xn *@MORE+8@
setexpr.q ea *@EFI@
setexpr.q en *@EFI+8@
if test ${en} != 0; then
    run args
    if test ${hook} != 0; then go ${hook} 7; fi
    if test ${xn} != 0; then bootefi ${ea}:${en} ${xa}:${xn}; fi
    bootefi ${ea}:${en}
    if test "${stall}" = 1; then sleep 86400; fi
fi
setexpr.q rd *@ESP@
setexpr.q rdsz *@ESP+8@
if test ${rdsz} != 0; then
    if test ${hook} != 0; then go ${hook} 4; fi
    setexpr rdblk ${rdsz} / 200
    blkmap create esp
    if test ${hook} != 0; then go ${hook} 3; fi
    blkmap map esp 0 ${rdblk} mem ${rd}
    if test ${hook} != 0; then go ${hook} 5; fi
    run args
    if test ${hook} != 0; then go ${hook} 6; fi
    if load blkmap 0 ${kernel_addr_r} EFI/BOOT/BOOTX64.EFI; then
        setexpr.q os *@ONESHOT@
        setexpr.q osn *@ONESHOT+8@
        if test ${osn} != 0; then setenv -e -bs -rt -guid 4a67b082-0a4c-41cf-b6c7-440b29bb8c4f -i ${os}:${osn} LoaderEntryOneShot; fi
        if test ${hook} != 0; then go ${hook} 7; fi
        bootefi ${kernel_addr_r}
    fi
    if load blkmap 0 ${kernel_addr_r} vmlinuz; then
        setenv ksz ${filesize}
        if load blkmap 0 ${ramdisk_addr_r} initrd.img; then
            if test ${xn} != 0; then
                setexpr end ${ramdisk_addr_r} + ${filesize}
                mw.b ${end} 0 4
                setexpr dst ${end} + 3
                setexpr dst ${dst} / 4
                setexpr dst ${dst} * 4
                cp.b ${xa} ${dst} ${xn}
                setexpr filesize ${dst} + ${xn}
                setexpr filesize ${filesize} - ${ramdisk_addr_r}
            fi
            if test ${hook} != 0; then go ${hook} 7; fi
            bootefi ${kernel_addr_r}:${ksz} ${ramdisk_addr_r}:${filesize}
        fi
        if test ${hook} != 0; then go ${hook} 7; fi
        bootefi ${kernel_addr_r}:${ksz}
    fi
fi
if test ${hook} != 0; then go ${hook} 0; fi
run args
bootflow scan -lb
