//! PS5 stage-1: finds the root, picks a BLS entry, kexecs into it (README).
use boot_loader_spec::{BLSEntry, BLSValue};
use ps5_common::root::{Disks, Fs, Part, Sysfs, probe};
use std::cmp::Ordering;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::thread::sleep;
use std::time::Duration;

const MNT: &str = "/mnt";
const INSTALLER: &str = "/usr/bin/ps5-m2-install";
/// The payload's installer settings; the second from payloads before 0.2.8.
const INSTALL_CONF: [&str; 2] = ["/ps5-bootc-install.conf", "/ps5-install.conf"];
const BT_SYNC: &str = "/ps5-bt-sync.json";
/// On the FAT with the boot files: every root's entries, for the payload to pick from.
const ENTRIES: &str = "ps5boot-entries.txt";
const FAT: &str = "/fat";
const VIOLA: [&str; 8] = ["ce", "me", "mec", "mec2", "pfp", "rlc", "sdma", "sdma1"];
const IW620: &str = "nxp/pcieuartiw620_combo_v1.bin";

macro_rules! log {
    ($($a:tt)*) => { println!("ps5boot: {}", format!($($a)*)) };
}

use ps5_bt as bt;
mod menu;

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

/// A file system with BLS entries on it.
fn bootable(dev: &Path) -> bool {
    fs::create_dir_all(MNT).ok();
    if mount(dev, libc::MS_RDONLY).is_err() {
        return false;
    }
    let ok = ["boot/loader/entries", "loader/entries"]
        .iter()
        .any(|d| Path::new(MNT).join(d).is_dir());
    unsafe { libc::umount(c"/mnt".as_ptr()) };
    ok
}

