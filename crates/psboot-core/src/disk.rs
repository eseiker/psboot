//! Roots: finding, mounting and listing them.
use crate::{MNT, bls, icon, log};
use boot_loader_spec::BLSEntry;
use psboot_blk::gpt;
use psboot_blk::probe::{Fs, probe};
use psboot_blk::root::{Disks, Part, Sysfs};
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

/// On every file system of a disk: nothing on it is run, and its device nodes are not psboot's.
const KEPT: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;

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
    let r = unsafe { libc::mount(dev.as_ptr(), c(at).as_ptr(), c(fstype).as_ptr(), flags | KEPT, data) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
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
    let r = unsafe {
        libc::mount(std::ptr::null(), at.as_ptr(), std::ptr::null(), libc::MS_REMOUNT | KEPT, std::ptr::null())
    };
    r == 0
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

/// Every root with BLS entries; `each` sees every file system, mounted on /mnt.
pub fn scan(each: &mut dyn FnMut(&Path, &Path)) -> Vec<Root> {
    let parts = Sysfs.partitions();
    let mut roots = vec![];
    crate::home::find();
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev) else { continue };
        if peek(&dev).is_err() {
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
                .map(|(c, e)| Entry { id: bls::entry_id(c, e), title: bls::title(c, e), look: look(e, &dev) })
                .collect();
            roots.push(Root { dev: dev.clone(), spec, name, entries });
        }
        umount(c"/mnt");
    }
    roots
}
