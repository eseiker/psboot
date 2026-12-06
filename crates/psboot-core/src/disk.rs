//! Roots: finding, mounting and listing them.
use crate::{MNT, MNT_C, bls, icon, log, text};
use psboot_blk::gpt;
use psboot_blk::probe::{Fs, probe};
use psboot_blk::root::{Disks, Part, Sysfs};
use std::collections::HashMap;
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
    let ok = bls::found_in(Path::new(MNT));
    umount(MNT_C);
    ok
}

/// The root spec names; when its entries are not on it, the XBOOTLDR or ESP
/// on its disk that has them, where the Boot Loader Specification puts them.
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
/// entries from an ESP need it as root=.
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
    mount_with(dev, MNT_C, flags, None, kind(dev))
}

pub fn mount_at(dev: &Path, at: &str, flags: libc::c_ulong) -> io::Result<()> {
    mount_with(dev, &c(at)?, flags, None, kind(dev))
}

/// The file system on `dev`, as mount(2) names it.
fn kind(dev: &Path) -> Option<&'static str> {
    probe(dev).map(|f| f.kind)
}

/// Read-only on /mnt without replaying a journal or log: looking at every
/// file system must not write to them (a system that hibernated, say). The
/// one that boots is mounted again with mount().
pub fn peek(dev: &Path) -> io::Result<()> {
    peek_as(dev, MNT_C, false, kind(dev))
}

/// `top`: btrfs' top level, whatever its default subvolume.
pub fn peek_at(dev: &Path, at: &str, top: bool) -> io::Result<()> {
    peek_as(dev, &c(at)?, top, kind(dev))
}