fn find(spec: &str) -> Option<PathBuf> {
    Sysfs.find(spec, &bootable)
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

fn find_root(o: &Opts) -> PathBuf {
    let (mut root, mut fallback) = match &o.root {
        Some(r) => (r.clone(), None),
        None => (
            "LABEL=ps5root".to_string(),
            Some("LABEL=ps5root-m2".to_string()),
        ),
    };
    // The SSD shows up at once.
    let conf_file = INSTALL_CONF.into_iter().find(|c| Path::new(c).exists());
    let mut install = Path::new(INSTALLER).exists() && conf_file.is_some();
    let wait = o.wait.unwrap_or(if install { 10 } else { 30 });
    if install {
        let conf = conf_file
            .and_then(|c| fs::read_to_string(c).ok())
            .unwrap_or_default();
        let label = conf
            .lines()
            .find_map(|l| l.trim_end().strip_prefix("label="))
            .filter(|l| !l.is_empty());
        // The payload's reinstall of the USB drive, whatever cmdline.txt boots.
        if conf.lines().any(|l| l.trim_end() == "target=usb") {
            (root, fallback) = (format!("LABEL={}", label.unwrap_or("ps5root")), None);
        } else if let Some(l) = label {
            (root, fallback) = (format!("LABEL={l}"), None);
        } else if let Some(f) = fallback.take() {
            root = f;
        }
        if conf
            .lines()
            .any(|l| l.starts_with("dryrun=") && !l.starts_with("dryrun=0"))
        {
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

fn mount(dev: &Path, flags: libc::c_ulong) -> io::Result<()> {
    mount_at(dev, MNT, flags)
}

fn mount_at(dev: &Path, at: &str, flags: libc::c_ulong) -> io::Result<()> {
    let fstype = probe(dev).map_or("ext4", |f| f.kind);
    let c = |s: &str| CString::new(s).unwrap();
    let dev = c(dev.to_str().unwrap_or_default());
    let r = unsafe {
        libc::mount(
            dev.as_ptr(),
            c(at).as_ptr(),
            c(fstype).as_ptr(),
            flags,
            std::ptr::null(),
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn remount_rw() -> bool {
    remount_rw_at(c"/mnt")
}

fn remount_rw_at(at: &std::ffi::CStr) -> bool {
    let r = unsafe {
        libc::mount(
            std::ptr::null(),
            at.as_ptr(),
            std::ptr::null(),
            libc::MS_REMOUNT,
            std::ptr::null(),
        )
    };
    r == 0
}

fn value(v: &BLSValue) -> &str {
    match v {
        BLSValue::Value(s) | BLSValue::ValueWithComment(s, _) => s,
    }
}

/// UAPI version order: digit runs numerically, the rest bytewise.
fn vercmp(a: &str, b: &str) -> Ordering {
    fn digits(s: &[u8]) -> (&[u8], &[u8]) {
        let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
        let z = s[..n].iter().take_while(|&&c| c == b'0').count();
        (&s[z..n], &s[n..])
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ((da, ra), (db, rb)) = (digits(a), digits(b));
                let o = da.len().cmp(&db.len()).then(da.cmp(db));
                if o.is_ne() {
                    return o;
                }
                (a, b) = (ra, rb);
            }
            (Some(x), Some(y)) if x != y => return x.cmp(y),
            _ => (a, b) = (&a[1..], &b[1..]),
        }
    }
}

fn entries(dir: &Path) -> Vec<(PathBuf, BLSEntry)> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "conf"))
        .filter_map(|p| match BLSEntry::parse(&fs::read_to_string(&p).ok()?) {
            Ok(e) => Some((p, e)),
            Err(err) => {
                log!("skipping {}: {err}", p.display());
                None
            }
        })
        .collect();
    let ver = |e: &BLSEntry| e.version.as_ref().map_or("0", value).to_string();
    v.sort_by(|(pa, a), (pb, b)| vercmp(&ver(b), &ver(a)).then_with(|| pb.cmp(pa)));
    v
}

fn entries_dir() -> Option<PathBuf> {
    ["boot/loader/entries", "loader/entries"]
        .iter()
        .map(|d| Path::new(MNT).join(d))
        .find(|d| d.is_dir())
}

fn options(e: &BLSEntry) -> Vec<String> {
    e.options
        .iter()
        .flat_map(|v| value(v).split_whitespace().map(String::from))
        .collect()
}

/// The same entry after updates: ostree's deployment, composefs' image, else the file name.
fn entry_id(conf: &Path, e: &BLSEntry) -> String {
    let opts = options(e);
    let arg = |k: &str| opts.iter().find_map(|a| a.strip_prefix(k));
    let deployment = arg("ostree=")
        .and_then(|p| fs::read_link(Path::new(MNT).join(p.trim_start_matches('/'))).ok())
        .and_then(|l| Some(l.file_name()?.to_string_lossy().into_owned()));
    deployment
        .or_else(|| arg("composefs=").map(String::from))
        .unwrap_or_else(|| {
            conf.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
}

fn title(conf: &Path, e: &BLSEntry) -> String {
    e.title
        .as_ref()
        .map_or_else(|| conf.display().to_string(), |t| value(t).to_string())
}

/// ps5boot.entry=: a number from 1, or an id from ps5boot-entries.txt.
fn pick<'a>(list: &'a [(PathBuf, BLSEntry)], want: &str, dir: &Path) -> &'a (PathBuf, BLSEntry) {
    if let Ok(n) = want.parse::<usize>() {
        return list
            .get(n.wrapping_sub(1))
            .unwrap_or_else(|| fail(format!("no BLS entry number {n} in {}", dir.display())));
    }
    match list.iter().find(|(p, e)| entry_id(p, e) == want) {
        Some(x) => x,
        None => {
            log!("no BLS entry {want}; booting the default one");
            list.first()
                .unwrap_or_else(|| fail(format!("no BLS entries in {}", dir.display())))
        }
    }
}

/// The FAT with the boot files, mounted on /fat: their folder, as the loader looks.
fn mount_fat() -> Option<(PathBuf, String)> {
    fs::create_dir_all(FAT).ok();
    let parts = Sysfs.partitions();
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev).filter(|f| f.kind == "vfat") else {
            continue;
        };
        if mount_at(&dev, FAT, libc::MS_RDONLY).is_err() {
            continue;
        }
        let dir = ["", "PS5/Linux"]
            .iter()
            .map(|d| Path::new(FAT).join(d))
            .find(|d| {
                ["bzImage", "initrd.img"]
                    .iter()
                    .all(|f| d.join(f).is_file())
            });
        if let Some(d) = dir {
            return Some((d, spec(&dev, parts.iter().find(|p| p.dev == dev), &f)));
        }
        unsafe { libc::umount(c"/fat".as_ptr()) };
    }
    None
}

struct Root {
    dev: PathBuf,
    /// How ps5boot.root= names it.
    spec: String,
    name: String,
    /// Id and title, in ps5boot.entry= order.
    entries: Vec<(String, String)>,
}

