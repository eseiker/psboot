//! Where files are on their devices, for psboot-stub to read them before Linux.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use rustix::fs::{self as fs, Mode, OFlags};
use rustix::ioctl::{Getter, Updater, ioctl};

fn size_of(p: &str) -> u64 {
    fs::stat(p).map_or(0, |s| s.st_size as u64)
}

/// Where the file is on its file system's device: (offset, length) in bytes, in its order.
pub fn extents(p: &str) -> Result<Vec<(u64, u64)>, String> {
    let fd = fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(|e| format!("{p}: {e}"))?;
    let st = fs::fstatfs(&fd).map_err(|e| e.to_string())?;
    // btrfs' addresses are its own, not the device's.
    if st.f_type as u64 == magic::BTRFS {
        return Err("on btrfs: copy it to another file system".into());
    }
    let size = size_of(p);
    let mut out: Vec<(u64, u64)> = vec![];
    let mut at = 0;
    while at < size {
        let mut m =
            Fiemap { start: at, length: size - at, flags: 1, mapped: 0, count: 64, reserved: 0, extents: [[0; 7]; 64] };
        // FS_IOC_FIEMAP.
        if unsafe { ioctl(&fd, Updater::<0xc020_660b, Fiemap>::new(&mut m)) }.is_err() {
            return bmap(&fd, size, st.f_bsize as u64);
        }
        if m.mapped == 0 {
            return Err(format!("{p}: has a hole"));
        }
        for e in &m.extents[..m.mapped as usize] {
            let [logical, physical, len, _, _, flags, _] = *e;
            // Unknown, delayed, encoded, encrypted, not aligned, inline, tail, unwritten.
            if flags & 0xf8e != 0 || logical != at {
                return Err(format!("{p}: not plain blocks on the disk"));
            }
            push(&mut out, physical, len.min(size - at));
            at += len;
        }
        if out.len() > 2000 {
            return Err(format!("{p}: in too many pieces"));
        }
    }
    Ok(out)
}

#[repr(C)]
struct Fiemap {
    start: u64,
    length: u64,
    flags: u32,
    mapped: u32,
    count: u32,
    reserved: u32,
    /// logical, physical, length, 2 reserved, flags (and 4 bytes reserved), reserved.
    extents: [[u64; 7]; 64],
}

fn push(out: &mut Vec<(u64, u64)>, at: u64, len: u64) {
    match out.last_mut() {
        Some(l) if l.0 + l.1 == at => l.1 += len,
        _ => out.push((at, len)),
    }
}

/// [`extents`] by FIBMAP where there is no FIEMAP (FAT, exFAT), a cluster (statfs' block size) at a time.
fn bmap(fd: &rustix::fd::OwnedFd, len: u64, cluster: u64) -> Result<Vec<(u64, u64)>, String> {
    let size = block_size(fd)?;
    let step = if cluster > size && cluster.is_multiple_of(size) { cluster } else { size };
    let mut out = vec![];
    for i in 0..len.div_ceil(step) {
        let mut b = (i * step / size) as i32;
        unsafe { ioctl(fd, Updater::<1, i32>::new(&mut b)) }.map_err(|e| format!("FIBMAP: {e}"))?;
        if b <= 0 {
            return Err("a block not on the disk".into());
        }
        push(&mut out, b as u64 * size, step.min(len - i * step));
        if out.len() > 2000 {
            return Err("in too many pieces".into());
        }
    }
    Ok(out)
}

/// The unit of FIBMAP's block numbers (FIGETBSZ): FAT's sector, not the cluster size statfs gives.
fn block_size(fd: &rustix::fd::OwnedFd) -> Result<u64, String> {
    match unsafe { ioctl(fd, Getter::<2, i32>::new()) } {
        Ok(n) if n > 0 => Ok(n as u64),
        _ => Err("FIGETBSZ failed".into()),
    }
}

/// Where a file of the image (ISO 9660: in one piece) is in it: offset and length.
pub fn block(p: &str) -> Result<(u64, u64), String> {
    let fd = fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(|e| format!("{p}: {e}"))?;
    let size = block_size(&fd)?;
    let mut b = 0i32;
    unsafe { ioctl(&fd, Updater::<1, i32>::new(&mut b)) }.map_err(|e| format!("FIBMAP: {e}"))?;
    Ok((b as u64 * size, size_of(p)))
}

