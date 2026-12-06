# psboot

psboot is substrate bootloader: a Linux kernel and a small initramfs that
find the boot entries on every disk, show a menu, and kexec the one picked.

- **Entries**: BLS entries (`/boot/loader/entries`, `loader/entries`, also
  ones naming a `uki`) and unified kernel images in `EFI/Linux`, in
  systemd-boot's order. That is Fedora and bootc (ostree, or composefs with
  systemd-boot's ESP), not Windows or Ubuntu's GRUB menu. An entry without
  `root=` gets the root partition systemd's gpt-auto would find. On arm64
  an entry's `devicetree` (or a UKI's `.dtb`) is the next kernel's, unless
  locked down; overlays are left out.
- **Disks**: mounted read-only, without replaying journals. LVM (linear and
  striped) and LUKS1/2 volumes are opened read-only; a passphrase typed in
  the menu goes on to the entry's initrd as
  `/etc/cryptsetup-keys.d/luks-<UUID>.key`, for volumes on the entry's disk.
- **Menu**: entries as icons, picked with arrows and Enter, a mouse, a
  touchpad or a game pad. `e` edits the entry for this boot as GRUB shows
  one, its `linux` and `initrd` lines (`uki` for a unified kernel image):
  Ctrl-x or F10 boots it, Ctrl-c or F2 is the command line, Esc leaves it.
  `c` opens a command line like GRUB's, with its line editing keys,
  Tab's completion and the earlier lines on Up: `help` lists psboot's
  commands (`ls`, `root`, `search`, `linux`, `initrd`, `boot`, `insmod`...),
  and any other line runs by sh. Under Secure Boot there is no editor and
  no shell, and the commands that boot what is typed or load a module refuse. The hints at the
  bottom name a pad's buttons for these once one is connected. It
  draws on `/dev/fb0`, else through KMS, else as text on the serial console.
- **Secure Boot**: the kernel is locked down, and kexec loads only kernels
  signed by a key it trusts (built in, the firmware's db, shim's MOK list).
  As `grubx64.efi` next to a distribution's shim, signed with a key enrolled
  with `mokutil`, it boots that distribution's kernels. Kernel arguments
  then come only from the entry and psboot's own command line. A UKI boots
  only when a key in db or the MOK list (and not in dbx or MokListX) signed
  all of it, as the firmware would ask, and with its own command line.
- **TPM**: on a machine with a TPM 2.0, psboot measures what it boots as
  systemd-boot and systemd-stub do: a UKI's sections into PCR 11 (PCR
  policies `systemd-measure` signs hold), the command line, credentials
  and confexts into 12, sysexts into 13, and into 9 what the kernel's EFI
  stub would; as the boot loader also SMBIOS into 1 and `loader.conf` into
  5. These are not in the firmware's event log, which Linux cannot add to.
  When a measurement fails, those PCRs get the TCG's error separator, so
  nothing sealed to them opens; when the TPM refuses even that, psboot does
  not boot the entry.

## Use it

