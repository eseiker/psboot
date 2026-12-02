//! A kexec boot loader: finds the roots and their BLS entries, shows a menu
//! when there is a screen, kexecs into the entry picked. What a machine
//! needs on top is its [`Platform`].
#[cfg(feature = "bt")]
mod bluetooth;
#[cfg(feature = "net")]
mod network;
#[cfg(feature = "wifi")]
mod wifi;

#[cfg(feature = "bt")]
pub use psboot_bt as bt;
pub use psboot_core::{MNT, addon, bls, cmdline, disk, efi, kexec, log, luks, lvm, modules, name, set_name};
pub use psboot_ui as ui;

use disk::Root;
use std::fs;
use std::io;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::thread::sleep;
use std::time::Duration;
use std::time::Instant;

pub fn fail(msg: impl std::fmt::Display) -> ! {
    ui::quiet(false);
    log!("{msg}");
    // When it is init, its end panics the kernel, which does not wait for the console.
    unsafe { libc::tcdrain(1) };
    exit(1)
}

/// Marks that the menu was shown before, by this initramfs.
const AGAIN: &str = "/tmp/psboot-again";

/// root= by its node, for a host that boots the entry on this kernel and
/// these disks: udev names unkernel's (wd*) by neither UUID nor label.
fn by_node(options: &mut [String]) {
    for a in options.iter_mut() {
        let Some(spec) = a.strip_prefix("root=").filter(|s| !s.starts_with("/dev/") || s.starts_with("/dev/disk/"))
        else {
            continue;
        };
        if let Some(n) = disk::node(spec) {
            log!("root={spec} is {}", n.display());
            *a = format!("root={}", n.display());
        }
    }
}

/// What the kernel command line asks of the boot loader: <prefix>.root=,
/// .entry=, .menu=, .wait=, .shell, .handoff=vsock:<port>, .url=, .uefi=0; `pass`
/// is for the entry's kernel.
pub struct Opts {
    pub root: Option<String>,
    pub entry: Option<String>,
    /// Seconds the boot menu waits; 0: no menu.
    pub menu: u64,
    pub wait: Option<u64>,
    pub shell: bool,
    /// The host's vsock port that boots the entry instead of kexec ([`psboot_core::handoff::boot`]).
    pub handoff: Option<u32>,
    /// A list of BLS entries on an HTTP server; `<prefix>.root=net` boots one without waiting for disks.
    pub url: Option<String>,
    /// Booting through U-Boot's UEFI (psboot_core::efi) is allowed.
    pub uefi: bool,
    pub pass: Vec<String>,
}