/// [`peek_at`] of a device that is probed already: `kind` is its file system.
pub(crate) fn peek_as(dev: &Path, at: &CStr, top: bool, kind: Option<&'static str>) -> io::Result<()> {
    let keep = match kind {
        Some("ext4") => Some("noload"),
        Some("xfs") => Some("norecovery"),
        Some("btrfs") if top => Some("rescue=nologreplay,subvolid=5"),
        Some("btrfs") => Some("rescue=nologreplay"),
        _ => None,
    };
    mount_with(dev, at, libc::MS_RDONLY, keep, kind).or_else(|e| {
        if let Some(k) = keep {
            log!("{}: no {k} ({e}); mounting it read-only as it is", dev.display());
        }
        mount_with(dev, at, libc::MS_RDONLY, top.then_some("subvolid=5").filter(|_| kind == Some("btrfs")), kind)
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
        return mapped(n);
    }
    if let Some((vg, lv)) = spec.strip_prefix("/dev/").and_then(|r| r.split_once('/'))
        && let Some(d) = mapped(&format!("{}-{}", vg.replace('-', "--"), lv.replace('-', "--")))
    {
        return Some(d);
    }
    Sysfs.find(spec, &|_| true)
}

/// The node of the device mapper device `name`, when there is one.
pub fn mapped(name: &str) -> Option<PathBuf> {
    fs::read_dir("/sys/block").ok()?.flatten().find_map(|e| {
        let n = fs::read_to_string(e.path().join("dm/name")).ok()?;
        (n.trim() == name).then(|| PathBuf::from("/dev").join(e.file_name()))
    })
}

/// Where another root is mounted to look at it.
const OTHER: &CStr = c"/tmp/psboot-root";

/// The looks read from other roots in one scan: by device, subvolume, tree and the UKI's os-release.
type Looks = HashMap<(PathBuf, Option<String>, Option<String>, Option<String>), icon::Look>;

/// How the entry looks: from its own tree when that has an os-release, else
/// from the root= it names (a root apart from /boot, in a subvolume, on LVM,
/// in an opened LUKS volume), mounted read-only for it.
fn look(e: &bls::Entry, dev: &Path, seen: &mut Looks) -> icon::Look {
    let opts = bls::options(e);
    let (tree, uki) = (bls::tree(&opts), e.osrel.as_deref());
    let arg = |k: &str| opts.iter().find_map(|a| a.strip_prefix(k));
    let other = (!icon::has_release(&tree)).then(|| arg("root=").and_then(node)).flatten().filter(|d| d != dev);
    let Some(d) = other else { return icon::look(&tree, uki) };
    let subvol = arg("rootflags=").and_then(|f| f.split(',').find_map(|o| o.strip_prefix("subvol=")));
    // A root's entries mostly name the one tree: it is mounted and read once.
    let rel = bls::tree_of(&opts);
    let key = (d.clone(), subvol.map(String::from), rel.clone(), uki.map(String::from));
    if let Some(l) = seen.get(&key) {
        return l.clone();
    }
    fs::create_dir_all(text(OTHER)).ok();
    if peek_as(&d, OTHER, subvol.is_some(), kind(&d)).is_err() {
        return icon::look(&tree, uki);
    }
    let mut t = Path::new(text(OTHER)).join(subvol.unwrap_or_default().trim_start_matches('/'));
    if let Some(r) = rel {
        t.push(r.trim_start_matches('/'));
    }
    let l = icon::look(&t, uki);
    umount(OTHER);
    seen.insert(key, l.clone());
    l
}

/// On every file system of a disk: nothing on it is run, and its device nodes are not psboot's.
const KEPT: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;

/// mount(2).
pub(crate) fn sys_mount(
    src: Option<&CStr>,
    at: &CStr,
    kind: Option<&CStr>,
    flags: libc::c_ulong,
    data: Option<&CStr>,
) -> io::Result<()> {
    let p = |s: Option<&CStr>| s.map_or(std::ptr::null(), CStr::as_ptr);
    let r = unsafe { libc::mount(p(src), at.as_ptr(), p(kind), flags, p(data).cast()) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// An entry's options are a disk's text: a NUL in them is an error, not psboot's end.
fn c(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(io::Error::other)
}

/// `kind`: the file system [`probe`] found on `dev`. On btrfs, unless `data` names a subvolume, the one
/// [`boot_subvol`] finds.
fn mount_with(dev: &Path, at: &CStr, flags: libc::c_ulong, data: Option<&str>, kind: Option<&str>) -> io::Result<()> {
    let sub = (kind == Some("btrfs") && !dev.is_dir() && !data.is_some_and(|d| d.contains("subvol")))
        .then(|| boot_subvol(dev))
        .flatten()
        .map(|s| format!("subvol={s}"));
    let data = match (data, sub) {
        (Some(d), Some(s)) => Some(format!("{d},{s}")),
        (d, s) => s.or(d.map(String::from)),
    };
    mount_raw(dev, at, flags, data.as_deref(), kind)
}

/// Where [`boot_subvol`] looks.
const TOP: &CStr = c"/tmp/psboot-top";

/// The btrfs subvolume on `dev` that has the entries when its default one has none: the first below the
/// top level that does (Fedora's root, Ubuntu's @), found once.
fn boot_subvol(dev: &Path) -> Option<String> {
    static SEEN: Mutex<Vec<(PathBuf, Option<String>)>> = Mutex::new(Vec::new());
    if let Some((_, s)) = SEEN.lock().unwrap().iter().find(|(d, _)| d == dev) {
        return s.clone();
    }
    let at = Path::new(text(TOP));
    let peek = |data: &str| {
        fs::create_dir_all(at).is_ok()
            && (mount_raw(dev, TOP, libc::MS_RDONLY, Some(&format!("rescue=nologreplay,{data}")), Some("btrfs"))
                .is_ok()
                || mount_raw(dev, TOP, libc::MS_RDONLY, Some(data).filter(|d| !d.is_empty()), Some("btrfs")).is_ok())
    };
    let mut found = None;
    if peek("") {
        let default = bls::found_in(at);
        umount(TOP);
        if !default && peek("subvolid=5") {
            found = subvol_with_entries(at);
            umount(TOP);
        }
    }
    if let Some(s) = &found {
        log!("{}: entries in the btrfs subvolume {s}", dev.display());
    }
    SEEN.lock().unwrap().push((dev.into(), found.clone()));
    found
}

/// The first subvolume right below `top` with entries, by name.
fn subvol_with_entries(top: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    // A subvolume's own directory is inode 256 (BTRFS_FIRST_FREE_OBJECTID).
    let mut subs: Vec<_> = fs::read_dir(top)
        .ok()?
        .flatten()
        .filter(|e| fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir() && m.ino() == 256))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.contains(','))
        .collect();
    subs.sort();
    subs.into_iter().find(|n| bls::found_in(&top.join(n)))
}

fn mount_raw(dev: &Path, at: &CStr, flags: libc::c_ulong, data: Option<&str>, kind: Option<&str>) -> io::Result<()> {
    let node = c(dev.to_str().ok_or_else(|| io::Error::other("a name that is not text"))?)?;
    if dev.is_dir() {
        return sys_mount(Some(&node), at, None, libc::MS_BIND, None);
    }
    // Linux's NTFS is ntfs3.
    let kind = if kind == Some("ntfs") { "ntfs3" } else { kind.unwrap_or("ext4") };
    let (kind, data) = (c(kind)?, data.map(c).transpose()?);
    sys_mount(Some(&node), at, Some(&kind), flags | KEPT, data.as_deref())
}

/// `file` as a read-only block device, /dev/loopN, that goes once nothing has it open or mounted: to keep until
/// mounted.
pub fn loop_device(file: &Path) -> io::Result<(PathBuf, fs::File)> {
    use std::os::fd::AsRawFd;
    const SET_FD: libc::Ioctl = 0x4c00;
    const SET_STATUS64: libc::Ioctl = 0x4c04;
    const GET_FREE: libc::Ioctl = 0x4c82;
    if !Path::new("/dev/loop-control").exists() {
        crate::modules::modprobe(&["loop"]);
    }
    let ctl = fs::File::open("/dev/loop-control")?;
    let n = unsafe { libc::ioctl(ctl.as_raw_fd(), GET_FREE) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let dev = PathBuf::from(format!("/dev/loop{n}"));
    // devtmpfs makes its node.
    let mut l = fs::File::open(&dev);
    for _ in 0..50 {
        if l.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        l = fs::File::open(&dev);
    }
    let (l, f) = (l?, fs::File::open(file)?);
    if unsafe { libc::ioctl(l.as_raw_fd(), SET_FD, f.as_raw_fd()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // struct loop_info64, its lo_flags LO_FLAGS_AUTOCLEAR.
    let mut info = [0u8; 232];
    info[52..56].copy_from_slice(&4u32.to_ne_bytes());
    unsafe { libc::ioctl(l.as_raw_fd(), SET_STATUS64, info.as_ptr()) };
    Ok((dev, l))
}

pub fn umount(at: &CStr) {
    unsafe { libc::umount(at.as_ptr()) };
}

pub fn remount_rw_at(at: &CStr) -> bool {
    sys_mount(None, at, None, libc::MS_REMOUNT | KEPT, None).is_ok()
}

/// Back to read-only, what was written on its disk.
pub fn remount_ro_at(at: &CStr) -> bool {
    sys_mount(None, at, None, libc::MS_REMOUNT | libc::MS_RDONLY | KEPT, None).is_ok()
}

pub struct Root {
    pub dev: PathBuf,
    /// How psboot.root= names it.
    pub spec: String,
    pub name: String,
    /// In psboot.entry= order.
    pub entries: Vec<Entry>,
}

pub struct Entry {
    pub id: String,
    /// systemd-boot's name for it ([`bls::loader_id`]).
    pub name: String,
    pub title: String,
    pub look: icon::Look,
}

/// How psboot.root= names a file system: PARTUUID=, else UUID=, else its node.
pub fn spec(dev: &Path, part: Option<&Part>, f: &Fs) -> String {
    match part.filter(|p| !p.entry.uuid.is_empty()) {
        Some(p) => format!("PARTUUID={}", p.entry.uuid),
        None if !f.uuid.is_empty() => format!("UUID={}", f.uuid),
        None => dev.display().to_string(),
    }
}

/// A directory with BLS entries (fetched from the network, say) as a root, each entry looking like `look`.
pub fn dir_root(dir: &Path, name: &str, look: &icon::Look) -> Option<Root> {
    // An entry without a title is named by its file, as it is when the directory is on /mnt to boot it.
    let file = |c: &Path| Path::new(MNT).join(c.strip_prefix(dir).unwrap_or(c));
    let entries: Vec<Entry> = bls::entries_in(dir)
        .iter()
        .map(|(c, e)| Entry {
            id: bls::entry_id_in(dir, c, e),
            name: bls::loader_id(c, e),
            title: bls::title(&file(c), e),
            look: look.clone(),
        })
        .collect();
    let spec = dir.display().to_string();
    (!entries.is_empty()).then(|| Root { dev: dir.into(), spec, name: name.into(), entries })
}

/// Every root with BLS entries; `each` sees every file system, mounted on /mnt.
pub fn scan(each: &mut dyn FnMut(&Path, &Path)) -> Vec<Root> {
    let parts = Sysfs.partitions();
    let (mut roots, mut looks) = (vec![], Looks::new());
    crate::home::find();
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev) else { continue };
        if peek_as(&dev, MNT_C, false, Some(f.kind)).is_err() {
            continue;
        }
        each(&dev, Path::new(MNT));
        crate::config::found(&dev, Path::new(MNT), &crate::home::on(&dev, Path::new(MNT)));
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
                    name: bls::loader_id(c, e),
                    title: bls::title(c, e),
                    look: look(e, &dev, &mut looks),
                })
                .collect();
            roots.push(Root { dev: dev.clone(), spec, name, entries });
        }
        umount(MNT_C);
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_as_a_root() {
        let d = std::env::temp_dir().join(format!("psboot-dir-root-{}", std::process::id()));
        fs::create_dir_all(d.join("loader/entries")).unwrap();
        fs::write(d.join("loader/entries/t.conf"), "title T\nlinux /k\n").unwrap();
        fs::write(d.join("loader/entries/n.conf"), "linux /k\n").unwrap();
        let look = icon::Look::system("network", "Network", 0);
        let r = dir_root(&d, "Network", &look).unwrap();
        let got: Vec<_> = r.entries.iter().map(|e| (e.id.as_str(), e.title.as_str())).collect();
        assert_eq!(got, [("t", "T"), ("n", "/mnt/loader/entries/n.conf")]);
        assert_eq!((r.dev.as_path(), r.spec, r.name.as_str()), (d.as_path(), d.display().to_string(), "Network"));
        assert!(dir_root(&d.join("loader"), "Network", &look).is_none());
        fs::remove_dir_all(d).unwrap();
    }
}
