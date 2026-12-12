//! A psboot plugin: macOS on an Apple Silicon Mac, and the other systems its boot picker shows, started once by
//! iBoot after a restart (asahi-bless's `--next`: the System NVRAM variable `alt-boot-volume`). Under m1n1 only.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
pub mod apfs;
pub mod nvram;

use psboot_plugin::{self as host, Item, Picked, Place, Root};
use rustix::fs::{Mode, OFlags};
use rustix::ioctl::{Setter, ioctl, opcode};

/// What m1n1 names the ESP it was installed with: there only on a Mac.
const ESP: &str = "/proc/device-tree/chosen/asahi,efi-system-partition";
/// The volume group iBoot started (the stub's), where m1n1 passes it on (aurora-silicon's).
const STARTED: &str = "/proc/device-tree/chosen/apfs-preboot-uuid";
const ALT_BOOT: &[u8] = b"alt-boot-volume";

#[derive(Clone)]
struct Found {
    part: apfs::Part,
    dev: String,
    group: apfs::Group,
}

/// The `n`th one as the Boot Loader Interface names it: systemd-boot's `auto-osx`, then `auto-osx-2`.
fn id(n: usize) -> String {
    if n == 0 { "auto-osx".into() } else { format!("auto-osx-{}", n + 1) }
}

struct Macos(host::Lock<Option<Vec<Found>>>);

static MACOS: Macos = Macos(host::Lock::new(None));

psboot_plugin::plugin!(MACOS);

impl Macos {
    fn found(&self) -> Vec<Found> {
        if let Some(found) = self.0.with(|f| f.clone()) {
            return found;
        }
        let found = look();
        self.0.with(|f| *f = Some(found.clone()));
        found
    }
}

impl host::Plugin for Macos {
    fn scanned(&self, _roots: &[Root]) {
        self.0.with(|f| *f = None);
    }

    fn items(&self, place: Place) -> Vec<Item> {
        if place != Place::Entries {
            return Vec::new();
        }
        let item = |(n, f): (usize, &Found)| Item {
            id: id(n),
            title: f.group.name.clone(),
            sub: format!("{}, after a restart", f.dev.trim_start_matches("/dev/")),
            icon: "macos".into(),
            off: false,
        };
        self.found().iter().enumerate().map(item).collect()
    }

    fn picked(&self, _place: Place, id: &str) -> Picked {
        let found = self.found();
        let Some(f) = (0..found.len()).find(|&n| self::id(n) == id).map(|n| &found[n]) else { return Picked::Nothing };
        let e = match next(f) {
            Ok(()) => {
                host::log(&format!("booting {} next, after a restart", f.group.name));
                host::restart()
            }
            Err(e) => e,
        };
        host::tell(&format!("Cannot start {}", f.group.name), &e);
        Picked::Nothing
    }
}

/// The stub of `esp`, for an m1n1 that does not say which it was: an APFS container right next to it on the disk (the Asahi installer puts it before; moved, it
/// can be after), of a stub's size (the installer makes 2.5 GB ones), never a macOS.
fn stub(parts: &[apfs::Part], esp: &apfs::Part, sector: u64) -> Option<usize> {
    const MOST: u64 = 4 << 30;
    const GAP: u64 = 16 << 20;
    let gap =
        |p: &apfs::Part| if p.last < esp.first { esp.first - p.last - 1 } else { p.first.saturating_sub(esp.last + 1) };
    let next = |p: &&apfs::Part| p.kind == apfs::APFS && gap(p) * sector <= GAP;
    let small = |p: &&apfs::Part| (p.last + 1 - p.first) * sector <= MOST;
    parts.iter().filter(next).filter(small).min_by_key(|p| gap(p)).map(|p| p.n)
}