The [nightly release](https://github.com/eseiker/psboot/releases/tag/nightly)
and `ghcr.io/eseiker/psboot:latest` (`podman artifact pull`) hold, for
x86_64 and arm64, unsigned:

| File | |
|---|---|
| `psboot-<arch>.efi` | a unified kernel image, for UEFI |
| `psboot-<arch>.linux`, `.initrd` | for what starts a kernel itself (SYSLINUX, U-Boot's extlinux.conf) |
| `psboot-<arch>-minimal.efi`, `-minimal.initrd` | disks, USB, input and file systems only |
| `psboot-<arch>-<name>.psb` | plugins: `bt`, `net`, `pad`, `wifi`, `files`, `https`, `bootc`, `windows`, and `uefi` on x86_64 |

To try it, copy `psboot-x86_64.efi` to `EFI/BOOT/BOOTX64.EFI` (arm64:
`BOOTAA64.EFI`) on a FAT USB drive. To install it next to the boot loader
there is:

```sh
sudo install -D psboot-x86_64.efi /boot/efi/EFI/psboot/psboot.efi
sudo efibootmgr --create --disk /dev/nvme0n1 --part 1 --label psboot \
    --loader '\EFI\psboot\psboot.efi' --unicode 'psboot.menu=5'
```

Its options are on its kernel command line (`--unicode` above), then in
`config` in its directory (`set`, `unset` and `save` on the command line
write it), then in a root's `boot/psboot/once`, which psboot removes as it
reads it. Other words there are kernel arguments for every entry.

psboot's directory is the one `psboot.efi` was started from (`EFI/psboot/`
above; the stub's EFI variables name it, on an MBR disk only psboot-stub's),
and after it `psboot/` at the top of the same file system. Only there does
psboot read anything for itself: `config`, plugins, themes,
`connection.json`; of two files the first directory's counts. Any other
disk brings entries and nothing more. Where the variables are missing (a
disk without partitions, a kernel and initrd started by SYSLINUX or
extlinux.conf, an image started from memory), `psboot.dir=` names the
directory, best by `PARTUUID=` or `UUID=`: another disk can carry the same
label.

| Option | |
|---|---|
| `psboot.root=` | the root to boot: `LABEL=`, `UUID=`, `PARTUUID=`, a node, or `net` |
| `psboot.dir=` | psboot's directory, `<file system>[:<directory>]`, the file system named as for `psboot.root=`; on the kernel command line only |
| `psboot.entry=` | the entry to boot, by its file name |
| `psboot.menu=` | seconds the menu waits (8); 0 for no menu |
| `psboot.wait=` | seconds to wait for the root (30) |
| `psboot.shell` | a shell on the console; not under Secure Boot |
| `psboot.theme=` | a theme's name |
| `psboot.ui=` | `text` or `kms` |
| `psboot.rotate=` | `90`, `180` or `270`: the menu turned clockwise, for a panel on its side the kernel does not know; `0` for none |
| `psboot.url=` | the list of entries for network boot (without it, PXE) |
| `psboot.uefi=0` | boot without U-Boot's UEFI (below) |
| `psboot.quiet=1` | its messages only in the kernel's log, and drivers' kernel lines off the console, until the menu, so a firmware's boot logo stays; on the kernel command line only |

Firmware comes from an OS on the disks: psboot points the kernel at the
first `(usr/)lib/firmware` it finds.

### Plugins

`*.psb` files (cpio archives) in psboot's directory, or one directory
below it (`psboot/plugins/`), are plugins: psboot unpacks them into its
root while it scans the disks. One brings modules, firmware, themes,
programs or code, and `etc/psboot/features/<name>` in it turns a feature
on. One built for another kernel version is left out.

Its code is a `no_std` shared object, `usr/lib/psboot/plugins/<name>.so`,
that psboot loads into itself and that has the hooks of a built-in
`psboot::Plugin`: psboot calls them in JSON, and the plugin calls psboot back
through one function (`crates/psboot-plugin`). It adds roots, kernel
arguments and items to the menu, changes the entry about to boot, runs work
on a thread of its own, and once its item is picked asks for lists and
prompts and hands back a kernel, initrd and command line to boot, or has
psboot restart the machine.
`plugins/files` is one: a read-only file browser that boots a kernel, UKI,
BLS entry file or ISO image, with exFAT, NTFS and ISO 9660. Its ISO images
item lists every `.iso` up to three folders deep, and the disks an image was
written to (dd), which boot by their own GRUB or ISOLINUX menu. An image boots by its GRUB
`boot/grub/loopback.cfg` (Ubuntu, Debian live, Arch and others ship one),
else by its GRUB or ISOLINUX menu with what tells its initrd where the image
is: `iso-scan/filename=` for dracut (Fedora) and casper (Ubuntu), `findiso=`
for live-boot (Debian), `img_dev= img_loop=` for archiso. The image has to be
on a file system that initrd reads (NTFS only with ntfs3 in it); an image
with no menu psboot knows opens in the browser. Start with the firmware, under
real UEFI, starts an image's own EFI boot loader instead (Windows' and other
images psboot cannot boot itself): psboot puts where the file is on its
partition in an EFI variable and restarts through the boot option it was
started by, and psboot-stub (its `chain` feature) makes the file a CD and
starts `EFI/BOOT/BOOTX64.EFI` from it. Not on btrfs; Windows' installer
has Install Windows instead.

