//! Addons ([`psboot_addon`]): unpacked from every file system as the disks are scanned; the drivers of a
//! feature are there when the initramfs or an addon names it.
use crate::{Plugin, Root};
use psboot_addon as addon;
use psboot_core::{firmware, modules};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Addons {
    new: AtomicBool,
}

pub static ADDONS: Addons = Addons { new: AtomicBool::new(false) };

impl Plugin for Addons {
    fn name(&self) -> &'static str {
        "addons"
    }

    fn has_modules(&self, group: &str) -> bool {
        addon::has(group)
    }

    /// The ones no device asks for, such as Bluetooth HID.
    fn load_modules(&self, group: &str) -> Vec<String> {
        modules::modprobe(&addon::modules(group));
        vec![]
    }

    fn scanning(&self, _dev: &Path, root: &Path) {
        if !addon::load(root).is_empty() {
            self.new.store(true, Ordering::Relaxed);
        }
    }

    fn scanned(&self, roots: &[Root]) {
        if self.new.swap(false, Ordering::Relaxed) {
            // Drivers from addons (Wi-Fi's) ask for their firmware as they load.
            firmware::from(&roots.iter().map(|r| r.dev.clone()).collect::<Vec<_>>());
            modules::coldplug();
        }
    }
}
