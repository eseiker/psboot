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
use std::sync::{Mutex, OnceLock};

/// What a root's `dev` names.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// A block device with a file system: mounted, and what counts a boot or keeps a seed is written there.
    Disk,
    /// A directory with entries (fetched from a network, a plugin's): bound, never written.
    Dir,
    /// Nothing that is there: a root a plugin named and has not brought.
    Absent,
}

impl Kind {
    pub fn of(dev: &Path) -> Kind {
        match fs::metadata(dev) {
            Ok(m) if m.is_dir() => Kind::Dir,
            Ok(_) => Kind::Disk,
            Err(_) => Kind::Absent,
        }
    }
}

/// A file system with BLS entries on it.
pub fn bootable(dev: &Path) -> bool {
    fs::create_dir_all(MNT).ok();
    if peek(dev).is_err() {
        return false;
    }
    let ok = bls::mounted().found();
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

/// [`by_type`] among the file systems that boot without entries ([`bls::Root::unlisted`]).
pub fn by_type_unlisted() -> Option<PathBuf> {
    Sysfs.by_type(&|dev| {
        let ok = peek(dev).is_ok() && !bls::mounted().entries().is_empty();
        umount(MNT_C);
        ok
    })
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

/// On /mnt; read-only, a journal or log is replayed, unless the system [`hibernated`].
pub fn mount(dev: &Path, flags: libc::c_ulong) -> io::Result<()> {
    mount_as(dev, MNT_C, flags, kind(dev))
}

pub fn mount_at(dev: &Path, at: &str, flags: libc::c_ulong) -> io::Result<()> {
    mount_as(dev, &c(at)?, flags, kind(dev))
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

/// The directory of its file system mounted on `at`: `/`, or a btrfs subvolume's path from the top level. None
/// when mountinfo has it escaped (a space, say).
pub fn fs_root(at: &Path) -> Option<String> {
    fs_root_in(&fs::read_to_string("/proc/self/mountinfo").ok()?, at)
}

/// The btrfs subvolume mounted on `at`, as its path from the top level; none for the top level itself, and for
/// any other file system.
pub fn subvolume(at: &Path) -> Option<String> {
    subvolume_in(&fs::read_to_string("/proc/self/mountinfo").ok()?, at)
}

/// A medium written once, an installer's: no system's root.
const MEDIA: [&str; 1] = ["iso9660"];

/// The file system mounted on `at`, whole or as a btrfs subvolume: its UUID, and that subvolume ([`subvolume`]).
/// None for another file system's directory bound there, for one of [`MEDIA`], and for nothing mounted.
pub fn whole(at: &Path) -> Option<(String, Option<String>)> {
    let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let fs = probe(&device_in(&info, at)?).filter(|f| !MEDIA.contains(&f.kind))?;
    Some((fs.uuid, subvolume_in(&info, at)))
}

fn device_in(info: &str, at: &Path) -> Option<PathBuf> {
    let at = at.to_str()?;
    let line = info.lines().rfind(|l| l.split(' ').nth(4) == Some(at))?;
    let mut fs = line.split_once(" - ")?.1.split(' ');
    let (kind, dev) = (fs.next()?, fs.next()?);
    (line.split(' ').nth(3) == Some("/") || kind == BTRFS.name).then(|| dev.into())
}

fn subvolume_in(info: &str, at: &Path) -> Option<String> {
    let at = at.to_str()?;
    let line = info.lines().rfind(|l| l.split(' ').nth(4) == Some(at))?;
    let btrfs = line.split_once(" - ").is_some_and(|(_, fs)| fs.split(' ').next() == Some(BTRFS.name));
    let root = line.split(' ').nth(3).filter(|r| btrfs && *r != "/" && !r.contains('\\'))?;
    Some(root.to_string())
}

fn fs_root_in(info: &str, at: &Path) -> Option<String> {
    let at = at.to_str()?;
    let root = info.lines().filter_map(|l| l.split(' ').nth(3).zip(l.split(' ').nth(4))).rfind(|(_, m)| *m == at)?.0;
    (!root.contains('\\')).then(|| root.to_string())
}

/// The file system on `dev`, as [`probe`] names it.
fn kind(dev: &Path) -> Option<&'static str> {
    probe(dev).map(|f| f.kind)
}

/// How a file system [`probe`] names is mounted.
#[derive(Clone, Copy)]
struct FsKind {
    /// Its name for mount(2).
    name: &'static str,
    /// The option that keeps it from replaying a journal or log, which writes.
    no_replay: Option<&'static str>,
    /// Subvolumes, of which the one with the entries is mounted (btrfs).
    subvolumes: bool,
}

/// The file systems [`probe`] names that are mounted with more than their name.
const BTRFS: FsKind = FsKind { name: "btrfs", no_replay: Some("rescue=nologreplay"), subvolumes: true };

const FS_KINDS: [(&str, FsKind); 4] = [
    ("ext4", FsKind { name: "ext4", no_replay: Some("noload"), subvolumes: false }),
    ("xfs", FsKind { name: "xfs", no_replay: Some("norecovery"), subvolumes: false }),
    (BTRFS.name, BTRFS),
    ("ntfs", FsKind { name: "ntfs3", no_replay: None, subvolumes: false }),
];

/// What a directory is bound as: its kind does not count.
const BIND: FsKind = FsKind { name: "", no_replay: None, subvolumes: false };

impl FsKind {
    /// How `dev`, of the file system `probed`, is mounted: a directory is bound; a file system that [`probe`]
    /// does not know is not mounted.
    fn of(dev: &Path, probed: Option<&'static str>) -> io::Result<FsKind> {
        if Kind::of(dev) == Kind::Dir {
            return Ok(BIND);
        }
        let Some(name) = probed else {
            crate::debug!("{}: no file system psboot knows; not mounted", dev.display());
            return Err(io::Error::new(io::ErrorKind::Unsupported, "no file system psboot knows"));
        };
        let plain = FsKind { name, no_replay: None, subvolumes: false };
        Ok(FS_KINDS.iter().find(|(p, _)| *p == name).map_or(plain, |(_, k)| *k))
    }

    /// `top`: btrfs' top level; else the subvolume with the entries, when its default one has none.
    fn subvolume(self, dev: &Path, top: bool) -> Option<String> {
        if !self.subvolumes || Kind::of(dev) == Kind::Dir {
            return None;
        }
        if top { Some("subvolid=5".into()) } else { boot_subvol(dev).map(|s| format!("subvol={s}")) }
    }
}

fn mount_as(dev: &Path, at: &CStr, flags: libc::c_ulong, kind: Option<&'static str>) -> io::Result<()> {
    let fs = FsKind::of(dev, kind)?;
    let subvolume = fs.subvolume(dev, false);
    if fs.no_replay.is_some() && hibernated() {
        if flags & libc::MS_RDONLY == 0 {
            return Err(io::Error::new(io::ErrorKind::ReadOnlyFilesystem, HIBERNATED));
        }
        return peek_raw(dev, at, fs, subvolume.as_deref());
    }
    mount_raw(dev, at, flags, fs, subvolume.as_deref())
}

const HIBERNATED: &str = "the system hibernated";

/// systemd's EFI variable naming where it hibernated to, a swap file too, until the system resumes.
const HIBERNATE_LOCATION: &str = "HibernateLocation-8cf2644b-4b0b-428f-9387-6d876050dc67";

/// Whether the system hibernated: as systemd's HibernateLocation says, or to a swap partition psboot sees. A swap
/// file without that variable, and swap in LUKS or LVM that is not open, are not seen. Its file systems, which it
/// resumes to as it left them, are then mounted without replaying a journal and not written but for FAT ones.
pub fn hibernated() -> bool {
    static TO: OnceLock<Option<PathBuf>> = OnceLock::new();
    let to = TO.get_or_init(|| {
        let var = crate::efivar::path(HIBERNATE_LOCATION);
        let var = crate::efivar::there().then_some(var).filter(|v| v.exists());
        let to = var.or_else(|| Sysfs.devices().into_iter().find(|d| psboot_blk::probe::hibernated(d)));
        if let Some(to) = &to {
            log!("the system hibernated ({}): its file systems are left as they are, but for FAT", to.display());
        }
        to
    });
    to.is_some()
}

/// [`peek_at`] of a device that is probed already: `kind` is its file system.
pub(crate) fn peek_as(dev: &Path, at: &CStr, top: bool, kind: Option<&'static str>) -> io::Result<()> {
    let fs = FsKind::of(dev, kind)?;
    peek_raw(dev, at, fs, fs.subvolume(dev, top).as_deref())
}

/// Read-only without replaying a journal or log, else read-only as it is.
fn peek_raw(dev: &Path, at: &CStr, fs: FsKind, data: Option<&str>) -> io::Result<()> {
    if Kind::of(dev) == Kind::Dir {
        return bind_ro(dev, at);
    }
    let Some(keep) = fs.no_replay else { return mount_raw(dev, at, libc::MS_RDONLY, fs, data) };
    let with = data.map_or_else(|| keep.to_string(), |d| format!("{keep},{d}"));
    mount_raw(dev, at, libc::MS_RDONLY, fs, Some(&with)).or_else(|e| {
        log!("{}: no {keep} ({e}); mounting it read-only as it is", dev.display());
        mount_raw(dev, at, libc::MS_RDONLY, fs, data)
    })
}

/// mount(2) of the device `dev`, or a bind mount of the directory.
fn mount_raw(dev: &Path, at: &CStr, flags: libc::c_ulong, fs: FsKind, data: Option<&str>) -> io::Result<()> {
    let node = c(dev.to_str().ok_or_else(|| io::Error::other("a name that is not text"))?)?;
    if Kind::of(dev) == Kind::Dir {
        return sys_mount(Some(&node), at, None, libc::MS_BIND, None);
    }
    let (kind, data) = (c(fs.name)?, data.map(c).transpose()?);
    sys_mount(Some(&node), at, Some(&kind), flags | KEPT, data.as_deref())
}

/// A read-only bind mount of the directory `dir`: a bind takes MS_RDONLY only when it is remounted.
fn bind_ro(dir: &Path, at: &CStr) -> io::Result<()> {
    mount_raw(dir, at, 0, BIND, None)?;
    let ro = libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | KEPT;
    sys_mount(None, at, None, ro, None).inspect_err(|_| umount(at))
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
    let (tree, uki) = (bls::mounted().tree(&opts), e.osrel.as_deref());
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

/// Where [`boot_subvol`] looks.
const TOP: &CStr = c"/tmp/psboot-top";

/// The btrfs subvolume on `dev` that has the entries when its default one has none: the first below the
/// top level that does, by name, found once; when none has, and the default one boots nothing without them
/// either ([`bls::Root::unlisted`]), the first that does. Its entries may name their files from the top level
/// ([`crate::fslayout`]).
fn boot_subvol(dev: &Path) -> Option<String> {
    static SEEN: Mutex<Vec<(PathBuf, Option<String>)>> = Mutex::new(Vec::new());
    if let Some((_, s)) = SEEN.lock().unwrap().iter().find(|(d, _)| d == dev) {
        return s.clone();
    }
    let at = Path::new(text(TOP));
    let peek = |data| fs::create_dir_all(at).is_ok() && peek_raw(dev, TOP, BTRFS, data).is_ok();
    let mut found = None;
    if peek(None) {
        let (listed, any) = (bls::Root(at).found(), !bls::Root(at).entries().is_empty());
        umount(TOP);
        if !listed && peek(Some("subvolid=5")) {
            let uuid = probe(dev).map(|f| f.uuid).unwrap_or_default();
            let unlisted = |r: bls::Root, name: &str| !r.unlisted(&uuid, Some(name)).is_empty();
            found = subvol_with(at, &|r, _| r.found());
            if found.is_none() && !any {
                found = subvol_with(at, &unlisted);
            }
            umount(TOP);
        }
    }
    if let Some(s) = &found {
        log!("{}: entries in the btrfs subvolume {s}", dev.display());
    }
    SEEN.lock().unwrap().push((dev.into(), found.clone()));
    found
}

/// The first subvolume right below `top`, by name, that `boots`.
fn subvol_with(top: &Path, boots: &dyn Fn(bls::Root, &str) -> bool) -> Option<String> {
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
    subs.into_iter().find(|n| boots(bls::Root(&top.join(n)), n))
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

/// Unmounts what is on `at`. A program another thread starts has a copy of psboot's open files until it runs
/// (modprobe, as devices come), and with them the mount: still busy then, it is detached, to go once they close.
/// Left there, it would refuse the next mount of the same file system on `at` (EBUSY).
pub fn umount(at: &CStr) {
    if unsafe { libc::umount(at.as_ptr()) } != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY) {
        crate::debug!("{}: busy; detached", at.to_string_lossy());
        unsafe { libc::umount2(at.as_ptr(), libc::MNT_DETACH) };
    }
}

/// Read-write, unless [`unwritable`].
pub fn remount_rw_at(at: &CStr) -> bool {
    if let Some(why) = unwritable(at) {
        log!("{} stays read-only: {why}", at.to_string_lossy());
        return false;
    }
    sys_mount(None, at, None, libc::MS_REMOUNT | KEPT, None).is_ok()
}

/// Why the file system on `at` is not to be made writable.
pub fn unwritable(at: &CStr) -> Option<&'static str> {
    let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
    unwritable_in(&info, at.to_str().ok()?, hibernated)
}

const FAT: [&str; 2] = ["vfat", "msdos"];

/// [`unwritable`] in `info`, mountinfo: one not FAT when the system `hibernated`, and one mounted without
/// replaying its journal, which ext4 would then write without.
fn unwritable_in(info: &str, at: &str, hibernated: impl FnOnce() -> bool) -> Option<&'static str> {
    let line = info.lines().rfind(|l| l.split(' ').nth(4) == Some(at))?;
    let mut fs = line.split_once(" - ")?.1.split(' ');
    let (kind, options) = (fs.next()?, fs.nth(1)?);
    if !FAT.contains(&kind) && hibernated() {
        return Some(HIBERNATED);
    }
    let rescue = |o: &str| o.strip_prefix("rescue=").is_some_and(|r| r.split(':').any(|r| r == "nologreplay"));
    let replayed = !options.split(',').any(|o| o == "noload" || o == "norecovery" || rescue(o));
    (!replayed).then_some("it is mounted without replaying its journal")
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

impl Root {
    pub fn kind(&self) -> Kind {
        Kind::of(&self.dev)
    }
}

pub struct Entry {
    pub id: String,
    /// systemd-boot's name for it ([`bls::loader_id`]).
    pub name: String,
    pub title: String,
    pub look: icon::Look,
    /// Its `uki-url`: what it boots is fetched from there.
    pub uki_url: Option<String>,
    /// Out of tries: LoaderEntryPreferred passes it over.
    pub bad: bool,
    /// An EFI program that is not Linux ([`bls::Entry::program`]).
    pub program: bool,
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
    let entries: Vec<Entry> = bls::Root(dir)
        .entries()
        .iter()
        .map(|(c, e)| Entry {
            id: bls::Root(dir).entry_id(c, e),
            name: bls::loader_id(c, e),
            title: bls::title(&file(c), e),
            look: look.clone(),
            uki_url: e.uki_url.clone(),
            bad: e.tries.is_some_and(|t| t.0 == 0),
            program: e.program,
        })
        .collect();
    let spec = dir.display().to_string();
    (!entries.is_empty()).then(|| Root { dev: dir.into(), spec, name: name.into(), entries })
}

/// Every root with entries; `each` sees every file system, mounted on /mnt. A root that only boots without
/// entries ([`bls::Root::unlisted`]) is left out when another's entries boot it: those are its own.
pub fn scan(each: &mut dyn FnMut(&Path, &Path)) -> Vec<Root> {
    let parts = Sysfs.partitions();
    let (mut roots, mut looks) = (vec![], Looks::new());
    // The roots without entries, and the root= of the others' entries, each with its device.
    let (mut unlisted, mut named): (Vec<PathBuf>, Vec<(PathBuf, Option<String>)>) = (vec![], vec![]);
    crate::home::find();
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev) else { continue };
        if peek_as(&dev, MNT_C, false, Some(f.kind)).is_err() {
            continue;
        }
        each(&dev, Path::new(MNT));
        crate::config::found(&dev, Path::new(MNT), crate::home::on(&dev, Path::new(MNT)).as_deref());
        let list: Vec<_> = bls::mounted().entries().into_iter().filter(|(_, e)| !e.missing).collect();
        if !list.is_empty() {
            if list.iter().all(|(_, e)| e.id.is_some()) {
                unlisted.push(dev.clone());
            } else {
                for (_, e) in &list {
                    let root = bls::options(e).iter().find_map(|a| a.strip_prefix("root=").map(String::from));
                    if !named.iter().any(|(d, r)| *d == dev && *r == root) {
                        named.push((dev.clone(), root));
                    }
                }
            }
            let part = parts.iter().find(|p| p.dev == dev);
            let spec = spec(&dev, part, &f);
            let name = [f.label.as_str(), part.map_or("", |p| p.entry.name.as_str())]
                .into_iter()
                .find(|n| !n.is_empty())
                .map_or_else(|| dev.display().to_string(), String::from);
            let entries = list
                .iter()
                .map(|(c, e)| Entry {
                    id: bls::mounted().entry_id(c, e),
                    name: bls::loader_id(c, e),
                    // As systemd-boot sorts it: last, out of tries.
                    title: match e.tries {
                        Some((0, _)) => format!("{} (failed)", bls::title(c, e)),
                        _ => bls::title(c, e),
                    },
                    look: look(e, &dev, &mut looks),
                    uki_url: e.uki_url.clone(),
                    bad: e.tries.is_some_and(|t| t.0 == 0),
                    program: e.program,
                })
                .collect();
            roots.push(Root { dev: dev.clone(), spec, name, entries });
        }
        umount(MNT_C);
    }
    if !unlisted.is_empty() {
        // An entry without a root= gets its disk's ([`gpt_auto_root`]).
        let auto = |dev: &Path| gpt_auto_root(dev)?.strip_prefix("root=").map(String::from);
        let theirs: Vec<PathBuf> =
            named.into_iter().filter_map(|(dev, root)| node(&root.or_else(|| auto(&dev))?)).collect();
        roots.retain(|r| !(unlisted.contains(&r.dev) && theirs.contains(&r.dev)));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_subvolume_mounted() {
        let info = "22 1 0:21 / /sys rw - sysfs sysfs rw\n40 1 0:33 /@ /mnt ro - btrfs /dev/vda2 ro\n";
        assert_eq!(fs_root_in(info, Path::new("/mnt")).as_deref(), Some("/@"));
        assert_eq!(fs_root_in(info, Path::new("/sys")).as_deref(), Some("/"));
        assert_eq!(fs_root_in(info, Path::new("/run")), None);
        assert_eq!(fs_root_in("41 1 0:33 /a\\040b /mnt ro - btrfs x ro\n", Path::new("/mnt")), None);
        assert_eq!(subvolume_in(info, Path::new("/mnt")).as_deref(), Some("/@"));
        // The top level, another file system's directory (a bind mount), nothing mounted.
        let other = "40 1 0:33 / /mnt ro - btrfs /dev/vda2 ro\n41 1 8:1 /dir /srv ro - ext4 /dev/sda1 ro\n";
        let none = [("/mnt", other), ("/srv", other), ("/run", info), ("/sys", info)];
        assert!(none.iter().all(|(at, info)| subvolume_in(info, Path::new(at)).is_none()));
        // The device of a file system mounted whole, or as a btrfs subvolume; not of a bound directory.
        let dev = |at, info| device_in(info, Path::new(at));
        assert_eq!([dev("/mnt", info), dev("/mnt", other)], [Some("/dev/vda2".into()), Some("/dev/vda2".into())]);
        assert_eq!([dev("/srv", other), dev("/run", info)], [None, None]);
    }

    /// Mountinfo as Linux shows the options: ext4's noload as norecovery, btrfs' as rescue=.
    #[test]
    fn written_only_replayed_and_fat_when_hibernated() {
        let line = |kind, options| format!("40 1 8:2 / /mnt ro,nodev - {kind} /dev/sda2 {options}\n");
        let why = |kind, options, hibernated| unwritable_in(&line(kind, options), "/mnt", || hibernated);
        for kind in ["ext4", "xfs", "btrfs"] {
            assert_eq!(why(kind, "ro,relatime", false), None);
            assert_eq!(why(kind, "ro,relatime", true), Some(HIBERNATED));
        }
        assert_eq!(why("vfat", "ro,fmask=0022,codepage=437", true), None);
        let not_replayed = Some("it is mounted without replaying its journal");
        for options in [
            "ro,norecovery",
            "ro,noload",
            "ro,space_cache=v2,rescue=nologreplay",
            "ro,rescue=usebackuproot:nologreplay",
        ] {
            assert_eq!(why("ext4", options, false), not_replayed, "{options}");
        }
        assert_eq!(why("btrfs", "ro,rescue=usebackuproot", false), None);
        assert_eq!(unwritable_in(&line("ext4", "ro"), "/srv", || true), None);
    }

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

    #[test]
    fn what_is_mounted_as_what() {
        let f = std::env::temp_dir().join(format!("psboot-kinds-{}", std::process::id()));
        fs::write(&f, "").unwrap();
        let name = |k| FsKind::of(&f, k).map(|k| k.name);
        // Every kind probe() names, as mount(2) takes it.
        let kinds = ["ext4", "btrfs", "xfs", "exfat", "ntfs", "iso9660", "vfat"];
        let names = kinds.map(|k| name(Some(k)).unwrap());
        assert_eq!(names, ["ext4", "btrfs", "xfs", "exfat", "ntfs3", "iso9660", "vfat"]);
        assert_eq!(name(None).unwrap_err().kind(), io::ErrorKind::Unsupported, "not ext4");
        fs::remove_file(&f).unwrap();
        assert!(FsKind::of(&std::env::temp_dir(), None).is_ok(), "a directory is bound");
    }

    #[test]
    #[ignore = "needs root and losetup"]
    fn peeked_read_only_then_mounted() {
        let sh = |c: &str| {
            let o = std::process::Command::new("sh").arg("-c").arg(c).output().unwrap();
            assert!(o.status.success(), "{c}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let d = std::env::temp_dir().join(format!("psboot-peek-{}", std::process::id()));
        let (tree, img, at) = (d.join("tree"), d.join("img"), d.join("at"));
        fs::create_dir_all(tree.join("loader/entries")).unwrap();
        fs::create_dir_all(&at).unwrap();
        fs::write(tree.join("loader/entries/a.conf"), "linux /k\n").unwrap();
        sh(&format!("mke2fs -q -F -t ext4 -d {} {} 8M", tree.display(), img.display()));
        let dev = PathBuf::from(sh(&format!("losetup -f --show {}", img.display())));
        let at_c = c(at.to_str().unwrap()).unwrap();
        for (dir, top) in [(&dev, false), (&tree, true)] {
            peek_at(dir, at.to_str().unwrap(), top).unwrap();
            assert!(bls::Root(&at).found());
            // A directory too is bound read-only.
            assert_eq!(fs::write(at.join("x"), "").unwrap_err().raw_os_error(), Some(libc::EROFS), "{top}");
            umount(&at_c);
        }
        for dir in [&dev, &tree] {
            mount_at(dir, at.to_str().unwrap(), 0).unwrap();
            fs::write(at.join("x"), "").unwrap();
            umount(&at_c);
        }
        // A file still open there, as in a program a thread is starting: the file system goes from `at` all the
        // same, and comes there again.
        peek_at(&dev, at.to_str().unwrap(), false).unwrap();
        let open = fs::File::open(at.join("loader/entries/a.conf")).unwrap();
        umount(&at_c);
        peek_at(&dev, at.to_str().unwrap(), false).unwrap();
        umount(&at_c);
        drop(open);
        assert!(fs_root(&at).is_none(), "nothing left on it");
        sh(&format!("losetup -d {}", dev.display()));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    #[ignore = "needs root and losetup"]
    fn a_root_without_entries() {
        let sh = |c: &str| {
            let o = std::process::Command::new("sh").arg("-c").arg(c).output().unwrap();
            assert!(o.status.success(), "{c}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let d = std::env::temp_dir().join(format!("psboot-unlisted-root-{}", std::process::id()));
        let (tree, img, at) = (d.join("tree"), d.join("img"), d.join("at"));
        fs::create_dir_all(tree.join("boot")).unwrap();
        fs::create_dir_all(&at).unwrap();
        fs::write(tree.join("boot/vmlinuz-6.1"), "K").unwrap();
        fs::write(tree.join("boot/initrd.img-6.1"), "I").unwrap();
        let uuid = "01234567-89ab-cdef-0123-456789abcdef";
        sh(&format!("mke2fs -q -F -t ext4 -U {uuid} -d {} {} 8M", tree.display(), img.display()));
        let dev = PathBuf::from(sh(&format!("losetup -f --show {}", img.display())));
        let at_c = c(at.to_str().unwrap()).unwrap();
        // The file system itself boots its kernel as its root; its tree bound somewhere is no root to name.
        for (from, want) in [(&dev, vec![format!("root=UUID={uuid}"), "ro".to_string()]), (&tree, vec![])] {
            peek_at(from, at.to_str().unwrap(), false).unwrap();
            let list = bls::Root(&at).entries();
            assert!(!bls::Root(&at).found());
            assert_eq!(list.iter().flat_map(|(_, e)| bls::options(e)).collect::<Vec<_>>(), want);
            assert!(list.iter().all(|(c, e)| bls::loader_id(c, e) == "auto-linux-vmlinuz-6.1"));
            umount(&at_c);
        }
        sh(&format!("losetup -d {}", dev.display()));
        fs::remove_dir_all(d).unwrap();
    }
}
