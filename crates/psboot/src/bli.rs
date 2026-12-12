//! systemd's Boot Loader Interface: the EFI variables bootctl and systemctl set for the next boot, and loader.conf,
//! as systemd-boot takes them; where psboot stands in for the firmware, also the entries there are and the one
//! booted. And psboot's own PsbootOptionsOneShot.
use crate::{Opts, Want, log, scratch};
use psboot_core::bls::{self, Entry};
use psboot_core::{disk, efivar};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// A timeout of menu-force: the menu waits.
pub const FOREVER: u64 = u64::MAX;

/// A timeout of menu-disabled, as it is read: no menu, whatever key is held.
const DISABLED: u64 = u64::MAX - 1;

/// The pseudo-entry for the one booted last.
const SAVED: &str = "@saved";

const CONF_MAX: u64 = 64 << 10;
/// An authenticated variable: a key list, signed.
const AUTH_MAX: u64 = 1 << 20;

#[derive(Default)]
struct Asked {
    entry: Option<String>,
    menu_once: Option<u64>,
    /// LoaderEntryPreferred.
    preferred: Option<String>,
    default: Option<String>,
    /// LoaderEntrySysFail, when the stub found the last firmware update failed (LoaderSysFailReason).
    sysfail: Option<String>,
    menu: Option<u64>,
    /// LoaderEntryLastBooted.
    last: Option<String>,
    /// PsbootOptionsOneShot's kernel arguments ([`crate::one_shot`]).
    args: Vec<String>,
}

/// loader.conf's, and the Secure Boot keys beside it.
struct Conf {
    preferred: Option<String>,
    default: Option<String>,
    menu: Option<u64>,
    /// `editor`: false takes the editor and the command line away.
    editor: bool,
    enroll: Enroll,
    /// auto-entries, auto-firmware, auto-reboot and auto-poweroff, where it says: psboot shows them all.
    auto: [Option<bool>; 4],
    on_error: OnError,
    beep: bool,
    /// `log-level`, as [`psboot_core::level`] numbers it.
    level: Option<u8>,
    /// As read, which systemd-boot measures.
    text: Option<String>,
}

impl Default for Conf {
    fn default() -> Self {
        Conf {
            preferred: None,
            default: None,
            menu: None,
            editor: true,
            enroll: Enroll::default(),
            auto: [None; 4],
            on_error: OnError::No,
            beep: false,
            level: None,
            text: None,
        }
    }
}

/// loader.conf's `editor`, once it is read.
pub fn editor() -> bool {
    CONF.get().is_none_or(|c| c.editor)
}

/// loader.conf's `beep`.
pub fn beep() -> bool {
    CONF.get().is_some_and(|c| c.beep)
}

/// loader.conf's `reboot-on-error`: what follows an entry that did not start.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum OnError {
    /// Restart.
    Yes,
    /// Back to psboot's menu; psboot's own default, where systemd-boot's is `auto`: it has a menu to go back to.
    No,
    /// Restart when the entry's boot was counted and it has tries left.
    Auto,
}

/// The tries left of the entry whose boot was counted ([`count`]); none counted: `u32::MAX`.
static TRIES_LEFT: AtomicU32 = AtomicU32::new(u32::MAX);

/// Whether to restart after the entry did not start.
pub fn restart_on_error() -> bool {
    let left = Some(TRIES_LEFT.load(Ordering::Relaxed)).filter(|l| *l != u32::MAX);
    restarts(CONF.get().map_or(OnError::No, |c| c.on_error), left)
}

fn restarts(on_error: OnError, tries_left: Option<u32>) -> bool {
    on_error == OnError::Yes || (on_error == OnError::Auto && tries_left.is_some_and(|l| l > 0))
}

/// Whether the item with systemd-boot's `id` is in the menu: loader.conf's auto-firmware, auto-reboot and
/// auto-poweroff take theirs away, auto-entries the other `auto-` ones (Windows).
pub fn shown(id: &str) -> bool {
    CONF.get().is_none_or(|c| hides(&c.auto, id) != Some(true))
}

