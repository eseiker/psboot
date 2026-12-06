//! An ISO image started by the firmware after a restart, as a CD: psboot-stub gets where the file is on its
//! partition (psboot_efiboot::Chain) and starts the image's EFI boot loader. Windows' installers and other images
//! psboot cannot boot itself; real UEFI only.
use super::*;
use psboot_efiboot::{self as efi, Chain, VARS, Vars};
use rustix::ioctl::{Updater, ioctl};

#[cfg(target_arch = "x86_64")]
const LOADER: [&str; 3] = ["efi", "boot", "bootx64.efi"];
#[cfg(not(target_arch = "x86_64"))]
const LOADER: [&str; 3] = ["efi", "boot", "bootaa64.efi"];

/// The image's EFI boot loader, mounted on `mnt`, in whatever case its names are.
fn loader(mnt: &str) -> Option<String> {
    let at = |dir: String, n: &str| list(&dir).into_iter().find(|f| f.eq_ignore_ascii_case(n)).map(|f| join(&dir, &f));
    let p = LOADER.iter().try_fold(mnt.to_string(), |dir, n| at(dir, n))?;
    is_file(&p).then_some(p)
}

/// Whether the image mounted on `mnt` boots that way here.
pub fn can(mnt: &str) -> bool {
    efi::here() && loader(mnt).is_some()
}

/// Starts `iso` on `d`, mounted on `mnt`: returns why it did not.
pub fn boot(d: &Disk, iso: &str, mnt: &str) -> String {
    host::busy(&format!("Finding {} on {}", name(iso), d.dev));
    let set = || {
        let (part, _) = efi::partition(&d.dev).ok_or("not on a partition")?;
        let extents = extents(iso)?;
        let file = block(&loader(mnt).ok_or("no EFI boot loader")?)?;
        Chain { part: &part, size: size_of(iso), file, extents: &extents }.set(&Vars(VARS))
    };
    if let Err(e) = set() {
        return e;
    }
    host::log(&format!("booting {} through the firmware, after a restart", name(iso)));
    host::restart()
}

/// Where the file is on its file system's device: (offset, length) in bytes, in its order.
fn extents(p: &str) -> Result<Vec<(u64, u64)>, String> {
    let fd = fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(|e| format!("{p}: {e}"))?;
    let st = fs::fstatfs(&fd).map_err(|e| e.to_string())?;
    // btrfs' addresses are its own, not the device's.
    if st.f_type as u64 == 0x9123_683e {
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

/// [`extents`] by FIBMAP, one block of `size` at a time, where there is no FIEMAP (exFAT).
fn bmap(fd: &rustix::fd::OwnedFd, len: u64, size: u64) -> Result<Vec<(u64, u64)>, String> {
    let mut out = vec![];
    for i in 0..len.div_ceil(size) {
        let mut b = i as i32;
        unsafe { ioctl(fd, Updater::<1, i32>::new(&mut b)) }.map_err(|e| format!("FIBMAP: {e}"))?;
        if b <= 0 {
            return Err("a block not on the disk".into());
        }
        push(&mut out, b as u64 * size, size.min(len - i * size));
    }
    Ok(out)
}

/// Where a file of the image (ISO 9660: in one piece) is in it: offset and length.
fn block(p: &str) -> Result<(u64, u64), String> {
    let fd = fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(|e| format!("{p}: {e}"))?;
    let size = fs::fstatfs(&fd).map_err(|e| e.to_string())?.f_bsize as u64;
    let mut b = 0i32;
    unsafe { ioctl(&fd, Updater::<1, i32>::new(&mut b)) }.map_err(|e| format!("FIBMAP: {e}"))?;
    Ok((b as u64 * size, size_of(p)))
}