`plugins/bootc` (`PSBOOT_BOOTC=<libpsboot_bootc.so>` and
`PSBOOT_LIVE=<psboot-live>` for `psboot-build`) runs a bootc container image
in memory: a name such as `quay.io/fedora/fedora-bootc:42` typed in the
Network menu's Other or Container image (only there `http://` for a
registry without TLS); one over https needs the `https` plugin. It pulls the image's layers for this
machine, checks each against its digest, and makes them one squashfs (LZ4)
in an initrd with `psboot-live` as its /init, which mounts it under an
overlay in memory and starts the image's systemd with the image's own
kernel and bootc's `kargs.d`. Log in leaves the image as it is (its own
first boot setup), or makes a user (an administrator, in wheel or sudo),
sets root's password, or logs root in on the consoles without one. Nothing
is written to a disk, and what changes is gone at the next boot. It needs about 2.4 times the compressed layers' size in memory, and
an image of at most 4 GiB unpacked.

`plugins/windows` (`PSBOOT_WINDOWS=<libpsboot_windows.so>`) puts Windows in
the menu for each FAT partition with `EFI/Microsoft/Boot/bootmgfw.efi`, on
a disk or a USB drive (Windows To Go). Picked, it sets BootNext to the
firmware's Boot#### for that file and restarts, and the firmware starts
Windows once; when the firmware has none, it makes one, which it deletes
the next time psboot runs. Real UEFI only, not U-Boot's.
A `.wim` (Windows PE) or a `.vhd`/`.vhdx` picked in the file browser starts
through that Windows' boot manager: psboot writes a BCD of its own, and after
a restart psboot-stub serves the boot manager, the BCD and, for a WIM, the WIM
and a `boot.sdi` (next to the WIM, else from Windows' own partitions) on a
read-only FAT disk in memory. A VHD has to be on NTFS, a WIM not on btrfs.
Install Windows, in an installer ISO's menu, does the same with the ISO's own boot
manager, boot.sdi and boot.wim (LZX), no Windows on the PC needed: psboot-stub
serves boot.wim with `winpe/`'s helper (`PSBOOT_WINPE=` for psboot-build) as its
`winpeshl.exe`, which mounts the ISO for Setup and starts the real one. The ISO
has to be on FAT, exFAT or NTFS; what the helper did is in `X:\psboot.log`.

Under Secure Boot a plugin brings programs and code only when signed with a
key whose certificate is in db or the MOK list (and not in dbx or MokListX):
`psboot-build sign <key.pem> <plugin.psb>...`. What its code hands over does
not boot then.

### Game pads

The `pad` plugin has the pads' drivers, which the kernel loads when it
finds one, and a profile for each kind in `usr/share/psboot/pads/`
(`crates/psboot-build/sets/pad` here). A pad without a profile does nothing
in the menu. A profile is a file like this one, and `pads/<name>` in
psboot's directory adds one:

```
id 045e:*          # vendor:product of the pads it is for, in hex; * is any
south A            # a button by its place, and what the pad calls it
north Y 0x134      # and its key code, where the driver's is not Linux's for that place
```

The places are `south` (pick), `east` (back), `north` (edit), `west`
(commands), `l1`, `r1`, `l2`, `r2`, `select` and `start`. The name is drawn
in the hints: `cross`, `circle`, `square` and `triangle` as shapes, any
other on a pill.

### Bluetooth pads and Wi-Fi

psboot reads no OS's pairings or Wi-Fi passwords and makes no pairings of
its own. It takes `/psboot/connection.json` from its initramfs (a loader
that starts it from memory puts it there) and `connection.json` put by hand
in its directory (`/boot/efi/EFI/psboot/connection.json`):

```json
{"version": 2,
 "devices": [{"peer": "A0:5A:5E:01:02:03", "name": "Wireless Controller", "type": 4, "key": "<32 hex digits>"}],
 "networks": [{"ssid": "Home", "psk": "correct horse"}, {"ssid": "Cafe"}]}
```

A paired pad connects when it is switched on (a DualSense: its PS button);
the `pad` plugin has its driver and buttons. The Wi-Fi icon lists
the networks around; a passphrase typed there is for that boot only.

### Network boot

With the `net` plugin psboot takes an address by DHCP and fetches a list of
BLS entry files, one a line, from `psboot.url=` (or the DHCP boot file when
it is a URL). In the menu they are behind one Network item, the last in
Advanced; `linux` and `initrd` are relative to the list and fetched when
the entry boots. `psboot.root=net` boots one without the disks' menu, and
with a menu the countdown is in Network. URLs are http://, tftp:// or one a
plugin takes. Without a URL psboot boots by PXE: from the DHCP boot server
(option 66 or next-server) by TFTP it reads PXELINUX's configuration beside
the boot file (`pxelinux.cfg/01-<MAC>`, the address in hex, `default`), and
its Linux entries (LABEL, KERNEL or LINUX, INITRD, APPEND, MENU LABEL,
DEFAULT, IPAPPEND 2) are the root's entries. It asks as a PXE client of
architecture 0 on x86 and 11 on ARM64 with user class `psboot`, so a server
can give psboot a list instead.

The Network item is there whenever psboot has an address, with or without
entries, and its last item, Other, asks for an address: the URL of such a
list or of a unified kernel image, which is fetched whole. Any other text
(an image's name, say) is for a plugin that takes it.

Nothing checks what DHCP, TFTP and http:// bring, so such an entry has a
warning on its icon, and picked in the menu it boots only after one more
yes. An entry is trusted when `psboot.url=` or the address typed in Other
names an https:// server, when a host boots it itself (`psboot.handoff=`: a browser's page is its network,
too), or under Secure Boot when it is a unified kernel image, which is
checked whole; of any other entry Secure Boot checks the kernel's signature
and nothing else. What `psboot.root=net` boots by itself, after the countdown or without
a menu, is not asked about. The `https` plugin (`plugins/https`,
about 1 MB, `PSBOOT_HTTPS=<libpsboot_https.so>` for `psboot-build`) takes
https:// URLs: rustls, checking the server against Mozilla's roots and the
PEM files in `/etc/psboot/certs/` (a plugin of your own; under Secure Boot a
signed one). A machine whose clock is not set checks certificates as of the
plugin's build.

### Themes

`themes/<name>/theme.toml` in psboot's directory, picked with
`psboot.theme=` or a file `theme` there. `themes/` here has two to start
from; what one leaves out is the built-in theme's. An entry's icon is
`.VolumeIcon.png`, `.svg` or `.icns` at the top of its file system, else
`<id>.svg` or `.png` for its os-release `ID` (`ID-VARIANT_ID` first,
`ID_LIKE` last) in the theme's `icons/` or in an icon pack
(`icons/<pack>/` in psboot's directory: every pack, or the ones the
theme's `icons.packs` names), else its os-release `LOGO`, else a letter.

## Without UEFI

`uefi/` builds U-Boot behind a kernel's header, `uboot-shim`: firmware or a
loader that starts a Linux kernel starts it, and U-Boot starts its initrd,
`psboot.efi`, through its UEFI. So the same psboot runs everywhere as an EFI
application, and the OS it boots has efivarfs and efibootmgr.

| Machine | |
|---|---|
| A BIOS PC | `psboot-build bios <disk> <uboot-shim> [<kernel arguments>]` writes the shim to the BIOS boot partition and its boot code to the MBR; U-Boot boots the ESP's `EFI/BOOT/BOOTX64.EFI` |
| An arm64 board whose firmware boots a kernel | `uefi/build.sh <out> aarch64`; on a Raspberry Pi 4 or 5, config.txt: `kernel=uboot-shim-aa64`, `initramfs psboot.efi followkernel` |
| Another machine | a crate of its own with `uboot_shim::shim!`, built with `SHIM=<crate> uefi/build.sh` (ps5-bootc has the PS5's) |

psboot started without UEFI and with the `uefi` plugin wraps the entry it
boots the same way. The variables the OS sets are kept in the root's
`boot/psboot/ubootefi.var`: psboot adds a unit to the entry's initrd that
saves them at shutdown, and writes nothing to the root itself. An initrd
without systemd needs the `uefi` plugin's `usr/lib/psboot/efivars` as the root's
`boot/psboot/init`.

A UKI built on `stub/`'s psboot-stub (`STUB=` for psboot-build) takes the
initrd a loader appends, and systemd-stub's addons (`loader/addons/`,
`<UKI>.extra.d/`) with their `.dtb` and `.ucode` sections.

## In a browser

psboot runs in [unkernel](https://github.com/pithings/unkernel), Linux
compiled to WebAssembly. There is no kexec there: with
`psboot.handoff=vsock:<port>` psboot sends the entry's kernel, initrd and
command line to the host (`web/host.mjs`), which boots them and comes back
to psboot when that kernel restarts. The page (`web/index.html`, on this
repository's GitHub Pages) shows the menu on a canvas, boots unkernel's
distributions and disk images picked from the computer, and installs a
container image with a kernel, an arm64 bootc image say, onto a disk kept in
IndexedDB. `web/registry-proxy/` is the Cloudflare Worker it reads
registries through. It needs JSPI: Chrome or Edge 137+, Firefox 153+,
Safari 27+.

## Build it, extend it

`build/kernel.sh` builds kernel.org's release in `kernel/version` with
`kernel/<arch>.config` (the kernel-bump workflow keeps both on kernel.org's
newest stable release: the newest of its series, a new series from its .3 on
or once its own series is end of life), and `psboot-build`
(`crates/psboot-build`, whose first lines list its arguments) makes the
images above from it or from a distribution's kernel.

What the initramfs and each plugin hold is a set, a directory in
`crates/psboot-build/sets`: `<name>/set` lists its modules and programs,
and what is under `<name>/files/` goes in as it is. `SETS=<directory>`
adds sets, or replaces the ones of the same name: a `.psb` with a
machine's drivers, themes or pad profiles needs no change to psboot.

```
dir drivers/gpu/drm/amd    # modules: a directory under kernel/ and all below it
files drivers/scsi         # the ones right in a directory
module simpledrm           # one by name, wherever it is
always hidp                # loaded whatever the devices
bin WPA_SUPPLICANT usr/sbin/wpa_supplicant   # a program: the variable that names the file, where it goes
```

`base` and `base-<arch>` are the initramfs' own.

`crates/psboot` is the binary and a library. Everything past finding roots,
listing entries and kexec (`psboot-core`) is a `psboot::Plugin`: the cargo
features `bootc`, `bt`, `commands`, `handoff`, `luks`, `lvm`, `net`,
`plugins`, `uefi` and `wifi` are each one, and a machine adds its own:

```rust
let mut plugins: Vec<&'static dyn psboot::Plugin> = vec![&MACHINE];
plugins.extend(psboot::builtin());
psboot::run("name", plugins)
```

## Test

`tests/qemu.sh` boots psboot in QEMU (UEFI, Secure Boot, BIOS, arm64) and
takes screenshots of its menu; `web/test.mjs` runs it in unkernel. CI runs
both on every pull request.

## License

[Apache-2.0](LICENSE). The menu's font is [Inter](https://rsms.me/inter/)
(`crates/psboot-ui/fonts`, OFL-1.1). The images on ghcr.io also carry Linux
(GPL-2.0-only: kernel.org's release in `kernel/version`, unmodified, with
`kernel/<arch>.config`) and BusyBox (GPL-2.0, Ubuntu's source package).
unkernel's SDK is MIT and its kernel GPL-2.0.
