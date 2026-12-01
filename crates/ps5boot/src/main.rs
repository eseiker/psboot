//! PS5 stage-1: finds the root, picks a BLS entry, kexecs into it (README).
use ps5_common::conf;
use ps5_common::root::{Disks, M2_ROOT, Sysfs, USB_ROOT};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::thread::sleep;
use std::time::Duration;

const MNT: &str = "/mnt";
const INSTALLER: &str = "/usr/bin/ps5-m2-install";
const BT_SYNC: &str = "/ps5-bt-sync.json";

macro_rules! log {
    ($($a:tt)*) => { println!("ps5boot: {}", format!($($a)*)) };
}

use ps5_bt as bt;
mod bls;
mod disk;
mod firmware;
mod kexec;
mod menu;

use bls::{entry_id, title, value};
use disk::{Root, bootable, find, mount};

fn fail(msg: impl std::fmt::Display) -> ! {
    menu::quiet(false);
    log!("{msg}");
    exit(1)
}

struct Opts {
    root: Option<String>,
    entry: Option<String>,
    /// Seconds the boot menu waits; 0: no menu.
    menu: u64,
    wait: Option<u64>,
    shell: bool,
    pass: Vec<String>,
}

fn cmdline() -> String {
    std::env::var("PS5BOOT_CMDLINE")
        .unwrap_or_else(|_| fs::read_to_string("/proc/cmdline").unwrap_or_default())
}

fn opts() -> Opts {
    let cmdline = cmdline();
    let mut o = Opts {
        root: None,
        entry: None,
        menu: 8,
        wait: None,
        shell: false,
        pass: vec![],
    };
    for arg in cmdline.split_whitespace() {
        match arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)))
        {
            ("ps5boot.root", Some(v)) => o.root = Some(v.into()),
            ("ps5boot.entry", Some(v)) => o.entry = Some(v.into()),
            ("ps5boot.menu", Some(v)) => o.menu = v.parse().unwrap_or(o.menu),
            ("ps5boot.wait", Some(v)) => o.wait = v.parse().ok(),
            ("ps5boot.shell", None) => o.shell = true,
            // "--" would hand the rest to systemd.
            ("--" | "rw" | "ro" | "rootwait", None) => {}
            (
                "root" | "rootflags" | "rootfstype" | "ostree" | "init" | "rdinit" | "initrd"
                | "BOOT_IMAGE",
                Some(_),
            ) => {}
            _ => o.pass.push(arg.into()),
        }
    }
    o
}

fn run_installer(root: &str) -> bool {
    match Command::new(INSTALLER)
        .args(["auto", root])
        .status()
        .map(|s| s.code())
    {
        Ok(Some(0)) => true,
        Ok(Some(2)) => {
            log!("rebooting in 5 s");
            sleep(Duration::from_secs(5));
            unsafe {
                libc::sync();
                libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
            }
            fail("reboot failed")
        }
        _ => false,
    }
}

/// The payload's settings for the installer, when this initramfs has both.
fn install_conf() -> Option<String> {
    let conf = fs::read_to_string(Path::new("/").join(conf::INSTALL)).ok();
    conf.filter(|_| Path::new(INSTALLER).exists())
}

fn find_root(o: &Opts) -> PathBuf {
    let (mut root, mut fallback) = match &o.root {
        Some(r) => (r.clone(), None),
        None => (
            format!("LABEL={USB_ROOT}"),
            Some(format!("LABEL={M2_ROOT}")),
        ),
    };
    let conf = install_conf();
    let mut install = conf.is_some();
    // The SSD shows up at once.
    let wait = o.wait.unwrap_or(if install { 10 } else { 30 });
    if let Some(conf) = &conf {
        let label = conf::get(conf, "label");
        // The payload's reinstall of the USB drive, whatever cmdline.txt boots.
        if conf::get(conf, "target") == Some("usb") {
            (root, fallback) = (format!("LABEL={}", label.unwrap_or(USB_ROOT)), None);
        } else if let Some(l) = label {
            (root, fallback) = (format!("LABEL={l}"), None);
        } else if let Some(f) = fallback.take() {
            root = f;
        }
        if conf::on(conf, "dryrun") {
            if !run_installer(&root) {
                log!("the dry run failed");
            }
            log!("booting on in 5 s");
            sleep(Duration::from_secs(5));
            install = false;
        }
    }
    for i in 0..wait {
        if let Some(dev) = find(&root) {
            return dev;
        }
        if let Some(f) = fallback.as_ref().filter(|_| i >= 10)
            && let Some(dev) = find(f)
        {
            log!("no ps5boot.root= and no {root}; booting {f}");
            return dev;
        }
        sleep(Duration::from_secs(1));
    }
    // The installer, when there is one, puts the root where it was asked to.
    if !install && let Some(dev) = Sysfs.by_type(&bootable) {
        log!("no {root}; booting {} by its partition type", dev.display());
        return dev;
    }
    if install {
        log!("root {root} not found after {wait}s; running the installer");
        if !run_installer(&root) {
            fail("the installer failed");
        }
        if let Some(dev) = find(&root) {
            return dev;
        }
    }
    fail(format!("root {root} not found after {wait}s"))
}

