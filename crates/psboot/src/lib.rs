//! A kexec boot loader: finds the roots and their BLS entries, shows a menu when there is a screen, kexecs
//! into the entry picked. Everything else, a machine's needs too, is a [`Plugin`].
mod bli;
#[cfg(feature = "bt")]
mod bluetooth;
#[cfg(feature = "bootc")]
mod bootc;
#[cfg(feature = "commands")]
mod commands;
#[cfg(any(feature = "bt", feature = "wifi"))]
mod connection;
mod firmware;
#[cfg(feature = "handoff")]
mod handoff;
mod measure;
#[cfg(feature = "net")]
mod network;
#[cfg(feature = "plugins")]
mod plugins;
#[cfg(feature = "plugins")]
mod so;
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
use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::{Duration, Instant};

pub fn fail(msg: impl std::fmt::Display) -> ! {
    ui::quiet(false);
    log!("{msg}");
    // When it is init, its end panics the kernel, which does not wait for the console.
    unsafe { libc::tcdrain(1) };
    exit(1)
}

/// Marks that the menu was shown before, by this initramfs.
const AGAIN: &str = "/tmp/psboot-again";
const GRAY: u32 = 0x6b7280;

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
    /// Kernel arguments from psboot's command line, psboot/config and psboot/once.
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

/// What the kernel command line asks of the boot loader: psboot.root=, .entry=, .menu=, .wait=, .shell;
/// a plugin reads its own with [`psboot_core::option`], and psboot.dir= is [`psboot_core::home`]'s. `pass` is
/// for the entry's kernel.
#[derive(Default)]
pub struct Opts {
    pub root: Option<String>,
    pub entry: Option<String>,
    /// The entry the menu starts on, as LoaderEntryDefault names it ([`bli`]).
    pub default: Option<String>,
    /// Seconds the boot menu waits; 0: no menu, [`bli::FOREVER`]: no countdown.
    pub menu: u64,
    /// psboot.menu= is given.
    pub menu_set: bool,
    pub wait: Option<u64>,
    pub shell: bool,
    pub pass: Vec<String>,
}

