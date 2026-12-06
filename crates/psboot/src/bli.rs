//! systemd's Boot Loader Interface: the EFI variables bootctl and systemctl set for the next boot, and loader.conf,
//! as systemd-boot takes them; under U-Boot, also the entries there are and the one booted. And psboot's own
//! PsbootOptionsOneShot.
use crate::{Opts, log, scratch};
use psboot_core::bls::{self, Entry};
use psboot_core::{disk, efivar};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A timeout of menu-force: the menu waits.
pub const FOREVER: u64 = u64::MAX;

/// The pseudo-entry for the one booted last.
const SAVED: &str = "@saved";

const CONF_MAX: u64 = 64 << 10;
/// An authenticated variable: a key list, signed.
const AUTH_MAX: u64 = 1 << 20;

#[derive(Default)]
struct Asked {
    entry: Option<String>,
    menu_once: Option<u64>,
    default: Option<String>,
    menu: Option<u64>,
    /// LoaderEntryLastBooted.
    last: Option<String>,
    /// PsbootOptionsOneShot's kernel arguments ([`crate::one_shot`]).
    args: Vec<String>,
}

/// loader.conf's, and the Secure Boot keys beside it.
struct Conf {
    default: Option<String>,
    menu: Option<u64>,
    /// `editor`: false takes the editor and the command line away.
    editor: bool,
    enroll: Enroll,
    /// As read, which systemd-boot measures.
    text: Option<String>,
}

impl Default for Conf {
    fn default() -> Self {
        Conf { default: None, menu: None, editor: true, enroll: Enroll::default(), text: None }
    }
}

/// loader.conf's `editor`, once it is read.
pub fn editor() -> bool {
    CONF.get().is_none_or(|c| c.editor)
}

/// loader.conf's secure-boot-enroll, -action and -timeout-sec, and loader/keys/: as systemd-boot reads them.
pub struct Enroll {
    pub mode: Mode,
    pub shut_down: bool,
    /// Seconds to change one's mind where it is not safe; none: not asked.
    pub wait: Option<u64>,
    pub keys: Vec<Keys>,
}

