//! A psboot plugin: Windows on a disk or a USB drive (Windows To Go) in the menu. Picked, the firmware starts its
//! boot manager after a restart, once (BootNext), through a Boot#### of its own when the firmware has none for it.
//! Real UEFI only: U-Boot's forgets its variables. Also WIMs, VHD(X)s and installer ISOs that the file browser hands it.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
pub mod bcd;

use psboot_efiboot::{self as efi, Part, Source, VARS, Vars};
use psboot_plugin::{self as host, Item, Picked, Place, Root};
use rustix::fs::Mode;

const BOOTMGR: &str = "EFI/Microsoft/Boot/bootmgfw.efi";
/// The Boot#### the plugin makes: gone again the next time psboot runs.
const MINE: &str = "Windows (psboot)";

struct Found {
    dev: String,
    part: Part,
    usb: bool,
}

/// What it found, once asked; hooks run on psboot's main thread.
struct Windows(UnsafeCell<Option<Vec<Found>>>);

unsafe impl Sync for Windows {}

static WINDOWS: Windows = Windows(UnsafeCell::new(None));

psboot_plugin::plugin!(WINDOWS);

impl Windows {
    fn found(&self) -> &[Found] {
        let f = unsafe { &mut *self.0.get() };
        f.get_or_insert_with(|| if efi::here() { look() } else { Vec::new() })
    }
}

impl host::Plugin for Windows {
    fn scanned(&self, _roots: &[Root]) {
        unsafe { *self.0.get() = None };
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
        let item = |f: &Found| {
            let name = f.dev.trim_start_matches("/dev/");
            let sub = if f.usb { format!("USB drive, {name}") } else { name.to_string() };
            Item { id: f.dev.clone(), title: "Windows".into(), sub, icon: "windows".into(), off: false }
        };
        self.found().iter().map(item).collect()
    }

    fn open(&self, file: &str) -> Option<Picked> {
        let ext = file.rsplit_once('.')?.1.to_ascii_lowercase();
        if !["wim", "vhd", "vhdx", "iso"].contains(&ext.as_str()) {
            return None;
        }
        let e = match ext.as_str() {
            _ if !efi::here() => "needs the PC's own UEFI firmware".into(),
            "iso" => setup(file),
            e => image(self.found(), file, e == "wim"),
        };
        host::tell("Cannot start Windows", &e);
        Some(Picked::Nothing)
    }