/// The volume groups with a system in the APFS containers of the Mac's disk, but the stub of the ESP psboot came
/// from.
fn look() -> Vec<Found> {
    let Ok(esp) = host::read_file(ESP, usize::MAX) else { return Vec::new() };
    let esp = String::from_utf8_lossy(&esp).trim_end_matches('\0').trim().to_ascii_uppercase();
    let Some((disk, sector)) = disk_of(&esp) else { return Vec::new() };
    let Ok(fd) = rustix::fs::open(&disk, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) else { return Vec::new() };
    let read = |at: u64, b: &mut [u8]| read_at(&fd, at, b);
    let parts = apfs::gpt(&read, sector);
    let started = host::read_file(STARTED, usize::MAX)
        .ok()
        .map(|u| String::from_utf8_lossy(&u).trim_end_matches('\0').trim().to_ascii_uppercase());
    // Without it, the stub of the ESP m1n1 names.
    let own = match &started {
        Some(_) => None,
        None => parts.iter().find(|p| guid(&p.id, true) == esp).and_then(|e| stub(&parts, e, sector)),
    };
    if let Some(n) = own {
        host::log(&format!("macos: {} is the stub psboot came from", part_dev(&disk, n)));
    }
    let mut found = Vec::new();
    for part in parts.into_iter().filter(|p| p.kind == apfs::APFS && Some(p.n) != own) {
        let dev = part_dev(&disk, part.n);
        let Ok(fd) = rustix::fs::open(&dev, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) else { continue };
        for group in apfs::groups(&|at, b| read_at(&fd, at, b)) {
            if started.as_deref() == Some(guid(&group.id, false).as_str()) {
                host::log(&format!("macos: {} on {dev} is the stub psboot came from", group.name));
                continue;
            }
            host::log(&format!("macos: {} on {dev}", group.name));
            found.push(Found { part: part.clone(), dev: dev.clone(), group });
        }
    }
    found
}

/// The disk the partition `partuuid` is on ("/dev/nvme0n1"), and its logical block size.
fn disk_of(partuuid: &str) -> Option<(String, u64)> {
    let has = |p: &String| {
        host::read_file(&format!("/sys/class/block/{p}/uevent"), usize::MAX).is_ok_and(|u| {
            String::from_utf8_lossy(&u)
                .lines()
                .any(|l| l.strip_prefix("PARTUUID=").is_some_and(|v| v.eq_ignore_ascii_case(partuuid)))
        })
    };
    let part = psboot_efiboot::list("/sys/class/block").into_iter().find(has)?;
    let (disk, sector, _) = psboot_efiboot::disk(&part)?;
    Some((disk, sector))
}

/// Partition `n` of `disk`, named as Linux does: "p" between where the disk's name ends in a digit.
fn part_dev(disk: &str, n: usize) -> String {
    let p = if disk.ends_with(|c: char| c.is_ascii_digit()) { "p" } else { "" };
    format!("{disk}{p}{n}")
}

/// Has iBoot start `f` once, at the next restart.
fn next(f: &Found) -> Result<(), String> {
    let value = format!("{}:{}:{}", guid(&apfs::APFS, false), guid(&f.part.id, false), guid(&f.group.id, false));
    let mtd = nvram_mtd().ok_or("no NVRAM flash")?;
    let fd =
        rustix::fs::open(&mtd, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()).map_err(|e| format!("{mtd}: {e}"))?;
    let all = |fd| -> Result<Vec<u8>, String> {
        let mut b = vec![0u8; mtd_size(&mtd).ok_or("NVRAM size unknown")?];
        if read_at(fd, 0, &mut b) { Ok(b) } else { Err(format!("{mtd}: cannot read it")) }
    };
    let mut nv = nvram::Nvram::parse(&all(&fd)?).ok_or("NVRAM in a format psboot does not know")?;
    nv.set(&nvram::SYSTEM, ALT_BOOT, value.as_bytes());
    nv.apply(&mut Mtd(&fd))?;
    let nv = nvram::Nvram::parse(&all(&fd)?).ok_or("NVRAM unreadable after writing it")?;
    if nv.get(&nvram::SYSTEM, ALT_BOOT) != Some(value.as_bytes()) {
        return Err("NVRAM did not keep it".into());
    }
    host::log(&format!("macos: alt-boot-volume={value}"));
    Ok(())
}

/// A GUID as text: as the standard says (its first three fields little-endian), or its bytes in order, as iBoot
/// wants them.
fn guid(b: &[u8; 16], standard: bool) -> String {
    let order: [usize; 16] =
        if standard { [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15] } else { core::array::from_fn(|i| i) };
    let mut s = String::new();
    for (i, &o) in order.iter().enumerate() {
        if [4, 6, 8, 10].contains(&i) {
            s.push('-');
        }
        s.push_str(&format!("{:02X}", b[o]));
    }
    s
}

