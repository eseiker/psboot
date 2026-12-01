//! Device mapper: read-only devices from a table, as dmsetup makes them.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

/// struct dm_ioctl and struct dm_target_spec.
const HEAD: usize = 312;
const SPEC: usize = 40;
const READONLY: u32 = 1;
const CREATE: u64 = 3;
const REMOVE: u64 = 4;
const RESUME: u64 = 6;
const LOAD: u64 = 9;

pub struct Target {
    pub start: u64,
    pub len: u64,
    pub kind: &'static str,
    pub params: String,
}

fn ioctl(ctl: &File, nr: u64, name: &str, flags: u32, targets: &[Target]) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; HEAD];
    for t in targets {
        let mut params = t.params.clone().into_bytes();
        params.push(0);
        params.resize((SPEC + params.len()).next_multiple_of(8) - SPEC, 0);
        b.extend(t.start.to_ne_bytes());
        b.extend(t.len.to_ne_bytes());
        b.extend(0i32.to_ne_bytes());
        b.extend(((SPEC + params.len()) as u32).to_ne_bytes());
        let mut kind = [0u8; 16];
        kind[..t.kind.len()].copy_from_slice(t.kind.as_bytes());
        b.extend(kind);
        b.extend(params);
    }
    let put = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_ne_bytes());
    let size = b.len() as u32;
    put(&mut b, 0, 4);
    put(&mut b, 12, size);
    put(&mut b, 16, HEAD as u32);
    put(&mut b, 20, targets.len() as u32);
    put(&mut b, 28, flags);
    b[48..48 + name.len()].copy_from_slice(name.as_bytes());
    let req = (0xc000_0000 | (HEAD as u64) << 16 | 0xfd << 8 | nr) as libc::Ioctl;
    if unsafe { libc::ioctl(ctl.as_raw_fd(), req, b.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(b)
}

/// The node of the device mapper device `name`, when there is one.
pub fn find(name: &str) -> Option<PathBuf> {
    fs::read_dir("/sys/block").ok()?.flatten().find_map(|e| {
        let n = fs::read_to_string(e.path().join("dm/name")).ok()?;
        (n.trim() == name).then(|| PathBuf::from("/dev").join(e.file_name()))
    })
}

/// A read-only device `name` made of `targets`; its node.
pub fn create(name: &str, targets: &[Target]) -> io::Result<PathBuf> {
    if let Some(p) = find(name) {
        return Ok(p);
    }
    if name.len() >= 128 {
        return Err(io::Error::other(format!("{name}: name too long")));
    }
    let ctl = OpenOptions::new().read(true).write(true).open("/dev/mapper/control")?;
    ioctl(&ctl, CREATE, name, READONLY, &[])?;
    let made = ioctl(&ctl, LOAD, name, READONLY, targets).and_then(|_| ioctl(&ctl, RESUME, name, 0, &[]));
    let b = made.inspect_err(|_| {
        let _ = ioctl(&ctl, REMOVE, name, 0, &[]);
    })?;
    let dev = u64::from_ne_bytes(b[40..48].try_into().unwrap());
    let uevent = fs::read_to_string(format!("/sys/dev/block/{}:{}/uevent", libc::major(dev), libc::minor(dev)))?;
    let node = uevent.lines().find_map(|l| l.strip_prefix("DEVNAME=")).ok_or_else(|| io::Error::other("no DEVNAME"))?;
    Ok(PathBuf::from("/dev").join(node))
}

/// Size in 512-byte sectors.
pub fn sectors(dev: &std::path::Path) -> io::Result<u64> {
    let name = dev.file_name().ok_or_else(|| io::Error::other("no device name"))?;
    let s = fs::read_to_string(PathBuf::from("/sys/class/block").join(name).join("size"))?;
    s.trim().parse().map_err(io::Error::other)
}
