# psboot

<p align="center"><img src=".github/logo-readme.svg" alt="" width="185"></p>

PSBoot is a Pluggable Substrate Bootloader: a Linux kernel and a small initramfs that find the BLS entries and
unified kernel images on every disk (LUKS and LVM included, all read-only), show a menu, and kexec the one picked.
Under Secure Boot it boots only signed kernels, and with a TPM it measures what it boots as systemd-boot and
systemd-stub do; when a measurement fails, nothing sealed to those PCRs opens. A file system without either is
offered too: the Linux entries of its `grub.cfg`, else the kernels in its `/boot` beside their initrds
(`auto-linux-<kernel file>`, the same kernel again `…@2`).

It aims to be compatible with systemd-boot: it boots what systemd-boot would, reads `loader.conf`, takes its keys,
keeps the Boot Loader Interface for `bootctl` and `systemctl`, loads its drivers (`EFI/systemd/drivers/`), and
gives a UKI what systemd-stub would. Where it does otherwise without this file saying so, that is a bug. It does
say so of these: an EFI program that is not Linux (an entry's `efi`, `auto-efi-shell`, `auto-efi-default`,
`auto-osx`) starts after a restart, which only real UEFI firmware can do; so does Windows, always, as if
`reboot-for-bitlocker` were `yes`; `console-mode` is set at every boot, not only when the menu shows; `beep` is
silent under Secure Boot; `r` and `R` change no resolution, as the menu keeps the mode the kernel got;
`LoaderTimeExecUSec`, set from Linux when the entry's kernel starts, is there only under uboot-shim, where the times
count from the shim's start: on real UEFI it would be a write to NVRAM at every boot, and the loader time
`systemd-analyze` shows there, from an ACPI FPDT, ends when psboot's kernel starts; `LoaderTimeMenuUSec`, read by
nothing, is not set; a UKI's `.dtbauto` is chosen by the DeviceTree psboot's kernel has, a panel in its hardware
IDs is the one Linux finds connected, not the firmware's EDID, and psboot's own UKI's by the DeviceTree alone. An
entry's `$name`s, which GRUB fills in and systemd-boot keeps as they are (Fedora's `$tuned_initrd`), are filled in
from the `grub2/grubenv` of its file system when it has one, as GRUB does.

## Files

