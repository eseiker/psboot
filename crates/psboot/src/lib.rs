//! A kexec boot loader: finds the roots and their BLS entries, shows a menu when there is a screen, kexecs
//! into the entry picked. Everything else, a machine's needs too, is a [`Plugin`].
mod bli;
#[cfg(feature = "bt")]
mod bluetooth;
#[cfg(feature = "commands")]
mod commands;
#[cfg(any(feature = "bt", feature = "wifi"))]
mod connection;
mod firmware;
#[cfg(feature = "handoff")]
mod handoff;
mod keys;
mod measure;
mod menu;
#[cfg(feature = "net")]
mod network;
#[cfg(feature = "plugins")]
mod plugins;
mod program;
mod scratch;
#[cfg(feature = "plugins")]
mod so;
mod stub;
mod typed;
#[cfg(feature = "uefi")]
mod uefi;
#[cfg(any(feature = "luks", feature = "lvm"))]
mod volumes;
#[cfg(feature = "wifi")]
mod wifi;

pub use psboot_core::{MNT, bls, cmdline, disk, kexec, log, modules, name, set_name};
pub use psboot_ui as ui;

use disk::Root;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};
use stub::Stub;

pub fn fail(msg: impl std::fmt::Display) -> ! {
    ui::quiet(false);
    log!("{msg}");
    // When it is init, its end panics the kernel, which does not wait for the console.
    unsafe { libc::tcdrain(1) };
    exit(1)
}

/// What may change what boots. Locked down (Secure Boot) kexec takes only signed kernels, which boot as they
/// are; loader.conf's `editor no` takes the editor and the command line away, as in systemd-boot.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Policy {
    pub locked: bool,
    /// `e`: an entry changed for this boot.
    pub edit: bool,
    /// `c`: the command line.
    pub console: bool,
    /// psboot.shell, sh, and modules loaded by hand.
    pub shell: bool,
    /// Kernel arguments from psboot's command line, psboot/config and PsbootOptionsOneShot.
    pub extra_args: bool,
    /// A kernel typed at the command line or handed over by a plugin.
    pub typed_boot: bool,
}

impl Policy {
    pub const fn new(locked: bool, editor: bool) -> Policy {
        let free = !locked;
        Policy { locked, edit: editor && free, console: editor, shell: free, extra_args: free, typed_boot: free }
    }
}

pub(crate) fn policy() -> Policy {
    Policy::new(kexec::locked_down(), bli::editor())
}

/// psboot-stub's own arguments for psboot's kernel, which no entry gets: nr_cpus=1 on an arm64 spin-table machine.
const STUB_ARGS: &[&str] = if cfg!(target_arch = "aarch64") { &["nr_cpus"] } else { &[] };

/// An entry asked for: by the id systemd-boot gives it, which may be a glob, or by psboot's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Want {
    pub name: String,
    /// Not one out of tries (LoaderEntryPreferred).
    pub good: bool,
    /// For this boot only: it may also be to restart or shut down.
    pub once: bool,
}

/// What the command line asks of the boot loader ([`OWN`] names every option); a plugin reads its own with
/// [`psboot_core::option`]. `pass` is for the entry's kernel.
#[derive(Default)]
pub struct Opts {
    pub root: Option<String>,
    pub(crate) entry: Option<String>,
    /// `entry` is for this boot only (LoaderEntryOneShot).
    pub(crate) once: bool,
    /// What the menu starts on, the first of them there is: LoaderEntryPreferred, LoaderEntryDefault and
    /// loader.conf's ([`bli`]).
    pub(crate) default: Vec<Want>,
    /// Seconds the boot menu waits; 0: no menu, [`bli::FOREVER`]: no countdown; none: nothing says yet, and
    /// [`bli::apply`] makes it systemd-boot's own, the hidden menu.
    pub(crate) menu: Option<u64>,
    /// The 0 is systemd-boot's timeout, not psboot.menu=: a key held as psboot starts shows the menu.
    pub(crate) hidden: bool,
    pub wait: Option<u64>,
    pub(crate) shell: bool,
    pub(crate) pass: Vec<String>,
}

impl Opts {
    pub(crate) fn menu_secs(&self) -> u64 {
        self.menu.unwrap_or(0)
    }
}

pub(crate) fn opts() -> Opts {
    let (mut o, allowed) = (Opts::default(), policy());
    let all = cmdline();
    // Locked down, the disk's words come first ([`cmdline`]) and add no kernel arguments: only psboot's options.
    let unsigned = match allowed.extra_args {
        false => all.split_whitespace().count() - psboot_core::kernel_cmdline().split_whitespace().count(),
        true => 0,
    };
    let mut dashes = false;
    for (n, arg) in all.split_whitespace().enumerate() {
        let (k, v) = psboot_core::config::key_value(arg);
        dashes |= arg == "--";
        match (own(k), v) {
            (Some("root"), Some(v)) => o.root = Some(v.into()),
            (Some("entry"), Some(v)) => o.entry = Some(v.into()),
            (Some("menu"), Some(v)) => o.menu = v.parse().ok().or(o.menu),
            (Some("wait"), Some(v)) => o.wait = v.parse().ok(),
            (Some("shell"), None) => o.shell = allowed.shell,
            (Some(_), _) => {}
            // "--" would hand the rest to systemd.
            (None, None) if ["--", "rw", "ro", "rootwait"].contains(&k) => {}
            (None, Some(_))
                if ["root", "rootflags", "rootfstype", "init", "rdinit", "initrd", "BOOT_IMAGE"].contains(&k)
                    || STUB_ARGS.contains(&k) => {}
            // After "--" the system's, whatever a plugin says.
            (None, _) if !dashes && plugins().iter().any(|p| p.not_passed().contains(&k)) => {}
            (None, _) if n >= unsigned => o.pass.push(arg.into()),
            (None, _) => {}
        }
    }
    o
}