/// The MTD partition the device tree calls nvram.
fn nvram_mtd() -> Option<String> {
    let dir =
        rustix::fs::open("/sys/class/mtd", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut dir = rustix::fs::Dir::read_from(&dir).ok()?;
    while let Some(Ok(e)) = dir.next() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("mtd")
            && !name.ends_with("ro")
            && host::read_file(&format!("/sys/class/mtd/{name}/name"), usize::MAX)
                .is_ok_and(|n| n.trim_ascii() == b"nvram")
        {
            return Some(format!("/dev/{name}"));
        }
    }
    None
}

fn mtd_size(mtd: &str) -> Option<usize> {
    let s = host::read_file(&format!("/sys/class/mtd/{}/size", mtd.trim_start_matches("/dev/")), usize::MAX).ok()?;
    String::from_utf8_lossy(&s).trim().parse().ok()
}

/// `struct erase_info_user`.
#[repr(C)]
struct EraseInfo {
    start: u32,
    length: u32,
}

const MEMERASE: rustix::ioctl::Opcode = opcode::write::<EraseInfo>(b'M', 2);

struct Mtd<'a>(&'a rustix::fd::OwnedFd);

impl nvram::Flash for Mtd<'_> {
    fn erase(&mut self, at: usize, len: usize) -> Result<(), &'static str> {
        let e = EraseInfo { start: at as u32, length: len as u32 };
        unsafe { ioctl(self.0, Setter::<MEMERASE, EraseInfo>::new(e)) }.map_err(|_| "cannot erase the NVRAM flash")
    }

    fn write(&mut self, mut at: usize, mut b: &[u8]) -> Result<(), &'static str> {
        while !b.is_empty() {
            let n = rustix::io::pwrite(self.0, b, at as u64).map_err(|_| "cannot write the NVRAM flash")?;
            if n == 0 {
                return Err("cannot write the NVRAM flash");
            }
            (at, b) = (at + n, &b[n..]);
        }
        Ok(())
    }
}

fn read_at(fd: &rustix::fd::OwnedFd, mut at: u64, mut b: &mut [u8]) -> bool {
    while !b.is_empty() {
        match rustix::io::pread(fd, &mut *b, at) {
            Ok(0) | Err(_) => return false,
            Ok(n) => (at, b) = (at + n as u64, &mut b[n..]),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids() {
        assert_eq!(guid(&apfs::APFS, false), "EF57347C-0000-AA11-AA11-00306543ECAC");
        assert_eq!(guid(&apfs::APFS, true), "7C3457EF-0000-11AA-AA11-00306543ECAC");
    }

    #[test]
    fn part_devs() {
        assert_eq!(part_dev("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
        assert_eq!(part_dev("/dev/sda", 2), "/dev/sda2");
    }

    #[test]
    fn stubs() {
        const GB: u64 = (1 << 30) / 4096;
        let part = |n, kind, first, size| apfs::Part { n, kind, id: [n as u8; 16], first, last: first + size - 1 };
        let esp = [0x28; 16];
        // macOS, Fedora's stub, ESP and root, psboot's stub and ESP.
        let disk = [
            part(2, apfs::APFS, 100, 200 * GB),
            part(3, apfs::APFS, 601 * GB / 2, 5 * GB / 2),
            part(4, esp, 303 * GB, GB / 2),
            part(5, [9; 16], 607 * GB / 2, GB),
            part(6, apfs::APFS, 609 * GB / 2, 5 * GB / 2),
            part(7, esp, 307 * GB, GB / 2),
        ];
        assert_eq!(stub(&disk, &disk[2], 4096), Some(3));
        assert_eq!(stub(&disk, &disk[5], 4096), Some(6));
        // This Mac's after a change: macOS, then psboot's ESP with its stub after it.
        let mac = [
            part(2, apfs::APFS, 100, 400 * GB),
            part(3, esp, 491 * GB, GB / 2),
            part(4, apfs::APFS, 491 * GB + GB / 2, 5 * GB / 2),
        ];
        assert_eq!(stub(&mac, &mac[1], 4096), Some(4));
        let far = [
            part(2, apfs::APFS, 100, 200 * GB),
            part(3, esp, 200 * GB + 100, GB / 2),
            part(4, apfs::APFS, 300 * GB, 5 * GB / 2),
        ];
        assert_eq!(stub(&far, &far[1], 4096), None);
        let first = [part(1, esp, 100, GB / 2), part(2, apfs::APFS, 100 + GB / 2, 200 * GB)];
        assert_eq!(stub(&first, &first[0], 4096), None);
    }
}
