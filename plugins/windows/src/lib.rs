//! A psboot plugin: Windows on a disk or a USB drive (Windows To Go) in the menu. Picked, the firmware starts its
//! boot manager after a restart, once (BootNext), through a Boot#### of its own when the firmware has none for it.
//! Real UEFI only: U-Boot's forgets its variables. Also WIMs and VHD(X)s the file browser hands it ([`image`]).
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
        let wim = match ext.as_str() {
            "wim" => true,
            "vhd" | "vhdx" => false,
            _ => return None,
        };
        let e = if efi::here() { image(self.found(), file, wim) } else { "needs the PC's own UEFI firmware".into() };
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
            let store = bcd::store(title, &bcd::Dev::Ramdisk(&bcd::Dev::Boot, "\\sources\\boot.wim"));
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
            let store = bcd::store(title, &bcd::Dev::Vhd(&partition(&dev)?, &path));
            efi::Files(&[(BOOTMGR, Source::On(&w.part, &mgr)), ("EFI/Microsoft/Boot/BCD", Source::Bytes(&store))])
                .set(&Vars(VARS))
        }
    };
    if let Err(e) = set() {
        return e;
    }
    host::log(&format!("starting {file} through Windows' boot manager, after a restart"));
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