    fn picked(&self, _place: Place, id: &str) -> Picked {
        let Some(f) = self.found().iter().find(|f| f.dev == id) else { return Picked::Nothing };
        let file = format!("\\{}", BOOTMGR.replace('/', "\\"));
        let vars = Vars(VARS);
        let next = vars.boot_for(&f.part, &file, MINE).and_then(|n| {
            vars.set("BootNext", &n.to_le_bytes())?;
            Ok(n)
        });
        let e = match next {
            Ok(n) => {
                host::log(&format!("booting Windows on {}: {} next, after a restart", f.dev, efi::boot(n)));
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

/// Starts a WIM (Windows PE, from RAM) or a VHD(X) through the boot manager of the PC's Windows, after a restart:
/// psboot-stub serves it with a BCD of its own and the WIM on a read-only FAT disk. Returns why it did not.
fn image(found: &[Found], file: &str, wim: bool) -> String {
    let set = || -> Result<(), String> {
        let w = found.first().ok_or("no Windows on this PC to take its boot manager from")?;
        let top = host::mount(&w.dev)?;
        let mgr = efi::extents(&format!("{top}/{BOOTMGR}"))?;
        let name = file.rsplit('/').next().unwrap_or(file);
        let title = name.rsplit_once('.').map_or(name, |n| n.0);
        if wim {
            let sdi = sdi(file).ok_or("no boot.sdi next to it or on Windows' partitions")?;
            let (sdi_part, sdi) = on_partition(&sdi)?;
            let (part, wim) = on_partition(file)?;
            let store = bcd::store(title, &bcd::Dev::Ramdisk(&bcd::Dev::Boot, "\\sources\\boot.wim"))?;
            efi::Files(&[
                (BOOTMGR, Source::On(&w.part, &mgr)),
                ("EFI/Microsoft/Boot/BCD", Source::Bytes(&store)),
                ("boot/boot.sdi", Source::On(&sdi_part, &sdi)),
                ("sources/boot.wim", Source::On(&part, &wim)),
            ])
            .set(&Vars(VARS))
        } else {
            let (dev, mnt) = efi::device(file).ok_or("not on a disk partition")?;
            let ntfs = rustix::fs::statfs(file).is_ok_and(|s| [0x5346_544e, 0x7366_746e].contains(&(s.f_type as u64)));
            if !ntfs {
                return Err("Windows starts VHDs only from NTFS".into());
            }
            let path = file.strip_prefix(&mnt).ok_or("not under its mount point")?.replace('/', "\\");
            let store = bcd::store(title, &bcd::Dev::Vhd(&partition(&dev)?, &path))?;
            efi::Files(&[(BOOTMGR, Source::On(&w.part, &mgr)), ("EFI/Microsoft/Boot/BCD", Source::Bytes(&store))])
                .set(&Vars(VARS))
        }
    };
    if let Err(e) = set() {
        return e;
    }
    host::log(&format!("booting {file} through Windows' boot manager, after a restart"));
    host::restart()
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
    let find = |dir: &str, path: &str| {
        path.split('/').try_fold(dir.to_string(), |at, n| {
            let e = list(&at).into_iter().find(|f| f.eq_ignore_ascii_case(n))?;
            Some(format!("{at}/{e}"))
        })
    };
    let dir = file.rsplit_once('/').map_or(".", |d| d.0);
    find(dir, "boot.sdi").or_else(|| {
        host::disks().into_iter().filter(|d| d.kind == "ntfs" || d.kind == "ntfs3").find_map(|d| {
            let top = host::mount(&d.dev).ok()?;
            ["Windows/Boot/DVD/EFI/boot.sdi", "Recovery/WindowsRE/boot.sdi", "Windows/Boot/PXE/boot.sdi"]
                .into_iter()
                .find_map(|p| find(&top, p))
        })
    })
}

fn list(dir: &str) -> Vec<String> {
    use rustix::fs::{Dir, OFlags};
    let Ok(fd) = rustix::fs::open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) else {
        return Vec::new();
    };
    let Ok(mut d) = Dir::read_from(&fd) else { return Vec::new() };
    let mut out = Vec::new();
    while let Some(Ok(e)) = d.read() {
        out.push(e.file_name().to_string_lossy().into_owned());
    }
    out
}

#[cfg(target_arch = "x86_64")]
const LOADER: &str = "efi/boot/bootx64.efi";
#[cfg(not(target_arch = "x86_64"))]
const LOADER: &str = "efi/boot/bootaa64.efi";
/// psboot's installer helper (winpe/): psboot-stub makes it boot.wim's winpeshl.exe, which mounts the ISO.
const HELPER: &str = "/usr/lib/psboot/winpe.exe";
/// The longest ISO path the helper takes: its buffer of 1024 UTF-16 units holds a drive (`D:`) and a NUL too.
const HELPER_PATH: usize = 1021;

/// Starts Windows Setup from the installer ISO `file` after a restart: its boot manager, a BCD of the plugin's,
/// boot.sdi and its boot.wim with the helper in it, on psboot-stub's FAT disk. Returns why it did not.
fn setup(file: &str) -> String {
    let set = || -> Result<(), String> {
        let top = host::mount(file)?;
        let at = |p: &str| {
            p.split('/')
                .try_fold(top.clone(), |dir, n| {
                    let e = list(&dir).into_iter().find(|f| f.eq_ignore_ascii_case(n))?;
                    Some(format!("{dir}/{e}"))
                })
                .ok_or(format!("not Windows' installer: no {p}"))
        };
        let wim = at("sources/boot.wim")?;
        let (sdi, loader) = (at("boot/boot.sdi")?, at(LOADER)?);
        let (dev, mnt) = efi::device(file).ok_or("not on a disk partition")?;
        // FAT, exFAT, NTFS: what Windows reads the ISO from.
        let kind = rustix::fs::statfs(file).map_or(0, |s| s.f_type as u64);
        if ![0x4d44, 0x2011_bab0, 0x5346_544e, 0x7366_746e].contains(&kind) {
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
        let store = bcd::store("Windows Setup", &bcd::Dev::Ramdisk(&bcd::Dev::Boot, "\\sources\\boot.wim"))?;
        efi::Files(&[
            (BOOTMGR, Source::On(&part, &loader)),
            ("EFI/Microsoft/Boot/BCD", Source::Bytes(&store)),
            ("boot/boot.sdi", Source::On(&part, &sdi)),
            ("sources/boot.wim", Source::Wim(&part, &wim, &program)),
        ])
        .set(&Vars(VARS))
    };
    if let Err(e) = set() {
        return e;
    }
    host::log(&format!("booting {file} through its Windows Setup, after a restart"));
    host::restart()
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
    assert_eq!(within(&iso, 4000, 200), Some(alloc::vec![(5000, 96), (9000, 104)]));
    assert_eq!(within(&iso, 0, 10), Some(alloc::vec![(1000, 10)]));
    assert_eq!(within(&iso, 8000, 200), None);
}
