//! A kexec boot loader: finds the roots and their BLS entries, shows a menu
//! when there is a screen, kexecs into the entry picked. What a machine
//! needs on top is its [`Platform`].
pub use kboot_bt as bt;
pub use kboot_core::{MNT, bls, cmdline, disk, kexec, log, name, set_name};
pub use kboot_ui as ui;

use disk::Root;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::thread::sleep;
use std::time::Duration;

pub fn fail(msg: impl std::fmt::Display) -> ! {
    ui::quiet(false);
    log!("{msg}");
    exit(1)
}

/// What the kernel command line asks of the boot loader: <prefix>.root=,
/// .entry=, .menu=, .wait=, .shell; `pass` is for the entry's kernel.
pub struct Opts {
    pub root: Option<String>,
    pub entry: Option<String>,
    /// Seconds the boot menu waits; 0: no menu.
    pub menu: u64,
    pub wait: Option<u64>,
    pub shell: bool,
    pub pass: Vec<String>,
}

pub fn opts(prefix: &str) -> Opts {
    let mut o = Opts { root: None, entry: None, menu: 8, wait: None, shell: false, pass: vec![] };
    for arg in cmdline().split_whitespace() {
        let (k, v) = arg.split_once('=').map_or((arg, None), |(k, v)| (k, Some(v)));
        match (k.strip_prefix(prefix).and_then(|k| k.strip_prefix('.')), v) {
            (Some("root"), Some(v)) => o.root = Some(v.into()),
            (Some("entry"), Some(v)) => o.entry = Some(v.into()),
            (Some("menu"), Some(v)) => o.menu = v.parse().unwrap_or(o.menu),
            (Some("wait"), Some(v)) => o.wait = v.parse().ok(),
            (Some("shell"), None) => o.shell = true,
            _ => match (k, v) {
                // "--" would hand the rest to systemd.
                ("--" | "rw" | "ro" | "rootwait", None) => {}
                (
                    "root" | "rootflags" | "rootfstype" | "ostree" | "init" | "rdinit" | "initrd" | "BOOT_IMAGE",
                    Some(_),
                ) => {}
                _ => o.pass.push(arg.into()),
            },
        }
    }
    o
}

/// The entry picked, about to be kexec'd.
pub struct Boot {
    pub dev: PathBuf,
    /// How <prefix>.root= names the root.
    pub spec: String,
    pub id: String,
    pub title: String,
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    /// The entry's own, then `extra`.
    pub options: Vec<String>,
    /// Kernel arguments from the boot loader's command line and the platform.
    pub extra: Vec<String>,
}

/// What a machine adds. Every hook has a default that does nothing.
pub trait Platform: Sync {
    /// Kernel arguments are <prefix>.root= and so on.
    fn prefix(&self) -> &'static str {
        "kboot"
    }

    /// Over the menu.
    fn title(&self) -> &str {
        "kboot"
    }

    /// No menu this time, whatever the command line says.
    fn no_menu(&self) -> bool {
        false
    }

    /// Whether this initramfs has drivers for `group`: "menu" (screen and
    /// input) or "bt" (Bluetooth adapters).
    fn has_modules(&self, _group: &str) -> bool {
        true
    }

    /// Loads them; returns the ones that failed.
    fn load_modules(&self, _group: &str) -> Vec<String> {
        vec![]
    }

    /// Pairings besides the BlueZ ones on the roots.
    fn bt_keys(&self) -> Vec<bt::Key> {
        vec![]
    }

    /// The root to boot when nothing is picked in the menu.
    fn find_root(&self, o: &Opts) -> PathBuf {
        find_root(o)
    }

    /// Every root found; returns kernel arguments for the entry, unless the
    /// command line has them already.
    fn scanned(&self, _roots: &[Root]) -> Vec<String> {
        vec![]
    }

    /// The root is mounted on /mnt: change the entry, keep files there.
    fn prepare(&self, _b: &mut Boot) {}

    /// Last chance to boot it another way; returns when it does not.
    fn before_kexec(&self, _b: &Boot) {}

    /// Menu items under the entries.
    fn menu_items(&self) -> Vec<String> {
        vec![]
    }

    /// Item `i` of [`Platform::menu_items`] was picked.
    fn menu_item(&self, i: usize) -> ! {
        fail(format!("no menu item {i}"))
    }
}

/// No platform: any machine with its drivers built in.
pub struct Generic;

impl Platform for Generic {}

/// <prefix>.root= when given, else the first root by its partition type.
pub fn find_root(o: &Opts) -> PathBuf {
    let wait = o.wait.unwrap_or(30);
    for _ in 0..wait {
        let dev = match &o.root {
            Some(r) => disk::find(r),
            None => disk::by_type(),
        };
        if let Some(d) = dev {
            return d;
        }
        sleep(Duration::from_secs(1));
    }
    if let Some(r) = &o.root
        && let Some(d) = disk::by_type()
    {
        log!("no {r}; booting {} by its partition type", d.display());
        return d;
    }
    fail(format!("no root found after {wait}s"))
}