/// `psboot.<key>=` that says where the boot comes from or goes: locked down, only the kernel's command line's.
#[cfg(any(feature = "net", feature = "handoff"))]
pub(crate) fn signed_option(key: &str) -> Option<String> {
    if policy().locked { psboot_core::kernel_option(key) } else { psboot_core::option(key) }
}

/// `key` without psboot.: one of psboot's own.
fn own(key: &str) -> Option<&str> {
    key.strip_prefix("psboot.")
}

/// The entry picked, about to be kexec'd.
pub struct Boot {
    pub dev: PathBuf,
    /// How psboot.root= names the root.
    pub spec: String,
    pub id: String,
    pub title: String,
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    /// The entry's own, then `extra`; or as edited in the menu.
    pub options: Vec<String>,
    /// Kernel arguments from the boot loader's command line and the plugins.
    pub extra: Vec<String>,
    /// Named in errors: the entry's file.
    pub file: PathBuf,
    /// A disk's entry as it is, a signed UKI when locked down: what it boots may have secrets, the LUKS
    /// passphrases. Not one typed, edited, from a network or handed over by a plugin.
    #[cfg_attr(not(feature = "luks"), allow(dead_code))]
    pub(crate) trusted: bool,
    pub(crate) stub: Stub,
}

/// Where in the menu a plugin's items go.
#[derive(Clone, Copy, PartialEq)]
pub enum Place {
    /// After the entries.
    Entries,
    /// In the Advanced menu.
    Advanced,
    /// Small icons in the corner; asked again each second.
    Corner,
    /// Behind the power icon.
    Power,
    /// In a plugin's own menu ([`Submenu`]) of this id, after its entries.
    Menu(&'static str),
}

/// A menu of a plugin's own, opened by its item last in Advanced: the entries of the roots it has
/// [`Plugin::behind`] it, then the plugins' items for [`Place::Menu`] of its `id`. When the root to boot is
/// behind it, the countdown is there.
pub struct Submenu {
    /// Its [`Place::Menu`]; the plugin files' place of that name too, if they have one.
    pub id: &'static str,
    pub item: ui::Item,
}

/// What picking an item brought.
pub enum Picked {
    Nothing,
    Roots(Vec<Root>),
    /// The disks changed: scan them again.
    Rescan,
}

/// A part of psboot: what a feature or a machine adds. Every hook has a default that does nothing; they run
/// in the order the plugins were given to [`run`].
pub trait Plugin: Sync {
    fn name(&self) -> &'static str;

    /// The `psboot.<key>` options it reads, for the command line's `set` to know them.
    fn options(&self) -> &'static [&'static str] {
        &[]
    }

