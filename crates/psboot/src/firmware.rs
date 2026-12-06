//! The firmware's own, as systemd-boot offers them: its setup, behind the power icon when it can boot into it
//! (OsIndicationsSupported), as `systemctl reboot --firmware-setup` asks; under U-Boot, whose setup psboot is
//! (uefi/u-boot.patch says it has one), that asks for psboot's menu, which then waits; and Secure Boot keys enrolled from the
//! boot partition's loader/keys/<name>/ (loader.conf's secure-boot-enroll, [`bli::enroll`]) while it is in setup
//! mode: an entry for each, and "auto" by itself where that is safe (a virtual machine), or forced. Not under
//! U-Boot, which takes authenticated variables only before an OS starts.
use crate::bli::{self, Mode};
use crate::{Picked, Place, Plugin, Power, fail, log, reboot, title, ui};
use psboot_core::efivar;
use std::fs;

const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const SECURITY_DB: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
/// OsIndications' boot into the firmware's setup.
const BOOT_TO_FW_UI: u64 = 1;
/// Non-volatile, for boot and runtime services, written with a time-based authentication.
const AUTHENTICATED: u32 = efivar::NV_BS_RT | 0x20;

pub struct Firmware;

/// A global variable's value, past its attributes.
fn global(name: &str) -> Option<Vec<u8>> {
    let v = fs::read(efivar::path(&format!("{name}-{GLOBAL}"))).ok()?;
    Some(v.get(4..)?.to_vec())
}

fn number(name: &str) -> u64 {
    global(name).map_or(0, |v| v.iter().take(8).rev().fold(0, |n, &b| n << 8 | b as u64))
}

/// Whether it can boot into its setup: not U-Boot's, which is psboot.
fn setup_ui() -> bool {
    efivar::there() && number("OsIndicationsSupported") & BOOT_TO_FW_UI != 0 && !efivar::uboot()
}

fn set_indications(value: u64) -> std::io::Result<()> {
    let path = efivar::path(&format!("OsIndications-{GLOBAL}"));
    if value == 0 {
        return efivar::unset(&path);
    }
    efivar::set(&path, &[&efivar::NV_BS_RT.to_le_bytes()[..], &value.to_le_bytes()].concat())
}

/// The keys to offer: in setup mode (or audit mode), not under U-Boot.
fn offered() -> &'static [bli::Keys] {
    let e = bli::enroll();
    let open = efivar::there() && (number("SetupMode") == 1 || number("AuditMode") == 1);
    if e.mode == Mode::Off || e.keys.is_empty() || !open || efivar::uboot() { &[] } else { &e.keys }
}

/// Writes `k`'s variables, db first and PK last, which ends setup mode; then restarts or shuts down as
/// loader.conf says. Returns why it did not.
fn enroll(k: &bli::Keys) -> String {
    for name in ["db", "dbx", "KEK", "PK"] {
        let Some((_, data)) = k.vars.iter().find(|(v, _)| *v == name) else { continue };
        // A PK without a signature needs the firmware's custom mode, which only its setup can turn on.
        if name == "PK" && data.get(16..20).is_some_and(|s| u32::from_le_bytes(s.try_into().unwrap()) <= 24) {
            return format!("{}: its PK.auth is not signed", k.name);
        }
        let vendor = if name.starts_with("db") { SECURITY_DB } else { GLOBAL };
        let value = [&AUTHENTICATED.to_le_bytes()[..], data].concat();
        if let Err(e) = efivar::set(&efivar::path(&format!("{name}-{vendor}")), &value) {
            return format!("cannot enroll the Secure Boot keys of {}: {name}: {e}", k.name);
        }
    }
    let off = bli::enroll().shut_down;
    log!("Secure Boot keys of {} enrolled; {}", k.name, if off { "shutting down" } else { "restarting" });
    reboot(if off { Power::Off } else { Power::Restart })
}

/// The keys named "auto", enrolled before the menu when it is safe or forced; asked about for the seconds
/// loader.conf gives where it is not safe.
pub fn auto(screen: bool) {
    let e = bli::enroll();
    let Some(k) = offered().iter().find(|k| k.name.eq_ignore_ascii_case("auto")) else { return };
    let safe = psboot_core::extras::virtual_machine();
    if e.mode == Mode::Manual || !(safe || e.mode == Mode::Force) {
        return;
    }
    log!("enrolling the Secure Boot keys of {}", k.name);
    if !safe && let Some(secs) = e.wait {
        let why = "Enrolling custom Secure Boot keys might leave this machine unable to start.";
        if screen && !ui::confirm(title(), &format!("Enroll Secure Boot keys: {}?", k.name), why) {
            return log!("not enrolling them");
        }
        if !screen {
            log!("{why} Enrolling in {secs}s");
            std::thread::sleep(std::time::Duration::from_secs(secs));
        }
    }
    log!("{}", enroll(k));
}

impl Plugin for Firmware {
    fn name(&self) -> &'static str {
        "firmware"
    }

    /// Under U-Boot, once its variables are back: the setup asked for is psboot's menu, shown until a pick
    /// (LoaderConfigTimeoutOneShot of 0).
    fn found(&self, _dev: &std::path::Path) {
        let asked = number("OsIndications");
        if !efivar::uboot() || asked & BOOT_TO_FW_UI == 0 {
            return;
        }
        log!("the firmware's setup asked for: the menu waits");
        if let Err(e) = set_indications(asked & !BOOT_TO_FW_UI) {
            log!("cannot clear OsIndications: {e}");
        }
        if let Err(e) = efivar::set_loader("LoaderConfigTimeoutOneShot", &efivar::utf16(["0"])) {
            log!("cannot set LoaderConfigTimeoutOneShot: {e}");
        }
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        let item = |icon, title: String| ui::Item {
            look: ui::Look::system(icon, &title, ui::accent::SYSTEM),
            title,
            ..Default::default()
        };
        match place {
            Place::Power if setup_ui() => vec![item("advanced", "Firmware setup".into())],
            Place::Entries => {
                offered().iter().map(|k| item("locked", format!("Enroll Secure Boot keys: {}", k.name))).collect()
            }
            _ => vec![],
        }
    }

    fn picked(&self, place: Place, n: usize) -> Picked {
        if place == Place::Power {
            match set_indications(number("OsIndications") | BOOT_TO_FW_UI) {
                Ok(()) => fail(reboot(Power::Restart)),
                Err(e) => ui::tell(title(), "Cannot boot into the firmware's setup", &e.to_string()),
            }
            return Picked::Nothing;
        }
        let Some(k) = offered().get(n) else { return Picked::Nothing };
        let why = "Enrolling custom Secure Boot keys might leave this machine unable to start.";
        if ui::confirm(title(), &format!("Enroll Secure Boot keys: {}?", k.name), why) {
            let e = enroll(k);
            log!("{e}");
            ui::tell(title(), "Secure Boot keys not enrolled", &e);
        }
        Picked::Nothing
    }
}
