//! A psboot plugin: Windows on a disk or USB drive, started once by the firmware (BootNext) after a restart, by the
//! boot option Windows made for itself where there is one, so that a TPM measures what it does without psboot
//! (systemd-boot's reboot-for-bitlocker); also WIMs, VHD(X)s and installer ISOs the file browser hands it. Real
//! UEFI only.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
pub mod bcd;

use psboot_efiboot::{self as efi, Part, Source, VARS, Vars, magic};
use psboot_plugin::{self as host, Item, Picked, Place, Root};
use rustix::fs::Mode;

const BOOTMGR: &str = "EFI/Microsoft/Boot/bootmgfw.efi";
/// The Boot#### the plugin makes where the firmware has none for that Windows: gone again the next time psboot
/// runs.
const MINE: &str = "Windows (psboot)";
/// The file systems Windows starts a VHD from.
const NTFS: [u64; 2] = [magic::NTFS, magic::NTFS3];

#[derive(Clone)]
struct Found {
    dev: String,
    part: Part,
    usb: bool,
}

/// The `n`th Windows as the Boot Loader Interface names it: systemd-boot's `auto-windows`, then `auto-windows-2`.
fn id(n: usize) -> String {
    if n == 0 { "auto-windows".into() } else { format!("auto-windows-{}", n + 1) }
}

/// What it found, once asked.
struct Windows(host::Lock<Option<Vec<Found>>>);

static WINDOWS: Windows = Windows(host::Lock::new(None));

psboot_plugin::plugin!(WINDOWS);

impl Windows {
    fn found(&self) -> Vec<Found> {
        if let Some(found) = self.0.with(|f| f.clone()) {
            return found;
        }
        let found = if efi::here() { look() } else { Vec::new() };
        self.0.with(|f| *f = Some(found.clone()));
        found
    }
}

impl host::Plugin for Windows {
    fn scanned(&self, _roots: &[Root]) {
        self.0.with(|f| *f = None);
        if efi::here()
            && let Err(e) = Vars(VARS).remove(MINE)
        {
            host::log(&format!("windows: {e}"));
        }
    }

    fn items(&self, place: Place) -> Vec<Item> {
        if place != Place::Entries {
            return Vec::new();
        }
        let item = |(n, f): (usize, &Found)| {
            let name = f.dev.trim_start_matches("/dev/");
            let sub = if f.usb { format!("USB drive, {name}") } else { name.to_string() };
            Item { id: id(n), title: "Windows".into(), sub, icon: "windows".into(), off: false }
        };
        self.found().iter().enumerate().map(item).collect()
    }

    fn open(&self, file: &str) -> Option<Picked> {
        let ext = file.rsplit_once('.')?.1;
        let target = TARGETS.iter().find(|(e, _)| e.eq_ignore_ascii_case(ext))?.1;
        let e =
            if efi::here() { start(&self.found(), file, target) } else { "needs the PC's own UEFI firmware".into() };
        host::tell("Cannot start Windows", &e);
        Some(Picked::Nothing)
    }

    fn picked(&self, _place: Place, id: &str) -> Picked {
        let found = self.found();
        let Some(f) = (0..found.len()).find(|&n| self::id(n) == id).map(|n| &found[n]) else { return Picked::Nothing };
        let file = format!("\\{}", BOOTMGR.replace('/', "\\"));
        let vars = Vars(VARS);
        let next = vars.boot_for(&f.part, &file, MINE).and_then(|(n, own)| {
            vars.set("BootNext", &n.to_le_bytes())?;
            Ok((n, own))
        });
        let e = match next {
            Ok((n, own)) => {
                // What was there says its name: Windows' own most of the time.
                let own = own.map_or(String::new(), |desc| format!(" ({desc})"));
                host::log(&format!("booting Windows on {}: {}{own} next, after a restart", f.dev, efi::boot(n)));
                host::restart()
            }
            Err(e) => e,
        };
        host::tell("Cannot start Windows", &e);
        Picked::Nothing
    }
}

/// The FAT partitions with Windows' boot manager.
fn look() -> Vec<Found> {
    let mut found = Vec::new();
    for d in host::disks().into_iter().filter(|d| d.kind == "vfat") {
        let Some((part, usb)) = efi::partition(&d.dev) else { continue };
        if host::mount(&d.dev).is_ok_and(|top| rustix::fs::stat(format!("{top}/{BOOTMGR}")).is_ok()) {
            host::log(&format!("windows: {BOOTMGR} on {}", d.dev));
            found.push(Found { dev: d.dev, part, usb });
        }
    }
    found
}

/// What a file handed over starts as.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    /// Windows PE, from RAM.
    Wim,
    Vhd,
    /// Windows' installer ISO.
    Setup,
}

const TARGETS: [(&str, Target); 4] =
    [("wim", Target::Wim), ("vhd", Target::Vhd), ("vhdx", Target::Vhd), ("iso", Target::Setup)];