    /// Kernel arguments on psboot's own command line that are no entry's to get, by key, with a value or not;
    /// after `--` they are.
    fn not_passed(&self) -> &'static [&'static str] {
        &[]
    }

    /// How the systems it knows lay out an entry's tree on their roots.
    fn layout(&self) -> Option<&'static dyn bls::Layout> {
        None
    }

    /// No menu this time, whatever the command line says.
    fn no_menu(&self) -> bool {
        false
    }

    /// Whether it has drivers for `group`: "bt" (Bluetooth adapters), "net", "wifi".
    fn has_modules(&self, _group: &str) -> bool {
        false
    }

    /// Loads its drivers for `group` ("menu": screen and input, too); returns the ones that failed.
    fn load_modules(&self, _group: &str) -> Vec<String> {
        vec![]
    }

    /// First thing, before the disks are looked for.
    fn early(&self, _o: &Opts) {}

    /// psboot's own directory ([`psboot_core::home`]), when the machine knows it: its file system's node,
    /// and the directory on it.
    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        None
    }

    /// Makes the block devices it knows of (logical volumes), before each look at the disks.
    fn devices(&self) {}

    /// Where the block device `name` (`sda`, `nvme0n1p2`) comes in the order the disks are looked at, lower
    /// first, for a machine that knows better than psboot: 0 for the disk its image was started from, 1 for
    /// removable and USB ones, 2 for the rest.
    fn disk_rank(&self, _name: &str) -> Option<u8> {
        None
    }

    /// The LBA of the GPT header on the whole disk `disk`, when its platform keeps one where UEFI puts none: asked
    /// for a disk without a GPT at LBA 1 or its end, and what is there is checked like any GPT.
    fn gpt_at(&self, _disk: &Path) -> Option<u64> {
        None
    }

    /// No root is found: None when it hides none, else whether it showed more (asked a passphrase, say).
    fn unlock(&self) -> Option<bool> {
        None
    }

    /// Whether the machine's UEFI is one psboot runs behind and stands in for (U-Boot's, started by a shim): its
    /// setup is psboot's menu, psboot reports the entries as its boot manager would, and it enrolls no keys.
    fn uefi_stand_in(&self) -> bool {
        false
    }

    /// The root found to boot, before psboot reads what bootctl and systemctl asked of this boot ([`bli`]).
    fn found(&self, _dev: &Path) {}

    /// The root to boot when nothing is picked in the menu; else psboot.root=, else, without it, one by its
    /// partition type (see [`find_root`]).
    fn find_root(&self, _o: &Opts) -> Option<PathBuf> {
        None
    }

    /// Each file system while the disks are scanned: `dev` mounted on `root`.
    fn scanning(&self, _dev: &Path, _root: &Path) {}

    /// The disks are scanned.
    fn scanned(&self, _roots: &[Root]) {}

    /// Roots besides the disks', after the scan.
    fn roots(&self) -> Vec<Root> {
        vec![]
    }

    /// Roots that have come since: asked when the menu is about to show, and each second while it is up.
    fn late(&self) -> Vec<Root> {
        vec![]
    }

    /// Its own menu, now: none, or none yet.
    fn submenu(&self) -> Option<Submenu> {
        None
    }

    /// Whether `root`'s entries are in its [`Plugin::submenu`], not among the menu's own, while it has one.
    fn behind(&self, _root: &Root) -> bool {
        false
    }

    /// Why entry `n` of `root` is not to be trusted, a line or more: its icon is marked, and picked in the
    /// menu it boots only once that is read and agreed to.
    fn untrusted(&self, _root: &Root, _n: usize) -> Option<String> {
        None
    }

    /// Every root found; returns kernel arguments for the entry, unless the command line has them already.
    fn arguments(&self, _roots: &[Root]) -> Vec<String> {
        vec![]
    }

    /// The roots are scanned and the menu is up.
    fn start(&self) {}

    /// Its items in a part of the menu, now.
    fn items(&self, _place: Place) -> Vec<ui::Item> {
        vec![]
    }

    /// Item `n` of [`Plugin::items`] for `place` was picked.
    fn picked(&self, _place: Place, _n: usize) -> Picked {
        Picked::Nothing
    }

    /// Its command line, opened by `c` in the menu and Ctrl-c in the entry editor.
    fn console(&self) -> Option<fn()> {
        None
    }

    /// The entry's files on `root` (as the entry names them), before they are read.
    fn fetch(&self, _root: &Path, _files: &[String]) -> Result<(), String> {
        Ok(())
    }

    /// The root is mounted on /mnt: change the entry, keep files there.
    fn prepare(&self, _b: &mut Boot) {}

    /// Boots it another way; returns when it does not.
    fn boot(&self, _b: &Boot) {}

    /// The entry's kernel is loaded; the kexec is next.
    fn stop(&self) {}

    /// Restarts or shuts down the machine its own way: true when it took it, and then it returns only when that
    /// failed.
    fn power(&self, _p: Power) -> bool {
        false
    }
}

/// A plugin that is only how its systems lay out their roots, from a crate that knows them.
pub struct Systems {
    pub name: &'static str,
    /// [`Plugin::not_passed`].
    pub not_passed: &'static [&'static str],
    pub layout: &'static dyn bls::Layout,
}

impl Plugin for Systems {
    fn name(&self) -> &'static str {
        self.name
    }

    fn not_passed(&self) -> &'static [&'static str] {
        self.not_passed
    }

    fn layout(&self) -> Option<&'static dyn bls::Layout> {
        Some(self.layout)
    }
}

static SETUP: OnceLock<(&'static str, Vec<&'static dyn Plugin>)> = OnceLock::new();

/// psboot's own `psboot.<key>` options and the menu's.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) const OWN: [&str; 10] =
    ["root", "entry", "menu", "wait", "shell", "count", "theme", "ui", "rotate", "keymap"];

/// The ones psboot/config comes too late for: only the kernel's command line sets them.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) const KERNEL_ONLY: [&str; 3] = ["dir", "quiet", "logo_log"];

/// Every `psboot.<key>` option psboot/config takes: [`OWN`], then `plugins`'.
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) fn options_of(plugins: &[&'static dyn Plugin]) -> Vec<&'static str> {
    OWN.into_iter().chain(plugins.iter().flat_map(|p| p.options().iter().copied())).collect()
}

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) fn options() -> Vec<&'static str> {
    options_of(plugins())
}

/// Over the menu.
pub(crate) fn title() -> &'static str {
    SETUP.get().map_or("psboot", |s| s.0)
}

pub(crate) fn plugins() -> &'static [&'static dyn Plugin] {
    SETUP.get().map_or(&[], |s| &s.1)
}

pub(crate) fn uefi_stand_in() -> bool {
    plugins().iter().any(|p| p.uefi_stand_in())
}