pub fn opts() -> Opts {
    let (mut o, allowed) = (Opts { menu: 8, ..Default::default() }, policy());
    let all = cmdline();
    // Locked down, the disk's words come first ([`cmdline`]) and add no kernel arguments: only psboot's options.
    let unsigned = match allowed.extra_args {
        false => all.split_whitespace().count() - psboot_core::kernel_cmdline().split_whitespace().count(),
        true => 0,
    };
    for (n, arg) in all.split_whitespace().enumerate() {
        let (k, v) = psboot_core::config::key_value(arg);
        match (own(k), v) {
            (Some("root"), Some(v)) => o.root = Some(v.into()),
            (Some("entry"), Some(v)) => o.entry = Some(v.into()),
            (Some("menu"), Some(v)) => (o.menu, o.menu_set) = (v.parse().unwrap_or(o.menu), true),
            (Some("wait"), Some(v)) => o.wait = v.parse().ok(),
            (Some("shell"), None) => o.shell = allowed.shell,
            (Some(_), _) => {}
            // "--" would hand the rest to systemd.
            (None, None) if ["--", "rw", "ro", "rootwait"].contains(&k) => {}
            (None, Some(_))
                // nr_cpus is psboot-stub's, for psboot's own kernel on a spin-table machine.
                if ["root", "rootflags", "rootfstype", "init", "rdinit", "initrd", "BOOT_IMAGE", "nr_cpus"]
                    .contains(&k)
                    || plugins().iter().any(|p| p.not_passed().contains(&k)) => {}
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
    pub trusted: bool,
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
    /// In the Network menu, after its entries.
    Network,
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

    /// Kernel arguments on psboot's own command line that are no entry's to get.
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

    /// No root is found: None when it hides none, else whether it showed more (asked a passphrase, say).
    fn unlock(&self) -> Option<bool> {
        None
    }

    /// The root found to boot, before psboot reads what bootctl and systemctl asked of this boot ([`bli`]).
    fn found(&self, _dev: &Path) {}

    /// The root to boot when nothing is picked in the menu; else psboot.root=, else one by its partition type
    /// (see [`find_root`]).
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

    /// The Network item, last in Advanced, when it has a network. It opens a menu of the entries of the roots
    /// that are [`Plugin::behind`] it, then the plugins' items for [`Place::Network`].
    fn network(&self) -> Option<ui::Item> {
        None
    }

    /// Whether `root`'s entries are in the Network menu, not among the menu's own.
    fn behind(&self, _root: &Root) -> bool {
        false
    }

    /// An address typed in the Network menu that is no URL of psboot's own (an image's name, say): None when
    /// it does not take such a one, else as [`Plugin::picked`].
    fn address(&self, _text: &str) -> Option<Picked> {
        None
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

static SETUP: OnceLock<(&'static str, Vec<&'static dyn Plugin>)> = OnceLock::new();

/// Every `psboot.<key>` option: psboot's own and the menu's, then the plugins'.
pub fn options() -> Vec<&'static str> {
    let own = ["root", "entry", "menu", "wait", "shell", "theme", "ui", "rotate"];
    own.into_iter().chain(plugins().iter().flat_map(|p| p.options().iter().copied())).collect()
}

/// Over the menu.
pub fn title() -> &'static str {
    SETUP.get().map_or("psboot", |s| s.0)
}

pub fn plugins() -> &'static [&'static dyn Plugin] {
    SETUP.get().map_or(&[], |s| &s.1)
}

fn each(mut f: impl FnMut(&'static dyn Plugin)) {
    plugins().iter().for_each(|p| f(*p));
}

pub fn has_modules(group: &str) -> bool {
    plugins().iter().any(|p| p.has_modules(group))
}

pub fn load_modules(group: &str) -> Vec<String> {
    plugins().iter().flat_map(|p| p.load_modules(group)).collect()
}

/// Stops every plugin, before a kexec.
pub fn stop() {
    each(|p| p.stop());
}

/// Restart and Shut down behind the power icon.
struct PowerMenu;

impl Plugin for PowerMenu {
    fn name(&self) -> &'static str {
        "power"
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        let item = |icon, title: &str| ui::Item {
            title: title.into(),
            look: ui::Look::system(icon, title, GRAY),
            ..Default::default()
        };
        if place == Place::Power { vec![item("restart", "Restart"), item("power", "Shut down")] } else { vec![] }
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
        &bootc::Bootc,
        &firmware::Firmware,
        &PowerMenu,
    ]
}

/// How long psboot.root= is waited for when psboot.wait= does not say.
const ROOT_WAIT: Duration = Duration::from_secs(30);

/// The first of `specs` ([`disk::find`]'s names; none: the first root by its partition type) there is, looked for
/// once a second and as a block device comes, until `wait` is over. The plugins make theirs before each look
/// ([`Plugin::devices`]), and one may unlock a volume once when none is there ([`Plugin::unlock`]).
pub fn find_root(specs: &[&str], wait: Duration) -> Option<PathBuf> {
    let until = Instant::now() + wait;
    let mut asked = false;
    let blocks = || fs::read_dir("/sys/class/block").into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    let (mut seen, mut tried): (Vec<_>, Option<Instant>) = (vec![], None);
    loop {
        let now = blocks();
        if now == seen && tried.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            if Instant::now() >= until {
                return None;
            }
            sleep(Duration::from_millis(100));
            continue;
        }
        (seen, tried) = (now, Some(Instant::now()));
        each(|p| p.devices());
        let dev = if specs.is_empty() { disk::by_type() } else { specs.iter().find_map(|s| disk::find(s)) };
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

/// psboot.root= when given and found, else the first root by its partition type.
fn default_root(o: &Opts) -> PathBuf {
    let wait = o.wait.map_or(ROOT_WAIT, Duration::from_secs);
    let specs: Vec<&str> = o.root.as_deref().into_iter().collect();
    if let Some(d) = find_root(&specs, wait) {
        return d;
    }
    if let Some(r) = &o.root
        && let Some(d) = disk::by_type()
    {
        log!("no {r}; booting {} by its partition type", d.display());
        return d;
    }
    fail(format!("no root found after {}s", wait.as_secs()))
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

/// An entry in the menu: its root, which one it is there, and why to ask before it boots.
#[derive(Clone)]
struct At {
    dev: PathBuf,
    want: String,
    title: String,
    why: Option<String>,
}

enum Pick {
    Entry(At),
    /// The same, to change first.
    Edit(At),
    Item(&'static dyn Plugin, Place, usize),
    /// Roots that came while the menu was up, the entry picked then, the seconds left of the countdown and
    /// whether it was the Network menu.
    More(Vec<Root>, Option<usize>, Option<u64>, bool),
    Again,
}

/// A plugin's item in a part of the menu, and its number there.
struct Found {
    plugin: &'static dyn Plugin,
    n: usize,
    item: ui::Item,
}

/// The plugins' items for `place`.
fn items(place: Place) -> Vec<Found> {
    let of = |p: &&'static dyn Plugin| {
        let plugin = *p;
        p.items(place).into_iter().enumerate().map(move |(n, item)| Found { plugin, n, item })
    };
    plugins().iter().flat_map(of).collect()
}

/// A menu of the plugins' items for `place`.
fn submenu(place: Place) -> Pick {
    let found = items(place);
    if found.is_empty() {
        return Pick::Again;
    }
    let shown: Vec<ui::Item> = found.iter().map(|f| f.item.clone()).collect();
    match ui::choose(ui::Menu { title: title(), entries: &shown, back: true, ..Default::default() }) {
        ui::Choice::Boot(i) => Pick::Item(found[i].plugin, place, found[i].n),
        ui::Choice::Shell => shell(),
        _ => Pick::Again,
    }
}

/// Advanced: what the plugins put there, then Network when there is one: the menu does not change as it comes.
fn advanced(roots: &[Root]) -> Pick {
    let (found, net) = (items(Place::Advanced), plugins().iter().find_map(|p| p.network()));
    let mut shown: Vec<ui::Item> = found.iter().map(|f| f.item.clone()).collect();
    shown.extend(net.clone());
    match ui::choose(ui::Menu { title: title(), entries: &shown, back: true, ..Default::default() }) {
        ui::Choice::Boot(i) => match (found.get(i), &net) {
            (Some(f), _) => Pick::Item(f.plugin, Place::Advanced, f.n),
            (None, Some(n)) => network(roots, n, None),
            (None, None) => Pick::Again,
        },
        ui::Choice::Shell => shell(),
        _ => Pick::Again,
    }
}

/// A plugin's command line ([`Plugin::console`]), unless the [`Policy`] says none.
fn console() -> Option<fn()> {
    plugins().iter().find_map(|p| p.console()).filter(|_| policy().console)
}

fn shell() -> Pick {
    if let Some(open) = console() {
        open();
    }
    Pick::Again
}

/// The entries of `roots` as a menu shows them, and where each is.
fn listed<'a>(roots: impl Iterator<Item = &'a Root>) -> (Vec<ui::Item>, Vec<At>) {
    let edit = policy().edit;
    let (mut shown, mut at) = (vec![], vec![]);
    for r in roots {
        for (n, e) in r.entries.iter().enumerate() {
            let why = plugins().iter().find_map(|p| p.untrusted(r, n));
            shown.push(ui::Item {
                title: e.title.clone(),
                root: r.name.clone(),
                look: e.look.clone(),
                edit,
                warn: why.is_some(),
                ..Default::default()
            });
            at.push(At { dev: r.dev.clone(), want: (n + 1).to_string(), title: e.title.clone(), why });
        }
    }
    (shown, at)
}

/// Where `want` (psboot.entry=, LoaderEntryDefault) is in a root's entries: a number from 1, or one
/// [`bls::named`]; else the first.
fn at_entry(entries: &[disk::Entry], want: &str) -> usize {
    match want.parse::<usize>() {
        Ok(n) => n.saturating_sub(1),
        Err(_) => entries.iter().position(|e| bls::named(&e.id, &e.name, want)).unwrap_or(0),
    }
}

/// The seconds went by: the configuration's choice, not asked about.
fn waited(a: &At) -> Pick {
    Pick::Entry(At { why: None, ..a.clone() })
}

fn notes() -> Vec<String> {
    policy().locked.then(|| "Secure Boot: only signed kernels boot".to_string()).into_iter().collect()
}

/// Asks before an entry that is not to be trusted boots.
fn sure(a: &At) -> bool {
    a.why.as_ref().is_none_or(|why| ui::confirm(title(), &format!("Boot {}?", a.title), why))
}

/// The Network menu: the entries of the roots behind it, then the plugins' items.
fn network(roots: &[Root], item: &ui::Item, secs: Option<u64>) -> Pick {
    let (mut shown, at) = listed(roots.iter().filter(|r| behind(r)));
    let more = items(Place::Network);
    shown.extend(more.iter().map(|m| m.item.clone()));
    log!("{}: {} entries", item.title, at.len());
    let secs = secs.filter(|_| !at.is_empty());
    let late = RefCell::new(vec![]);
    let news = || {
        late.borrow_mut().extend(plugins().iter().flat_map(|p| p.late()));
        !late.borrow().is_empty()
    };
    match ui::choose(ui::Menu {
        title: &item.title,
        entries: &shown,
        secs,
        notes: &notes,
        back: true,
        news: &news,
        ..Default::default()
    }) {
        ui::Choice::News(_, left) => Pick::More(late.into_inner(), None, left, true),
        ui::Choice::Waited(i) if i < at.len() => waited(&at[i]),
        ui::Choice::Boot(i) | ui::Choice::Waited(i) => match (at.get(i), more.get(i.saturating_sub(at.len()))) {
            (Some(a), _) => Pick::Entry(a.clone()),
            (None, Some(m)) => Pick::Item(m.plugin, Place::Network, m.n),
            (None, None) => Pick::Again,
        },
        ui::Choice::Edit(i) => Pick::Edit(at[i].clone()),
        ui::Choice::Shell => shell(),
        _ => Pick::Again,
    }
}

fn behind(r: &Root) -> bool {
    plugins().iter().any(|p| p.behind(r))
}

/// The boot menu; `secs` None for no countdown, `open` to show the Network menu.
fn menu(roots: &[Root], dev: &Path, want: &str, secs: Option<u64>, picked: Option<usize>, open: bool) -> Pick {
    let net = plugins().iter().find_map(|p| p.network());
    let own = || roots.iter().filter(|r| net.is_none() || !behind(r));
    let (mut shown, at) = listed(own());
    let entries = shown.len();
    let more = items(Place::Entries);
    shown.extend(more.iter().map(|m| m.item.clone()));
    // The root to boot is behind Network: the countdown is there.
    let there = net.is_some() && roots.iter().any(|r| r.dev == dev && behind(r));
    if let Some(n) = net.as_ref().filter(|_| open || (there && secs.is_some() && picked.is_none())) {
        return network(roots, n, secs);
    }
    let advanced = net.is_some() || !items(Place::Advanced).is_empty();
    let default = match there {
        true => shown.len(),
        false => {
            let before: usize = own().take_while(|r| r.dev != dev).map(|r| r.entries.len()).sum();
            let n = roots.iter().find(|r| r.dev == dev).map_or(0, |r| at_entry(&r.entries, want));
            (before + n).min(entries.saturating_sub(1))
        }
    };
    if advanced {
        let look = ui::Look::system("advanced", "Advanced", GRAY);
        shown.push(ui::Item {
            title: "Advanced".into(),
            root: "Other ways to boot".into(),
            look,
            ..Default::default()
        });
    }
    let tools = || {
        let look = ui::Look::system("power", "Power", GRAY);
        let power = ui::Item { title: "Restart or shut down".into(), look, ..Default::default() };
        let off = (!items(Place::Power).is_empty()).then_some(power);
        items(Place::Corner).into_iter().map(|c| c.item).chain(off).collect()
    };
    let late = RefCell::new(vec![]);
    // Roots that came, or a network that brings Advanced; one under Advanced already changes nothing here.
    let news = || {
        late.borrow_mut().extend(plugins().iter().flat_map(|p| p.late()));
        !late.borrow().is_empty() || (!advanced && plugins().iter().any(|p| p.network().is_some()))
    };
    // Nothing to count down to.
    let secs = secs.filter(|_| entries > 0);
    match ui::choose(ui::Menu {
        title: title(),
        entries: &shown,
        tools: &tools,
        default: picked.unwrap_or(default),
        secs,
        notes: &notes,
        back: false,
        news: &news,
    }) {
        ui::Choice::News(i, left) => Pick::More(late.into_inner(), (i < entries).then_some(i), left, false),
        // The icons of a second ago.
        ui::Choice::Tool(k) => match items(Place::Corner).get(k) {
            Some(c) => Pick::Item(c.plugin, Place::Corner, c.n),
            None => submenu(Place::Power),
        },
        ui::Choice::Boot(i) if i < entries => Pick::Entry(at[i].clone()),
        ui::Choice::Waited(i) if i < entries => waited(&at[i]),
        ui::Choice::Boot(i) | ui::Choice::Waited(i) => match more.get(i - entries) {
            Some(m) => Pick::Item(m.plugin, Place::Entries, m.n),
            None => {
                log!("Advanced");
                self::advanced(roots)
            }
        },
        ui::Choice::Edit(i) => Pick::Edit(at[i].clone()),
        ui::Choice::Shell => shell(),
        ui::Choice::Back => Pick::Again,
    }
}

/// Boots, `title` over the menu, with `plugins` (the [`builtin`] ones, and a machine's own). Returns only by
/// exiting, for the init to drop to a shell.
pub fn run(title: &'static str, plugins: Vec<&'static dyn Plugin>) -> ! {
    let _ = SETUP.set((title, plugins));
    ui::hush();
    self::plugins().iter().filter_map(|p| p.layout()).for_each(bls::add_layout);
    ui::on_power(|| {
        log!("power button: shutting down");
        fail(power(Power::Off));
    });
    // The root of a boot that failed, when the init starts psboot again: the same one does not mount there twice.
    disk::umount(psboot_core::MNT_C);
    let mut o = opts();
    if policy().locked {
        log!("locked down (Secure Boot): kexec boots only signed kernels, and there is no shell");
    }
    let off = |o: &Opts| o.menu == 0 || o.entry.is_some() || o.shell || self::plugins().iter().any(|p| p.no_menu());
    let screen = (!off(&o)).then(|| ui::start(|| load_modules("menu")));
    each(|p| p.early(&o));
    let mut dev = self::plugins().iter().find_map(|p| p.find_root(&o)).unwrap_or_else(|| default_root(&o));
    each(|p| p.found(&dev));
    fs::create_dir_all(MNT).ok();
    let mut roots = scan();
    // With its config, found on the way, and what was asked of this boot.
    o = opts();
    bli::read_conf(&dev);
    bli::apply(&mut o);
    let screen = if off(&o) { None } else { screen.or_else(|| Some(ui::start(|| load_modules("menu")))) };
    firmware::auto(screen.is_some());
    roots.extend(self::plugins().iter().flat_map(|p| p.roots()));
    // A plugin's root that it then did not bring.
    if (dev.is_dir() || !dev.exists()) && !roots.iter().any(|r| r.dev == dev) {
        fail(format!("no entries from {}", o.root.as_deref().unwrap_or("the root")));
    }
    let args: Vec<String> = self::plugins().iter().flat_map(|p| p.arguments(&roots)).collect();
    let wanted = |o: &Opts| o.entry.clone().or(o.default.clone()).unwrap_or_else(|| "1".into());
    let mut want = wanted(&o);
    let mut edited = None;
    if let Some(mut s) = screen {
        let mut devs: Vec<PathBuf> = vec![dev.clone()];
        devs.extend(roots.iter().map(|r| r.dev.clone()).filter(|d| *d != dev));
        psboot_core::firmware::from(&devs);
        each(|p| p.start());
        // Back from the shell: no countdown.
        let again = Path::new(AGAIN).exists();
        fs::write(AGAIN, "").ok();
        let mut secs = (!again).then_some(o.menu).filter(|&s| s != bli::FOREVER);
        let (mut picked, mut open) = (None, false);
        while s.up() {
            roots.extend(self::plugins().iter().flat_map(|p| p.late()));
            // Back in the Network menu after an item of it.
            match menu(&roots, &dev, &want, secs, picked.take(), std::mem::take(&mut open)) {
                Pick::More(more, at, left, there) => {
                    roots.extend(more);
                    (picked, secs, open) = (at, left, there);
                    continue;
                }
                Pick::Entry(a) => {
                    if sure(&a) {
                        (dev, want) = (a.dev, a.want);
                        break;
                    }
                }
                Pick::Edit(a) => {
                    edited = edit(&o, &args, &a.dev, &a.want).filter(|_| sure(&a));
                    if edited.is_some() {
                        (dev, want) = (a.dev, a.want);
                        break;
                    }
                }
                Pick::Item(p, place, n) => {
                    open = place == Place::Network;
                    match p.picked(place, n) {
                        // One that came again takes the place of the one before.
                        Picked::Roots(r) => {
                            roots.retain(|old| !r.iter().any(|new| new.dev == old.dev));
                            roots.extend(r);
                        }
                        Picked::Rescan => {
                            let others: Vec<_> = roots.into_iter().filter(|r| r.dev.is_dir()).collect();
                            roots = scan();
                            roots.extend(others);
                        }
                        Picked::Nothing => {}
                    }
                }
                Pick::Again => {}
            }
            // What the command line's `set` changed.
            o = opts();
            bli::apply(&mut o);
            want = wanted(&o);
            secs = None;
        }
    }
    psboot_core::firmware::release();
    mount(&dev).unwrap_or_else(|e| fail(format!("cannot mount {}: {e}", dev.display())));
    if o.shell {
        fail("psboot.shell is set; root is mounted on /mnt".to_string());
    }

    let list = bls::mounted().entries();
    let (conf, e) = bls::mounted().pick(&list, &want).unwrap_or_else(|e| fail(format!("{e} on {}", dev.display())));
    bli::report(&list, &(conf.clone(), e.clone()));
    // Locked down, a UKI is verified whole below; a Type #1 entry's initrd and arguments are not.
    let from_disk = !dev.is_dir() && dev.exists() && e.uki_url.is_none();
    let trusted = edited.is_none() && from_disk && (!policy().locked || bls::uki_file(e).is_some());
    let e = &uki_url(e.clone()).unwrap_or_else(|e| fail(e));
    let (kernel, initrd, options, extra) = match edited {
        Some((kernel, initrd, options)) => (kernel, initrd, options, vec![]),
        None => {
            for p in self::plugins() {
                p.fetch(&dev, &bls::entry_files(e)).unwrap_or_else(|e| fail(e));
            }
            let (kernel, initrd, own) = match bls::mounted().uki_file(e).filter(|_| policy().locked) {
                Some(u) => signed(&u, e.profile).map(|(k, i, own)| (k, i, own.unwrap_or_else(|| bls::options(e)))),
                None => bls::mounted().boot_files(conf, e).map(|(k, i)| (k, i, bls::options(e))),
            }
            .unwrap_or_else(|e| fail(e));
            devicetree(e);
            let (initrd, own) = match bls::mounted().uki_file(e) {
                Some(u) => stub_extras(&u, e.profile, initrd, own),
                None => (initrd, own),
            };
            let (options, extra) = arguments(&o, &args, &dev, own);
            (kernel, initrd, options, extra)
        }
    };
    let spec = roots.iter().find(|r| r.dev == dev).map_or_else(|| dev.display().to_string(), |r| r.spec.clone());
    let (id, title) = (bls::mounted().entry_id(conf, e), bls::title(conf, e));
    bli::before_boot(&dev, conf);
    launch(Boot { spec, id, title, dev, kernel, initrd, options, extra, file: conf.clone(), trusted })
}

/// The entry's own DeviceTree for the next kernel, as systemd-boot installs one: its `devicetree`, else its UKI's
/// .dtb. Only arm64 kernels take one, through kexec_load, which lockdown refuses.
fn devicetree(e: &bls::Entry) {
    let tree = match (&e.devicetree, bls::mounted().uki_file(e)) {
        (Some(p), _) => bls::mounted()
            .resolve(p)
            .ok_or_else(|| io::Error::other(format!("{p} not found")))
            .and_then(|f| psboot_core::read_file(f, 8 << 20)),
        (None, Some(u)) => match psboot_core::uki::dtb(&u, e.profile) {
            Ok(Some(d)) => Ok(d),
            _ => return,
        },
        _ => return,
    };
    if !cfg!(target_arch = "aarch64") || policy().locked {
        if e.devicetree.is_some() {
            log!("the entry's devicetree is left out: only arm64 kernels take one, and not when locked down");
        }
        return;
    }
    if !e.overlays.is_empty() {
        log!("the entry's devicetree-overlay is left out: psboot does not apply overlays");
    }
    match tree {
        Ok(t) => psboot_core::devicetree::set(Some(t)),
        Err(err) => log!("the entry's DeviceTree: {err}; booting with the firmware's"),
    }
}

/// An entry's `uki-url` fetched to a file, which it then boots.
fn uki_url(e: bls::Entry) -> Result<bls::Entry, String> {
    let Some(url) = e.uki_url.clone() else { return Ok(e) };
    #[cfg(feature = "net")]
    {
        let to = PathBuf::from("/tmp/psboot/uki-url.efi");
        log!("fetching {url}");
        network::fetch(&url, &to)?;
        Ok(bls::Entry { fetched: Some(to), ..e })
    }
    #[cfg(not(feature = "net"))]
    Err(format!("{url}: psboot is built without the network"))
}

/// What systemd-stub adds to the UKI `uki` ([`psboot_core::extras`]): the initrd with the credentials and
/// extensions beside it, and the command line with the SMBIOS one at its end.
fn stub_extras(uki: &Path, profile: u32, initrd: PathBuf, mut options: Vec<String>) -> (PathBuf, Vec<String>) {
    use psboot_core::extras;
    options.extend(extras::smbios_cmdline().iter().flat_map(|x| x.split_whitespace().map(String::from)));
    let sets = extras::initrd(uki);
    let more: Vec<u8> = sets.iter().flat_map(|(_, b)| b.iter().copied()).collect();
    measure::uki(uki, profile, sets);
    if more.is_empty() {
        return (initrd, options);
    }
    let pad = fs::metadata(&initrd).map_or(0, |m| m.len().next_multiple_of(4) - m.len()) as usize;
    let out = PathBuf::from("/tmp/psboot/initrd-extras");
    match psboot_core::cpio::append_to(&initrd, &[vec![0; pad], more].concat(), &out) {
        Ok(()) => {
            log!("with the credentials and extensions beside {}", uki.display());
            (out, options)
        }
        Err(e) => {
            log!("cannot add what is beside {} ({e}); booting without it", uki.display());
            (initrd, options)
        }
    }
}

/// A UKI as the firmware starts one under Secure Boot: its kernel and initrd when a Secure Boot key signed it,
/// and its own command line when it has one, which systemd-stub then takes in place of the entry's options.
fn signed(uki: &Path, profile: u32) -> Result<(PathBuf, PathBuf, Option<Vec<String>>), String> {
    let at = |e: io::Error| format!("{}: {e}", uki.display());
    // Read once: what is checked is what boots.
    let b = psboot_core::open_file(uki, 0).and_then(|f| psboot_core::read_all(f, psboot_core::room())).map_err(at)?;
    psboot_sig::pe::verify(&b).map_err(|e| format!("Secure Boot refused {}: {e}", uki.display()))?;
    let mut f = io::Cursor::new(&b);
    let own = psboot_core::uki::info_at(&mut f, profile).map_err(at)?.cmdline;
    let (kernel, initrd) = psboot_core::uki::split_at(&mut f, Path::new("/tmp/psboot"), profile).map_err(at)?;
    Ok((kernel, initrd, (!own.is_empty()).then(|| own.split_whitespace().map(String::from).collect())))
}

/// Boots `b`: the plugins change it, one may boot it its own way, else it is kexec'd.
pub fn launch(mut b: Boot) -> ! {
    // First: a plugin's psboot.<key> in once is for this boot too.
    let more = once(&psboot_core::config::take_once(Path::new(MNT)).unwrap_or_default());
    each(|p| p.prepare(&mut b));
    let at = b.options.iter().position(|a| a == "--").unwrap_or(b.options.len());
    b.options.splice(at..at, more);
    log!("booting {}", b.title);
    if !b.extra.is_empty() {
        log!("extra kernel arguments: {}", b.extra.join(" "));
    }
    each(|p| p.boot(&b));
    kexec(&b, &b.kernel, &b.initrd, &b.options.join(" "))
}

/// Kexecs `b` as these files, which a plugin may have made of its own.
pub fn kexec(b: &Boot, kernel: &Path, initrd: &Path, cmdline: &str) -> ! {
    let measured = || measure::boot(kernel, initrd, cmdline);
    let err = kexec::exec(kernel, initrd, cmdline, &measured, &stop).unwrap_err();
    let unsigned = matches!(
        err.raw_os_error(),
        Some(libc::EPERM | libc::EKEYREJECTED | libc::ENOKEY | libc::EBADMSG | libc::ENODATA)
    );
    if unsigned && policy().locked {
        fail(format!(
            "kexec refused {} ({err}): the kernel is locked down (Secure Boot) and loads only kernels signed by \
             a key it trusts: built in, in the firmware's db, or in shim's MOK list",
            kernel.display()
        ));
    }
    fail(format!("kexec failed for {}: {err}", b.file.display()))
}

/// A read-only device (LVM, LUKS) cannot replay a journal.
pub(crate) fn mount(dev: &Path) -> io::Result<()> {
    disk::mount(dev, libc::MS_RDONLY).or_else(|_| disk::peek(dev))
}

/// The entry's kernel arguments, and after them the extra ones: from the boot
/// loader's command line, the plugins' `args`, and root= if none.
fn arguments(o: &Opts, args: &[String], dev: &Path, mut options: Vec<String>) -> (Vec<String>, Vec<String>) {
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
    options.extend(extra.iter().cloned());
    (options, extra)
}

/// An entry as GRUB's editor shows one, a command a line: `word` (linux, or uki for a unified kernel image)
/// with the first of `files` and the arguments it would boot with (`now`), and initrd with the next. The files
/// are the entry's (`bls::entry_files`), shown where they are on the root on /mnt; as the entry names them
/// when they are yet to be fetched.
fn entry_lines(word: &str, files: &[String], now: &str) -> Vec<String> {
    let path = |p: &String| match bls::mounted().resolve(p) {
        Some(f) => format!("/{}", f.strip_prefix(MNT).unwrap_or(&f).display()),
        None => format!("/{}", p.trim_start_matches('/')),
    };
    let mut lines: Vec<String> = files.first().map(|f| format!("{word} {} {now}", path(f))).into_iter().collect();
    lines.extend(files.iter().skip(1).map(|f| format!("initrd {}", path(f))));
    lines
}

/// Entry `want` on `dev` as changed in its editor, for this boot: the kernel, its initramfs and its arguments;
/// None to go back to the menu. Under Secure Boot there is nothing to change.
fn edit(o: &Opts, args: &[String], dev: &Path, want: &str) -> Option<(PathBuf, PathBuf, Vec<String>)> {
    let allowed = policy();
    if !allowed.edit {
        log!("{}", if allowed.locked { typed::REFUSED } else { "loader.conf: editor no" });
        return None;
    }
    if let Err(e) = mount(dev) {
        log!("cannot mount {}: {e}", dev.display());
        return None;
    }
    let list = bls::mounted().entries();
    let found = bls::mounted().pick(&list, want).ok().map(|(c, e)| {
        let word = if e.linux.is_empty() { "uki" } else { "linux" };
        let now = arguments(o, args, dev, bls::options(e)).0.join(" ");
        (bls::title(c, e), entry_lines(word, &bls::entry_files(e), &now))
    });
    let Some((title, mut lines)) = found else {
        disk::umount(psboot_core::MNT_C);
        return None;
    };
    log!("editing {title}");
    let console = console();
    let mut note = "For this boot only".to_string();
    let files = loop {
        let complete = |before: &str| typed::complete(before, Path::new(MNT));
        match ui::edit_entry(self::title(), &title, &note, &lines, console.is_some(), &complete) {
            ui::Edited::Boot(l) => {
                lines = l;
                let fetched = plugins().iter().try_for_each(|p| p.fetch(dev, &typed::named(&lines)));
                match fetched.and_then(|()| typed::lines(Some(dev.into()), &lines, !allowed.typed_boot)) {
                    Ok(files) => break Some(files),
                    Err(e) => note = e,
                }
            }
            // The command line has /mnt for its own root.
            ui::Edited::Shell(l) => {
                lines = l;
                disk::umount(psboot_core::MNT_C);
                if let Some(open) = console {
                    open();
                }
                if let Err(e) = mount(dev) {
                    log!("cannot mount {}: {e}", dev.display());
                    return None;
                }
            }
            ui::Edited::Back => break None,
        }
    };
    disk::umount(psboot_core::MNT_C);
    if files.is_some() {
        log!("{title} as edited: {}", lines.join("; "));
    }
    files
}

/// The root's psboot/once ([`psboot_core::config::take_once`]): all its words join the command line for this
/// boot, so the plugins and a psboot it boots through see them; returns the ones for the kernel, which are not
/// psboot's and, locked down, none.
fn once(args: &str) -> Vec<String> {
    if !args.is_empty() {
        log!("{}/once for this boot: {args}", psboot_core::config::dir(Path::new(MNT)));
    }
    args.split_whitespace().for_each(psboot_core::config::once);
    let key = psboot_core::config::key;
    let more: Vec<String> = args.split_whitespace().filter(|a| own(key(a)).is_none()).map(String::from).collect();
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
    fn once_words() {
        let more = once("psboot.hop=0 psboot.uefi=0 quiet loglevel=7");
        if policy().extra_args {
            assert_eq!(more, ["quiet", "loglevel=7"]);
        }
        let line = psboot_core::config::once_words().join(" ");
        assert_eq!(line, "psboot.hop=0 psboot.uefi=0 quiet loglevel=7");
        // Locked down, the kernel's own words win.
        let kernel = psboot_core::kernel_cmdline();
        match policy().locked {
            true => assert!(cmdline().starts_with(&line) && cmdline().ends_with(&kernel)),
            false => assert!(cmdline().starts_with(&kernel) && cmdline().ends_with(&line)),
        }
        assert_eq!(psboot_core::option("uefi").as_deref(), Some("0"));
    }
}