/// The files on psboot-stub's FAT disk, the boot manager first.
type Disk = Vec<(&'static str, Source)>;

const BCD: &str = "EFI/Microsoft/Boot/BCD";
const SDI: &str = "boot/boot.sdi";
const BOOT_WIM: &str = "sources/boot.wim";
/// The BCD's device for [`BOOT_WIM`].
const RAMDISK: bcd::Dev = bcd::Dev::Ramdisk(&bcd::Dev::Boot, "\\sources\\boot.wim");
/// Where Windows keeps a boot.sdi, for a WIM without one next to it.
const SDI_ON_WINDOWS: [&str; 3] =
    ["Windows/Boot/DVD/EFI/boot.sdi", "Recovery/WindowsRE/boot.sdi", "Windows/Boot/PXE/boot.sdi"];

/// Starts `file` as `target` after a restart, from a read-only FAT disk psboot-stub makes. Returns why it did not.
fn start(found: &[Found], file: &str, target: Target) -> String {
    let disk = match target {
        Target::Wim => wim(found, file),
        Target::Vhd => vhd(found, file),
        Target::Setup => setup(file),
    };
    if let Err(e) = disk.and_then(|d| efi::Files(&d).set(&Vars(VARS))) {
        return e;
    }
    let through = if target == Target::Setup { "its Windows Setup" } else { "Windows' boot manager" };
    host::log(&format!("booting {file} through {through}, after a restart"));
    host::restart()
}

/// The boot manager of the PC's Windows, and a BCD that starts `dev` as `title`.
fn manager(found: &[Found], title: &str, dev: &bcd::Dev) -> Result<Disk, String> {
    let w = found.first().ok_or("no Windows on this PC to take its boot manager from")?;
    let top = host::mount(&w.dev)?;
    let mgr = efi::extents(&format!("{top}/{BOOTMGR}"))?;
    Ok(vec![(BOOTMGR, Source::On(w.part.clone(), mgr)), (BCD, Source::Bytes(bcd::store(title, dev)?))])
}

/// The file's name without its extension.
fn title(file: &str) -> &str {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.rsplit_once('.').map_or(name, |n| n.0)
}

fn wim(found: &[Found], file: &str) -> Result<Disk, String> {
    let mut disk = manager(found, title(file), &RAMDISK)?;
    let sdi = sdi(file).ok_or("no boot.sdi next to it or on Windows' partitions")?;
    let (sdi_part, sdi) = on_partition(&sdi)?;
    let (part, wim) = on_partition(file)?;
    disk.extend([(SDI, Source::On(sdi_part, sdi)), (BOOT_WIM, Source::On(part, wim))]);
    Ok(disk)
}

fn vhd(found: &[Found], file: &str) -> Result<Disk, String> {
    let (dev, mnt) = efi::device(file).ok_or("not on a disk partition")?;
    if !NTFS.contains(&efi::fs_type(file)) {
        return Err("Windows starts VHDs only from NTFS".into());
    }
    let path = file.strip_prefix(&mnt).ok_or("not under its mount point")?.replace('/', "\\");
    manager(found, title(file), &bcd::Dev::Vhd(&partition(&dev)?, &path))
}

/// The partition a file is on and where the file is there.
fn on_partition(file: &str) -> Result<(Part, Vec<(u64, u64)>), String> {
    let (dev, _) = efi::device(file).ok_or(format!("{file}: not on a disk partition"))?;
    let (part, _) = efi::partition(&dev).ok_or(format!("{dev}: not a partition the firmware knows"))?;
    Ok((part, efi::extents(file)?))
}

/// A partition as the BCD names it: GPT by its and its disk's GUIDs, MBR by its offset and the disk's signature.
fn partition(dev: &str) -> Result<bcd::Dev<'static>, String> {
    let (part, _) = efi::partition(dev).ok_or(format!("{dev}: not a partition the firmware knows"))?;
    let (disk, sector, _) = efi::disk(dev).ok_or(format!("{dev}: no disk"))?;
    let mut id = [0; 16];
    if part.gpt {
        // The GPT header's disk GUID, at 56 in LBA 1.
        let fd = rustix::fs::open(&disk, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| format!("{disk}: {e}"))?;
        if rustix::io::pread(&fd, &mut id, sector + 56).ok() != Some(16) {
            return Err(format!("{disk}: cannot read its GPT"));
        }
        Ok(bcd::Dev::Part { gpt: true, part: part.sig, disk: id })
    } else {
        let mut at = [0; 16];
        at[..8].copy_from_slice(&(part.start * sector).to_le_bytes());
        id[..4].copy_from_slice(&part.sig[..4]);
        Ok(bcd::Dev::Part { gpt: false, part: at, disk: id })
    }
}