fn each(mut f: impl FnMut(&'static dyn Plugin)) {
    plugins().iter().for_each(|p| f(*p));
}

#[cfg_attr(not(any(feature = "bt", feature = "net")), allow(dead_code))]
pub(crate) fn has_modules(group: &str) -> bool {
    plugins().iter().any(|p| p.has_modules(group))
}

pub(crate) fn load_modules(group: &str) -> Vec<String> {
    plugins().iter().flat_map(|p| p.load_modules(group)).collect()
}

/// Stops every plugin, before a kexec, and has the log over a boot logo drawn to its end.
pub fn stop() {
    each(|p| p.stop());
    ui::logo_log_now();
}

/// Restart and Shut down behind the power icon.
struct PowerMenu;

impl Plugin for PowerMenu {
    fn name(&self) -> &'static str {
        "power"
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        let item = |icon, title: &str, id: &str| ui::Item {
            title: title.into(),
            look: ui::Look::system(icon, title, ui::accent::SYSTEM),
            id: id.into(),
            ..Default::default()
        };
        match place {
            Place::Power => {
                vec![item("restart", "Restart", "auto-reboot"), item("power", "Shut down", "auto-poweroff")]
            }
            _ => vec![],
        }
    }

    fn picked(&self, _place: Place, n: usize) -> Picked {
        fail(power(if n == 0 { Power::Restart } else { Power::Off }))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Power {
    Restart,
    Off,
}

/// Restarts or shuts down: the first plugin whose [`Plugin::power`] takes it, else [`reboot`]. Returns why not.
pub fn power(p: Power) -> String {
    match plugins().iter().find(|x| x.power(p)) {
        Some(x) => format!("the {} plugin did not {}", x.name(), if p == Power::Off { "shut down" } else { "restart" }),
        None => reboot(p),
    }
}

/// Stops every plugin and has the kernel restart the machine or shut it down; returns why it did not.
pub(crate) fn reboot(p: Power) -> String {
    stop();
    unsafe { libc::sync() };
    unsafe { libc::reboot(if p == Power::Off { libc::RB_POWER_OFF } else { libc::RB_AUTOBOOT }) };
    format!("cannot restart or shut down: {}", io::Error::last_os_error())
}

/// The plugins built in, by their cargo features. A feature's drivers are in the initramfs or come in a `.psb`.
pub fn builtin() -> Vec<&'static dyn Plugin> {
    vec![
        #[cfg(feature = "plugins")]
        &plugins::FILES,
        #[cfg(any(feature = "luks", feature = "lvm"))]
        &volumes::Volumes,
        #[cfg(feature = "bt")]
        &bluetooth::BT,
        #[cfg(feature = "net")]
        &network::NET,
        #[cfg(feature = "wifi")]
        &wifi::WIFI,
        #[cfg(feature = "commands")]
        &commands::Commands,
        #[cfg(feature = "handoff")]
        &handoff::Handoff,
        #[cfg(feature = "uefi")]
        &uefi::Uefi,
        #[cfg(feature = "bootc")]
        &Systems { name: "bootc", not_passed: psboot_bootc_layout::NOT_PASSED, layout: &psboot_bootc_layout::Bootc },
        &program::Programs,
        &firmware::Firmware,
        &PowerMenu,
    ]
}

/// How long psboot.root= is waited for when psboot.wait= does not say.
const ROOT_WAIT: Duration = Duration::from_secs(30);
/// How long a root with entries is waited for before one that boots without them is the default: a disk with
/// entries may come later than one without.
const UNLISTED_WAIT: Duration = Duration::from_secs(5);

/// The first of `specs` ([`disk::find`]'s names; none: the first root by its partition type, with entries, or
/// after [`UNLISTED_WAIT`] without) there is, looked for once a second and as a block device comes, until `wait`
/// is over. The plugins make theirs before each look ([`Plugin::devices`]), and one may unlock a volume once
/// when none is there ([`Plugin::unlock`]).
pub fn find_root(specs: &[&str], wait: Duration) -> Option<PathBuf> {
    let started = Instant::now();
    let until = started + wait;
    // Looked for once more before the wait is over, however short.
    let unlisted_from = UNLISTED_WAIT.min(wait.saturating_sub(Duration::from_secs(1)));
    let mut asked = false;
    let blocks = || fs::read_dir("/sys/class/block").into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    let (mut seen, mut tried): (Vec<_>, Option<Instant>) = (vec![], None);
    loop {
        if tried.is_some() && Instant::now() >= until {
            return None;
        }
        let now = blocks();
        if now == seen && tried.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            sleep(Duration::from_millis(100));
            continue;
        }
        (seen, tried) = (now, Some(Instant::now()));
        each(|p| p.devices());
        let dev = if specs.is_empty() {
            // Its own disk's partitions come first.
            psboot_core::home::find();
            let unlisted = || (started.elapsed() >= unlisted_from).then(disk::by_type_unlisted)?;
            disk::by_type().or_else(unlisted)
        } else {
            specs.iter().find_map(|s| disk::find(s))
        };
        if dev.is_some() {
            return dev;
        }
        if !asked && let Some(more) = plugins().iter().find_map(|p| p.unlock()) {
            asked = true;
            if more {
                tried = None;
            }
        }
    }
}

/// psboot.root=, else the first root by its partition type; an error when there is none: no other root stands
/// in for psboot.root=.
fn default_root(o: &Opts) -> Result<PathBuf, String> {
    let wait = o.wait.map_or(ROOT_WAIT, Duration::from_secs);
    let specs: Vec<&str> = o.root.as_deref().into_iter().collect();
    let what = o.root.as_ref().map_or("no root".into(), |r| format!("psboot.root={r} not"));
    find_root(&specs, wait).ok_or_else(|| format!("{what} found after {}s", wait.as_secs()))
}

/// Every root on the disks, the plugins looking on.
fn scan() -> Vec<Root> {
    each(|p| p.devices());
    if let Some((dev, dir)) = plugins().iter().find_map(|p| p.home()) {
        psboot_core::home::set(dev, dir);
    }
    let roots = disk::scan(&mut |dev, root| each(|p| p.scanning(dev, root)));
    each(|p| p.scanned(&roots));
    roots
}

/// A kernel, its initramfs and its arguments.
pub(crate) type Files = (PathBuf, PathBuf, Vec<String>);

