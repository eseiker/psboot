//! systemd's Boot Loader Interface: what bootctl and systemctl ask of the next boot in EFI variables, taken as
//! systemd-boot takes them. LoaderEntryOneShot boots an entry once (as psboot.entry= does) and
//! LoaderConfigTimeoutOneShot shows the menu once; LoaderEntryDefault picks the entry the menu starts on and
//! LoaderConfigTimeout its countdown until they change, where psboot's own options do not say. Under U-Boot,
//! whose variables psboot keeps, it says which entries there are and which it booted (LoaderEntries,
//! LoaderEntrySelected). An entry is named by its file, as systemd-boot names it. psboot-stub tells which of
//! these psboot has, in LoaderFeatures.
use crate::{Opts, log};
use psboot_core::bls::Entry;
use psboot_core::efivar;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A timeout of menu-force: the menu waits.
pub const FOREVER: u64 = u64::MAX;

#[derive(Default)]
struct Asked {
    entry: Option<String>,
    menu_once: Option<u64>,
    default: Option<String>,
    menu: Option<u64>,
}

static ASKED: OnceLock<Asked> = OnceLock::new();

/// Read the first time; the one-shot ones are removed then, so a boot they break is not tried again.
fn asked() -> &'static Asked {
    ASKED.get_or_init(|| {
        if !efivar::there() {
            return Asked::default();
        }
        let once = |name: &str| {
            let v = efivar::text(name)?;
            if let Err(e) = efivar::unset(&efivar::path(&efivar::loader(name))) {
                log!("cannot remove {name} ({e}); not using it");
                return None;
            }
            Some(v)
        };
        let a = Asked {
            entry: once("LoaderEntryOneShot"),
            // It shows the menu: with no time, the menu waits.
            menu_once: once("LoaderConfigTimeoutOneShot")
                .and_then(|t| timeout(&t))
                .map(|t| if t == 0 { FOREVER } else { t }),
            default: efivar::text("LoaderEntryDefault"),
            menu: efivar::text("LoaderConfigTimeout").and_then(|t| timeout(&t)),
        };
        if let Some(e) = &a.entry {
            log!("booting {e} once, as LoaderEntryOneShot asks");
        }
        a
    })
}

/// systemd-boot's timeout: seconds, or menu-force (the menu waits), menu-hidden and menu-disabled (none).
fn timeout(t: &str) -> Option<u64> {
    match t {
        "menu-force" => Some(FOREVER),
        "menu-hidden" | "menu-disabled" => Some(0),
        n => n.parse().ok(),
    }
}

/// `o` with what was asked: the entry once before psboot.entry=; the timeout once before psboot.menu=, and
/// the variable's after it; the default entry when no entry is named.
pub fn apply(o: &mut Opts) {
    with(o, asked());
}

fn with(o: &mut Opts, a: &Asked) {
    o.entry = a.entry.clone().or(o.entry.take());
    o.default = a.default.clone();
    if let Some(m) = a.menu_once.or(a.menu.filter(|_| !o.menu_set)) {
        o.menu = m;
    }
}

/// Under U-Boot: the entries of the root booted, and the one booted.
pub fn report(list: &[(PathBuf, Entry)], booted: &Path) {
    if !efivar::uboot() {
        return;
    }
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let names: Vec<String> = list.iter().map(|(p, _)| name(p)).collect();
    for (var, data) in [
        ("LoaderEntries", efivar::utf16(names.iter().map(String::as_str))),
        ("LoaderEntrySelected", efivar::utf16([name(booted).as_str()])),
    ] {
        if let Err(e) = efivar::set_loader(var, &data) {
            log!("cannot set {var}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_asked_and_the_options() {
        let o = |entry: Option<&str>, menu: Option<u64>| Opts {
            entry: entry.map(String::from),
            menu: menu.unwrap_or(8),
            menu_set: menu.is_some(),
            ..Default::default()
        };
        let asked = |entry: Option<&str>, once: Option<u64>, default: Option<&str>, menu: Option<u64>| Asked {
            entry: entry.map(String::from),
            menu_once: once,
            default: default.map(String::from),
            menu,
        };
        let mut x = o(Some("cmdline"), Some(3));
        with(&mut x, &asked(Some("once"), None, Some("def"), Some(9)));
        assert_eq!((x.entry.as_deref(), x.default.as_deref(), x.menu), (Some("once"), Some("def"), 3));
        let mut x = o(None, None);
        with(&mut x, &asked(None, None, None, Some(9)));
        assert_eq!((x.entry, x.menu), (None, 9));
        let mut x = o(None, Some(0));
        with(&mut x, &asked(None, Some(FOREVER), None, Some(9)));
        assert_eq!(x.menu, FOREVER);
        assert_eq!(
            [timeout("menu-force"), timeout("menu-hidden"), timeout("5"), timeout("x")],
            [Some(FOREVER), Some(0), Some(5), None]
        );
    }
}