impl Default for Enroll {
    fn default() -> Self {
        Enroll { mode: Mode::IfSafe, shut_down: false, wait: Some(15), keys: vec![] }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Off,
    Manual,
    IfSafe,
    Force,
}

/// A directory of loader/keys/: its name and the authenticated variables in it (db.auth and so on), read.
pub struct Keys {
    pub name: String,
    pub vars: Vec<(&'static str, Vec<u8>)>,
}

/// The keys of loader/keys/ under `at`, each directory's with its db, KEK and PK at least, in name order.
fn keys(at: &Path) -> Vec<Keys> {
    let Ok(dirs) = fs::read_dir(at) else { return vec![] };
    let mut v: Vec<Keys> = dirs
        .flatten()
        .filter(|d| d.path().is_dir() && !d.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|d| {
            let vars: Vec<_> = ["db", "dbx", "KEK", "PK"]
                .into_iter()
                .filter_map(|v| {
                    Some((
                        v,
                        psboot_core::read_all(fs::File::open(d.path().join(format!("{v}.auth"))).ok()?, AUTH_MAX)
                            .ok()?,
                    ))
                })
                .collect();
            let have = |n| vars.iter().any(|(v, _)| *v == n);
            (have("db") && have("KEK") && have("PK"))
                .then(|| Keys { name: d.file_name().to_string_lossy().into(), vars })
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// What loader.conf and loader/keys/ say of enrolling Secure Boot keys.
pub fn enroll() -> &'static Enroll {
    &CONF.get_or_init(Conf::default).enroll
}

/// loader.conf as read.
pub fn loader_conf() -> Option<&'static str> {
    CONF.get_or_init(Conf::default).text.as_deref()
}

static ASKED: OnceLock<Asked> = OnceLock::new();
static CONF: OnceLock<Conf> = OnceLock::new();

/// Read the first time; the one-shot ones are removed then, so a boot they break is not tried again.
fn asked() -> &'static Asked {
    ASKED.get_or_init(|| {
        if !efivar::there() {
            return Asked::default();
        }
        let once = |name: &str, guid: &str| {
            let var = efivar::name(name, guid);
            let v = efivar::text_of(&var)?;
            if let Err(e) = efivar::unset(&efivar::path(&var)) {
                log!("cannot remove {name} ({e}); not using it");
                return None;
            }
            Some(v)
        };
        let a = Asked {
            entry: once("LoaderEntryOneShot", efivar::LOADER),
            // It shows the menu: with no time, the menu waits.
            menu_once: once("LoaderConfigTimeoutOneShot", efivar::LOADER)
                .and_then(|t| timeout(&t))
                .map(|t| if t == 0 { FOREVER } else { t }),
            default: efivar::text("LoaderEntryDefault"),
            menu: efivar::text("LoaderConfigTimeout").and_then(|t| timeout(&t)),
            last: efivar::text("LoaderEntryLastBooted"),
            args: once(efivar::OPTIONS_ONE_SHOT, efivar::PSBOOT).map(|w| crate::one_shot(&w)).unwrap_or_default(),
        };
        if let Some(e) = &a.entry {
            log!("booting {e} once, as LoaderEntryOneShot asks");
        }
        a
    })
}

/// What was asked of this boot, before the options are read again: loader.conf on `dev`, the root the menu
/// starts on, and the variables.
pub fn read(dev: Option<&Path>) {
    if let Some(d) = dev {
        read_conf(d);
    }
    asked();
}

/// PsbootOptionsOneShot's kernel arguments, for the entry booted.
pub fn one_shot_args() -> &'static [String] {
    &asked().args
}

/// loader.conf on `dev`, read once: on an ESP or XBOOTLDR, or in a root's /boot.
fn read_conf(dev: &Path) {
    CONF.get_or_init(|| {
        if dev.is_dir()
            || !dev.exists()
            || std::fs::create_dir_all(scratch::LOADER).is_err()
            || disk::peek_at(dev, scratch::LOADER, false).is_err()
        {
            return Conf::default();
        }
        let at = ["loader", "boot/loader"].iter().map(|d| Path::new(scratch::LOADER).join(d)).find(|d| d.is_dir());
        let text = at.as_ref().and_then(|d| psboot_core::read_text(d.join("loader.conf"), CONF_MAX).ok());
        let mut c = text.as_deref().map(conf).unwrap_or_default();
        c.text = text;
        if c.enroll.mode != Mode::Off {
            c.enroll.keys = at.map(|d| keys(&d.join("keys"))).unwrap_or_default();
        }
        if let Ok(at) = std::ffi::CString::new(scratch::LOADER) {
            disk::umount(&at);
        }
        c
    });
}

fn conf(text: &str) -> Conf {
    let mut c = Conf::default();
    for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
        match line.split_once(char::is_whitespace).map(|(k, v)| (k, v.trim())) {
            Some(("default", v)) => c.default = Some(v.into()),
            Some(("timeout", v)) => c.menu = timeout(v),
            Some(("editor", v)) => c.editor = psboot_core::boolean(v).unwrap_or(c.editor),
            Some(("secure-boot-enroll", v)) => {
                c.enroll.mode = match v {
                    "off" => Mode::Off,
                    "manual" => Mode::Manual,
                    "force" => Mode::Force,
                    _ => Mode::IfSafe,
                }
            }
            Some(("secure-boot-enroll-action", v)) => c.enroll.shut_down = v == "shutdown",
            Some(("secure-boot-enroll-timeout-sec", v)) => match v {
                "hidden" => c.enroll.wait = None,
                n => match n.parse() {
                    Ok(0) => c.enroll.wait = None,
                    Ok(s) => c.enroll.wait = Some(s),
                    Err(_) => {}
                },
            },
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
    o.menu = a.menu_once.or(o.menu).or(a.menu).or(c.menu);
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

/// The entry whose boot was counted: its file under its new name, and the kernel argument naming it.
pub struct Counted {
    pub file: PathBuf,
    pub arg: Option<String>,
}

/// How the system that boots is told which entry to mark good.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Tell {
    /// LoaderBootCountPath, systemd-bless-boot's.
    var: bool,
    /// psboot.counted=.
    arg: bool,
}

const COUNT_PATH: &str = "LoaderBootCountPath";

/// Whether whoever started psboot marks entries good by psboot.counted=.
fn always() -> bool {
    psboot_core::option("count").as_deref() == Some("always")
}

/// A boot is counted only when the system can be told, which is known before the entry is renamed: there are
/// EFI variables (`var`), or psboot.counted= can name the file and reach the kernel (`arg`) and is asked for
/// (`always`). Else an entry no one marks good would run out of tries.
fn tell(var: bool, arg: bool, always: bool) -> Result<Tell, &'static str> {
    match (var, arg, always) {
        (true, ..) => Ok(Tell { var, arg }),
        (false, true, true) => Ok(Tell { var, arg }),
        (false, _, false) => Err("no EFI variables to tell systemd-bless-boot"),
        (false, false, true) => Err("no psboot.counted= for it (no file system UUID, a space, or a signed UKI)"),
    }
}

/// `psboot.counted=<file system UUID>:<path>` for the system to find `file`, on the root of `dev` mounted on
/// `root`: its path from the file system's top (a btrfs one's top level). A word of the command line, which
/// nothing would unquote.
fn counted_arg(dev: &Path, root: &Path, file: &Path) -> Option<String> {
    let uuid = psboot_blk::probe::probe(dev).map(|f| f.uuid).filter(|u| !u.is_empty())?;
    let (top, rel) = (disk::fs_root(root)?, file.strip_prefix(root).ok()?.to_str()?);
    let arg = format!("psboot.counted={uuid}:{}/{rel}", top.trim_end_matches('/'));
    (!arg.contains(|c: char| c.is_whitespace() || c.is_control() || "\"'\\".contains(c))).then_some(arg)
}

/// Before anything boots: the LoaderBootCountPath of an earlier boot goes, which systemd-bless-boot would mark
/// good for this one. psboot sets it from Linux, so it is not volatile as systemd-boot's.
pub fn forget_counted() {
    let var = efivar::path(&efivar::loader(COUNT_PATH));
    if efivar::there()
        && var.exists()
        && let Err(e) = efivar::unset(&var)
    {
        log!("cannot remove {COUNT_PATH}: {e}");
    }
}

/// Before the entry in `file`, on the root on /mnt, boots: its boot counted, when its name has a counter and
/// the system can be told ([`tell`]; `arg_ok`: it may get a kernel argument), and the random seed of its boot
/// partition used and replaced ([`psboot_core::seed`]); both write to its disk, `dev`. A directory (a network's
/// entries) is no disk: nothing there is written.
pub fn before_boot(dev: &Path, file: &Path, arg_ok: bool) -> Option<Counted> {
    let root = Path::new(psboot_core::MNT);
    if dev.is_dir() || !dev.exists() {
        return None;
    }
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let how = bls::counter(&name).1.and_then(|_| {
        let var = efivar::there() && bls::loader_path(root, file).is_some();
        let arg = arg_ok && counted_arg(dev, root, file).is_some();
        tell(var, arg, always()).inspect_err(|why| log!("not counting the boot of {name}: {why}")).ok()
    });
    // A boot partition's (an ESP, XBOOTLDR), as systemd-boot keeps it: not in a root's /boot.
    let seed = Some(bls::top(root)).filter(|t| t == root).map(|t| t.join("loader"));
    let seed = seed.filter(|l| fs::symlink_metadata(l).is_ok_and(|m| m.is_dir()));
    if how.is_none() && seed.is_none() {
        return None;
    }
    if !disk::remount_rw_at(psboot_core::MNT_C) {
        log!("not counting this boot or using a random seed: {} is read-only", root.display());
        return None;
    }
    match seed.as_ref().map(|_| psboot_core::seed::refresh(root)) {
        Some(Ok(Some(true))) => log!("random seed used and replaced"),
        Some(Ok(Some(false))) => log!("random seed made"),
        Some(Err(e)) => log!("cannot use the random seed: {e}"),
        _ => {}
    }
    let counted = how.and_then(|how| count(dev, root, file, how));
    unsafe { libc::sync() };
    disk::remount_ro_at(psboot_core::MNT_C);
    counted
}

/// Counts the boot of the entry in `file`: renames it as systemd-boot does and tells the system as `how` says,
/// systemd-bless-boot in LoaderBootCountPath, which renames it to the name without a counter once the system
/// is up. When the system could not be told after all, the file gets its name back.
fn count(dev: &Path, root: &Path, file: &Path, how: Tell) -> Option<Counted> {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let to = match bls::count_boot(file)? {
        Ok(to) => to,
        Err(e) => {
            log!("cannot count the boot of {name}: {e}");
            return None;
        }
    };
    let path = bls::loader_path(root, &to).filter(|_| how.var);
    let var = path.as_ref().is_some_and(|p| {
        let set = efivar::set_loader(COUNT_PATH, &efivar::utf16([p.as_str()]));
        set.inspect_err(|e| log!("cannot set {COUNT_PATH}: {e}")).is_ok()
    });
    let arg = counted_arg(dev, root, &to).filter(|_| how.arg);
    if !var && !(arg.is_some() && always()) {
        match bls::rename_new(&to, file) {
            Ok(()) => log!("not counting the boot of {name}: the system cannot be told"),
            Err(e) => log!("the boot of {name} is counted, but the system cannot be told ({e})"),
        }
        return None;
    }
    log!("counting this boot of {name}: {}", path.unwrap_or_else(|| to.display().to_string()));
    Some(Counted { file: to, arg })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_asked_and_the_options() {
        let o = |entry: Option<&str>, menu: Option<u64>| Opts {
            entry: entry.map(String::from),
            menu,
            ..Default::default()
        };
        let asked = |entry: Option<&str>, once: Option<u64>, default: Option<&str>, menu: Option<u64>| Asked {
            entry: entry.map(String::from),
            menu_once: once,
            default: default.map(String::from),
            menu,
            last: Some("last.conf".into()),
            args: vec![],
        };
        let none = Conf::default();
        let mut x = o(Some("cmdline"), Some(3));
        with(&mut x, &asked(Some("once"), None, Some("def"), Some(9)), &none);
        assert_eq!((x.entry.as_deref(), x.default.as_deref(), x.menu), (Some("once"), Some("def"), Some(3)));
        let mut x = o(None, None);
        with(&mut x, &asked(None, None, None, Some(9)), &none);
        assert_eq!((x.entry, x.menu), (None, Some(9)));
        let mut x = o(None, Some(0));
        with(&mut x, &asked(None, Some(FOREVER), None, Some(9)), &none);
        assert_eq!(x.menu, Some(FOREVER));
        // loader.conf after the variables; @saved is the entry booted last.
        let c = conf("# c\ntimeout 4\ndefault @saved\neditor no\n");
        assert!(!c.editor && Conf::default().editor && conf("editor yes").editor);
        let mut x = o(None, None);
        with(&mut x, &asked(None, None, None, None), &c);
        assert_eq!((x.default.as_deref(), x.menu), (Some("last.conf"), Some(4)));
        let mut x = o(None, Some(2));
        with(&mut x, &asked(None, None, Some("def"), None), &c);
        assert_eq!((x.default.as_deref(), x.menu), (Some("def"), Some(2)));
        let c = conf(
            "secure-boot-enroll force\nsecure-boot-enroll-action shutdown\nsecure-boot-enroll-timeout-sec hidden\n",
        );
        assert_eq!((c.enroll.mode, c.enroll.shut_down, c.enroll.wait), (Mode::Force, true, None));
        let c = conf("secure-boot-enroll-timeout-sec 5\n");
        assert_eq!((c.enroll.mode, c.enroll.shut_down, c.enroll.wait), (Mode::IfSafe, false, Some(5)));
        assert_eq!(
            [timeout("menu-force"), timeout("menu-hidden"), timeout("5"), timeout("x")],
            [Some(FOREVER), Some(0), Some(5), None]
        );
    }

    #[test]
    fn a_boot_is_counted_only_when_the_system_is_told() {
        // (EFI variables, psboot.counted= possible, psboot.count=always)
        assert_eq!(tell(true, true, false), Ok(Tell { var: true, arg: true }));
        assert_eq!(tell(true, false, false), Ok(Tell { var: true, arg: false }));
        assert_eq!(tell(false, true, true), Ok(Tell { var: false, arg: true }));
        // A signed UKI's own command line takes no argument: without variables no one would mark it good.
        assert!(tell(false, false, true).is_err());
        assert!(tell(false, true, false).is_err() && tell(false, false, false).is_err());
    }
}