/// Root `dev` mounted on /mnt, its entries, and the one whose file [`bls::loader_id`] names `name`: no other.
/// Of two by that name, the one with psboot's `id`.
pub(crate) fn entry_on(dev: &Path, name: &str, id: &str) -> Result<(Vec<(PathBuf, bls::Entry)>, usize), String> {
    mount(dev).map_err(|e| format!("cannot mount {}: {e}", dev.display()))?;
    let list = bls::mounted().entries();
    let named = |(p, e): &(PathBuf, bls::Entry)| bls::loader_id(p, e) == name;
    let same = |(p, e): &(PathBuf, bls::Entry)| bls::mounted().entry_id(p, e) == id;
    match list.iter().position(|x| named(x) && same(x)).or_else(|| list.iter().position(named)) {
        Some(at) => Ok((list, at)),
        None => {
            disk::umount(psboot_core::MNT_C);
            Err(format!("{name} is no longer on {}", dev.display()))
        }
    }
}

/// Root `dev` mounted on /mnt, its entries, and the first one that one of `wants` names as psboot.entry= does
/// ([`bls::named`]), with tries left where it is to be good; else the first.
fn picked_on(dev: &Path, wants: &[Want]) -> (Vec<(PathBuf, bls::Entry)>, usize) {
    mount(dev).unwrap_or_else(|e| fail(format!("cannot mount {}: {e}", dev.display())));
    let list = bls::mounted().entries();
    if list.is_empty() {
        fail(format!("no BLS entries on {}", dev.display()));
    }
    let local = disk::Kind::of(dev) == disk::Kind::Disk;
    let at = |w: &Want| {
        let named = |(p, e): &(PathBuf, bls::Entry)| {
            bls::named(&bls::mounted().entry_id(p, e), &bls::loader_id(p, e), &w.name)
                && !(w.good && e.tries.is_some_and(|t| t.0 == 0))
                && !(local && e.missing)
        };
        list.iter().position(named)
    };
    let at = wants.iter().find_map(at).unwrap_or_else(|| {
        if let Some(w) = wants.first() {
            log!("no BLS entry {}; booting the default one", w.name);
        }
        0
    });
    (list, at)
}

/// First, before the options are read: the plugins are known, and the root of a boot that failed, when the init
/// starts psboot again, is unmounted.
fn setup(title: &'static str, plugins: Vec<&'static dyn Plugin>) {
    let _ = SETUP.set((title, plugins));
    ui::hush();
    ui::logo_log();
    self::plugins().iter().filter_map(|p| p.layout()).for_each(bls::add_layout);
    psboot_blk::gpt::elsewhere(|disk| self::plugins().iter().find_map(|p| p.gpt_at(disk)));
    psboot_blk::root::rank(|name| {
        let asked = self::plugins().iter().find_map(|p| p.disk_rank(name));
        asked.or_else(|| psboot_core::home::started_from(name).then_some(0))
    });
    ui::on_power(|| {
        log!("power button: shutting down");
        fail(power(Power::Off));
    });
    disk::umount(psboot_core::MNT_C);
}

/// No menu, whatever its seconds: an entry or a shell is asked for, or a plugin says so.
fn never_menu(o: &Opts) -> bool {
    o.entry.is_some() || o.shell || plugins().iter().any(|p| p.no_menu())
}

/// No menu: one is not asked for, or [`never_menu`].
fn no_menu(o: &Opts) -> bool {
    o.menu == Some(0) || never_menu(o)
}

/// systemd-boot's hidden menu: a key held or pressed as psboot starts shows it, and it waits; an entry's own key
/// (`1` to `9`, `l`, `w`, `a`, `s`) boots that entry instead, which the menu finds (this returns the key), and
/// shows it where there is none. So do an entry that did not start ([`failed_boot`]) and no root to boot (`lost`).
fn held(o: &mut Opts, lost: bool) -> Option<ui::Hot> {
    let again = Path::new(scratch::AGAIN).exists();
    if !o.hidden || never_menu(o) {
        return None;
    }
    let key = if again || lost { None } else { ui::held() };
    let entry = key.flatten().filter(|h| matches!(h, ui::Hot::Entry(_) | ui::Hot::Next(_)));
    let why = match (again, lost, key) {
        (true, ..) => "back from an entry or a shell: the boot menu",
        (_, true, _) => "no root: the boot menu",
        (.., Some(_)) if entry.is_some() => "an entry's own key is held: that entry, else the boot menu",
        (.., Some(_)) => "a key is held: the boot menu",
        (.., None) => return None,
    };
    log!("{why}");
    o.menu = Some(bli::FOREVER);
    entry
}

/// The options again, with the config found on the way and what bootctl, systemctl and PsbootOptionsOneShot
/// asked of this boot.
fn reread(dev: Option<&Path>) -> Opts {
    bli::read(dev);
    let mut o = opts();
    bli::apply(&mut o);
    o
}

