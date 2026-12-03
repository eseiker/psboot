//! Roots in LUKS volumes and on LVM: logical volumes are made as the disks are looked at, a locked volume asks
//! its passphrase when no root is found or from the menu, and the entry's initrd gets the passphrases.
use crate::{Boot, Picked, Place, Plugin, fail, log, title, ui};
use psboot_core::{luks, lvm};

pub struct Volumes;

/// Asks for a passphrase until a locked LUKS volume opens with it, then makes the logical volumes on what
/// opened; false when none did.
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
            lvm::activate();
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
        lvm::activate();
    }

    fn unlock(&self) -> Option<bool> {
        (!luks::locked().is_empty()).then(unlock)
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Entries || luks::locked().is_empty() {
            return vec![];
        }
        let look = ui::Look::system("locked", "Locked", 0x6b7280);
        vec![ui::Item { title: "Unlock encrypted volumes".into(), look, ..Default::default() }]
    }

    fn picked(&self, _place: Place, _n: usize) -> Picked {
        if unlock() { Picked::Rescan } else { Picked::Nothing }
    }

    fn prepare(&self, b: &mut Boot) {
        b.initrd =
            luks::with_keys(&b.initrd, &b.dev).unwrap_or_else(|e| fail(format!("cannot add the passphrases: {e}")));
    }
}