/// The boot menu, when there is a screen: the root and entry number picked.
fn menu(screen: menu::Screen, roots: &[Root], dev: &Path, secs: u64) -> Option<(PathBuf, String)> {
    if !screen.wait() {
        return None;
    }
    let mut items = vec![];
    let mut at = vec![];
    for r in roots {
        for (n, (_, title)) in r.entries.iter().enumerate() {
            items.push(menu::Item {
                title: title.clone(),
                root: r.name.clone(),
            });
            at.push((r.dev.clone(), (n + 1).to_string()));
        }
    }
    if items.is_empty() {
        return None;
    }
    let default = roots
        .iter()
        .take_while(|r| r.dev != dev)
        .map(|r| r.entries.len())
        .sum::<usize>();
    match menu::choose(&items, default.min(items.len() - 1), secs) {
        menu::Choice::Boot(i) => Some(at[i].clone()),
        menu::Choice::Shell => fail("shell from the boot menu"),
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("load") {
        return kexec::warm_reboot().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec")));
    }
    boot()
}

fn boot() {
    let o = opts();
    // An entry picked already (the payload's, for one start), the installer, or a shell: no menu.
    let installing = install_conf().is_some();
    let screen = (o.menu > 0 && o.entry.is_none() && !o.shell && !installing)
        .then(menu::start)
        .flatten();
    let pairings = fs::read_to_string(BT_SYNC).unwrap_or_default();
    let mut dev = find_root(&o);
    fs::create_dir_all(MNT).ok();
    let (roots, stored) = disk::scan();
    let efi = disk::write_entries(&roots).map(|s| format!("ps5boot.efi={s}"));
    let mut want = o.entry.clone().unwrap_or_else(|| "1".into());
    if let Some(s) = screen {
        let mut keys = bt::keys_json(&pairings);
        for k in stored {
            if !keys.iter().any(|x| x.peer == k.peer) {
                keys.push(k);
            }
        }
        bt::start(keys, || ps5_common::kmod::load("bt.list"));
        if let Some((d, n)) = menu(s, &roots, &dev, o.menu) {
            (dev, want) = (d, n);
        }
    }
    mount(&dev, libc::MS_RDONLY)
        .unwrap_or_else(|e| fail(format!("cannot mount {}: {e}", dev.display())));
    if o.shell {
        fail("ps5boot.shell is set; root is mounted on /mnt");
    }

    let dir =
        bls::entries_dir().unwrap_or_else(|| fail(format!("no loader/entries on {}", dev.display())));
    let list = bls::entries(&dir);
    let (conf, e) = bls::pick(&list, &want, &dir);
    let kernel = bls::resolve(value(&e.linux))
        .unwrap_or_else(|| fail(format!("kernel of {} not found", conf.display())));
    let mut initrd = e
        .initrd
        .first()
        .and_then(|i| bls::resolve(value(i)))
        .unwrap_or_else(|| fail(format!("initrd of {} not found", conf.display())));
    let mut options = bls::options(e);
    let mut extra = vec![];
    let has_efi = |l: &[String]| l.iter().any(|a| a.starts_with("ps5boot.efi="));
    for a in o
        .pass
        .iter()
        .chain(efi.iter().filter(|_| !has_efi(&o.pass)))
    {
        if !options.contains(a) && !extra.contains(a) {
            extra.push(a.clone());
        }
    }
    options.extend(extra.iter().cloned());

    let var = options
        .iter()
        .find_map(|a| a.strip_prefix("ostree=/ostree/boot."))
        .and_then(|r| r.split('/').nth(1))
        .map(|s| Path::new(MNT).join("ostree/deploy").join(s).join("var"))
        .filter(|v| v.is_dir());
    let var = var.as_deref();
    if Path::new(BT_SYNC).exists() {
        firmware::keep(
            var,
            "the Bluetooth pairings",
            Path::new(BT_SYNC),
            "lib/ps5-bootc/ps5-bt-sync.json",
            0o600,
        );
        let _ = fs::remove_file(BT_SYNC);
    }
    if let Some(i) = firmware::viola(var, &initrd) {
        initrd = i;
    }
    firmware::keep_wifi(var);

    // After amdgpu ran here, the next kernel's console gets no picture; after a
    // stage-1 without it (as on reboots), it does. So through the deployment's.
    if Path::new("/sys/module/amdgpu").exists()
        && let Some(stage1) = bls::deployment_stage1(&options)
    {
        let spec = roots
            .iter()
            .find(|r| r.dev == dev)
            .map_or_else(|| dev.display().to_string(), |r| r.spec.clone());
        let skip = ["ps5boot.root=", "ps5boot.entry=", "ps5boot.menu="];
        let mut args: Vec<String> = cmdline()
            .split_whitespace()
            .filter(|a| !skip.iter().any(|p| a.starts_with(p)))
            .map(String::from)
            .collect();
        args.push(format!("ps5boot.root={spec}"));
        args.push(format!("ps5boot.entry={}", entry_id(conf, e)));
        if !has_efi(&args) {
            args.extend(efi.clone());
        }
        log!("booting {} through its stage-1", title(conf, e));
        let err = kexec::exec(&kernel, &stage1, &args.join(" ")).unwrap_err();
        log!("kexec into {} failed: {err}", stage1.display());
    }
    log!("booting {}", title(conf, e));
    if !extra.is_empty() {
        log!("extra kernel arguments: {}", extra.join(" "));
    }
    let err = kexec::exec(&kernel, &initrd, &options.join(" ")).unwrap_err();
    fail(format!("kexec failed for {}: {err}", conf.display()))
}