The [nightly release](https://github.com/psboot-dev/psboot/releases/tag/nightly) (their sha256s in `SHA256SUMS`) and
`ghcr.io/psboot-dev/psboot:latest`, also tagged with the commit's first 12 digits (`podman artifact pull`), hold, for
x86_64 and arm64, unsigned:

| File | |
|---|---|
| `psboot-<arch>.zip` | what an ESP needs, to unpack at its top (the release only): the `.efi` as `EFI/BOOT/BOOT<X64\|AA64>.EFI`, the plugins that are not in it in `psboot/plugins/`, `psboot/uboot-shim` |
| `psboot-<arch>.efi` | a unified kernel image, for UEFI |
| `psboot-<arch>.linux`, `.initrd` | for what starts a kernel itself (SYSLINUX, U-Boot's extlinux.conf) |
| `psboot-<arch>-minimal.efi`, `-minimal.initrd` | disks, USB, input and file systems only |
| `psboot-<arch>-<name>.psb` | plugins (below) |
| `psbootctl-<arch>` | installs and manages psboot from Linux (below); each `.efi` has it too |

## Install

To try it, unpack `psboot-x86_64.zip` onto a FAT USB drive, or copy `psboot-x86_64.efi` there as
`EFI/BOOT/BOOTX64.EFI` (arm64: `BOOTAA64.EFI`). Next to another boot loader, from Linux, the `.efi` installs itself:

```sh
sudo sh psboot-x86_64.efi install
```

As a shell script it puts `psbootctl` in `/usr/local/bin` (a user's: `~/.local/bin`; `PSBOOTCTL_DIR=` elsewhere; it
takes `gzip`) and runs it, which puts psboot on the ESP as `EFI/psboot/psboot.efi`, first in the firmware's boot
order; without EFI variables or under U-Boot as `EFI/BOOT/BOOTX64.EFI`. Then `psbootctl` shows what is there and
what booted, and `psbootctl --help` the rest: `update`, `remove`, `config`, `once`, and `bootctl`'s `set-default`,
`set-oneshot` and `set-timeout` for systems without it. `psbootctl-<arch>` in the release is the same program.

`psbootctl --graceful update <psboot.efi>` works as `bootctl --graceful update` does in systemd-boot-update.service:
an OS image that ships psboot.efi runs it every boot, and it replaces the copies on the ESP only with a newer one (by
the UKI's `.psbver` section, else psboot-stub's version), never an older one after a rollback; `psboot/uboot-shim`
comes along from beside it.

`bootctl status` shows it under "Boot Loaders Listed in EFI Variables"; under "Available Boot Loaders on ESP", with
its version, only from `EFI/BOOT`.

In the menu `e` edits an entry for one boot and `c` opens a command line (`help`); under Secure Boot there is no
editor or shell. systemd-boot's keys work too (`h` lists them): `d`/`D` keep the entry as the default and `t`/`T` the
countdown in EFI variables.

## Options

Options are read from its kernel command line, then `config` in its directory (the command line's `set`, `unset`
and `save` write it, and `psbootctl config`), then the EFI variable `PsbootOptionsOneShot`, removed once read (without EFI variables
there is none); later ones win. Other words are kernel arguments for every entry it boots, by design: its own
command line's too (a loader's `cmdline.txt`, say), and under Secure Boot only those; a signed UKI with a command
line of its own takes none then, as with systemd-stub. Its directory is the one
`psboot.efi` was started from, then `psboot/` at the top of that file system: psboot reads its config, plugins,
themes and `connection.json` only there. Options for the next boot only, from Linux:

```sh
sudo psbootctl once psboot.entry=fedora.conf quiet
```

The menu waits as long as `psboot.menu=`, then `bootctl set-timeout`, then loader.conf's `timeout` says. When
none does, or the last two say 0 (`menu-hidden`), there is no menu, as in systemd-boot, unless a key is held as
psboot starts (on a serial console, one typed before) or as psboot-stub starts it from the firmware, which
has its keyboard sooner than Linux on some machines, no root is found, or an entry did not start. loader.conf's `preferred`, `default`, `editor`,
`beep` (a PC's speaker; not under Secure Boot), `log-level` (below `info`, psboot's lines are in the kernel's
log only; `debug` shows what it passed over), `auto-entries`, `auto-firmware`,
`auto-reboot`, `auto-poweroff` and `reboot-on-error` (without it `no`: back to the menu) are systemd-boot's, and
Windows, macOS, the firmware's setup, Restart and Shut down have its ids (`auto-windows`, `auto-osx`,
`auto-reboot-to-firmware-setup`, `auto-reboot`, `auto-poweroff`) for `bootctl` and `systemctl reboot
--boot-loader-entry=`; the last three only for one boot. `console-mode` (and `LoaderConfigConsoleMode` before it)
is set by psboot's stub, when the firmware started it, before the kernel takes the screen over: the menu shows
it where the firmware's text modes differ in resolution and no graphics driver takes the screen.