/// boot.sdi, which a WIM boots with: next to it, else from Windows' own partitions.
fn sdi(file: &str) -> Option<String> {
    let dir = file.rsplit_once('/').map_or(".", |d| d.0);
    efi::find_any_case(dir, "boot.sdi").or_else(|| {
        host::disks().into_iter().filter(|d| d.kind == "ntfs" || d.kind == "ntfs3").find_map(|d| {
            let top = host::mount(&d.dev).ok()?;
            SDI_ON_WINDOWS.into_iter().find_map(|p| efi::find_any_case(&top, p))
        })
    })
}

/// psboot's installer helper (winpe/): psboot-stub makes it boot.wim's winpeshl.exe, which mounts the ISO.
const HELPER: &str = "/usr/lib/psboot/winpe.exe";
/// The longest ISO path the helper takes: its buffer of 1024 UTF-16 units holds a drive (`D:`) and a NUL too.
const HELPER_PATH: usize = 1021;

/// Windows Setup from the installer ISO `file`: its boot manager, a BCD of the plugin's, boot.sdi and its boot.wim
/// with the helper in it.
fn setup(file: &str) -> Result<Disk, String> {
    let top = host::mount(file)?;
    let at = |p: &str| efi::find_any_case(&top, p).ok_or(format!("not Windows' installer: no {p}"));
    let wim = at(BOOT_WIM)?;
    let (sdi, loader) = (at(SDI)?, at(efi::REMOVABLE_LOADER)?);
    let (dev, mnt) = efi::device(file).ok_or("not on a disk partition")?;
    if ![magic::MSDOS, magic::EXFAT, magic::NTFS, magic::NTFS3].contains(&efi::fs_type(file)) {
        return Err("Windows Setup reads the ISO only from FAT, exFAT or NTFS".into());
    }
    let (part, iso) = on_partition(file)?;
    let piece = |p: &str| -> Result<Vec<(u64, u64)>, String> {
        let (off, len) = efi::block(p)?;
        within(&iso, off, len).ok_or(format!("{p}: not in the ISO"))
    };
    let (wim, sdi, loader) = (piece(&wim)?, piece(&sdi)?, piece(&loader)?);
    starts(&dev, &loader, b"MZ")?;
    starts(&dev, &wim, b"MSWIM")?;
    let helper = read(HELPER).ok_or("psboot has no installer helper (winpe.exe)")?;
    let path = file.strip_prefix(&mnt).ok_or("not under its mount point")?.replace('/', "\\");
    if path.encode_utf16().count() > HELPER_PATH {
        return Err("the ISO's path is too long for Windows Setup's helper".into());
    }
    let mut params = file_size(file).to_le_bytes().to_vec();
    params.extend(path.encode_utf16().flat_map(u16::to_le_bytes));
    let mut program = helper;
    program.extend(&params);
    program.extend((params.len() as u32).to_le_bytes());
    Ok(vec![
        (BOOTMGR, Source::On(part.clone(), loader)),
        (BCD, Source::Bytes(bcd::store("Windows Setup", &RAMDISK)?)),
        (SDI, Source::On(part.clone(), sdi)),
        (BOOT_WIM, Source::Wim(part, wim, program)),
    ])
}

fn file_size(p: &str) -> u64 {
    rustix::fs::stat(p).map_or(0, |s| s.st_size as u64)
}

/// The device's pieces of `len` bytes at `off` in a file that is `extents` there.
fn within(extents: &[(u64, u64)], mut off: u64, mut len: u64) -> Option<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    for &(at, n) in extents {
        if len == 0 {
            break;
        }
        if off >= n {
            off -= n;
            continue;
        }
        let k = (n - off).min(len);
        out.push((at + off, k));
        (off, len) = (0, len - k);
    }
    (len == 0).then_some(out)
}

/// Whether the device has `magic` where `extents` start.
fn starts(dev: &str, extents: &[(u64, u64)], magic: &[u8]) -> Result<(), String> {
    let fd = rustix::fs::open(dev, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC, Mode::empty())
        .map_err(|e| format!("{dev}: {e}"))?;
    let mut b = [0u8; 8];
    let at = extents.first().map_or(0, |e| e.0);
    match rustix::io::pread(&fd, &mut b[..magic.len()], at) {
        Ok(n) if n == magic.len() && &b[..n] == magic => Ok(()),
        _ => Err(format!("{dev}: the ISO is not where its file system says ({at})")),
    }
}

fn read(p: &str) -> Option<Vec<u8>> {
    let fd = rustix::fs::open(p, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut out = Vec::new();
    let mut b = [0u8; 4096];
    loop {
        match rustix::io::read(&fd, &mut b).ok()? {
            0 => return Some(out),
            n => out.extend(&b[..n]),
        }
    }
}

#[cfg(test)]
#[test]
fn pieces() {
    let iso = [(1000, 4096), (9000, 4096)];
    assert_eq!(within(&iso, 4000, 200), Some(vec![(5000, 96), (9000, 104)]));
    assert_eq!(within(&iso, 0, 10), Some(vec![(1000, 10)]));
    assert_eq!(within(&iso, 8000, 200), None);
}