/// Boots, `title` over the menu, with `plugins` (the [`builtin`] ones, and a machine's own). Returns only by
/// exiting, for the init to drop to a shell.
pub fn run(title: &'static str, plugins: Vec<&'static dyn Plugin>) -> ! {
    setup(title, plugins);
    let o = opts();
    kexec::lock_down();
    if policy().locked {
        log!("locked down (Secure Boot): kexec boots only signed kernels, and there is no shell");
    }
    // A menu psboot.menu= asks for loads its drivers while the root is looked for; the hidden one when it comes.
    let screen = (o.menu.is_some() && !no_menu(&o)).then(|| ui::start(|| load_modules("menu")));
    each(|p| p.early(&o));
    let dev = match self::plugins().iter().find_map(|p| p.find_root(&o)) {
        Some(d) => Ok(d),
        None => default_root(&o),
    };
    match &dev {
        Ok(d) => each(|p| p.found(d)),
        Err(e) if no_menu(&o) => fail(e),
        Err(e) => {
            log!("{e}: nothing boots by itself");
            menu::no_root(e);
        }
    }
    fs::create_dir_all(MNT).ok();
    let mut roots = scan();
    let mut o = reread(dev.as_deref().ok());
    let key = held(&mut o, dev.is_err());
    ui::beeps(bli::beep());
    let screen = if no_menu(&o) { None } else { screen.or_else(|| Some(ui::start(|| load_modules("menu")))) };
    firmware::auto(screen.is_some());
    roots.extend(self::plugins().iter().flat_map(|p| p.roots()));
    // A plugin's root that it then did not bring.
    if let Ok(dev) = &dev
        && disk::Kind::of(dev) != disk::Kind::Disk
        && !roots.iter().any(|r| &r.dev == dev)
    {
        fail(format!("no entries from {}", o.root.as_deref().unwrap_or("the root")));
    }
    let args: Vec<String> = self::plugins().iter().flat_map(|p| p.arguments(&roots)).collect();
    if let (None, Ok(dev)) = (&screen, &dev) {
        menu::pick_item(&roots, dev, &menu::wanted(&o));
    }
    let chosen = screen.and_then(|s| menu::choose(s, &mut o, &mut roots, dev.as_deref().ok(), &args, key));
    psboot_core::firmware::release();
    let chosen = match (chosen, dev) {
        (Some(c), _) => c,
        (None, Err(e)) => fail(e),
        (None, Ok(dev)) => {
            LATE.store(o.hidden && !never_menu(&o), Ordering::Relaxed);
            if o.shell {
                mount(&dev).unwrap_or_else(|e| fail(format!("cannot mount {}: {e}", dev.display())));
                fail("psboot.shell is set; root is mounted on /mnt".to_string());
            }
            let (list, at) = picked_on(&dev, &menu::wanted(&o));
            menu::Chosen { dev, list, at, edited: None }
        }
    };
    if o.shell {
        fail("psboot.shell is set; root is mounted on /mnt".to_string());
    }
    boot_entry(&o, &roots, &args, chosen)
}

/// The hidden menu was not asked for as psboot started: a key held when the entry is about to start still shows it
/// ([`late_key`]).
static LATE: AtomicBool = AtomicBool::new(false);

/// A keyboard that came after [`held`] looked (USB ones after a warm reboot, a Mac's seconds late) and a key held on
/// it: psboot again, with the boot menu.
fn late_key() {
    if !LATE.load(Ordering::Relaxed) || !ui::key_down() {
        return;
    }
    log!("a key is held: the boot menu");
    fs::write(scratch::AGAIN, "").ok();
    stop();
    let mut args = std::env::args_os();
    let name = args.next().unwrap_or_else(|| "psboot".into());
    let e = Command::new("/proc/self/exe").arg0(name).args(args).exec();
    fail(format!("cannot start psboot again: {e}"))
}

/// Boots the entry chosen, on its root on /mnt.
fn boot_entry(o: &Opts, roots: &[Root], args: &[String], c: menu::Chosen) -> ! {
    let (conf, e) = &c.list[c.at];
    let dev = c.dev;
    bli::report(&c.list, &menu::item_ids(), &c.list[c.at]);
    if e.program {
        let file = e.efi.as_deref().and_then(|f| bls::mounted().resolve(f));
        let Some(file) = file.as_deref().and_then(|f| f.strip_prefix(MNT).ok()) else {
            fail(format!("EFI program of {} not found", conf.display()))
        };
        let (title, file) = (bls::title(conf, e), file.to_string_lossy());
        failed_boot(program::start(&title, &dev, Path::new(MNT), &file, &e.options.join(" ")));
    }
    // Locked down, a UKI is verified whole below; a Type #1 entry's initrd and arguments are not.
    let from_disk = disk::Kind::of(&dev) == disk::Kind::Disk && e.uki_url.is_none();
    let trusted = c.edited.is_none() && from_disk && (!policy().locked || bls::mounted().uki_file(e).is_some());
    let e = &uki_url(e.clone()).unwrap_or_else(|e| fail(e));
    let (kernel, initrd, options, extra, stub) = match c.edited {
        Some((kernel, initrd, options)) => (kernel, initrd, options, vec![], Stub::entry(None)),
        None => {
            for p in plugins() {
                p.fetch(&dev, &bls::entry_files(e)).unwrap_or_else(|e| fail(e));
            }
            let uki = bls::mounted().uki_file(e);
            let image =
                uki.as_deref().map(|u| measure::staged(u, "uki.efi").map_err(|err| format!("{}: {err}", u.display())));
            let image = image.transpose().unwrap_or_else(|e| fail(e));
            let read = &bls::Entry { file: image.clone().or_else(|| e.file.clone()), ..e.clone() };
            let (kernel, initrd, own) = match uki.as_deref().zip(image.as_deref()).filter(|_| policy().locked) {
                Some((u, i)) => signed(u, i, e.profile),
                None => bls::mounted().boot_files(conf, read, Path::new(psboot_core::SCRATCH)).map(|(k, i)| (k, i, None)),
            }
            .unwrap_or_else(|e| fail(e));
            let mut stub = Stub::entry(uki.zip(image).map(|(u, i)| (u, i, e.profile)));
            stub.sealed = own.is_some();
            stub.tree = devicetree(read).unwrap_or_else(|e| fail(e));
            let (initrd, own) = stub.files(initrd, own.unwrap_or_else(|| bls::options(e)));
            let (options, extra) = if stub.sealed { (own, vec![]) } else { arguments(o, args, &dev, own) };
            (kernel, initrd, options, extra, stub)
        }
    };
    let spec = roots.iter().find(|r| r.dev == dev).map_or_else(|| dev.display().to_string(), |r| r.spec.clone());
    let (id, title) = (bls::mounted().entry_id(conf, e), bls::title(conf, e));
    launch(Boot { spec, id, title, dev, kernel, initrd, options, extra, file: conf.clone(), trusted, stub })
}

