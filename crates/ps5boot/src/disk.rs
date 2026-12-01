//! Roots and the FAT with the boot files: finding and mounting them.
use crate::{MNT, bls};
use ps5_bt as bt;
use ps5_common::entries;
use ps5_common::probe::{Fs, probe};
use ps5_common::root::{Disks, Part, Sysfs};
use std::ffi::CString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FAT: &str = "/fat";

/// A file system with BLS entries on it.
pub fn bootable(dev: &Path) -> bool {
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

pub fn find(spec: &str) -> Option<PathBuf> {
    Sysfs.find(spec, &bootable)
}

pub fn mount(dev: &Path, flags: libc::c_ulong) -> io::Result<()> {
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

pub fn remount_rw() -> bool {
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

pub struct Root {
    pub dev: PathBuf,
    /// How ps5boot.root= names it.
    pub spec: String,
    pub name: String,
    /// Id and title, in ps5boot.entry= order.
    pub entries: Vec<(String, String)>,
}

/// How ps5boot.root= and ps5boot.efi= name a file system.
fn spec(dev: &Path, part: Option<&Part>, f: &Fs) -> String {
    match part.filter(|p| !p.entry.uuid.is_empty()) {
        Some(p) => format!("PARTUUID={}", p.entry.uuid),
        None if !f.uuid.is_empty() => format!("UUID={}", f.uuid),
        None => dev.display().to_string(),
    }
}

/// Every root with BLS entries, and the Bluetooth link keys in their /var.
pub fn scan() -> (Vec<Root>, Vec<bt::Key>) {
    let parts = Sysfs.partitions();
    let (mut roots, mut keys) = (vec![], vec![]);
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
            let entries = bls::entries(&dir)
                .iter()
                .map(|(c, e)| (bls::entry_id(c, e), bls::title(c, e)))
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

/// Every root's BLS entries into ps5boot-entries.txt on the FAT.
/// Returns how ps5boot.efi= names the FAT, for Linux to mount it on /boot/efi.
pub fn write_entries(roots: &[Root]) -> Option<String> {
    let (fat, efi) = mount_fat()?;
    let list: Vec<_> = roots
        .iter()
        .flat_map(|r| {
            r.entries.iter().map(|(id, title)| entries::Entry {
                root: r.spec.clone(),
                name: r.name.clone(),
                id: id.clone(),
                title: title.clone(),
            })
        })
        .collect();
    let out = entries::format(&list);
    let path = fat.join(entries::FILE);
    if fs::read_to_string(&path).ok().as_deref() != Some(out.as_str()) {
        let ok = remount_rw_at(c"/fat") && fs::write(&path, &out).is_ok();
        log!(
            "{} the boot entries in {}",
            if ok { "wrote" } else { "could not write" },
            entries::FILE
        );
    }
    unsafe {
        libc::sync();
        libc::umount(c"/fat".as_ptr());
    }
    Some(efi)
}
