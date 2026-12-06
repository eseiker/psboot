//! Roots in LUKS volumes and on LVM ([`psboot_dm`]): logical volumes are made as the disks are looked at, a
//! locked volume asks its passphrase when no root is found or from the menu, and the entry's initrd gets the
//! passphrases.
use crate::Plugin;
#[cfg(feature = "luks")]
use crate::{Boot, Picked, Place, fail, log, title, ui};
#[cfg(feature = "luks")]
use psboot_dm::luks;
#[cfg(feature = "luks")]
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Volumes;

/// A passphrase opened a volume.
#[cfg(feature = "luks")]
static OPENED: AtomicBool = AtomicBool::new(false);

fn activate() {
    #[cfg(feature = "lvm")]
    psboot_dm::lvm::activate();
}

/// Asks for a passphrase until a locked LUKS volume opens with it, then makes the logical volumes on what
/// opened; false when none did.
#[cfg(feature = "luks")]
fn unlock() -> bool {
    let mut note = String::new();
    for _ in 0..3 {
        let locked = luks::locked();
        if locked.is_empty() {
            return false;
        }
        let names: Vec<String> = locked
            .iter()
            .map(|v| if v.label.is_empty() { v.dev.display().to_string() } else { v.label.clone() })
            .collect();
        let label = format!("Passphrase for {}", names.join(", "));
        log!("{label}?");
        let Some(pass) = ui::ask(title(), &label, &note) else { return false };
        let mut opened = false;
        for v in &locked {
            match v.open(pass.as_bytes()) {
                Ok(o) => opened |= o,
                Err(e) => log!("{}: {e}", v.dev.display()),
            }
        }
        if opened {
            OPENED.store(true, Ordering::Relaxed);
            activate();
            return true;
        }
        log!("wrong passphrase");
        note = "Wrong passphrase".into();
    }
    false
}

impl Plugin for Volumes {
    fn name(&self) -> &'static str {
        "volumes"
    }

    fn devices(&self) {
        activate();
    }

    #[cfg(feature = "luks")]
    fn unlock(&self) -> Option<bool> {
        (!luks::locked().is_empty()).then(unlock)
    }

    #[cfg(feature = "luks")]
    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Entries || luks::locked().is_empty() {
            return vec![];
        }
        let look = ui::Look::system("locked", "Locked", ui::accent::SYSTEM);
        vec![ui::Item { title: "Unlock encrypted volumes".into(), look, ..Default::default() }]
    }

    #[cfg(feature = "luks")]
    fn picked(&self, _place: Place, _n: usize) -> Picked {
        if unlock() { Picked::Rescan } else { Picked::Nothing }
    }

    #[cfg(feature = "luks")]
    fn prepare(&self, b: &mut Boot) {
        if !b.trusted {
            if OPENED.load(Ordering::Relaxed) {
                log!("the LUKS passphrases are not given to {}: not a disk's entry as it is", b.title);
            }
            return;
        }
        b.initrd =
            luks::with_keys(&b.initrd, &b.dev).unwrap_or_else(|e| fail(format!("cannot add the passphrases: {e}")));
    }
}