/// Every root with BLS entries, and the Bluetooth link keys in their /var.
/// How ps5boot.root= and ps5boot.efi= name a file system.
fn spec(dev: &Path, part: Option<&Part>, f: &Fs) -> String {
    match part.filter(|p| !p.entry.uuid.is_empty()) {
        Some(p) => format!("PARTUUID={}", p.entry.uuid),
        None if !f.uuid.is_empty() => format!("UUID={}", f.uuid),
        None => dev.display().to_string(),
    }
}

fn scan() -> (Vec<Root>, Vec<bt::Key>) {
    let parts = Sysfs.partitions();
    let (mut roots, mut keys) = (vec![], vec![]);
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev) else { continue };
        if mount(&dev, libc::MS_RDONLY).is_err() {
            continue;
        }
        if let Some(dir) = entries_dir() {
            let part = parts.iter().find(|p| p.dev == dev);
            let spec = spec(&dev, part, &f);
            let name = [f.label.as_str(), part.map_or("", |p| p.entry.name.as_str())]
                .into_iter()
                .find(|n| !n.is_empty())
                .map_or_else(|| dev.display().to_string(), String::from);
            let entries = entries(&dir)
                .iter()
                .map(|(c, e)| (entry_id(c, e), title(c, e)))
                .collect();
            roots.push(Root {
                dev: dev.clone(),
                spec,
                name,
                entries,
            });
            keys.extend(bt::keys_bluez(Path::new(MNT)));
        }
        unsafe { libc::umount(c"/mnt".as_ptr()) };
    }
    (roots, keys)
}

