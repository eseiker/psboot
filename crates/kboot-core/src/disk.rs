//! Roots: finding, mounting and listing them.
use crate::{MNT, bls};
use ps5_common::probe::{Fs, probe};
use ps5_common::root::{Disks, Part, Sysfs};
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// A file system with BLS entries on it.
pub fn bootable(dev: &Path) -> bool {
    fs::create_dir_all(MNT).ok();
    if mount(dev, libc::MS_RDONLY).is_err() {
        return false;
    }
    let ok = bls::entries_dir().is_some();
    umount(c"/mnt");
    ok
}

pub fn find(spec: &str) -> Option<PathBuf> {
    Sysfs.find(spec, &bootable)
}

/// The first root by its partition type: /boot on its own, ESP, root, Linux data.
pub fn by_type() -> Option<PathBuf> {
    Sysfs.by_type(&bootable)
}

pub fn mount(dev: &Path, flags: libc::c_ulong) -> io::Result<()> {
    mount_at(dev, MNT, flags)
}

pub fn mount_at(dev: &Path, at: &str, flags: libc::c_ulong) -> io::Result<()> {
    let fstype = probe(dev).map_or("ext4", |f| f.kind);
    let c = |s: &str| CString::new(s).unwrap();
    let dev = c(dev.to_str().unwrap_or_default());
    let r = unsafe { libc::mount(dev.as_ptr(), c(at).as_ptr(), c(fstype).as_ptr(), flags, std::ptr::null()) };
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
    /// Id and title, in <name>.entry= order.
    pub entries: Vec<(String, String)>,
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
        if mount(&dev, libc::MS_RDONLY).is_err() {
            continue;
        }
        if let Some(dir) = bls::entries_dir() {
            let part = parts.iter().find(|p| p.dev == dev);
            let spec = spec(&dev, part, &f);
            let name = [f.label.as_str(), part.map_or("", |p| p.entry.name.as_str())]
                .into_iter()
                .find(|n| !n.is_empty())
                .map_or_else(|| dev.display().to_string(), String::from);
            let entries = bls::entries(&dir).iter().map(|(c, e)| (bls::entry_id(c, e), bls::title(c, e))).collect();
            roots.push(Root { dev: dev.clone(), spec, name, entries });
            each(Path::new(MNT));
        }
        umount(c"/mnt");
    }
    roots
}