/// The entry's own DeviceTree for the next kernel, as systemd-boot installs one: its `devicetree`, which must
/// be there, else its UKI's .dtb. Only arm64 kernels take one, through kexec_load, which lockdown refuses.
fn devicetree(e: &bls::Entry) -> Result<Option<Vec<u8>>, String> {
    let taken = cfg!(target_arch = "aarch64") && !policy().locked;
    let tree = match (&e.devicetree, bls::mounted().uki_file(e)) {
        (Some(_), _) if !taken => {
            log!("the entry's devicetree is left out: only arm64 kernels take one, and not when locked down");
            None
        }
        (Some(p), _) => {
            let file = bls::mounted().resolve(p).ok_or_else(|| io::Error::other("not found"));
            let tree = file.and_then(|f| psboot_core::read_file(f, psboot_core::uki::DTB_MAX));
            Some(tree.map_err(|err| format!("devicetree {p}: {err}"))?)
        }
        (None, Some(u)) if taken => psboot_core::uki::dtb(&u, e.profile, psboot_core::chid::Machine::this())
            .unwrap_or_else(|err| {
                log!("{}: its DeviceTree: {err}; booting with the firmware's", u.display());
                None
            }),
        _ => None,
    };
    if tree.is_some() && !e.overlays.is_empty() {
        log!("the entry's devicetree-overlay is left out: psboot does not apply overlays");
    }
    Ok(tree)
}

/// An entry's `uki-url` fetched to a file, which it then boots.
fn uki_url(e: bls::Entry) -> Result<bls::Entry, String> {
    let Some(url) = e.uki_url.clone() else { return Ok(e) };
    #[cfg(feature = "net")]
    {
        let to = Path::new(psboot_core::SCRATCH).join("uki-url.efi");
        log!("fetching {url}");
        network::fetch(&url, &to)?;
        Ok(bls::Entry { file: Some(to), ..e })
    }
    #[cfg(not(feature = "net"))]
    Err(format!("{url}: psboot is built without the network"))
}

/// A UKI as the firmware starts one under Secure Boot: its kernel and initrd when a Secure Boot key signed it,
/// and its own command line when it has one, which systemd-stub then takes in place of the entry's options.
fn signed(uki: &Path, image: &Path, profile: u32) -> Result<(PathBuf, PathBuf, Option<Vec<String>>), String> {
    let at = |e: io::Error| format!("{}: {e}", uki.display());
    // Read once: what is checked is what boots.
    let b = psboot_core::open_file(image, 0).and_then(|f| psboot_core::read_all(f, psboot_core::room())).map_err(at)?;
    psboot_sig::pe::verify(&b)
        .and_then(|()| psboot_sig::sbat::verify(&b))
        .map_err(|e| format!("Secure Boot refused {}: {e}", uki.display()))?;
    let mut f = io::Cursor::new(&b);
    let own = psboot_core::uki::info_at(&mut f, profile).map_err(at)?.cmdline;
    let (kernel, initrd) = psboot_core::uki::split_at(&mut f, Path::new(psboot_core::SCRATCH), profile).map_err(at)?;
    Ok((kernel, initrd, (!own.is_empty()).then(|| own.split_whitespace().map(String::from).collect())))
}

/// Boots `b`: the plugins change it, one may boot it its own way, else it is kexec'd.
pub(crate) fn launch(mut b: Boot) -> ! {
    bli::forget_counted();
    if let Some(a) = b.stub.before(&b.dev, &b.file) {
        add(&mut b.options, [a.clone()]);
        b.extra.push(a);
    }
    let more = bli::one_shot_args().to_vec();
    each(|p| p.prepare(&mut b));
    add(&mut b.options, more);
    log!("booting {}", b.title);
    if !b.extra.is_empty() {
        log!("extra kernel arguments: {}", b.extra.join(" "));
    }
    each(|p| p.boot(&b));
    exec_boot(&b, &b.kernel, &b.initrd, &b.options.join(" "))
}