fn hides(auto: &[Option<bool>; 4], id: &str) -> Option<bool> {
    let [entries, firmware, reboot, poweroff] = *auto;
    let on = match id {
        "auto-reboot-to-firmware-setup" => firmware,
        "auto-reboot" => reboot,
        "auto-poweroff" => poweroff,
        _ if id.starts_with("auto-") => entries,
        _ => None,
    };
    on.map(|on| !on)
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
                .filter_map(|v| Some((v, psboot_core::read_file(d.path().join(format!("{v}.auth")), AUTH_MAX).ok()?)))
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
                .map(|t| if t == 0 || t == DISABLED { FOREVER } else { t }),
            preferred: efivar::text("LoaderEntryPreferred"),
            default: efivar::text("LoaderEntryDefault"),
            sysfail: efivar::text("LoaderSysFailReason").and_then(|why| {
                log!("the firmware reports a failure: {why}");
                efivar::text("LoaderEntrySysFail")
            }),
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
    // systemd-boot's level from the machine, then loader.conf's.
    let machine = || psboot_core::extras::smbios_loglevel().and_then(|l| psboot_core::level(&l));
    if let Some(l) = CONF.get().and_then(|c| c.level).or_else(machine) {
        psboot_core::set_level(l);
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
        if disk::Kind::of(dev) != disk::Kind::Disk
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
            Some(("preferred", v)) => c.preferred = Some(v.into()),
            Some(("default", v)) => c.default = Some(v.into()),
            Some(("timeout", v)) => c.menu = timeout(v),
            Some(("editor", v)) => c.editor = psboot_core::boolean(v).unwrap_or(c.editor),
            Some(("beep", v)) => c.beep = psboot_core::boolean(v).unwrap_or(c.beep),
            Some(("log-level", v)) => c.level = psboot_core::level(v).or(c.level),
            Some((k @ ("auto-entries" | "auto-firmware" | "auto-reboot" | "auto-poweroff"), v)) => {
                let n = ["auto-entries", "auto-firmware", "auto-reboot", "auto-poweroff"].iter().position(|a| *a == k);
                c.auto[n.unwrap_or_default()] = psboot_core::boolean(v).or(c.auto[n.unwrap_or_default()]);
            }
            Some(("reboot-on-error", v)) => {
                c.on_error = match (v, psboot_core::boolean(v)) {
                    ("auto", _) => OnError::Auto,
                    (_, Some(true)) => OnError::Yes,
                    (_, Some(false)) => OnError::No,
                    _ => c.on_error,
                }
            }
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

/// systemd-boot's timeout: seconds, or menu-force (the menu waits), menu-hidden (0: none, unless a key is held)
/// and menu-disabled ([`DISABLED`]).
fn timeout(t: &str) -> Option<u64> {
    match t {
        "menu-force" => Some(FOREVER),
        "menu-hidden" => Some(0),
        "menu-disabled" => Some(DISABLED),
        n => n.parse().ok(),
    }
}

/// `o` with what was asked: the entry once before psboot.entry=; the timeout once before psboot.menu=, and
/// the variable's and loader.conf's after it, a 0 of theirs being systemd-boot's hidden menu (`Opts::hidden`);
/// where the menu starts when no entry is named, in systemd-boot's order: the preferred entry that has tries
/// left, the variable's before loader.conf's, then the default one.
pub fn apply(o: &mut Opts) {
    with(o, asked(), CONF.get_or_init(Conf::default));
}

fn with(o: &mut Opts, a: &Asked, c: &Conf) {
    o.once = a.entry.is_some();
    o.entry = a.entry.clone().or(o.entry.take());
    let want = |name: &Option<String>, good| {
        let name = if name.as_deref() == Some(SAVED) { a.last.clone() } else { name.clone() };
        name.map(|name| Want { name, good, once: false })
    };
    let wants = [want(&a.preferred, true), want(&c.preferred, true), want(&a.default, false), want(&c.default, false)];
    o.default = wants.into_iter().flatten().collect();
    // Nothing says: systemd-boot's own 0.
    let (own, theirs) = (a.menu_once.or(o.menu), a.menu.or(c.menu).unwrap_or(0));
    o.hidden = own.is_none() && theirs == 0;
    o.menu = Some(own.unwrap_or(theirs)).map(|t| if t == DISABLED { 0 } else { t });
}

/// LoaderEntrySysFail after a failure of the firmware: before anything else asked for.
pub fn sysfail() -> Option<Want> {
    asked().sysfail.clone().map(|name| Want { name, good: false, once: false })
}

/// Whether the default is the entry booted last, and LoaderEntryLastBooted is to be kept: systemd-boot writes
/// it then only.
fn saving() -> bool {
    let c = CONF.get_or_init(Conf::default);
    asked().default.as_deref().or(c.default.as_deref()) == Some(SAVED)
}

/// Whether psboot is the boot loader the variables speak of: where it stands in for the firmware
/// ([`crate::Plugin::uefi_stand_in`]), or its stub said so (LoaderInfo), no other loader having started it.
fn the_loader() -> bool {
    crate::uefi_stand_in() || (efivar::there() && efivar::text("LoaderInfo").is_some_and(|i| i.starts_with("psboot")))
}

/// The entry booted: LoaderEntryLastBooted when the default is `@saved`; and, as the boot loader, the entries
/// of its root, the `items` with systemd-boot's ids after them, and that one. systemd-boot sets these two for
/// one boot; from Linux only a variable that stays can be made, which psboot-stub removes at the next boot.
pub fn report(list: &[(PathBuf, Entry)], items: &[String], booted: &(PathBuf, Entry)) {
    let id = bls::loader_id(&booted.0, &booted.1);
    let mut vars = vec![];
    if saving() && efivar::there() {
        vars.push(("LoaderEntryLastBooted", efivar::utf16([id.as_str()])));
    }
    if the_loader() {
        let mut names: Vec<String> = list.iter().map(|(p, e)| bls::loader_id(p, e)).collect();
        names.extend(items.iter().cloned());
        vars.push(("LoaderEntries", efivar::utf16(names.iter().map(String::as_str))));
        vars.push(("LoaderEntrySelected", efivar::utf16([id.as_str()])));
    }
    for (var, data) in vars {
        if let Err(e) = efivar::set_loader(var, &data) {
            log!("cannot set {var}: {e}");
        }
    }
}

const EXEC_TIME: &str = "LoaderTimeExecUSec";

/// LoaderTimeExecUSec, as systemd-boot sets it when it starts the kernel: when psboot-stub started psboot's
/// (StubTimeExecUSec) and that kernel's time since, as LoaderTimeInitUSec counts. Only after psboot-stub set that,
/// and only where psboot stands in for the firmware: on real UEFI the variable from Linux would be a write to
/// NVRAM at every boot, and where there is an ACPI FPDT systemd reads that instead.
pub fn exec_time() {
    if !crate::uefi_stand_in() || !efivar::there() {
        return;
    }
    let num = |var: &str| efivar::text_of(var)?.parse().ok();
    let (Some(init), Some(stub)) =
        (num(&efivar::loader("LoaderTimeInitUSec")), num(&efivar::name("StubTimeExecUSec", efivar::PSBOOT)))
    else {
        return;
    };
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    let Some(at) = exec_usec(init, stub, t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000) else { return };
    if let Err(e) = efivar::set_loader(EXEC_TIME, &efivar::utf16([at.to_string().as_str()])) {
        log!("cannot set {EXEC_TIME}: {e}");
    }
}

/// The stub's `stub` and this kernel's `now`, unless systemd would refuse that: before `init`, or over an hour after.
fn exec_usec(init: u64, stub: u64, now: u64) -> Option<u64> {
    let at = stub.checked_add(now)?;
    (at > 0 && at >= init && at - init <= 3_600_000_000).then_some(at)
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
/// (`always`). Else an entry no one marks good would run out of tries. psboot.counted= goes only where asked for.
fn tell(var: bool, arg: bool, always: bool) -> Result<Tell, &'static str> {
    match (var, arg, always) {
        (true, ..) => Ok(Tell { var, arg: arg && always }),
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
/// entries) is no disk: nothing there is written, nor on one [`disk::unwritable`].
pub fn before_boot(dev: &Path, file: &Path, arg_ok: bool) -> Option<Counted> {
    let root = Path::new(psboot_core::MNT);
    if disk::Kind::of(dev) != disk::Kind::Disk {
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
    if let Some(why) = disk::unwritable(psboot_core::MNT_C) {
        log!("not counting this boot or using a random seed: {why}");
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
    let left = bls::counter(&to.file_name().unwrap_or_default().to_string_lossy()).1.map_or(u32::MAX, |t| t.0);
    TRIES_LEFT.store(left, Ordering::Relaxed);
    log!("counting this boot of {name}: {}", path.unwrap_or_else(|| to.display().to_string()));
    Some(Counted { file: to, arg })
}

/// What the menu's keys say when there is no variable to keep their setting in.
const NO_VARS: &str = "No EFI variables to keep it in.";

/// Removes a Boot Loader Interface variable, if it is there.
fn forget(name: &str) -> std::io::Result<()> {
    let path = efivar::path(&efivar::loader(name));
    if path.exists() { efivar::unset(&path) } else { Ok(()) }
}

/// Under U-Boot, what the menu set stays as set when the root's saved variables are put back at the boot.
fn keep(_name: &str) {
    #[cfg(feature = "uefi")]
    psboot_efi::keep(_name);
}

/// The menu's d (`preferred`) and D: entry `id` in LoaderEntryPreferred or LoaderEntryDefault and the other
/// removed, as systemd-boot keeps them; both removed when one names it already. Returns what to say.
pub(crate) fn prefer(id: &str, preferred: bool) -> String {
    const VARS: [&str; 2] = ["LoaderEntryPreferred", "LoaderEntryDefault"];
    if !efivar::there() {
        return NO_VARS.into();
    }
    let (var, other) = if preferred { (VARS[0], VARS[1]) } else { (VARS[1], VARS[0]) };
    let set = VARS.iter().find_map(|v| efivar::text(v)).as_deref() != Some(id);
    VARS.iter().for_each(|v| keep(v));
    let kept = if set { efivar::set_loader(var, &efivar::utf16([id])) } else { forget(var) };
    match kept.and_then(|()| forget(other)) {
        Ok(()) if set => format!("{} boot entry selected: {id}", if preferred { "Preferred" } else { "Default" }),
        Ok(()) => format!("{} boot entry cleared.", if preferred { "Preferred" } else { "Default" }),
        Err(e) => format!("Cannot keep it in {var}: {e}"),
    }
}

/// The menu's t and T: its seconds in LoaderConfigTimeout, as systemd-boot keeps them. Returns why not.
pub(crate) fn keep_timeout(secs: u64) -> Result<(), String> {
    if !efivar::there() {
        return Err(NO_VARS.into());
    }
    keep("LoaderConfigTimeout");
    let text = if secs == FOREVER { "menu-force".into() } else { secs.to_string() };
    efivar::set_loader("LoaderConfigTimeout", &efivar::utf16([text.as_str()]))
        .map_err(|e| format!("Cannot keep it in LoaderConfigTimeout: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_time() {
        assert_eq!(exec_usec(1_000, 400_000, 2_000_000), Some(2_400_000));
        // systemd refuses 0, before LoaderTimeInitUSec, and more than an hour after it.
        assert_eq!((exec_usec(0, 0, 0), exec_usec(5, 1, 1)), (None, None));
        assert_eq!((exec_usec(0, 3_600_000_000, 0), exec_usec(0, 3_600_000_000, 1)), (Some(3_600_000_000), None));
        assert_eq!(exec_usec(0, u64::MAX, 1), None);
    }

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
            ..Default::default()
        };
        let names = |o: &Opts| o.default.iter().map(|w| (w.name.clone(), w.good)).collect::<Vec<_>>();
        let none = Conf::default();
        let mut x = o(Some("cmdline"), Some(3));
        with(&mut x, &asked(Some("once"), None, Some("def"), Some(9)), &none);
        assert_eq!((x.entry.as_deref(), x.once, x.menu), (Some("once"), true, Some(3)));
        assert_eq!(names(&x), [("def".to_string(), false)]);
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
        assert_eq!((names(&x), x.menu), (vec![("last.conf".to_string(), false)], Some(4)));
        let mut x = o(Some("cmdline"), Some(2));
        with(&mut x, &asked(None, None, Some("def"), None), &c);
        assert_eq!((x.entry.as_deref(), x.once, x.menu), (Some("cmdline"), false, Some(2)));
        assert_eq!(names(&x), [("def".to_string(), false), ("last.conf".to_string(), false)]);
        // The preferred entries first, which pass over one out of tries: the variable's, then loader.conf's.
        let c = conf("preferred conf-*\ndefault @saved\nauto-reboot no\nauto-entries off\nreboot-on-error auto\n");
        let a = Asked { preferred: Some("@saved".into()), ..asked(None, None, None, None) };
        let mut x = o(None, None);
        with(&mut x, &a, &c);
        let want: Vec<_> =
            [("last.conf", true), ("conf-*", true), ("last.conf", false)].map(|(n, g)| (n.into(), g)).into();
        assert_eq!(names(&x), want);
        assert_eq!((c.auto, c.on_error), ([Some(false), None, Some(false), None], OnError::Auto));
        assert_eq!(conf("reboot-on-error yes").on_error, OnError::Yes);
        assert_eq!((conf("reboot-on-error x").on_error, Conf::default().on_error), (OnError::No, OnError::No));
        // What loader.conf does not say stays as psboot shows it.
        let hidden = |id| hides(&c.auto, id) == Some(true);
        assert!(hidden("auto-reboot") && hidden("auto-windows") && hidden("auto-windows-2"));
        assert!(!hidden("auto-poweroff") && !hidden("auto-reboot-to-firmware-setup") && !hidden("a.conf"));
        assert_eq!(hides(&conf("auto-firmware no").auto, "auto-reboot-to-firmware-setup"), Some(true));
        // A restart after an entry that did not start: when asked for, or its boot was counted and tries are left.
        assert!(restarts(OnError::Yes, None) && restarts(OnError::Auto, Some(2)));
        assert!(!restarts(OnError::Auto, Some(0)) && !restarts(OnError::Auto, None) && !restarts(OnError::No, Some(2)));
        let c = conf(
            "secure-boot-enroll force\nsecure-boot-enroll-action shutdown\nsecure-boot-enroll-timeout-sec hidden\n",
        );
        assert_eq!((c.enroll.mode, c.enroll.shut_down, c.enroll.wait), (Mode::Force, true, None));
        let c = conf("secure-boot-enroll-timeout-sec 5\n");
        assert_eq!((c.enroll.mode, c.enroll.shut_down, c.enroll.wait), (Mode::IfSafe, false, Some(5)));
        assert_eq!(
            [timeout("menu-force"), timeout("menu-hidden"), timeout("menu-disabled"), timeout("5"), timeout("x")],
            [Some(FOREVER), Some(0), Some(DISABLED), Some(5), None]
        );
        // systemd-boot's hidden menu is a 0 of the variable's or loader.conf's: not psboot.menu=0, not menu-disabled.
        let hidden = |menu: Option<u64>, var: Option<u64>, conf: &str| {
            let mut x = o(None, menu);
            with(&mut x, &asked(None, None, None, var), &self::conf(conf));
            (x.menu, x.hidden)
        };
        assert_eq!(hidden(None, None, "timeout 0"), (Some(0), true));
        assert_eq!(hidden(None, Some(0), "timeout 5"), (Some(0), true));
        assert_eq!(hidden(None, None, "timeout menu-disabled"), (Some(0), false));
        assert_eq!(hidden(Some(0), None, "timeout menu-hidden"), (Some(0), false));
        assert_eq!(hidden(None, None, ""), (Some(0), true));
        let mut x = o(None, None);
        with(&mut x, &asked(None, Some(FOREVER), None, Some(0)), &none);
        assert_eq!((x.menu, x.hidden), (Some(FOREVER), false));
        let c = self::conf("beep yes\nlog-level warning\nlog-level loud\n");
        assert_eq!((c.beep, c.level), (true, Some(4)));
        assert_eq!((none.beep, none.level, self::conf("beep x").beep), (false, None, false));
    }

    #[test]
    fn a_boot_is_counted_only_when_the_system_is_told() {
        // (EFI variables, psboot.counted= possible, psboot.count=always)
        assert_eq!(tell(true, true, false), Ok(Tell { var: true, arg: false }));
        assert_eq!(tell(true, true, true), Ok(Tell { var: true, arg: true }));
        assert_eq!(tell(true, false, false), Ok(Tell { var: true, arg: false }));
        assert_eq!(tell(false, true, true), Ok(Tell { var: false, arg: true }));
        // A signed UKI's own command line takes no argument: without variables no one would mark it good.
        assert!(tell(false, false, true).is_err());
        assert!(tell(false, true, false).is_err() && tell(false, false, false).is_err());
    }
}
