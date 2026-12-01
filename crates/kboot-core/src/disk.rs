//! Roots: finding, mounting and listing them.
use crate::{MNT, bls, icon, log};
use ps5_bootc_common::gpt;
use ps5_bootc_common::probe::{Fs, probe};
use ps5_bootc_common::root::{Disks, Part, Sysfs};
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
            .then(|| table.iter().find(|e| e.kind == gpt::ROOT_X86_64).map(|e| format!("root=PARTUUID={}", e.uuid)))?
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
    let keep = match probe(dev).map(|f| f.kind) {
        Some("ext4") => Some("noload"),
        Some("xfs") => Some("norecovery"),
        Some("btrfs") => Some("rescue=nologreplay"),
        _ => None,
    };
    mount_with(dev, MNT, libc::MS_RDONLY, keep).or_else(|e| {
        if let Some(k) = keep {
            log!("{}: no {k} ({e}); mounting it read-only as it is", dev.display());
        }
        mount(dev, libc::MS_RDONLY)
    })
}

fn mount_with(dev: &Path, at: &str, flags: libc::c_ulong, data: Option<&str>) -> io::Result<()> {
    let fstype = probe(dev).map_or("ext4", |f| f.kind);
    let c = |s: &str| CString::new(s).unwrap();
    let (dev, data) = (c(dev.to_str().unwrap_or_default()), data.map(c));
    let data = data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast());
    let r = unsafe { libc::mount(dev.as_ptr(), c(at).as_ptr(), c(fstype).as_ptr(), flags, data) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub fn umount(at: &CStr) {
    unsafe { libc::umount(at.as_ptr()) };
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

/// Every root with BLS entries; `each` sees each one mounted on /mnt.
pub fn scan(each: &mut dyn FnMut(&Path)) -> Vec<Root> {
    let parts = Sysfs.partitions();
    let mut roots = vec![];
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev) else { continue };
        if peek(&dev).is_err() {
            continue;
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
                .map(|(c, e)| Entry {
                    id: bls::entry_id(c, e),
                    title: bls::title(c, e),
                    look: icon::look(&bls::deployment(&bls::options(e)), bls::uki_osrel(e).as_deref()),
                })
                .collect();
            roots.push(Root { dev: dev.clone(), spec, name, entries });
            each(Path::new(MNT));
        }
        umount(c"/mnt");
    }
    roots
}