/// Kexecs `b` as these files, which a plugin may have made of its own.
pub(crate) fn exec_boot(b: &Boot, kernel: &Path, initrd: &Path, cmdline: &str) -> ! {
    // Not through a shim, whose U-Boot starts the entry's kernel only later.
    let own = kernel == b.kernel;
    let staged =
        |f: &Path, name| measure::staged(f, name).unwrap_or_else(|e| failed_boot(format!("{}: {e}", f.display())));
    let (loaded, initrd) = (staged(kernel, "staged-kernel"), staged(initrd, "staged-initrd"));
    let measured = || b.stub.loaded(&loaded, &initrd, cmdline);
    let before = || {
        late_key();
        stop();
        if own {
            bli::exec_time();
        }
    };
    let err = kexec::exec(&loaded, &initrd, cmdline, b.stub.tree.as_deref(), &measured, &before).unwrap_err();
    let unsigned = matches!(
        err.raw_os_error(),
        Some(libc::EPERM | libc::EKEYREJECTED | libc::ENOKEY | libc::EBADMSG | libc::ENODATA)
    );
    if unsigned && policy().locked {
        failed_boot(format!(
            "kexec refused {} ({err}): the kernel is locked down (Secure Boot) and loads only kernels signed by \
             a key it trusts: built in, in the firmware's db, or in shim's MOK list",
            kernel.display()
        ));
    }
    failed_boot(format!("kexec failed for {}: {err}", b.file.display()))
}

/// The entry did not start, for `why`: back to the menu, or the restart loader.conf's reboot-on-error asks
/// for, after 5 s as systemd-boot's.
fn failed_boot(why: String) -> ! {
    fs::write(scratch::AGAIN, "").ok();
    if !bli::restart_on_error() {
        fail(why);
    }
    ui::quiet(false);
    log!("{why}");
    log!("restarting in 5s (loader.conf: reboot-on-error)");
    sleep(Duration::from_secs(5));
    fail(power(Power::Restart))
}

/// Read-only, its journal replayed; without that on a read-only device (LVM, LUKS), which cannot, and when the
/// system hibernated ([`disk::hibernated`]).
pub(crate) fn mount(dev: &Path) -> io::Result<()> {
    disk::mount(dev, libc::MS_RDONLY).or_else(|_| disk::peek(dev))
}

/// `more` at the end of the kernel's arguments in `options`: before a `--`, after which they are init's.
fn add(options: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    let at = options.iter().position(|a| a == "--").unwrap_or(options.len());
    options.splice(at..at, more);
}

/// The entry's kernel arguments, and after them the extra ones: from the boot
/// loader's command line, the plugins' `args`, and root= if none.
pub(crate) fn arguments(o: &Opts, args: &[String], dev: &Path, mut options: Vec<String>) -> (Vec<String>, Vec<String>) {
    let key = psboot_core::config::key;
    let given = |a: &String| o.pass.iter().any(|x| key(x) == key(a));
    let mut extra = vec![];
    for a in o.pass.iter().chain(args.iter().filter(|a| !given(a))) {
        if !options.contains(a) && !extra.contains(a) {
            extra.push(a.clone());
        }
    }
    if !options.iter().chain(&extra).any(|a| a.starts_with("root=")) {
        extra.extend(disk::gpt_auto_root(dev));
    }
    add(&mut options, extra.iter().cloned());
    (options, extra)
}

/// PsbootOptionsOneShot's words ([`bli`]): psboot's join its command line for this boot, so the options and the
/// plugins see them; returns the others, kernel arguments for the entry booted: locked down, none.
pub(crate) fn one_shot(args: &str) -> Vec<String> {
    log!("{} for this boot: {args}", psboot_core::efivar::OPTIONS_ONE_SHOT);
    let key = psboot_core::config::key;
    let (mine, more): (Vec<&str>, Vec<&str>) = args.split_whitespace().partition(|a| own(key(a)).is_some());
    mine.into_iter().for_each(psboot_core::config::once);
    let more: Vec<String> = more.into_iter().map(String::from).collect();
    if !policy().extra_args && !more.is_empty() {
        log!("Secure Boot: {} left out", more.join(" "));
        return vec![];
    }
    more
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies() {
        let p = |locked, editor| {
            let p = Policy::new(locked, editor);
            (p.edit, p.console, p.shell, p.extra_args, p.typed_boot)
        };
        assert_eq!(p(false, true), (true, true, true, true, true));
        assert_eq!(p(false, false), (false, false, true, true, true));
        assert_eq!(p(true, true), (false, true, false, false, false));
        assert_eq!(p(true, false), (false, false, false, false, false));
    }

    #[test]
    fn extra_arguments_stay_the_kernels() {
        let s = |w: &[&str]| w.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let o = Opts { pass: s(&["quiet", "root=/dev/x"]), ..Default::default() };
        let (options, extra) = arguments(&o, &s(&["a=1", "quiet"]), Path::new("/"), s(&["ro", "--", "single"]));
        assert_eq!(extra, ["quiet", "root=/dev/x", "a=1"]);
        assert_eq!(options, ["ro", "quiet", "root=/dev/x", "a=1", "--", "single"]);
        let mut options = s(&["ro"]);
        add(&mut options, s(&["psboot.counted=u:/x"]));
        assert_eq!(options, ["ro", "psboot.counted=u:/x"]);
    }

    #[test]
    fn one_shot_words() {
        let more = one_shot("psboot.hop=0 quiet psboot.uefi=0 loglevel=7");
        if policy().extra_args {
            assert_eq!(more, ["quiet", "loglevel=7"]);
        }
        let line = psboot_core::config::once_words().join(" ");
        assert_eq!(line, "psboot.hop=0 psboot.uefi=0");
        // Locked down, the kernel's own words win.
        let kernel = psboot_core::kernel_cmdline();
        match policy().locked {
            true => assert!(cmdline().starts_with(&line) && cmdline().ends_with(&kernel)),
            false => assert!(cmdline().starts_with(&kernel) && cmdline().ends_with(&line)),
        }
        assert_eq!(psboot_core::option("uefi").as_deref(), Some("0"));
    }
}
