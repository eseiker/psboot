//! systemd's Boot Loader Interface: what bootctl and systemctl ask of the next boot in EFI variables, and
//! loader.conf, taken as systemd-boot takes them. LoaderEntryOneShot boots an entry once (as psboot.entry=
//! does) and LoaderConfigTimeoutOneShot shows the menu once; LoaderEntryDefault, else loader.conf's `default`,
//! picks the entry the menu starts on, `@saved` the one booted last (LoaderEntryLastBooted, kept then); and
//! LoaderConfigTimeout, else loader.conf's `timeout`, its countdown, where psboot's own options do not say.
//! Under U-Boot, whose variables psboot keeps, it says which entries there are and which it booted
//! (LoaderEntries, LoaderEntrySelected). An entry is named as systemd-boot names it ([`bls::loader_id`]).
//! psboot-stub tells which of these psboot has, in LoaderFeatures.
use crate::{Opts, log};
use psboot_core::bls::{self, Entry};
use psboot_core::{disk, efivar};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A timeout of menu-force: the menu waits.
pub const FOREVER: u64 = u64::MAX;

/// The pseudo-entry for the one booted last.
const SAVED: &str = "@saved";

#[derive(Default)]
struct Asked {
    entry: Option<String>,
    menu_once: Option<u64>,
    default: Option<String>,
    menu: Option<u64>,
    /// LoaderEntryLastBooted.
    last: Option<String>,
}

/// loader.conf's.
#[derive(Default)]
struct Conf {
    default: Option<String>,
    menu: Option<u64>,
}

static ASKED: OnceLock<Asked> = OnceLock::new();
static CONF: OnceLock<Conf> = OnceLock::new();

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
            last: efivar::text("LoaderEntryLastBooted"),
        };
        if let Some(e) = &a.entry {
            log!("booting {e} once, as LoaderEntryOneShot asks");
        }
        a
    })
}

/// loader.conf on `dev`, the root the menu starts on, read once: on an ESP or XBOOTLDR, or in a root's /boot.
pub fn read_conf(dev: &Path) {
    CONF.get_or_init(|| {
        const AT: &str = "/tmp/psboot-loader";
        if dev.is_dir()
            || !dev.exists()
            || std::fs::create_dir_all(AT).is_err()
            || disk::peek_at(dev, AT, false).is_err()
        {
            return Conf::default();
        }
        let text = ["loader/loader.conf", "boot/loader/loader.conf"]
            .iter()
            .find_map(|f| psboot_core::read_text(Path::new(AT).join(f), 64 << 10).ok());
        disk::umount(c"/tmp/psboot-loader");
        text.map(|t| conf(&t)).unwrap_or_default()
    });
}

