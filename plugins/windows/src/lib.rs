//! A psboot plugin: Windows on a disk or a USB drive (Windows To Go) in the menu. Picked, the firmware starts its
//! boot manager after a restart, once (BootNext), through a Boot#### of its own when the firmware has none for it.
//! Real UEFI only: U-Boot's forgets its variables.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use efi::{Part, Vars};
use psboot_plugin::{self as host, Item, Picked, Place, Root};
use rustix::fs::{self as fs, Mode, OFlags};

mod efi;

const BOOTMGR: &str = "EFI/Microsoft/Boot/bootmgfw.efi";
const VARS: &str = "/sys/firmware/efi/efivars";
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
        f.get_or_insert_with(|| if efi_vars() { look() } else { Vec::new() })
    }
}

impl host::Plugin for Windows {
    fn scanned(&self, _roots: &[Root]) {
        unsafe { *self.0.get() = None };
        if efi_vars()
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

/// The firmware's variables, not U-Boot's.
fn efi_vars() -> bool {
    !list(VARS).is_empty() && !exists(&format!("{VARS}/VarToFile-b2ac5fc9-92b7-4acd-aeac-11e818c3130c"))
}

/// The FAT partitions with Windows' boot manager.
fn look() -> Vec<Found> {
    let mut found = Vec::new();
    for d in host::disks().into_iter().filter(|d| d.kind == "vfat") {
        let Some((part, usb)) = partition(&d.dev) else { continue };
        if host::mount(&d.dev).is_ok_and(|top| exists(&format!("{top}/{BOOTMGR}"))) {
            host::log(&format!("windows: {BOOTMGR} on {}", d.dev));
            found.push(Found { dev: d.dev, part, usb });
        }
    }
    found
}

/// The partition `dev` as Linux sees it, and whether it is on USB.
fn partition(dev: &str) -> Option<(Part, bool)> {
    let sys = format!("/sys/class/block/{}", dev.rsplit('/').next()?);
    let uevent = read(&format!("{sys}/uevent"))?;
    let key = |k: &str| uevent.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
    let num = |f: &str| read(&format!("{sys}/{f}"))?.trim().parse::<u64>().ok();
    let link = fs::readlink(sys.as_str(), Vec::new()).ok()?.into_string().ok()?;
    let disk = link.rsplit('/').nth(1)?;
    let sector = read(&format!("/sys/class/block/{disk}/queue/logical_block_size"))
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&s| s >= 512)
        .unwrap_or(512);
    let at = |n: u64| n * 512 / sector;
    let part = Part::new(key("PARTUUID")?, key("PARTN")?.parse().ok()?, at(num("start")?), at(num("size")?))?;
    Some((part, link.contains("/usb")))
}

fn exists(p: &str) -> bool {
    fs::stat(p).is_ok()
}

fn read(p: &str) -> Option<String> {
    let fd = fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut b = alloc::vec![0; 4096];
    let n = rustix::io::read(&fd, &mut b).ok()?;
    b.truncate(n);
    String::from_utf8(b).ok()
}

/// Its entries' names.
pub(crate) fn list(dir: &str) -> Vec<String> {
    let Ok(fd) = fs::open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) else {
        return Vec::new();
    };
    let Ok(mut d) = fs::Dir::read_from(&fd) else { return Vec::new() };
    let mut out = Vec::new();
    while let Some(Ok(e)) = d.read() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n != "." && n != ".." {
            out.push(n);
        }
    }
    out
}
