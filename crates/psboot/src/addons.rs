//! Addons ([`psboot_addon`]): unpacked from psboot's own directories ([`home`]) when the scan of the disks
//! comes to them; the drivers of a feature are there when the initramfs or an addon names it.
use crate::{Plugin, Root};
use psboot_addon as addon;
use psboot_core::{firmware, home, modules};
use std::path::{Path, PathBuf};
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

    fn scanning(&self, dev: &Path, root: &Path) {
        let dirs: Vec<PathBuf> = home::on(dev, root).iter().map(|d| root.join(d)).collect();
        if !addon::load(&dirs).is_empty() {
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
