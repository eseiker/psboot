//! Roots: finding, mounting and listing them.
use crate::{MNT, addon, bls, dm, icon, log, modules};
use boot_loader_spec::BLSEntry;
use psboot_blk::gpt;
use psboot_blk::probe::{Fs, probe};
use psboot_blk::root::{Disks, Part, Sysfs};
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A file system with BLS entries on it.
pub fn bootable(dev: &Path) -> bool {
    fs::create_dir_all(MNT).ok();
    if peek(dev).is_err() {
        return false;
    }
    let ok = bls::found();
    umount(c"/mnt");
    ok
}

/// The root spec names; when its entries are not on it (bootc's composefs
/// backend), the XBOOTLDR or ESP on its disk that has them.
pub fn find(spec: &str) -> Option<PathBuf> {
    let dev = Sysfs.find(spec, &bootable)?;
    if bootable(&dev) {
        return Some(dev);
    }
    Sysfs.colocated(&dev, &bootable).or(Some(dev))
}

/// The first root by its partition type: /boot on its own, ESP, root, Linux data.
pub fn by_type() -> Option<PathBuf> {
    Sysfs.by_type(&bootable)
}

/// The root systemd-gpt-auto-generator would mount: the first root
/// partition of this architecture on the disk `dev` is on. It goes by the
/// loader's EFI variable naming that disk, which a kexec cannot pass, so
/// entries from an ESP (bootc's composefs backend) need it as root=.
pub fn gpt_auto_root(dev: &Path) -> Option<String> {
    Sysfs.disks().into_iter().find_map(|(disk, sector)| {
        let table = gpt::table(&disk, sector);
        table
            .iter()
            .any(|e| Sysfs.partition(&disk, e.n).as_deref() == Some(dev))
            .then(|| table.iter().find(|e| e.kind == gpt::ROOT).map(|e| format!("root=PARTUUID={}", e.uuid)))?
    })
}

pub fn mount(dev: &Path, flags: libc::c_ulong) -> io::Result<()> {
    mount_at(dev, MNT, flags)
}

pub fn mount_at(dev: &Path, at: &str, flags: libc::c_ulong) -> io::Result<()> {
    mount_with(dev, at, flags, None)
}

/// Read-only on /mnt without replaying a journal or log: looking at every
/// file system must not write to them (a system that hibernated, say). The
/// one that boots is mounted again with mount().
pub fn peek(dev: &Path) -> io::Result<()> {
    peek_at(dev, MNT, false)
}

/// `top`: btrfs' top level, whatever its default subvolume.
pub fn peek_at(dev: &Path, at: &str, top: bool) -> io::Result<()> {
    let keep = match probe(dev).map(|f| f.kind) {
        Some("ext4") => Some("noload"),
        Some("xfs") => Some("norecovery"),
        Some("btrfs") if top => Some("rescue=nologreplay,subvolid=5"),
        Some("btrfs") => Some("rescue=nologreplay"),
        _ => None,
    };
    mount_with(dev, at, libc::MS_RDONLY, keep).or_else(|e| {
        if let Some(k) = keep {
            log!("{}: no {k} ({e}); mounting it read-only as it is", dev.display());
        }
        mount_at(dev, at, libc::MS_RDONLY)
    })
}

/// A root= value's node: LABEL=, UUID=, PARTUUID=, /dev/disk/by-*,
/// /dev/mapper/<name>, /dev/<vg>/<lv>.
pub fn node(spec: &str) -> Option<PathBuf> {
    let by =
        [("/dev/disk/by-label/", "LABEL="), ("/dev/disk/by-uuid/", "UUID="), ("/dev/disk/by-partuuid/", "PARTUUID=")];
    if let Some(s) = by.iter().find_map(|(dir, key)| spec.strip_prefix(dir).map(|v| format!("{key}{v}"))) {
        return Sysfs.find(&s, &|_| true);
    }
    if let Some(n) = spec.strip_prefix("/dev/mapper/") {
        return dm::find(n);
    }
    #[cfg(feature = "lvm")]
    if let Some((vg, lv)) = spec.strip_prefix("/dev/").and_then(|r| r.split_once('/'))
        && let Some(d) = dm::find(&crate::lvm::dm_name(vg, lv))
    {
        return Some(d);
    }
    Sysfs.find(spec, &|_| true)
}

/// Where another root is mounted to look at it.
const OTHER: &str = "/tmp/psboot-root";

/// How the entry looks: from its own tree when that has an os-release, else
/// from the root= it names (a root apart from /boot, in a subvolume, on LVM,
/// in an opened LUKS volume), mounted read-only for it.
fn look(e: &BLSEntry, dev: &Path) -> icon::Look {
    let opts = bls::options(e);
    let (tree, uki) = (bls::deployment(&opts), bls::uki_osrel(e));
    let arg = |k: &str| opts.iter().find_map(|a| a.strip_prefix(k));
    let other = (!icon::has_release(&tree)).then(|| arg("root=").and_then(node)).flatten().filter(|d| d != dev);
    let Some(d) = other else { return icon::look(&tree, uki.as_deref()) };
    let subvol = arg("rootflags=").and_then(|f| f.split(',').find_map(|o| o.strip_prefix("subvol=")));
    fs::create_dir_all(OTHER).ok();
    if peek_at(&d, OTHER, subvol.is_some()).is_err() {
        return icon::look(&tree, uki.as_deref());
    }
    let mut t = Path::new(OTHER).join(subvol.unwrap_or_default().trim_start_matches('/'));
    if let Some(o) = arg("ostree=") {
        t.push(o.trim_start_matches('/'));
    }
    let l = icon::look(&t, uki.as_deref());
    umount(c"/tmp/psboot-root");
    l
}

