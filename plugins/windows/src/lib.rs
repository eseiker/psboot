//! A psboot plugin: Windows on a disk or a USB drive (Windows To Go) in the menu. Picked, the firmware starts its
//! boot manager after a restart, once (BootNext), through a Boot#### of its own when the firmware has none for it.
//! Real UEFI only: U-Boot's forgets its variables.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use psboot_efiboot::{self as efi, Part, VARS, Vars};
use psboot_plugin::{self as host, Item, Picked, Place, Root};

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