fn conf(text: &str) -> Conf {
    let mut c = Conf::default();
    for line in text.lines().map(|l| l.split('#').next().unwrap_or_default().trim()) {
        match line.split_once(char::is_whitespace).map(|(k, v)| (k, v.trim())) {
            Some(("default", v)) => c.default = Some(v.into()),
            Some(("timeout", v)) => c.menu = timeout(v),
            _ => {}
        }
    }
    c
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
/// the variable's and loader.conf's after it; the default entry when no entry is named.
pub fn apply(o: &mut Opts) {
    with(o, asked(), CONF.get_or_init(Conf::default));
}

fn with(o: &mut Opts, a: &Asked, c: &Conf) {
    o.entry = a.entry.clone().or(o.entry.take());
    o.default = a.default.clone().or(c.default.clone());
    if o.default.as_deref() == Some(SAVED) {
        o.default = a.last.clone();
    }
    if let Some(m) = a.menu_once.or(a.menu.or(c.menu).filter(|_| !o.menu_set)) {
        o.menu = m;
    }
}

/// Whether the default is the entry booted last, and LoaderEntryLastBooted is to be kept: systemd-boot writes
/// it then only.
fn saving() -> bool {
    let c = CONF.get_or_init(Conf::default);
    asked().default.as_deref().or(c.default.as_deref()) == Some(SAVED)
}

/// The entry booted: LoaderEntryLastBooted when the default is `@saved`; and under U-Boot the entries of its
/// root and that one.
pub fn report(list: &[(PathBuf, Entry)], booted: &(PathBuf, Entry)) {
    let id = bls::loader_id(&booted.0, &booted.1);
    let mut vars = vec![];
    if saving() && efivar::there() {
        vars.push(("LoaderEntryLastBooted", efivar::utf16([id.as_str()])));
    }
    if efivar::uboot() {
        let names: Vec<String> = list.iter().map(|(p, e)| bls::loader_id(p, e)).collect();
        vars.push(("LoaderEntries", efivar::utf16(names.iter().map(String::as_str))));
        vars.push(("LoaderEntrySelected", efivar::utf16([id.as_str()])));
    }
    for (var, data) in vars {
        if let Err(e) = efivar::set_loader(var, &data) {
            log!("cannot set {var}: {e}");
        }
    }
}

/// Before the entry in `file`, on the root on /mnt, boots: its boot counted, when its name has a counter, and
/// the random seed of its boot partition used and replaced ([`psboot_core::seed`]); both write to its disk,
/// `dev`. A directory (a network's entries) is no disk: nothing there is written.
pub fn before_boot(dev: &Path, file: &Path) {
    let root = Path::new(psboot_core::MNT);
    if dev.is_dir() || !dev.exists() {
        return;
    }
    let counted = bls::counter(&file.file_name().unwrap_or_default().to_string_lossy()).1.is_some();
    // A boot partition's (an ESP, XBOOTLDR), as systemd-boot keeps it: not in a root's /boot.
    let seed = Some(bls::top(root)).filter(|t| t == root).map(|t| t.join("loader"));
    let seed = seed.filter(|l| fs::symlink_metadata(l).is_ok_and(|m| m.is_dir()));
    if !counted && seed.is_none() {
        return count(root, file, false);
    }
    if !disk::remount_rw_at(psboot_core::MNT_C) {
        log!("not counting this boot or using a random seed: {} is read-only", root.display());
        return count(root, file, false);
    }
    match seed.as_ref().map(|_| psboot_core::seed::refresh(root)) {
        Some(Ok(Some(true))) => log!("random seed used and replaced"),
        Some(Ok(Some(false))) => log!("random seed made"),
        Some(Err(e)) => log!("cannot use the random seed: {e}"),
        _ => {}
    }
    count(root, file, true);
    unsafe { libc::sync() };
    disk::remount_ro_at(psboot_core::MNT_C);
}

/// Counts the boot of the entry in `file` when its name has a boot counter: renames it as systemd-boot does
/// and tells systemd-bless-boot in LoaderBootCountPath, which renames it to the name without one once the
/// system is up. Without a counter, a LoaderBootCountPath left is removed.
fn count(root: &Path, file: &Path, writable: bool) {
    let var = efivar::path(&efivar::loader("LoaderBootCountPath"));
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    if bls::counter(&name).1.is_none() {
        if efivar::there() && var.exists() {
            let _ = efivar::unset(&var);
        }
        return;
    }
    // Not without the variable: an entry no one marks good would run out of tries.
    if !efivar::there() {
        return log!("not counting the boot of {name}: no EFI variables to tell systemd-bless-boot");
    }
    if !writable {
        return;
    }
    match bls::count_boot(root, file) {
        Some(Ok(path)) => match efivar::set_loader("LoaderBootCountPath", &efivar::utf16([path.as_str()])) {
            Ok(()) => log!("counting this boot of {name}: {path}"),
            Err(e) => log!("cannot set LoaderBootCountPath: {e}"),
        },
        Some(Err(e)) => log!("cannot count the boot of {name}: {e}"),
        None => {}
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
            last: Some("last.conf".into()),
        };
        let none = Conf::default();
        let mut x = o(Some("cmdline"), Some(3));
        with(&mut x, &asked(Some("once"), None, Some("def"), Some(9)), &none);
        assert_eq!((x.entry.as_deref(), x.default.as_deref(), x.menu), (Some("once"), Some("def"), 3));
        let mut x = o(None, None);
        with(&mut x, &asked(None, None, None, Some(9)), &none);
        assert_eq!((x.entry, x.menu), (None, 9));
        let mut x = o(None, Some(0));
        with(&mut x, &asked(None, Some(FOREVER), None, Some(9)), &none);
        assert_eq!(x.menu, FOREVER);
        // loader.conf after the variables; @saved is the entry booted last.
        let c = conf("# c\ntimeout 4\ndefault @saved\neditor no\n");
        let mut x = o(None, None);
        with(&mut x, &asked(None, None, None, None), &c);
        assert_eq!((x.default.as_deref(), x.menu), (Some("last.conf"), 4));
        let mut x = o(None, Some(2));
        with(&mut x, &asked(None, None, Some("def"), None), &c);
        assert_eq!((x.default.as_deref(), x.menu), (Some("def"), 2));
        assert_eq!(
            [timeout("menu-force"), timeout("menu-hidden"), timeout("5"), timeout("x")],
            [Some(FOREVER), Some(0), Some(5), None]
        );
    }
}