pub fn opts(prefix: &str) -> Opts {
    let mut o = Opts {
        root: None,
        entry: None,
        menu: 8,
        wait: None,
        shell: false,
        handoff: None,
        url: None,
        uefi: true,
        pass: vec![],
    };
    for arg in cmdline().split_whitespace() {
        let (k, v) = arg.split_once('=').map_or((arg, None), |(k, v)| (k, Some(v)));
        match (k.strip_prefix(prefix).and_then(|k| k.strip_prefix('.')), v) {
            (Some("root"), Some(v)) => o.root = Some(v.into()),
            (Some("entry"), Some(v)) => o.entry = Some(v.into()),
            (Some("menu"), Some(v)) => o.menu = v.parse().unwrap_or(o.menu),
            (Some("wait"), Some(v)) => o.wait = v.parse().ok(),
            (Some("shell"), None) => o.shell = true,
            (Some("handoff"), Some(v)) => o.handoff = v.strip_prefix("vsock:").and_then(|p| p.parse().ok()),
            (Some("url"), Some(v)) => o.url = Some(v.into()),
            (Some("uefi"), Some(v)) => o.uefi = v != "0",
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
    /// The entry's own, then `extra`; or as edited in the menu.
    pub options: Vec<String>,
    /// Kernel arguments from the boot loader's command line and the platform.
    pub extra: Vec<String>,
}

/// What a machine adds. Every hook has a default that does nothing.
pub trait Platform: Sync {
    /// Kernel arguments are <prefix>.root= and so on.
    fn prefix(&self) -> &'static str {
        "psboot"
    }

    /// Over the menu.
    fn title(&self) -> &str {
        "psboot"
    }

    /// No menu this time, whatever the command line says.
    fn no_menu(&self) -> bool {
        false
    }

    /// Whether this initramfs has drivers for `group`: "menu" (screen and
    /// input), "bt" (Bluetooth adapters), "net" or "wifi".
    fn has_modules(&self, _group: &str) -> bool {
        true
    }

    /// Loads them; returns the ones that failed.
    fn load_modules(&self, _group: &str) -> Vec<String> {
        vec![]
    }

    /// Pairings besides those in a connection.json.
    #[cfg(feature = "bt")]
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

    /// What the power icon in the menu's corner offers.
    fn menu_items(&self) -> Vec<String> {
        vec!["Restart".into(), "Shut down".into()]
    }

    /// Item `i` of [`Platform::menu_items`] was picked.
    fn menu_item(&self, i: usize) -> ! {
        stop();
        unsafe { libc::sync() };
        unsafe { libc::reboot(if i == 0 { libc::RB_AUTOBOOT } else { libc::RB_POWER_OFF }) };
        fail(format!("cannot restart or shut down: {}", std::io::Error::last_os_error()))
    }
}

/// An optional part, in the binary by its cargo feature; most also need
/// their modules, which the initramfs or an addon has ([`addon`]).
pub trait Feature: Sync {
    /// Its cargo feature and its file in etc/psboot/features.
    fn name(&self) -> &'static str;

    /// First thing, before the disks are looked for.
    fn early(&self, _p: &'static dyn Platform, _o: &Opts) {}

    /// Each root while they are scanned, mounted on /mnt.
    fn scanning(&self, _root: &Path) {}

    /// The disks are scanned.
    fn scanned(&self, _p: &'static dyn Platform) {}

    /// Roots besides the disks', after the scan.
    fn roots(&self) -> Vec<Root> {
        vec![]
    }

    /// The entry's files on `root` (as the entry names them), before they are read.
    fn fetch(&self, _root: &Path, _files: &[String]) -> Result<(), String> {
        Ok(())
    }

    /// The roots are scanned and the menu is up.
    fn start(&self, _p: &'static dyn Platform) {}

    /// A small icon in the menu's corner, while it has something to offer; asked again each second.
    fn item(&self) -> Option<ui::Item> {
        None
    }

    /// Its item was picked, in the menu titled `title`; the roots it brought.
    fn picked(&self, _p: &'static dyn Platform, _title: &str) -> Vec<Root> {
        vec![]
    }

    /// The entry's kernel is loaded; the kexec is next.
    fn stop(&self) {}
}

/// The features built in.
static FEATURES: &[&dyn Feature] = &[
    #[cfg(feature = "bt")]
    &bluetooth::BT,
    #[cfg(feature = "net")]
    &network::NET,
    #[cfg(feature = "wifi")]
    &wifi::WIFI,
];

pub fn features() -> &'static [&'static dyn Feature] {
    FEATURES
}

/// Stops every feature, before a kexec.
pub fn stop() {
    features().iter().for_each(|f| f.stop());
}

/// No platform: drivers built in, or modules for [`modules::autoload`];
/// a feature is there when the initramfs or an addon names it.
pub struct Generic;

impl Platform for Generic {
    fn has_modules(&self, group: &str) -> bool {
        group == "menu" || addon::has(group)
    }

    /// The ones no device asks for, such as Bluetooth HID.
    fn load_modules(&self, group: &str) -> Vec<String> {
        modules::modprobe(&addon::modules(group));
        vec![]
    }
}

/// <prefix>.root= when given, else the first root by its partition type;
/// it may be on LVM, or in an encrypted volume it asks the passphrase of.
pub fn find_root(o: &Opts) -> PathBuf {
    let wait = o.wait.unwrap_or(30);
    let mut asked = false;
    for _ in 0..wait {
        lvm::activate();
        let dev = match &o.root {
            Some(r) => disk::find(r),
            None => disk::by_type(),
        };
        if let Some(d) = dev {
            return d;
        }
        if !asked && !luks::locked().is_empty() {
            asked = true;
            if unlock(name()) {
                continue;
            }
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

/// Asks for a passphrase until a locked LUKS volume opens with it, then
/// makes the logical volumes on what opened; false when none did.
pub fn unlock(title: &str) -> bool {
    let mut note = String::new();
    for _ in 0..3 {
        let locked = luks::locked();
        if locked.is_empty() {
            return false;
        }
        let names: Vec<String> = locked
            .iter()
            .map(|v| if v.label.is_empty() { v.dev.display().to_string() } else { v.label.clone() })
            .collect();
        let label = format!("Passphrase for {}", names.join(", "));
        log!("{label}?");
        let Some(pass) = ui::ask(title, &label, &note) else { return false };
        let mut opened = false;
        for v in &locked {
            match v.open(pass.as_bytes()) {
                Ok(o) => opened |= o,
                Err(e) => log!("{}: {e}", v.dev.display()),
            }
        }
        if opened {
            lvm::activate();
            return true;
        }
        log!("wrong passphrase");
        note = "Wrong passphrase".into();
    }
    false
}

enum Pick {
    Entry(PathBuf, String),
    /// The same, its kernel arguments to change first.
    Edit(PathBuf, String),
    Unlock,
    Commands,
    Feature(&'static dyn Feature),
    Again,
    Default,
}

/// The boot menu: the root and entry number picked; `secs` None for no countdown.
fn menu(p: &dyn Platform, roots: &[Root], dev: &Path, secs: Option<u64>) -> Pick {
    let mut items = vec![];
    let mut at = vec![];
    // Locked down, the kernel's arguments stay as signed.
    let edit = !kexec::locked_down();
    for r in roots {
        for (n, e) in r.entries.iter().enumerate() {
            items.push(ui::Item {
                title: e.title.clone(),
                root: r.name.clone(),
                look: e.look.clone(),
                edit,
                ..Default::default()
            });
            at.push((r.dev.clone(), (n + 1).to_string()));
        }
    }
    let entries = items.len();
    if !luks::locked().is_empty() {
        let look = ui::Look::system("locked", "Locked", 0x6b7280);
        items.push(ui::Item { title: "Unlock encrypted volumes".into(), look, ..Default::default() });
    }
    let ours = items.len();
    if ours == 0 && features().iter().all(|f| f.item().is_none()) {
        return Pick::Default;
    }
    let power = !p.menu_items().is_empty();
    let tools = || {
        let look = ui::Look::system("power", "Power", 0x6b7280);
        let off = power.then(|| ui::Item { title: "Restart or shut down".into(), look, ..Default::default() });
        features().iter().filter_map(|f| f.item()).chain(off).collect()
    };
    let default = roots.iter().take_while(|r| r.dev != dev).map(|r| r.entries.len()).sum::<usize>();
    let lockdown = kexec::locked_down().then(|| "Secure Boot: only signed kernels boot".to_string());
    let notes = || lockdown.clone().into_iter().collect();
    // Nothing to count down to.
    let secs = secs.filter(|_| entries > 0);
    match ui::choose(p.title(), &items, &tools, default.min(entries.saturating_sub(1)), secs, &notes, false) {
        ui::Choice::Tool(k) => {
            // The same features as when it was picked, the icons a second ago.
            match features().iter().filter(|f| f.item().is_some()).nth(k) {
                Some(f) => Pick::Feature(*f),
                None if power => power_menu(p),
                None => Pick::Again,
            }
        }
        ui::Choice::Boot(i) if i >= entries => Pick::Unlock,
        ui::Choice::Boot(i) => {
            let (d, n) = at[i].clone();
            Pick::Entry(d, n)
        }
        ui::Choice::Edit(i) => {
            let (d, n) = at[i].clone();
            Pick::Edit(d, n)
        }
        ui::Choice::Shell => Pick::Commands,
        ui::Choice::Back => Pick::Again,
    }
}

/// The power icon's choices: the platform's ([`Platform::menu_items`]).
fn power_menu(p: &dyn Platform) -> Pick {
    let items: Vec<ui::Item> = p
        .menu_items()
        .into_iter()
        .enumerate()
        .map(|(i, title)| {
            let look = ui::Look::system(if i == 0 { "restart" } else { "power" }, &title, 0x6b7280);
            ui::Item { title, look, ..Default::default() }
        })
        .collect();
    match ui::choose(p.title(), &items, &Vec::new, 0, None, &Vec::new, true) {
        ui::Choice::Boot(i) => p.menu_item(i),
        _ => Pick::Again,
    }
}

/// Boots. Returns only by exiting, for the init to drop to a shell.
pub fn run(p: &'static dyn Platform) -> ! {
    let o = opts(p.prefix());
    if kexec::locked_down() {
        log!("locked down (Secure Boot): kexec boots only signed kernels");
    }
    let screen = (o.menu > 0 && o.entry.is_none() && !o.shell && !p.no_menu() && p.has_modules("menu"))
        .then(|| ui::start(move || p.load_modules("menu")));
    features().iter().for_each(|f| f.early(p, &o));
    let net = o.root.as_deref() == Some("net");
    let mut dev = if net { PathBuf::new() } else { p.find_root(&o) };
    fs::create_dir_all(MNT).ok();
    lvm::activate();
    let mut roots = disk::scan(&mut |m| features().iter().for_each(|f| f.scanning(m)));
    features().iter().for_each(|f| f.scanned(p));
    roots.extend(features().iter().flat_map(|f| f.roots()));
    if net {
        dev = roots
            .iter()
            .find(|r| r.spec == "net")
            .map(|r| r.dev.clone())
            .unwrap_or_else(|| fail("no entries from the network"));
    }
    let args = p.scanned(&roots);
    let mut want = o.entry.clone().unwrap_or_else(|| "1".into());
    let mut edited = None;
    if let Some(mut s) = screen {
        let mut devs: Vec<PathBuf> = vec![dev.clone()];
        devs.extend(roots.iter().map(|r| r.dev.clone()).filter(|d| *d != dev));
        psboot_core::firmware::from(&devs);
        features().iter().for_each(|f| f.start(p));
        // Back from the shell: no countdown.
        let again = Path::new(AGAIN).exists();
        fs::write(AGAIN, "").ok();
        let mut secs = (!again).then_some(o.menu);
        while s.up() {
            match menu(p, &roots, &dev, secs) {
                Pick::Entry(d, n) => {
                    (dev, want) = (d, n);
                    break;
                }
                Pick::Edit(d, n) => {
                    edited = edit(p, &o, &args, &d, &n);
                    if edited.is_some() {
                        (dev, want) = (d, n);
                        break;
                    }
                    secs = None;
                }
                Pick::Unlock => {
                    if unlock(p.title()) {
                        let others: Vec<_> = roots.into_iter().filter(|r| r.dev.is_dir()).collect();
                        roots = disk::scan(&mut |_| {});
                        roots.extend(others);
                    }
                    secs = None;
                }
                Pick::Feature(f) => {
                    roots.extend(f.picked(p, p.title()));
                    secs = None;
                }
                Pick::Commands => {
                    commands(p.title());
                    secs = None;
                }
                Pick::Again => secs = None,
                Pick::Default => break,
            }
        }
    }
    psboot_core::firmware::release();
    mount(&dev).unwrap_or_else(|e| fail(format!("cannot mount {}: {e}", dev.display())));
    if o.shell {
        fail(format!("{}.shell is set; root is mounted on /mnt", p.prefix()));
    }

    let list = bls::entries();
    let (conf, e) = bls::pick(&list, &want).unwrap_or_else(|e| fail(format!("{e} on {}", dev.display())));
    for f in features() {
        f.fetch(&dev, &bls::entry_files(e)).unwrap_or_else(|e| fail(e));
    }
    let (kernel, initrd) = bls::boot_files(conf, e).unwrap_or_else(|e| fail(e));
    let (options, extra) = match edited {
        Some(a) => {
            log!("kernel arguments as edited: {}", a.join(" "));
            (a, vec![])
        }
        None => arguments(&o, &args, &dev, bls::options(e)),
    };
    let spec = roots.iter().find(|r| r.dev == dev).map_or_else(|| dev.display().to_string(), |r| r.spec.clone());
    let mut b =
        Boot { spec, id: bls::entry_id(conf, e), title: bls::title(conf, e), dev, kernel, initrd, options, extra };
    p.prepare(&mut b);
    p.before_kexec(&b);
    log!("booting {}", b.title);
    if !b.extra.is_empty() {
        log!("extra kernel arguments: {}", b.extra.join(" "));
    }
    let initrd = luks::with_keys(&b.initrd).unwrap_or_else(|e| fail(format!("cannot add the passphrases: {e}")));
    if o.handoff.is_some() {
        by_node(&mut b.options);
    }
    let cmdline = b.options.join(" ");
    if let Some(port) = o.handoff {
        #[cfg(feature = "handoff")]
        let err = psboot_core::handoff::boot(port, &b.kernel, &initrd, &cmdline, &stop).unwrap_err();
        #[cfg(not(feature = "handoff"))]
        let err = format!("built without handoff, for port {port}");
        fail(format!("cannot hand {} to the host: {err}", conf.display()))
    }
    let (uefi, cmdline) = once(p, o.uefi, cmdline);
    let (kernel, initrd, cmdline) =
        if uefi { through_uefi(&b.kernel, initrd, cmdline) } else { (b.kernel.clone(), initrd, cmdline) };
    let err = kexec::exec(&kernel, &initrd, &cmdline, &stop).unwrap_err();
    let unsigned = matches!(
        err.raw_os_error(),
        Some(libc::EPERM | libc::EKEYREJECTED | libc::ENOKEY | libc::EBADMSG | libc::ENODATA)
    );
    if unsigned && kexec::locked_down() {
        fail(format!(
            "kexec refused {} ({err}): the kernel is locked down (Secure Boot) and loads only kernels signed by \
             a key it trusts: built in, in the firmware's db, or in shim's MOK list",
            b.kernel.display()
        ));
    }
    fail(format!("kexec failed for {}: {err}", conf.display()))
}

/// Commands typed in the menu, each run by sh and its output shown, until Esc or `exit`; `sh` leaves
/// psboot for the shell on the console.
fn commands(title: &str) {
    let note = "sh opens a shell on the console; Esc goes back";
    loop {
        log!("Command?");
        let Some(cmd) = ui::ask_text(title, "Command", note) else { return };
        let cmd = cmd.trim();
        let out = match cmd {
            "" => continue,
            "exit" => return,
            "sh" => fail("shell from the boot menu"),
            _ if cmd == "cd" || cmd.starts_with("cd ") => {
                let dir = cmd[2..].trim();
                std::env::set_current_dir(if dir.is_empty() { "/" } else { dir }).err().map(|e| e.to_string())
            }
            _ => Some({
                let _b = ui::busy(title, &format!("$ {cmd}"), "");
                command(cmd)
            }),
        };
        log!("$ {cmd}");
        ui::show(title, &format!("$ {cmd}"), &out.unwrap_or_default());
    }
}

/// What `cmd` writes, and how it ended if not well; stopped after 30 s.
fn command(cmd: &str) -> String {
    let child = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{cmd}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut c = match child {
        Ok(c) => c,
        Err(e) => return format!("sh: {e}"),
    };
    let (tx, rx) = channel();
    let mut so = c.stdout.take().unwrap();
    thread::spawn(move || {
        let mut b = [0; 4096];
        while let Ok(n @ 1..) = so.read(&mut b) {
            if tx.send(b[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let (end, mut out, mut ended, mut how) = (Instant::now() + Duration::from_secs(30), vec![], None, String::new());
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(b) => out.extend(b),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if ended.is_none() {
            if let Ok(Some(s)) = c.try_wait() {
                ended = Some(Instant::now());
                how = s.code().filter(|&c| c != 0).map(|c| format!("(exit status {c})")).unwrap_or_default();
            } else if Instant::now() > end {
                unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) };
                let _ = c.wait();
                (ended, how) = (Some(Instant::now()), "(stopped after 30 s)".into());
            }
        }
        // What it left running may hold the output open.
        if ended.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
            break;
        }
    }
    let out = String::from_utf8_lossy(&out[out.len().saturating_sub(256 << 10)..]).into_owned();
    let out = [out.trim_end(), &how].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    if out.is_empty() { "(no output)".into() } else { out }
}

/// A read-only device (LVM, LUKS) cannot replay a journal.
fn mount(dev: &Path) -> io::Result<()> {
    disk::mount(dev, libc::MS_RDONLY).or_else(|_| disk::peek(dev))
}

/// The entry's kernel arguments, and after them the extra ones: from the boot
/// loader's command line, the platform's `args`, and root= if none.
fn arguments(o: &Opts, args: &[String], dev: &Path, mut options: Vec<String>) -> (Vec<String>, Vec<String>) {
    let key = |a: &str| a.split_once('=').map_or(a, |(k, _)| k).to_string();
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

/// The kernel arguments entry `want` on `dev` would boot with, as changed on the screen; None to go back.
fn edit(p: &dyn Platform, o: &Opts, args: &[String], dev: &Path, want: &str) -> Option<Vec<String>> {
    if let Err(e) = mount(dev) {
        log!("cannot mount {}: {e}", dev.display());
        return None;
    }
    let list = bls::entries();
    let now = bls::pick(&list, want)
        .ok()
        .map(|(c, e)| (bls::title(c, e), arguments(o, args, dev, bls::options(e)).0.join(" ")));
    disk::umount(c"/mnt");
    let (title, now) = now?;
    log!("editing the kernel arguments of {title}");
    let label = format!("Kernel arguments for {title}");
    let typed = ui::edit(p.title(), &label, "For this boot only", &now)?;
    Some(typed.split_whitespace().map(String::from).collect())
}

/// The root's DIR/once (see psboot_core::efi::once) on top of `uefi` and
/// `cmdline`: <prefix>.uefi= decides UEFI, the rest go to the kernel.
fn once(p: &dyn Platform, mut uefi: bool, cmdline: String) -> (bool, String) {
    let Some(args) = efi::once(Path::new(MNT)) else {
        return (uefi, cmdline);
    };
    log!("{}/once for this boot: {args}", efi::DIR);
    let mut out: Vec<&str> = cmdline.split_whitespace().collect();
    let at = out.iter().position(|a| *a == "--").unwrap_or(out.len());
    let mut more = vec![];
    for a in args.split_whitespace() {
        match a.strip_prefix(p.prefix()).and_then(|k| k.strip_prefix(".uefi=")) {
            Some(v) => uefi = v != "0",
            None => more.push(a),
        }
    }
    out.splice(at..at, more);
    (uefi, out.join(" "))
}

/// The U-Boot shim and an ESP image with the entry in it, when there is a
/// shim (see psboot_core::efi); else the entry's own kernel and initrd.
fn through_uefi(kernel: &Path, initrd: PathBuf, cmdline: String) -> (PathBuf, PathBuf, String) {
    match efi::wrap(Path::new(MNT), kernel, &initrd, Path::new("/tmp/psboot-esp.img")) {
        Ok(Some((shim, esp))) => {
            log!("booting through UEFI: {} with the entry on an ESP", shim.display());
            let cmdline = efi::init(Path::new(MNT), &cmdline).unwrap_or_else(|e| {
                log!("cannot write {}/init ({e}); the EFI variables will not be saved", efi::DIR);
                cmdline
            });
            (shim, esp, cmdline)
        }
        Ok(None) => (kernel.to_path_buf(), initrd, cmdline),
        Err(e) => {
            log!("cannot make the ESP image ({e}); booting without UEFI");
            (kernel.to_path_buf(), initrd, cmdline)
        }
    }
}
