//! The entry booted with UEFI ([`psboot_efi`]), unless psboot.uefi=0: through U-Boot behind a shim, the
//! entry on an ESP image.
use crate::{Boot, MNT, Plugin, exec_boot, log};
use psboot_efi as efi;
use std::path::Path;

pub struct Uefi;

impl Plugin for Uefi {
    fn name(&self) -> &'static str {
        "uefi"
    }

    fn options(&self) -> &'static [&'static str] {
        &["uefi"]
    }

    fn found(&self, dev: &Path) {
        if psboot_core::option("uefi").as_deref() != Some("0") {
            efi::restore_from(dev)
        }
    }

    fn boot(&self, b: &Boot) {
        if psboot_core::option("uefi").as_deref() == Some("0") {
            return;
        }
        match efi::wrap(
            Path::new(MNT),
            &b.dev,
            &b.kernel,
            &b.initrd,
            &b.options.join(" "),
            Path::new("/tmp/psboot-efi"),
        ) {
            Ok(Some(w)) => {
                if w.shim {
                    log!("booting through UEFI: {} with the entry on an ESP", w.kernel.display());
                }
                exec_boot(b, &w.kernel, &w.initrd, &w.cmdline)
            }
            Ok(None) => {}
            Err(e) => log!("cannot make the ESP image ({e}); booting without UEFI"),
        }
    }
}