/// The block device the file `p` is on ("/dev/sda2"), and where that is mounted.
pub fn device(p: &str) -> Option<(String, String)> {
    let st = fs::stat(p).ok()?;
    let (major, minor) = (fs::major(st.st_dev), fs::minor(st.st_dev));
    let link = fs::readlink(format!("/sys/dev/block/{major}:{minor}"), Vec::new()).ok()?.into_string().ok()?;
    let mounts = super::read("/proc/self/mountinfo")?;
    let at = mounts.lines().find_map(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        (f.get(2) == Some(&format!("{major}:{minor}").as_str()) && f.get(3) == Some(&"/")).then(|| f[4].to_string())
    })?;
    Some((format!("/dev/{}", link.rsplit('/').next()?), at))
}

/// statfs' magic numbers (linux/magic.h) of the file systems plugins tell apart.
pub mod magic {
    pub const BTRFS: u64 = 0x9123_683e;
    pub const MSDOS: u64 = 0x4d44;
    pub const EXFAT: u64 = 0x2011_bab0;
    /// The old ntfs driver's.
    pub const NTFS: u64 = 0x5346_544e;
    pub const NTFS3: u64 = 0x7366_746e;
}

/// The magic number of the file system `p` is on; 0 when unknown.
pub fn fs_type(p: &str) -> u64 {
    fs::statfs(p).map_or(0, |s| s.f_type as u64)
}

/// `path` (names between `/`) under `dir`, each name in whatever case it has there, as FAT and ISO 9660 readers do.
pub fn find_any_case(dir: &str, path: &str) -> Option<String> {
    path.split('/').filter(|n| !n.is_empty()).try_fold(dir.trim_end_matches('/').to_string(), |at, n| {
        let e = super::list(&at).into_iter().find(|f| f.eq_ignore_ascii_case(n))?;
        Some(format!("{at}/{e}"))
    })
}

/// The device's pieces of `len` bytes at `off` in a file that is `extents` there.
pub fn within(extents: &[(u64, u64)], mut off: u64, mut len: u64) -> Option<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    for &(at, n) in extents {
        if len == 0 {
            break;
        }
        if off >= n {
            off -= n;
            continue;
        }
        let k = (n - off).min(len);
        out.push((at + off, k));
        (off, len) = (0, len - k);
    }
    (len == 0).then_some(out)
}

/// Whether `dev` has `magic` at byte `off` of a file that is `extents` there, as its file system says.
pub fn check_magic(dev: &str, extents: &[(u64, u64)], off: u64, magic: &[u8]) -> Result<(), String> {
    let at = within(extents, off, magic.len() as u64).and_then(|p| p.first().map(|p| p.0));
    let at = at.ok_or("past the image's end")?;
    let fd = fs::open(dev, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(|e| format!("{dev}: {e}"))?;
    let mut b = vec![0; magic.len()];
    match rustix::io::pread(&fd, &mut b, at) {
        Ok(n) if n == magic.len() && b == magic => Ok(()),
        _ => Err(format!("{dev}: the image is not where its file system says ({at})")),
    }
}

#[cfg(test)]
#[test]
fn pieces() {
    let iso = [(1000, 4096), (9000, 4096)];
    assert_eq!(within(&iso, 4000, 200), Some(vec![(5000, 96), (9000, 104)]));
    assert_eq!(within(&iso, 0, 10), Some(vec![(1000, 10)]));
    assert_eq!(within(&iso, 8000, 200), None);
}

/// Where windows' and files' copies differed: no extents is past the end, and the message names an image.
#[cfg(test)]
#[test]
fn magic_in_place() {
    let dev = std::env::temp_dir().join(format!("psboot-efiboot-{}", std::process::id()));
    let mut b = vec![0u8; 400];
    b[302..304].copy_from_slice(b"MZ");
    std::fs::write(&dev, &b).unwrap();
    let d = dev.to_str().unwrap();
    let extents = [(100, 10), (300, 10)];
    assert_eq!(check_magic(d, &extents, 12, b"MZ"), Ok(()));
    assert_eq!(
        check_magic(d, &extents, 0, b"MZ"),
        Err(format!("{d}: the image is not where its file system says (100)"))
    );
    assert_eq!(check_magic(d, &[], 0, b"MZ"), Err("past the image's end".into()));
    std::fs::remove_file(&dev).unwrap();
    assert!(check_magic(d, &extents, 12, b"MZ").unwrap_err().starts_with(&format!("{d}: ")));
}
