# psboot

psboot is substrate bootloader: a Linux kernel and a small initramfs that
find the boot entries on every disk, show a menu, and kexec the one picked.
It came out of [ps5-bootc](https://github.com/eseiker/ps5-bootc), whose
PS5 stage-1 (`ps5boot`) is psboot with the PS5's part on top.

- BLS entries in `/boot/loader/entries` or `loader/entries` (also ones
  naming a `uki`) and unified kernel images in `EFI/Linux`, in
  systemd-boot's order. So it boots Fedora, bootc (ostree, or composefs
  with systemd-boot's ESP), not Windows or Ubuntu's GRUB menu. A UKI is
  split into kernel and initrd for the kexec. An entry without `root=` gets
  the first root partition of its architecture on its disk, as systemd's
  gpt-auto would find it.
- File systems are mounted read-only without replaying their journals
  while it lists entries.
- Roots on LVM (linear and striped LVs) and in LUKS1 and LUKS2 volumes, all
  opened read-only. When the root it looks for is not found and a volume is
  locked, it asks for the passphrase on the screen or the console; the menu
  has an item to unlock others. The passphrases go on to the entry's initrd
  as `/etc/cryptsetup-keys.d/luks-<UUID>.key`.
- Under Secure Boot the kernel is locked down and kexec loads only kernels
  signed by a key it trusts: built in, in the firmware's db, or in shim's
  MOK list. Started by a distribution's shim (psboot's UKI as
  `grubx64.efi` next to it, signed with a key enrolled with `mokutil`), it
  boots that distribution's signed kernels. psboot says when it refuses one.
