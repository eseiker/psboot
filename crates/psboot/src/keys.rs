//! What the boot menu's typed keys say, as systemd-boot's do: the countdown t and T step, v's line, p's page.
use crate::{bli, policy};
use psboot_core::efivar;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The countdown the menu started with, then as t and T left it.
static SECS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn start(secs: u64) {
    SECS.store(secs, Ordering::Relaxed);
}

/// A second more or less; below 1 s the menu that waits, and 1 s again after it. Never no menu, as systemd-boot
/// steps to: psboot has no key to hold at its start that would bring one back.
fn stepped(now: u64, longer: bool) -> u64 {
    match (now, longer) {
        (bli::FOREVER, true) | (0, _) => 1,
        (bli::FOREVER | 1, false) => bli::FOREVER,
        (n, true) => (n + 1).min(bli::FOREVER - 1),
        (n, false) => n - 1,
    }
}

/// t (`longer`) or T: the step, kept in LoaderConfigTimeout. Returns what to say.
pub(crate) fn timeout(longer: bool) -> String {
    let secs = stepped(SECS.load(Ordering::Relaxed), longer);
    if let Err(e) = bli::keep_timeout(secs) {
        return e;
    }
    SECS.store(secs, Ordering::Relaxed);
    let first = if crate::opts().menu.is_some() { " (psboot.menu= comes first)" } else { "" };
    match secs {
        bli::FOREVER => format!("Timeout disabled, menu will always be shown{first}."),
        s => format!("Menu timeout set to {s}s{first}."),
    }
}

fn firmware() -> String {
    let said = [efivar::text("LoaderFirmwareType"), efivar::text("LoaderFirmwareInfo")];
    match (efivar::there(), said.into_iter().flatten().collect::<Vec<_>>().join(", ")) {
        (false, _) => "no UEFI".into(),
        (true, s) if s.is_empty() => "UEFI".into(),
        (true, s) => s,
    }
}

/// v's line.
pub(crate) fn version() -> String {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let (version, arch) = (env!("CARGO_PKG_VERSION"), std::env::consts::ARCH);
    format!("psboot {version} ({arch}), Linux {}, {}", kernel.trim(), firmware())
}

/// p's page: psboot's and the firmware's facts, what the variables ask, and the entries' ids and titles.
pub(crate) fn status(entries: &[(&str, &str)]) -> String {
    let var = |n: &str| efivar::text(n).unwrap_or_else(|| "-".into());
    let yes = |b: bool| if b { "yes" } else { "no" }.to_string();
    let secs = match SECS.load(Ordering::Relaxed) {
        bli::FOREVER => "the menu waits".into(),
        s => format!("{s} s"),
    };
    let facts = [
        ("loaded image", var("LoaderImageIdentifier")),
        ("loader partition UUID", var("LoaderDevicePartUUID")),
        ("stub", var("StubInfo")),
        ("stands in for UEFI", yes(crate::uefi_stand_in())),
        ("secure boot", yes(efivar::secure_boot())),
        ("locked down", yes(policy().locked)),
        ("TPM", yes(Path::new("/sys/class/tpm/tpm0").exists())),
        ("timeout", secs),
        ("timeout (EFI var)", var("LoaderConfigTimeout")),
        ("default (EFI var)", var("LoaderEntryDefault")),
        ("preferred (EFI var)", var("LoaderEntryPreferred")),
        ("saved entry", var("LoaderEntryLastBooted")),
        ("editor", yes(bli::editor())),
    ];
    let mut s = format!("{}\n", version());
    s.extend(facts.iter().map(|(k, v)| format!("{k}: {v}\n")));
    for (n, (id, title)) in entries.iter().enumerate() {
        s += &format!("\nboot entry: {}/{}\nid: {id}\ntitle: {title}\n", n + 1, entries.len());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_countdown_steps_as_systemd_boots_but_never_to_no_menu() {
        let down: Vec<u64> = std::iter::successors(Some(3), |&n| Some(stepped(n, false))).take(5).collect();
        assert_eq!(down, [3, 2, 1, bli::FOREVER, bli::FOREVER]);
        let up: Vec<u64> = std::iter::successors(Some(bli::FOREVER), |&n| Some(stepped(n, true))).take(3).collect();
        assert_eq!(up, [bli::FOREVER, 1, 2]);
        assert_eq!((stepped(0, true), stepped(0, false)), (1, 1));
    }
}