/// Every root's BLS entries into ps5boot-entries.txt on the FAT, one per
/// line: root, its name, entry id, title, tab-separated.
/// Returns how ps5boot.efi= names the FAT, for Linux to mount it on /boot/efi.
fn write_entries(roots: &[Root]) -> Option<String> {
    let (fat, efi) = mount_fat()?;
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut out = String::new();
    for r in roots {
        for (id, title) in &r.entries {
            let line = [r.spec.clone(), clean(&r.name), clean(id), clean(title)];
            out.push_str(&format!("{}\n", line.join("\t")));
        }
    }
    let path = fat.join(ENTRIES);
    if fs::read_to_string(&path).ok().as_deref() != Some(out.as_str()) {
        let ok = remount_rw_at(c"/fat") && fs::write(&path, &out).is_ok();
        log!(
            "{} the boot entries in {ENTRIES}",
            if ok { "wrote" } else { "could not write" }
        );
    }
    unsafe {
        libc::sync();
        libc::umount(c"/fat".as_ptr());
    }
    Some(efi)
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

/// The stage-1 the entry's deployment carries (ps5-platform), for its kernel.
fn deployment_stage1(options: &[String]) -> Option<PathBuf> {
    let root = options
        .iter()
        .find_map(|a| a.strip_prefix("ostree="))
        .map_or_else(
            || PathBuf::from(MNT),
            |p| Path::new(MNT).join(p.trim_start_matches('/')),
        );
    Some(root.join("usr/lib/ps5-boot/stage1.img")).filter(|f| f.is_file())
}

/// Relative to /boot, which may be a directory of the root.
fn resolve(p: &str) -> Option<PathBuf> {
    let p = p.trim_start_matches('/');
    [Path::new(MNT).join("boot").join(p), Path::new(MNT).join(p)]
        .into_iter()
        .find(|f| f.is_file())
}

fn copy(from: &Path, to: &Path, mode: u32) -> io::Result<()> {
    fs::create_dir_all(to.parent().unwrap())?;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(to)?;
    io::copy(&mut File::open(from)?, &mut out)?;
    out.set_permissions(fs::Permissions::from_mode(mode))
}

fn same(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

fn is_pro() -> bool {
    let dir = std::env::var("PS5BOOT_PCI").unwrap_or_else(|_| "/sys/bus/pci/devices".into());
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    fs::read_dir(dir).into_iter().flatten().flatten().any(|d| {
        read(d.path().join("vendor")) == "0x1002"
            && matches!(read(d.path().join("device")).as_str(), "0x13da" | "0x13dc")
    })
}

fn has_viola(dir: &Path, like: Option<&Path>) -> bool {
    VIOLA.iter().all(|n| {
        let f = dir.join(format!("viola_{n}.bin"));
        f.metadata().is_ok_and(|m| m.len() > 0)
            && like.is_none_or(|l| same(&f, &l.join(format!("viola_{n}.bin"))))
    })
}

fn viola_initrd(fw: &Path, initrd: &Path, out: &Path) -> io::Result<()> {
    let mut items = vec![];
    for d in [
        "usr",
        "usr/lib",
        "usr/lib/firmware",
        "usr/lib/firmware/amdgpu",
    ] {
        items.push((
            cpio::newc::Builder::new(d).mode(0o040755),
            io::Cursor::new(vec![]),
        ));
    }
    for n in VIOLA {
        let name = format!("viola_{n}.bin");
        let b = cpio::newc::Builder::new(&format!("usr/lib/firmware/amdgpu/{name}")).mode(0o100644);
        items.push((b, io::Cursor::new(fs::read(fw.join(name))?)));
    }
    let mut f = cpio::write_cpio(items.into_iter(), File::create(out)?)?;
    let len = f.metadata()?.len() as usize;
    f.write_all(&vec![0; (512 - len % 512) % 512])?;
    io::copy(&mut File::open(initrd)?, &mut f)?;
    Ok(())
}

fn kexec_load(kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    if let Ok(k) = std::env::var("PS5BOOT_KEXEC") {
        let st = Command::new(&k)
            .arg("-l")
            .arg(kernel)
            .arg(format!("--initrd={}", initrd.display()))
            .arg(format!("--command-line={cmdline}"))
            .status()?;
        return if st.success() {
            Ok(())
        } else {
            Err(io::Error::other("kexec -l failed"))
        };
    }
    let (k, i) = (File::open(kernel)?, File::open(initrd)?);
    let c = CString::new(cmdline).map_err(io::Error::other)?;
    let r = unsafe {
        libc::syscall(
            libc::SYS_kexec_file_load,
            k.as_raw_fd(),
            i.as_raw_fd(),
            c.as_bytes_with_nul().len(),
            c.as_ptr(),
            0 as libc::c_ulong,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn kexec(kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    kexec_load(kernel, initrd, cmdline)?;
    unsafe { libc::umount(c"/mnt".as_ptr()) };
    bt::stop();
    if let Ok(k) = std::env::var("PS5BOOT_KEXEC") {
        Command::new(&k).arg("-e").status()?;
        return Err(io::Error::other("kexec -e returned"));
    }
    unsafe { libc::reboot(libc::LINUX_REBOOT_CMD_KEXEC) };
    Err(io::Error::last_os_error())
}

/// Reboots kexec into stage-1, so they stay in Linux; `systemctl reboot ps5` is a
/// firmware reboot, back to the PS5 OS.
fn load() -> Result<(), String> {
    if fs::read_to_string("/run/systemd/reboot-param").is_ok_and(|p| p.trim() == "ps5") {
        log!("reboot ps5: firmware reboot");
        return Ok(());
    }
    let b = PathBuf::from(std::env::var("PS5BOOT_EFI").unwrap_or_else(|_| "/boot/efi".into()));
    let (mut kernel, mut initrd) = (b.join("bzImage"), b.join("initrd.img"));
    let fat = fs::read_to_string(b.join("cmdline.txt")).ok();
    let args = match fat.filter(|_| kernel.is_file() && initrd.is_file()) {
        Some(c) => c.split_whitespace().collect::<Vec<_>>().join(" "),
        None => {
            let kver = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            kernel = format!("/usr/lib/modules/{}/vmlinuz", kver.trim()).into();
            initrd = "/usr/lib/ps5-boot/stage1.img".into();
            let cmdline = cmdline();
            let root = cmdline
                .split_whitespace()
                .filter_map(|a| a.strip_prefix("root="))
                .next_back();
            let Some(root) = root.filter(|_| kernel.is_file() && initrd.is_file()) else {
                log!(
                    "no {}/bzImage and no {}, {} or root=; the reboot will not use kexec",
                    b.display(),
                    kernel.display(),
                    initrd.display()
                );
                return Ok(());
            };
            log!("no {}/bzImage, using {}", b.display(), kernel.display());
            format!("ps5boot.root={root}")
        }
    };
    kexec_load(&kernel, &initrd, &args).map_err(|e| format!("kexec: {e}"))
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("load") {
        return load().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec")));
    }
    boot()
}

fn boot() {
    let o = opts();
    // An entry picked already (the payload's, for one start), the installer, or a shell: no menu.
    let installing =
        Path::new(INSTALLER).exists() && INSTALL_CONF.iter().any(|c| Path::new(c).exists());
    let screen = (o.menu > 0 && o.entry.is_none() && !o.shell && !installing)
        .then(menu::start)
        .flatten();
    let pairings = fs::read_to_string(BT_SYNC).unwrap_or_default();
    let mut dev = find_root(&o);
    fs::create_dir_all(MNT).ok();
    let (roots, stored) = scan();
    let efi = write_entries(&roots).map(|s| format!("ps5boot.efi={s}"));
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
        entries_dir().unwrap_or_else(|| fail(format!("no loader/entries on {}", dev.display())));
    let list = entries(&dir);
    let (conf, e) = pick(&list, &want, &dir);
    let kernel = resolve(value(&e.linux))
        .unwrap_or_else(|| fail(format!("kernel of {} not found", conf.display())));
    let mut initrd = e
        .initrd
        .first()
        .and_then(|i| resolve(value(i)))
        .unwrap_or_else(|| fail(format!("initrd of {} not found", conf.display())));
    let mut options = options(e);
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
    let keep = |what: &str, from: &Path, to: &str, mode: u32| {
        let ok = var
            .as_ref()
            .is_some_and(|v| remount_rw() && copy(from, &v.join(to), mode).is_ok());
        log!(
            "{} {what} in /var",
            if ok { "kept" } else { "could not keep" }
        );
    };

    // From the loader: Linux cannot read /data.
    if Path::new(BT_SYNC).exists() {
        keep(
            "the Bluetooth pairings",
            Path::new(BT_SYNC),
            "lib/ps5-bootc/ps5-bt-sync.json",
            0o600,
        );
        let _ = fs::remove_file(BT_SYNC);
    }

    // amdgpu loads it from the initramfs; /var keeps a copy for warm reboots.
    if is_pro() {
        let fw = Path::new("/lib/firmware/amdgpu");
        let kept = var
            .as_ref()
            .map(|v| v.join("lib/ps5-bootc/firmware/amdgpu"));
        let src = if has_viola(fw, None) {
            if let Some(k) = kept.as_ref().filter(|k| !has_viola(k, Some(fw))) {
                let ok = remount_rw()
                    && VIOLA.iter().all(|n| {
                        copy(
                            &fw.join(format!("viola_{n}.bin")),
                            &k.join(format!("viola_{n}.bin")),
                            0o644,
                        )
                        .is_ok()
                    });
                log!(
                    "{} the Viola GPU firmware in /var",
                    if ok { "kept" } else { "could not keep" }
                );
            }
            Some(fw.to_path_buf())
        } else {
            kept.filter(|k| has_viola(k, None))
        };
        match src {
            Some(fw) => match viola_initrd(&fw, &initrd, Path::new("/initrd.img")) {
                Ok(()) => {
                    initrd = "/initrd.img".into();
                    log!("passing the Viola GPU firmware to amdgpu");
                }
                Err(e) => log!("could not pass the Viola GPU firmware to amdgpu: {e}"),
            },
            None => {
                log!("PS5 Pro without the Viola GPU firmware; amdgpu uses the Cyan Skillfish one")
            }
        }
    }

    let iw = Path::new("/lib/firmware").join(IW620);
    let iw_to = format!("lib/ps5-bootc/firmware/{IW620}");
    if iw.metadata().is_ok_and(|m| m.len() > 0)
        && var.as_ref().is_some_and(|v| !same(&iw, &v.join(&iw_to)))
    {
        keep("the Wi-Fi firmware", &iw, &iw_to, 0o644);
    }

    // After amdgpu ran here, the next kernel's console gets no picture; after a
    // stage-1 without it (as on reboots), it does. So through the deployment's.
    if Path::new("/sys/module/amdgpu").exists()
        && let Some(stage1) = deployment_stage1(&options)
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
        let err = kexec(&kernel, &stage1, &args.join(" ")).unwrap_err();
        log!("kexec into {} failed: {err}", stage1.display());
    }
    log!("booting {}", title(conf, e));
    if !extra.is_empty() {
        log!("extra kernel arguments: {}", extra.join(" "));
    }
    let err = kexec(&kernel, &initrd, &options.join(" ")).unwrap_err();
    fail(format!("kexec failed for {}: {err}", conf.display()))
}