- The menu: every root's entries as icons, the default one highlighted,
  picked with arrows and Enter, a mouse, a touchpad or a tablet; `c` or a
  pad's square opens a command line in the same prompt (`help` lists it):
  GRUB's `root`, `linux`, `initrd` and `boot` boot a kernel typed by hand,
  `set`, `unset` and `save` change `psboot/config`, and any other line runs
  by `sh` with its output shown; `sh` alone opens a shell on the console,
  whose `exit` comes back to the menu. `psboot/config`, on the first file
  system with a `psboot/` directory, holds kernel command line words read
  after the kernel's own: psboot's options (`psboot.menu=3`) and kernel
  arguments for every entry. `e` or a pad's triangle edits the entry's kernel arguments for
  this boot (not when locked down): typed on a keyboard or the one on the
  screen, the caret moved with the arrows, Home and End, or L1 and R1
  (L2 is Shift, R2 Enter, as on the PS5's keyboard). An entry's icon is `.VolumeIcon.png`, `.svg` or `.icns` at the
  top of its file system, else the theme's for its os-release `ID`, else
  its os-release `LOGO`, else a letter in its `ANSI_COLOR`. Themes change
  the colours, background, fonts and icons (below). It draws on `/dev/fb0`, else through KMS; without either,
  text on the serial console with the terminal's arrow keys and Enter.

## Use it

The [nightly release](https://github.com/eseiker/psboot/releases/tag/nightly)
and `ghcr.io/eseiker/psboot:latest`, both replaced on each push to main,
hold for x86_64 and arm64 what `psboot-build` (`crates/psboot-build`) makes
on its own kernel: `psboot-<arch>.efi`, a unified
kernel image for UEFI, `psboot-<arch>.linux` with `psboot-<arch>.initrd`
for anything that starts a kernel itself (SYSLINUX, U-Boot), the same
minimal as `psboot-<arch>-minimal.efi` and `psboot-<arch>-minimal.initrd`,
and the addons `psboot-<arch>-bt.psb` (Bluetooth), `psboot-<arch>-net.psb`
(wired network), `psboot-<arch>-wifi.psb` (Wi-Fi, with wpa_supplicant),
`psboot-<arch>-files.psb` (a file browser, below) and,
on x86_64, `psboot-x86_64-uefi.psb` (U-Boot's UEFI). The minimal initramfs
has psboot and the modules for disks, USB, input and file systems (on arm64
also SoC USB, PHYs, clocks and the like), which psboot loads as devices
show up; the other has Bluetooth, wired network and Wi-Fi too. Firmware
comes from an OS on the disks: with the menu up, psboot points the kernel at the first
`(usr/)lib/firmware` it finds. Secure Boot has to be off for these unsigned
images.

The kernel is kernel.org's release named in `kernel/version`, built by
`build/kernel.sh` with `kernel/<arch>.config` (`make savedefconfig`'s
output). Built in is what starting it and the menu need (EFI stub,
kexec_file, the firmware's framebuffer, serial console); the rest are
modules in the initramfs and the addons. `build/kernel.sh update <version>`
moves the config to a new release (olddefconfig, then savedefconfig), and
a build fails when the release drops an option the config names.

```sh
podman artifact pull ghcr.io/eseiker/psboot:latest
mkdir psboot && podman artifact extract ghcr.io/eseiker/psboot:latest psboot
```

To try it on a UEFI machine, copy `psboot-x86_64.efi` to
`EFI/BOOT/BOOTX64.EFI` (arm64: `psboot-aarch64.efi` to `BOOTAA64.EFI`) on a
FAT USB drive and start that from the firmware's boot menu. To install it
next to the boot loader there is, on the ESP (`/boot/efi` on Fedora and
bootc; `--part` is its partition number):

```sh
sudo install -D psboot-x86_64.efi /boot/efi/EFI/psboot/psboot.efi
sudo efibootmgr --create --disk /dev/nvme0n1 --part 1 --label psboot \
    --loader '\EFI\psboot\psboot.efi' --unicode 'psboot.menu=5'
```

That puts it first in the boot order; `efibootmgr --bootnum <n>
--delete-bootnum` takes it out. `--unicode` gives psboot's arguments
(`psboot.root=`, `psboot.entry=`, `psboot.menu=`, `psboot.shell`,
`psboot.url=`; any other
is added to the entry's). Copy a new `psboot.efi` over the old one to
update it.

Addons turn features on without a new image: `psboot/addons/*.psb` (cpio
archives, zstd or not) on any file system psboot looks at (the ESP next to
`psboot.efi`, say) are unpacked into its root while it scans the disks, and
it loads the drivers they bring for the devices there are.
`etc/psboot/features/<name>` in one turns that feature on and lists the
modules to load that no device asks for (`hidp` for `bt`). An addon whose
`lib/modules/<version>` is not the running kernel's is left out. For the
Bluetooth pad in the menu with the minimal image, copy `psboot-<arch>-bt.psb` to
`psboot/addons/` next to `psboot.efi`. `WITH=bt psboot-build ...` puts it
in the initramfs instead (`NAME=` names the initramfs and UKI), and `FIRMWARE=1` puts the firmware its drivers name
in the addon, for machines with no OS on the disks. The Wi-Fi addon takes
`WPA_SUPPLICANT=<static wpa_supplicant>`, which `build/hostap.sh` builds.

An addon is a plugin, and its code is a `no_std` shared object,
`usr/lib/psboot/plugins/<name>.so`, which psboot loads into itself as GRUB
loads its modules: it maps the segments, applies the relocations and gives
the few symbols it needs (`memcpy` and the like). A plugin calls psboot
through one function, in JSON (`crates/psboot-plugin`): it adds items, and
once one is picked it asks psboot to show lists and prompts, to mount a
disk read-only, then hands it a kernel, initrd and command line to boot.
Only psboot draws. Their items are in **Advanced**, the last entry of the
menu, with the command line. Plugins build apart from the crates, in
`plugins/` (`cargo build --release --manifest-path plugins/Cargo.toml --target
<arch>-unknown-linux-gnu`). `plugins/files` (`psboot-<arch>-files.psb`,
`PSBOOT_FILES=<libpsboot_files.so>` for `psboot-build`) browses every file
system read-only and boots a kernel, a unified kernel image or a BLS entry
file found there. What plugins hand over does not boot under Secure Boot.

Under Secure Boot an addon brings programs or plugins only when signed with
a Secure Boot key: one whose certificate is in db or shim's MOK list and not
in dbx or MokListX (which also revoke an addon by its SHA-256). Unsigned,
it may have only modules (the kernel checks them), firmware, features and
themes. `psboot-build` signs its addons with the UKI's key from
`UKIFY_ARGS`, and `psboot-build sign <key.pem> <addon.psb>...` signs others:
an RSA PKCS#1 v1.5 SHA-256 signature of the file, appended. psboot has no
crypto of its own: it hands the certificates to the kernel in a keyring of
its own and has it check the signature.

psboot reads no OS's pairings or Wi-Fi passwords. It takes what a payload
that loads it from memory hands over in its initramfs,
`/psboot/connection.json`, in the layout of ps5-linux-loader's
`ps5-bt-sync.json` with Wi-Fi networks added:

```json
{"version": 2,
 "devices": [{"peer": "A0:5A:5E:01:02:03", "name": "Wireless Controller", "type": 4, "key": "<32 hex digits>"}],
 "networks": [{"ssid": "Home", "psk": "correct horse"}, {"ssid": "Cafe"}]}
```

The same file may also be put, by hand, in `psboot/connection.json` on the
file system with the addons (`/boot/psboot/` to an OS that mounts it on
/boot); psboot never writes there and makes no pairings of its own. To export pairings on Linux, as
root:

```sh
for f in /var/lib/bluetooth/*/*/info; do
    key=$(sed -n '/^\[LinkKey\]/,/^\[/s/^Key=//p' "$f") && [ -n "$key" ] || continue
    type=$(sed -n '/^\[LinkKey\]/,/^\[/s/^Type=//p' "$f")
    printf '{"peer": "%s", "type": %s, "key": "%s"}\n' "$(basename "$(dirname "$f")")" "$type" "$key"
done | paste -sd, - | sed 's/.*/{"version": 2, "devices": [&]}/' > /boot/psboot/connection.json
```

A paired pad connects when its PS button is pressed. A Wi-Fi passphrase
typed in the menu is for that boot only.

With the network addon psboot also boots from an HTTP server, as PXE
would: it takes an address by DHCP on the first link with a cable,
fetches a list of BLS entry files, one a line, from `psboot.url=<URL>` (or
the DHCP server's boot file when that is an http URL), and shows them as
one more root. The entries' `linux` and `initrd` are relative to the list
too, and are fetched when one boots; `psboot.root=net` boots one without
the disks' menu. Plain HTTP: under Secure Boot kexec still checks the
kernel's signature. With the Wi-Fi addon too it joins the Wi-Fi networks
(WPA2, WPA3, open) in a `connection.json`; the Wi-Fi icon, there
while no cable is in, lists the networks around (Other network… takes a
hidden one's name) and asks for a passphrase on a keyboard, then shows the
network's entries. Networks handed over are looked for even when hidden.

```
psboot.url=http://10.0.0.1/psboot/entries.txt
  entries.txt                  loader/entries/fedora.conf
  loader/entries/fedora.conf   linux /vmlinuz, initrd /initramfs.img
  vmlinuz, initramfs.img
```

Themes: `psboot/themes/<name>/theme.toml` on any file system psboot looks
at, picked with `psboot.theme=<name>` or a file `psboot/theme` holding the
name. What a theme leaves out is the built-in one's; `themes/` has two.

```toml
[background]
top = "#3a3f47"        # a gradient, darker at the corners
bottom = "#16181c"
vignette = 0.45
image = "bg.png"       # or a picture (PNG, SVG) covering the screen
[colors]
text = "#f5f6f8"
dim = "#a3a9b3"
selection = "#ffffff"
selection_alpha = 0.14
[layout]
selection = "tile"     # tile, ring or underline
icon = 150             # px at 1080 lines
title = false
[fonts]
regular = "a.ttf"
bold = "b.ttf"
[icons]
packs = "mine"         # psboot/icons/mine/ after the theme's own icons/
```

Icons are `<id>.svg` or `<id>.png`, by os-release `ID` with `VARIANT_ID`
(`fedora-kinoite.svg`), `ID`, then `ID_LIKE`; `network.svg` and
`locked.svg` replace psboot's own.

A board whose U-Boot has no UEFI (`bootefi`) starts the other two, for
example from `extlinux/extlinux.conf` on its boot partition:

```
LABEL psboot
    LINUX /psboot-aarch64.linux
    INITRD /psboot-aarch64.initrd
    FDTDIR /dtbs
    APPEND console=ttyS2,1500000
```

The kernel psboot boots gets the same device tree (kexec passes it on); a
BLS entry's `devicetree` is not used. The board needs psboot's kernel to
support it: `kernel/aarch64.config` has Rockchip, Broadcom (Raspberry Pi),
Amlogic, Allwinner and NXP i.MX SoCs.

On a machine with no UEFI at all (a BIOS PC, a PS5), the OS can still get one
from U-Boot. The `uefi` addon (`UBOOT_SHIM=<uboot-shim>`, from
`uefi/build.sh`, in Rust with a little assembly; `PS5=1` for the PS5) has U-Boot
behind a bzImage header; with it, psboot started without UEFI kexecs that
shim with an ESP image holding the entry's kernel and initrd and
`boot/psboot/ubootefi.var`, and U-Boot starts the kernel through its EFI
stub with the same arguments. `psboot.uefi=0` boots without
it; a root's own `boot/psboot/uboot-shim` goes first (to try another U-Boot).
The shim can also start psboot itself, as a loader would start a kernel,
with psboot as the initrd: its UKI, or its kernel (EFI stub) with its
initrd after it. What follows the PE file is its initrd, so a loader's
appended cpio reaches psboot too; a UKI takes it when built on `stub/`'s
psboot-stub (`STUB=` for psboot-build; systemd-stub keeps to its own
initrd). psboot-stub also takes systemd-stub's addons (`*.addon.efi` in
`loader/addons/` and `<UKI>.extra.d/`, made with `ukify`; under Secure
Boot only signed ones) and its `.dtb`, `.dtbauto` and `.ucode` sections:
a board whose firmware's DeviceTree needs replacing gets a `.dtb` addon
on its own ESP. psboot then
runs on U-Boot's UEFI and boots entries with kexec, which keeps it, and
puts the root's saved variables back through efivarfs first. So everywhere
the same psboot starts as an EFI application; only what is under it
differs. An initrd that is an ESP image instead has U-Boot start its
`EFI/BOOT/BOOTX64.EFI`, else its `vmlinuz` with its `initrd.img`, and what
follows the image goes after `initrd.img`.
A BIOS PC starts the shim from its disk: `psboot-build bios <disk>
<uboot-shim> [<kernel arguments>]` writes the shim to the disk's BIOS boot
partition (GPT; on an MBR disk, the gap before the first partition) and its
boot code, the shim's first 440 bytes, to the MBR. The shim reads the rest of
itself through the BIOS, and U-Boot boots the ESP's `EFI/BOOT/BOOTX64.EFI`
(psboot.efi) with those arguments.
An arm64 board whose firmware boots a Linux kernel (a Raspberry Pi's, a
vendor U-Boot's extlinux.conf, ...) gets `uefi/build.sh <out> aarch64`: U-Boot
as an arm64 kernel Image, for no board in particular, that runs on the
DeviceTree the firmware gives it and boots its initrd, psboot.efi, through
its UEFI with the firmware's kernel arguments. On a Raspberry Pi 4 or 5,
config.txt: `kernel=uboot-shim-aa64` and `initramfs psboot.efi followkernel`.
Where the CPUs wait on a spin table (no PSCI), which Linux cannot hand back
for a kexec, psboot-stub adds `nr_cpus=1`: psboot runs on one CPU and the
next kernel starts the rest.
A root's `boot/psboot/once` holds arguments for the next boot only, for when
the boot loader's command line is out of the OS's reach. Its words come after
psboot/config's, for this boot: psboot's (`psboot.`, or the platform's prefix,
e.g. `ps5boot.hop=0`) as options, the rest to the kernel (and the shim).
psboot removes it before booting, so a boot it breaks is not tried again.
The OS has efivarfs and efibootmgr. To keep its variables, psboot adds the
addon's `efivars` script and a unit to the initrd on the ESP; psboot writes
nothing to the root for it. systemd in the initrd runs it, and it puts a unit
in `/run` that, at shutdown, copies the `VarToFile` variable, without its
first 4 bytes, to the root's `boot/psboot/ubootefi.var`
(`/sysroot/boot/psboot` on bootc systems). The OS needs no changes. For an
initrd without systemd, put that script (`crates/psboot-build/src/efivars.sh`)
at the root's `boot/psboot/init`: when it is there, psboot boots the entry
with `init=` pointing at it instead (the entry's own `init=` becomes
`psboot.init=`), and it adds the unit before starting the real init.

A PS5 shows nothing until the OS's amdgpu does, so the PS5 build has U-Boot
show its steps on the power LED (through the Salina's ICC, which the shim finds): blue
(preboot), white (bootcmd), orange (ESP found), blue+white (blkmap created),
blue+orange (ESP mapped), white+orange (EFI set up), all three (bootefi), off
(no bootefi ran). A hang leaves the colour of the last step.

## In a browser

psboot also runs in [unkernel](https://github.com/pithings/unkernel), Linux
compiled to WebAssembly, which runs arm64 programs as they are. There is no
kexec: with `psboot.handoff=vsock:<port>` psboot sends the entry's kernel,
initrd and command line to the host on that vsock port and restarts, and
the host boots them. `web/host.mjs` is that host, for a page or Node: it
starts psboot (`web/psboot-init` and an arm64 psboot over unkernel's base
initramfs), boots the entry it gets with a runtime that takes its kernel,
and goes back to psboot when that kernel restarts. An entry's `linux` can
be a WebAssembly kernel, booted as it is, or an arm64 Linux kernel:
unkernel's kernel boots in its place with the entry's initramfs (unpacked to
cpio on the host) and command line, where psboot has written `root=` as a
device node, since udev does not name unkernel's disks by UUID. bootc
installs of fedora-bootc and centos-bootc (ostree backend, ext4) boot to a
login prompt this way; the composefs backend needs fs-verity, which
unkernel's kernel lacks.
`web/test.mjs` boots a test disk this way under Node 24, and the manual
workflow `bootc-arm64` a bootc install.

The page (`web/index.html`, on this repository's GitHub Pages from main)
shows psboot's menu on a canvas and the console in a terminal. psboot
boots from the network there: the page answers its HTTP for `psboot.web`
with its own files, and `entries.txt` lists unkernel's Alpine and Debian
(an entry's `web.image=` names the distro image the page attaches when it
boots) and unkernel's shell. It also gets the sample disk, Alpine for arm64
with its own kernel and initramfs (`web/alpine-arm64.sh`), and any disk
images picked from the computer, read over HTTP as they are used. It needs a browser with JSPI: Chrome or Edge 137+, Firefox 153+,
Safari 27+. `web/build.sh` makes it.

A container image with a kernel, such as an arm64 bootc image, can be
typed in on the page too. The page reads it through the registry proxy
below, top layer first, dropping what upper layers replace or white out
(`web/container.mjs`), and a stage in unkernel (`web/pull`) unpacks it onto
an empty ext4 disk kept in IndexedDB and writes an entry for its kernel and
initramfs, with `rw enforcing=0` and no root password. psboot then boots it
on unkernel's kernel, and the disk stays for the next visit.
`web/container-test.mjs` does this with a local registry, and the manual
workflow `bootc-pull` with real images (`web/login.mjs <psboot> <image>`).

`web/registry-proxy/` is a Cloudflare Worker for reading public container
images from a page, which registries' missing CORS headers prevent: GET and
HEAD of `/<registry>/v2/…` for ghcr.io, quay.io and docker.io, with the
anonymous token taken and blob redirects followed in the Worker, for the
origins in `ORIGINS` and localhost. `npx wrangler deploy` there deploys it.

## As a library

`crates/psboot` is the binary and a library: a platform implements
`psboot::Platform` (where roots are, extra menu items, what to do before
the kexec) and calls `psboot::run`. Its cargo features, all on by default:
`bt` (a Bluetooth pad in the menu), `net` (network boot), `wifi`, `luks`, `lvm`, `svg` (SVG icons, about
1 MB of the 3.4 MB binary) and `handoff` (psboot in a browser). ps5-bootc's `ps5boot` does that; it
depends on this repository through Cargo's git dependencies.

| Crate | |
|---|---|
| `psboot-blk` | GPT, file system superblocks, finding a root (no libblkid) |
| `psboot-core` | roots, BLS entries, UKIs, LVM, LUKS, kexec, modules |
| `psboot-ui` | the menu: fb0, KMS, text; evdev input and pointer |
| `psboot-bt` | a Bluetooth game pad without bluetoothd |
| `psboot-net` | DHCP, DNS and HTTP for network boot |
| `psboot` | the boot flow and `Platform` |

## Test

`tests/qemu.sh` boots psboot in QEMU (UEFI, Secure Boot, BIOS, arm64) and
takes screenshots of its menu, `web/test.mjs` runs it in unkernel; CI runs
them on every pull request
(`.github/workflows/tests.yml`).

## License

[Apache-2.0](LICENSE). The menu's font is [Inter](https://rsms.me/inter/)
by Rasmus Andersson (`crates/psboot-ui/fonts`, OFL-1.1). The images on
ghcr.io also carry GPL-2.0-only (Linux: kernel.org's source of the release in
`kernel/version`, unmodified, with `kernel/<arch>.config`) and GPL-2.0
(BusyBox, Ubuntu's source package). unkernel's SDK
is MIT and its kernel GPL-2.0.