fn mount_with(dev: &Path, at: &str, flags: libc::c_ulong, data: Option<&str>) -> io::Result<()> {
    let c = |s: &str| CString::new(s).unwrap();
    if dev.is_dir() {
        let (dev, at) = (c(dev.to_str().unwrap_or_default()), c(at));
        let r = unsafe { libc::mount(dev.as_ptr(), at.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) };
        return if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
    }
    let fstype = probe(dev).map_or("ext4", |f| f.kind);
    let (dev, data) = (c(dev.to_str().unwrap_or_default()), data.map(c));
    let data = data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast());
    let r = unsafe { libc::mount(dev.as_ptr(), c(at).as_ptr(), c(fstype).as_ptr(), flags, data) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub fn umount(at: &CStr) {
    unsafe { libc::umount(at.as_ptr()) };
}

/// File systems with a psboot/ directory (addons, themes, Wi-Fi networks), found by [`scan`]: where psboot keeps
/// what it learns, and only there.
static OWN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Mounts the first of them writable on /run/psboot-keep, for `edit` to change its psboot/ directory.
pub fn keep(edit: &mut dyn FnMut(&Path) -> io::Result<()>) -> io::Result<()> {
    let own = OWN.lock().unwrap().first().cloned();
    let dev = own.ok_or_else(|| io::Error::other("no file system has a psboot directory"))?;
    fs::create_dir_all("/run/psboot-keep")?;
    mount_at(&dev, "/run/psboot-keep", 0)?;
    let r = edit(Path::new("/run/psboot-keep/psboot"));
    unsafe { libc::sync() };
    umount(c"/run/psboot-keep");
    r
}

pub fn remount_rw() -> bool {
    remount_rw_at(c"/mnt")
}

pub fn remount_rw_at(at: &CStr) -> bool {
    let r = unsafe { libc::mount(std::ptr::null(), at.as_ptr(), std::ptr::null(), libc::MS_REMOUNT, std::ptr::null()) };
    r == 0
}

pub struct Root {
    pub dev: PathBuf,
    /// How <name>.root= names it.
    pub spec: String,
    pub name: String,
    /// In <name>.entry= order.
    pub entries: Vec<Entry>,
}

pub struct Entry {
    pub id: String,
    pub title: String,
    pub look: icon::Look,
}

/// How <name>.root= names a file system: PARTUUID=, else UUID=, else its node.
pub fn spec(dev: &Path, part: Option<&Part>, f: &Fs) -> String {
    match part.filter(|p| !p.entry.uuid.is_empty()) {
        Some(p) => format!("PARTUUID={}", p.entry.uuid),
        None if !f.uuid.is_empty() => format!("UUID={}", f.uuid),
        None => dev.display().to_string(),
    }
}

/// A directory with BLS entries (fetched from the network, say) as a root, each entry looking like `look`.
pub fn dir_root(dir: &Path, name: &str, look: &icon::Look) -> Option<Root> {
    fs::create_dir_all(MNT).ok();
    mount(dir, 0).ok()?;
    let entries: Vec<Entry> = bls::entries()
        .iter()
        .map(|(c, e)| Entry { id: bls::entry_id(c, e), title: bls::title(c, e), look: look.clone() })
        .collect();
    umount(c"/mnt");
    let spec = dir.display().to_string();
    (!entries.is_empty()).then(|| Root { dev: dir.into(), spec, name: name.into(), entries })
}

/// Every root with BLS entries; `each` sees each one mounted on /mnt.
/// Addons on any file system are unpacked on the way.
pub fn scan(each: &mut dyn FnMut(&Path)) -> Vec<Root> {
    let parts = Sysfs.partitions();
    let mut roots = vec![];
    let mut addons = false;
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev) else { continue };
        if peek(&dev).is_err() {
            continue;
        }
        addons |= !addon::load(Path::new(MNT)).is_empty();
        if Path::new(MNT).join("psboot").is_dir() {
            OWN.lock().unwrap().push(dev.clone());
        }
        let list = bls::entries();
        if !list.is_empty() {
            let part = parts.iter().find(|p| p.dev == dev);
            let spec = spec(&dev, part, &f);
            let name = [f.label.as_str(), part.map_or("", |p| p.entry.name.as_str())]
                .into_iter()
                .find(|n| !n.is_empty())
                .map_or_else(|| dev.display().to_string(), String::from);
            let entries = list
                .iter()
                .map(|(c, e)| Entry { id: bls::entry_id(c, e), title: bls::title(c, e), look: look(e, &dev) })
                .collect();
            roots.push(Root { dev: dev.clone(), spec, name, entries });
            each(Path::new(MNT));
        }
        umount(c"/mnt");
    }
    if addons {
        // Drivers from addons (Wi-Fi's) ask for their firmware as they load.
        crate::firmware::from(&roots.iter().map(|r| r.dev.clone()).collect::<Vec<_>>());
        modules::coldplug();
    }
    roots
}