| Option | |
|---|---|
| `psboot.root=` | the root to boot: `LABEL=`, `UUID=`, `PARTUUID=`, a node, or `net`; not found, nothing boots by itself. Without it: the first root by its partition type, on the disk psboot was started from, then removable and USB disks, then the rest |
| `psboot.dir=` | its directory, `<file system>[:<directory>]`, else the EFI variables name it; psboot-stub, as the boot loader, adds it too, for a Linux that cannot read those; kernel command line only |
| `psboot.entry=` | the entry to boot, by its file name, not its place in the menu; or `auto-windows` |
| `psboot.menu=` | seconds the menu waits; 0 for no menu, whatever is held |
| `psboot.wait=` | seconds to wait for the root (30) |
| `psboot.shell` | a shell on the console; not under Secure Boot |
| `psboot.theme=` | `themes/<name>/theme.toml` in its directory (this repository's `themes/` has two; the release has none) |
| `psboot.ui=` | `text`, `kms` or `fb` (KMS comes first where fb0 is simpledrm's or another firmware framebuffer's) |
| `psboot.rotate=` | `0`, `90`, `180` or `270`: the menu turned clockwise |
| `psboot.keymap=` | keyboard layout: `us` (default); `de`, `fr`, `gb`, `es`, `it`, `dvorak` from the `keymap` plugin |
| `psboot.url=` | a list of BLS entry files for network boot (without it, PXE) |
| `psboot.handoff=vsock:<port>` | a host boots the entry (psboot in a browser) |
| `psboot.uefi=0` | boot without U-Boot's UEFI |
| `psboot.uefi.entry=` | the entry for this boot, as `psboot.entry=`, on `uboot-shim`'s command line: it sets LoaderEntryOneShot |
| `psboot.quiet=1` | its messages and drivers' only in the kernel's log, so a boot logo stays until the menu; on the console again for a shell or a failure; kernel command line only |
| `psboot.logo_log=0` | no log over the firmware's boot logo (by default the logo stays as the background, scaled to the screen, the kernel's log and psboot's drawn over it from the top left, until the menu, a shell or a failure has the screen); kernel command line only |
| `psboot.count=always` | count boots (`+3`, systemd-boot's boot counting) without EFI variables too |

An entry whose boot psboot counts gets `psboot.counted=<file system UUID>:<path>`: the entry file as renamed, its
path from the top of the file system (a btrfs one's top level), for the system to rename it once it is up, as
systemd-bless-boot does with LoaderBootCountPath. Without EFI variables nothing else tells it, so psboot counts
only with `psboot.count=always`, and not a signed UKI whose own command line takes no argument. An entry out of
tries is shown "(failed)" and sorted last.

A UKI it boots gets what systemd-stub would give it: its microcode first in the initrd; on arm64 its `.dtbauto` for
the machine (by the compatible of the DeviceTree psboot's kernel has, else by hardware ID through its `.hwids`), else
its `.dtb`; the credentials, extensions and addons (`*.addon.efi`, under Secure Boot only signed ones) beside it and
in its partition's `loader/`; the SMBIOS command line; and its PCR signature and public key, os-release and profile in
`/.extra`.

## Plugins

`*.psb` files in its directory or one below it (`psboot/plugins/`) bring drivers, firmware, themes, programs or
code (`crates/psboot-plugin`); under Secure Boot firmware, keymaps, programs and code only when signed
(`psboot-build sign`).

- `bt`: Bluetooth game pads
- `pad`: game pads' drivers and button profiles (`pads/<name>` in its directory adds one); a pad no profile fits goes
  by place with an Xbox pad's names, and a pad's left stick works as its d-pad
- `keymap`: keyboard layouts for `psboot.keymap=`
- `net`: network boot from `psboot.url=`, the DHCP boot file, or PXE
- `wifi`: the same over Wi-Fi
- `https`: `https://` URLs, checked against Mozilla's roots and `/etc/psboot/certs/*.pem`
- `files`: a file browser that boots a kernel, UKI, BLS entry file or ISO image
- `bootc`: a bootc container image from its registry, run in memory, its files labelled from its own SELinux policy
  (permissive by default; enforcing when picked)
- `windows`: Windows, WIMs, VHDs and installer ISOs, started by the firmware after a restart (real UEFI only);
  Windows by the boot option it made for itself where there is one (systemd-boot's `reboot-for-bitlocker`)
- `macos` (arm64): macOS and the other systems in an Apple Silicon Mac's boot picker, started by iBoot after a
  restart (asahi-bless's `--next`), when psboot came from m1n1; not psboot's own stub, which m1n1's
  `/chosen/apfs-preboot-uuid` names (psboot-asahi's and aurora-silicon's m1n1 pass it on), else the small APFS
  container next to the ESP
- `uefi` (x86_64): U-Boot's UEFI for the entry when psboot was started without UEFI

Network boot, what is trusted: an entry whose files come from an `https://` server that `psboot.url=`, an address
typed in the menu, or the `uki-url` of an entry on a disk or in such a list names (the `https` plugin checks the
server; a redirect stays on https), one through `psboot.handoff=`, and under Secure Boot a signed UKI from anywhere.
Every other one (http, TFTP, PXE, a server only DHCP named) gets a warning badge and boots after a confirmation,
or unasked when the configuration picks it: `psboot.root=net` with the countdown, or `psboot.entry=`. A list's
line `sha256 <file> <hex>` pins a file its entries name (kernel, initrd, UKI, or an entry file): psboot refuses a
download that differs. Pins come with the list, so they leave its entries' trust as it is; a file an https list
names that is not on https must be pinned. Under Secure Boot `psboot.url=` counts only on the kernel's own command
line, every kernel must be signed and a plugin hands psboot nothing to boot (a container image); an entry's initrd
and arguments are not checked, on the network as on a disk.

Pairings and Wi-Fi networks come only from `/psboot/connection.json` in its initramfs (put there by a loader) or
`connection.json` in its directory; Wi-Fi PSKs and Bluetooth link keys in that file are plain text on the ESP:

```json
{"version": 2,
 "devices": [{"peer": "A0:5A:5E:01:02:03", "name": "Wireless Controller", "type": 4, "key": "<32 hex digits>"}],
 "networks": [{"ssid": "Home", "psk": "correct horse"}]}
```

A keymap, `/usr/share/psboot/keymaps/<name>` from the initramfs or a plugin (never a disk's other files), has a line
for each key that types: its evdev name without `KEY_` (`Q`, `1`, `MINUS`, `102ND`) or code, then what it types
plain, with Shift, with AltGr (Right Alt) and with both: a character, `U+<hex>` (`U+002D` for `-`), or `-` for
nothing. `#` starts a comment line. Caps Lock is Shift on the keys whose Shift types their character in capitals.
There are no dead keys: such a key types its accent at once, without waiting for the next key. The keyboard on the
screen stays US.

## Without UEFI, in a browser

`uefi/build.sh` builds `uboot-shim`, U-Boot behind a Linux kernel's header, which starts its initrd `psboot.efi`
through UEFI: on a BIOS PC (`psboot-build bios <disk> <uboot-shim>`), a board whose firmware boots a kernel (a
Raspberry Pi, untested: `kernel=psboot/uboot-shim`, `initramfs psboot.efi followkernel`), or with a machine's own
crate (`SHIM=`).
The release's archives have it as `psboot/uboot-shim`.
Apple Silicon Macs start psboot through m1n1 and Asahi's U-Boot: [psboot-asahi](https://github.com/psboot-dev/psboot-asahi)
builds both and an installer.

In a browser psboot runs in [unkernel](https://github.com/pithings/unkernel) and hands the entry to the page
(`web/`, on this repository's GitHub Pages: [psboot.dev](https://psboot.dev)) with `psboot.handoff=`.

## Build

```sh
bash build/kernel.sh work/kernel
sh build/rust.sh x86_64
cargo run -p psboot-build -- target/x86_64-unknown-linux-musl/release/psboot work/kernel out
```

`psboot-build` without arguments prints its usage. What the initramfs and each plugin hold is a set in
`crates/psboot-build/sets` (`SETS=<dir>` adds or replaces sets): `<name>/files/` goes in as it is, with its
modes (a `files/init` in the initramfs replaces psboot's), and `<name>/set` lists the rest. `INITRD_ONLY=1` makes
the initramfs and plugins alone, also from a tree without modules; `PLUGINS=<set>,...` names the plugins to make.

```
dir drivers/gpu/drm/amd    # modules: a directory under kernel/ and all below it
files drivers/scsi         # the ones right in a directory
module simpledrm           # one by name
always hidp                # loaded whatever the devices
bin WPA_SUPPLICANT usr/sbin/wpa_supplicant   # a program: the variable naming the file, where it goes
```

`crates/psboot`'s cargo features `bootc`, `bt`, `commands`, `handoff`, `luks`, `lvm`, `net`, `plugins`, `svg`,
`uefi` and `wifi` are its built-in plugins.

## Test

`tests/qemu.sh` boots psboot in QEMU and `web/test.mjs` in unkernel; CI runs the first on every pull request and the
second on those that change `web/`, `crates/`, `Cargo.toml`, `Cargo.lock` or CI itself.

## License

[Apache-2.0](LICENSE). The menu's font is [Inter](https://rsms.me/inter/) (`crates/psboot-ui/fonts`, OFL-1.1), the log's
over the boot logo [Terminus Font](https://terminus-font.sourceforge.net/) (`crates/psboot-ui/fonts/terminus`,
OFL-1.1). The release's files and the images on ghcr.io also carry Linux (GPL-2.0-only: kernel.org's release in
`kernel/version`, unmodified, with `kernel/<arch>.config`) and BusyBox (GPL-2.0, Ubuntu's source package).
unkernel's SDK is MIT and its kernel GPL-2.0. The logo's Tux is Larry Ewing's, drawn in vector by Garrett LeSage
([garrett/Tux](https://github.com/garrett/Tux), CC0) and flattened.