/// The boot menu, when there is a screen: the root and entry number picked.
fn menu(p: &dyn Platform, screen: ui::Screen, roots: &[Root], dev: &Path, secs: u64) -> Option<(PathBuf, String)> {
    if !screen.wait() {
        return None;
    }
    let mut items = vec![];
    let mut at = vec![];
    for r in roots {
        for (n, (_, title)) in r.entries.iter().enumerate() {
            items.push(ui::Item { title: title.clone(), root: r.name.clone() });
            at.push((r.dev.clone(), (n + 1).to_string()));
        }
    }
    if items.is_empty() {
        return None;
    }
    let entries = items.len();
    items.extend(p.menu_items().into_iter().map(|title| ui::Item { title, root: String::new() }));
    let default = roots.iter().take_while(|r| r.dev != dev).map(|r| r.entries.len()).sum::<usize>();
    let kmsg = RefCell::new(bt::Kmsg::open());
    let notes = || {
        let mut k = kmsg.borrow_mut();
        k.read();
        let (status, failed) = (bt::status(), bt::failed());
        (!status.is_empty())
            .then(|| format!("Bluetooth: {status}"))
            .into_iter()
            .chain(k.1.iter().filter(|_| failed).cloned())
            .chain(bt::trace())
            .collect()
    };
    match ui::choose(p.title(), &items, default.min(entries - 1), secs, &notes) {
        ui::Choice::Boot(i) if i >= entries => p.menu_item(i - entries),
        ui::Choice::Boot(i) => Some(at[i].clone()),
        ui::Choice::Shell => fail("shell from the boot menu"),
    }
}

/// Boots. Returns only by exiting, for the init to drop to a shell.
pub fn run(p: &'static dyn Platform) -> ! {
    let o = opts(p.prefix());
    let screen = (o.menu > 0 && o.entry.is_none() && !o.shell && !p.no_menu() && p.has_modules("menu"))
        .then(|| ui::start(move || p.load_modules("menu")));
    let pairings = p.bt_keys();
    let mut dev = p.find_root(&o);
    fs::create_dir_all(MNT).ok();
    let mut stored = vec![];
    let roots = disk::scan(&mut |m| stored.extend(bt::keys_bluez(m)));
    let args = p.scanned(&roots);
    let mut want = o.entry.clone().unwrap_or_else(|| "1".into());
    if let Some(s) = screen {
        let mut keys = pairings;
        for k in stored {
            if !keys.iter().any(|x| x.peer == k.peer) {
                keys.push(k);
            }
        }
        if p.has_modules("bt") {
            bt::start(keys, move || p.load_modules("bt"));
        }
        if let Some((d, n)) = menu(p, s, &roots, &dev, o.menu) {
            (dev, want) = (d, n);
        }
    }
    disk::mount(&dev, libc::MS_RDONLY).unwrap_or_else(|e| fail(format!("cannot mount {}: {e}", dev.display())));
    if o.shell {
        fail(format!("{}.shell is set; root is mounted on /mnt", p.prefix()));
    }

    let dir = bls::entries_dir().unwrap_or_else(|| fail(format!("no loader/entries on {}", dev.display())));
    let list = bls::entries(&dir);
    let (conf, e) = bls::pick(&list, &want, &dir).unwrap_or_else(|e| fail(e));
    let kernel =
        bls::resolve(bls::value(&e.linux)).unwrap_or_else(|| fail(format!("kernel of {} not found", conf.display())));
    let initrd = e
        .initrd
        .first()
        .and_then(|i| bls::resolve(bls::value(i)))
        .unwrap_or_else(|| fail(format!("initrd of {} not found", conf.display())));
    let mut options = bls::options(e);
    let key = |a: &str| a.split_once('=').map_or(a, |(k, _)| k).to_string();
    let given = |a: &String| o.pass.iter().any(|x| key(x) == key(a));
    let mut extra = vec![];
    for a in o.pass.iter().chain(args.iter().filter(|a| !given(a))) {
        if !options.contains(a) && !extra.contains(a) {
            extra.push(a.clone());
        }
    }
    options.extend(extra.iter().cloned());
    let spec = roots.iter().find(|r| r.dev == dev).map_or_else(|| dev.display().to_string(), |r| r.spec.clone());
    let mut b =
        Boot { spec, id: bls::entry_id(conf, e), title: bls::title(conf, e), dev, kernel, initrd, options, extra };
    p.prepare(&mut b);
    p.before_kexec(&b);
    log!("booting {}", b.title);
    if !b.extra.is_empty() {
        log!("extra kernel arguments: {}", b.extra.join(" "));
    }
    let err = kexec::exec(&b.kernel, &b.initrd, &b.options.join(" "), &bt::stop).unwrap_err();
    fail(format!("kexec failed for {}: {err}", conf.display()))
}
