//! For psboot's plugins: the firmware's boot options in efivarfs, and a restart into psboot-stub that has it
//! start a file's image ([`Chain`], [`Files`]).
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use psboot_chain as chain;
use rustix::fs::{self as fs, IFlags, Mode, OFlags};
use rustix::io::Errno;

mod file;
pub use file::{block, check_magic, device, extents, find_any_case, fs_type, magic, within};

/// The UEFI specification's own variables.
const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
pub const VARS: &str = "/sys/firmware/efi/efivars";
/// Non-volatile, for boot and runtime services.
const NV_BS_RT: u32 = 7;
#[cfg(test)]
const ACTIVE: u32 = 1;

/// The loader firmware starts from removable media (UEFI 3.5.1.1).
#[cfg(target_arch = "x86_64")]
pub const REMOVABLE_LOADER: &str = "EFI/BOOT/BOOTX64.EFI";
#[cfg(target_arch = "aarch64")]
pub const REMOVABLE_LOADER: &str = "EFI/BOOT/BOOTAA64.EFI";
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("psboot-efiboot: no removable media loader name for this architecture");

use chain::load::text;
#[cfg(test)]
use chain::load::utf16;
pub use chain::load::{Part, parse};

/// A load option (EFI_LOAD_OPTION) that starts `file` on `part`.
pub fn option(desc: &str, part: &Part, file: &str) -> Vec<u8> {
    chain::load::option(desc, part, file, &[])
}

/// EFI variables in `dir` (efivarfs).
pub struct Vars<'a>(pub &'a str);

impl Vars<'_> {
    fn path(&self, name: &str) -> String {
        let guid = if name == chain::NAME { chain::GUID } else { GLOBAL };
        format!("{}/{name}-{guid}", self.0)
    }

    /// Its data, after the attributes.
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        psboot_plugin::read_file(&self.path(name), 1 << 16).ok()?.get(4..).map(<[u8]>::to_vec)
    }

    /// One write, as efivarfs wants it.
    pub fn set(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let value = [&NV_BS_RT.to_le_bytes()[..], data].concat();
        let write = || {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::CLOEXEC;
            // A write replaces a variable; the tests' files are plain ones.
            #[cfg(test)]
            let flags = flags | OFlags::TRUNC;
            let fd = fs::open(self.path(name), flags, Mode::from_raw_mode(0o644))?;
            rustix::io::write(&fd, &value).map(|_| ())
        };
        self.mutable(name, write).map_err(|e| format!("{name}: {e}"))
    }

    pub fn unset(&self, name: &str) -> Result<(), String> {
        self.mutable(name, || fs::unlink(self.path(name))).map_err(|e| format!("{name}: {e}"))
    }

    /// `f`, again with the immutable flag efivarfs sets cleared.
    fn mutable(&self, name: &str, f: impl Fn() -> rustix::io::Result<()>) -> rustix::io::Result<()> {
        match f() {
            Err(Errno::PERM) => {
                let fd = fs::open(self.path(name), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
                fs::ioctl_setflags(&fd, fs::ioctl_getflags(&fd)? - IFlags::IMMUTABLE)?;
                f()
            }
            r => r,
        }
    }

    /// The numbers of Boot####, BootOrder's first in its order.
    pub fn boots(&self) -> Vec<u16> {
        let mut all: Vec<u16> = list(self.0)
            .iter()
            .filter_map(|n| n.strip_suffix(GLOBAL)?.strip_suffix('-')?.strip_prefix("Boot"))
            .filter(|h| h.len() == 4 && h.bytes().all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c)))
            .filter_map(|h| u16::from_str_radix(h, 16).ok())
            .collect();
        all.sort();
        let mut order = Vec::new();
        for n in self.order() {
            if all.contains(&n) && !order.contains(&n) {
                order.push(n);
            }
        }
        all.retain(|n| !order.contains(n));
        order.extend(all);
        order
    }

    pub fn order(&self) -> Vec<u16> {
        let b = self.get("BootOrder").unwrap_or_default();
        b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
    }

    /// The Boot#### that starts `file` on `part` and its description, BootOrder's first; else a new one, which
    /// `desc` names (None).
    pub fn boot_for(&self, part: &Part, file: &str, desc: &str) -> Result<(u16, Option<String>), String> {
        let boots = self.boots();
        let there = |&n: &u16| {
            let (was, starts) = parse(&self.get(&boot(n))?, part, file)?;
            starts.then_some((n, Some(was)))
        };
        if let Some(there) = boots.iter().find_map(there) {
            return Ok(there);
        }
        let n = (0..=u16::MAX).find(|n| !boots.contains(n)).ok_or("no free Boot####")?;
        self.set(&boot(n), &option(desc, part, file))?;
        Ok((n, None))
    }

    /// Deletes the Boot#### that `desc` names, from BootOrder too.
    pub fn remove(&self, desc: &str) -> Result<(), String> {
        let mine: Vec<u16> = self
            .boots()
            .into_iter()
            .filter(|&n| self.get(&boot(n)).is_some_and(|b| text(b.get(6..).unwrap_or_default()).0 == desc))
            .collect();
        for &n in &mine {
            self.unset(&boot(n))?;
        }
        let order = self.order();
        if order.iter().any(|n| mine.contains(n)) {
            let left: Vec<u8> = order.iter().filter(|n| !mine.contains(n)).flat_map(|n| n.to_le_bytes()).collect();
            self.set("BootOrder", &left)?;
        }
        Ok(())
    }
}

pub fn boot(n: u16) -> String {
    format!("Boot{n:04X}")
}

/// An image in a file psboot-stub starts after a restart, through the boot option psboot was started by: a CD
/// (blocks of 2048 bytes) whose `file` (offset, length) it starts, else the CD's El Torito EFI image's.
pub struct Chain<'a> {
    pub part: &'a Part,
    pub size: u64,
    pub file: (u64, u64),
    /// Where the file is on `part`: (offset, length) in bytes, in its order.
    pub extents: &'a [(u64, u64)],
}

impl Chain<'_> {
    fn bytes(&self) -> Vec<u8> {
        chain::cd(&self.part.id(), self.size, self.file, self.extents)
    }

    /// Sets it, and BootNext to BootCurrent.
    pub fn set(&self, v: &Vars) -> Result<(), String> {
        request(v, &self.bytes())
    }
}

/// Where a file's bytes are: given, or on a partition, (offset, length) in bytes, in their order.
pub enum Source {
    Bytes(Vec<u8>),
    On(Part, Vec<(u64, u64)>),
    /// A WIM on a partition whose boot image's winpeshl.exe psboot-stub swaps for a program (psboot-stub's wim.rs).
    Wim(Part, Vec<(u64, u64)>, Vec<u8>),
}

/// A read-only FAT disk psboot-stub makes of files after a restart, through the boot option psboot was started by;
/// it starts the first. Paths with `/`, of 8.3 names (or longer ones of letters).
pub struct Files<'a>(pub &'a [(&'a str, Source)]);

impl Files<'_> {
    fn bytes(&self) -> Vec<u8> {
        let files: Vec<_> = self
            .0
            .iter()
            .map(|(path, from)| match from {
                Source::Bytes(d) => (*path, chain::Content::Bytes(d)),
                Source::On(p, e) => (*path, chain::Content::On(p.id(), e)),
                Source::Wim(p, e, program) => (*path, chain::Content::Wim(p.id(), e, program)),
            })
            .collect();
        chain::files(&files)
    }

    /// Sets it, and BootNext to BootCurrent.
    pub fn set(&self, v: &Vars) -> Result<(), String> {
        request(v, &self.bytes())
    }
}

/// PsbootChain as `b`, and BootNext to BootCurrent.
fn request(v: &Vars, b: &[u8]) -> Result<(), String> {
    // Firmware takes variables of 32 KiB at least, most of the time. Every count and length in `b` is below that
    // too, so none of their 16- or 32-bit fields wrapped.
    if b.len() > 32 << 10 {
        return Err("the file is in too many pieces".into());
    }
    let current = v.get("BootCurrent").filter(|b| b.len() == 2).ok_or("psboot was not started by a boot option")?;
    v.set(chain::NAME, b)?;
    // Not left for the next ordinary start of psboot-stub to take.
    v.set("BootNext", &current).inspect_err(|_| drop(v.unset(chain::NAME)))
}

/// The firmware's variables, not U-Boot's, which it forgets.
pub fn here() -> bool {
    !list(VARS).is_empty() && fs::stat(format!("{VARS}/VarToFile-b2ac5fc9-92b7-4acd-aeac-11e818c3130c")).is_err()
}

/// The partition `dev` as Linux sees it, and whether it is on USB.
pub fn partition(dev: &str) -> Option<(Part, bool)> {
    let sys = format!("/sys/class/block/{}", dev.rsplit('/').next()?);
    let uevent = read(&format!("{sys}/uevent"))?;
    let key = |k: &str| uevent.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
    let num = |f: &str| read(&format!("{sys}/{f}"))?.trim().parse::<u64>().ok();
    let (_, sector, usb) = disk(dev)?;
    let at = |n: u64| n * 512 / sector;
    let part = Part::new(key("PARTUUID")?, key("PARTN")?.parse().ok()?, at(num("start")?), at(num("size")?))?;
    Some((part, usb))
}

/// The disk partition `dev` is on ("/dev/sda"), its logical block size, and whether it is on USB.
pub fn disk(dev: &str) -> Option<(String, u64, bool)> {
    let link =
        fs::readlink(format!("/sys/class/block/{}", dev.rsplit('/').next()?), Vec::new()).ok()?.into_string().ok()?;
    let disk = link.rsplit('/').nth(1)?;
    let sector = read(&format!("/sys/class/block/{disk}/queue/logical_block_size"))
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&s| s >= 512)
        .unwrap_or(512);
    Some((format!("/dev/{disk}"), sector, link.contains("/usb")))
}

fn read(p: &str) -> Option<String> {
    String::from_utf8(psboot_plugin::read_file(p, usize::MAX).ok()?).ok()
}

/// Its entries' names, without . and ..
pub fn list(dir: &str) -> Vec<String> {
    let Ok(fd) = fs::open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) else {
        return Vec::new();
    };
    let Ok(mut d) = fs::Dir::read_from(&fd) else { return Vec::new() };
    let mut out = Vec::new();
    while let Some(Ok(e)) = d.read() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n != "." && n != ".." {
            out.push(n);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "\\EFI\\Microsoft\\Boot\\bootmgfw.efi";

    fn gpt() -> Part {
        Part::new("0b7e2c7a-5d2f-4b9e-8c1a-6f3e2d1c0b9a", 1, 2048, 204800).unwrap()
    }

    #[test]
    fn signatures() {
        let p = gpt();
        assert!(p.gpt);
        assert_eq!(p.sig[..4], [0x7a, 0x2c, 0x7e, 0x0b]);
        assert_eq!(p.sig[4..8], [0x2f, 0x5d, 0x9e, 0x4b]);
        assert_eq!(p.sig[8..], [0x8c, 0x1a, 0x6f, 0x3e, 0x2d, 0x1c, 0x0b, 0x9a]);
        let m = Part::new("1234abcd-02", 2, 63, 1000).unwrap();
        assert!(!m.gpt);
        assert_eq!(m.sig[..4], [0xcd, 0xab, 0x34, 0x12]);
        assert_eq!(Part::new("nonsense", 1, 0, 0), None);
    }

    #[test]
    fn options() {
        let (p, m) = (gpt(), Part::new("1234abcd-02", 2, 63, 1000).unwrap());
        let b = option("Windows", &p, FILE);
        assert_eq!(parse(&b, &p, FILE), Some(("Windows".into(), true)));
        assert_eq!(parse(&b, &p, "\\EFI\\BOOT\\BOOTX64.EFI").map(|p| p.1), Some(false));
        assert_eq!(parse(&b, &m, FILE).map(|p| p.1), Some(false));
        let other = Part { n: 2, ..m.clone() };
        assert_eq!(parse(&option("x", &m, FILE), &other, FILE).map(|p| p.1), Some(true));
        assert_eq!(parse(&option("x", &m, FILE), &Part { n: 3, ..m }, FILE).map(|p| p.1), Some(false));
        assert_eq!(parse(&b[..20], &p, FILE).map(|p| p.1), None);
        // Inactive: BootNext would not start it.
        let mut off = b.clone();
        off[0] = 0;
        assert_eq!(parse(&off, &p, FILE), Some(("Windows".into(), false)));
        // Two device paths: the firmware starts the first.
        let (first, second) = (option("x", &p, "\\a.efi"), option("x", &p, FILE));
        let mut two = ACTIVE.to_le_bytes().to_vec();
        two.extend(((first.len() + second.len() - 20) as u16).to_le_bytes());
        two.extend([&utf16("x")[..], &first[10..], &second[10..]].concat());
        assert_eq!(parse(&two, &p, "\\a.efi").map(|p| p.1), Some(true));
        assert_eq!(parse(&two, &p, FILE).map(|p| p.1), Some(false));
    }

    /// As Windows makes its own: a whole device path, its file in other case, and data after it.
    #[test]
    fn windows_own() {
        let p = gpt();
        let path = |hd: Vec<u8>| {
            let mut d = vec![2, 1, 12, 0, 0xd0, 0x41, 0x03, 0x0a, 0, 0, 0, 0]; // PciRoot(0)
            d.extend([3, 0x17, 16, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // NVMe
            d.extend(hd);
            let f = utf16("\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI");
            d.extend([4, 4]);
            d.extend(((f.len() + 4) as u16).to_le_bytes());
            d.extend(f);
            d.extend([0x7f, 0xff, 4, 0]);
            d
        };
        let d = path(p.node());
        let mut b = ACTIVE.to_le_bytes().to_vec();
        b.extend((d.len() as u16).to_le_bytes());
        b.extend(utf16("Windows Boot Manager"));
        b.extend(d);
        b.extend(b"WINDOWS\0\x01\0\0\0");
        assert_eq!(parse(&b, &p, FILE), Some(("Windows Boot Manager".into(), true)));
    }

    #[test]
    fn any_case() {
        let dir = std::env::temp_dir().join(format!("psboot-case-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("EFI/Boot")).unwrap();
        std::fs::write(dir.join("EFI/Boot/BOOTX64.efi"), b"MZ").unwrap();
        let d = dir.to_str().unwrap();
        assert_eq!(find_any_case(d, "efi/boot/bootx64.efi"), Some(format!("{d}/EFI/Boot/BOOTX64.efi")));
        assert_eq!(find_any_case(d, "efi/boot/bootaa64.efi"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn variables() {
        let dir = std::env::temp_dir().join(format!("psboot-windows-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let v = Vars(dir.to_str().unwrap());
        let p = gpt();
        v.set("Boot0000", &option("Linux", &Part { sig: [1; 16], ..p.clone() }, "\\EFI\\fedora\\shimx64.efi")).unwrap();
        v.set("BootOrder", &[0, 0]).unwrap();
        // None for it yet: a new one, after it, and that again.
        assert_eq!(v.boot_for(&p, FILE, "Windows (psboot)"), Ok((1, None)));
        assert_eq!(v.boot_for(&p, FILE, "Windows (psboot)"), Ok((1, Some("Windows (psboot)".into()))));
        assert_eq!(v.boots(), [0, 1]);
        // In BootOrder, put there by firmware: gone from it too.
        v.set("BootOrder", &[1, 0, 0, 0]).unwrap();
        v.remove("Windows (psboot)").unwrap();
        assert_eq!((v.boots(), v.order()), (vec![0], vec![0]));
        // Windows' own, which the firmware does not start (inactive): BootNext would be ignored. Then an active one,
        // after another loader's in BootOrder: that, and none made.
        let mut off = option("Windows Boot Manager", &p, FILE);
        off[0] = 0;
        v.set("Boot0002", &off).unwrap();
        assert_eq!(v.boot_for(&p, FILE, "Windows (psboot)"), Ok((1, None)));
        v.remove("Windows (psboot)").unwrap();
        assert_eq!(v.boots(), [0, 2]);
        v.set("Boot0003", &option("Windows Boot Manager", &p, FILE)).unwrap();
        v.set("BootOrder", &[0, 0, 3, 0, 2, 0]).unwrap();
        assert_eq!(v.boot_for(&p, FILE, "Windows (psboot)"), Ok((3, Some("Windows Boot Manager".into()))));
        // psboot's clean-up leaves what is not its own.
        v.remove("Windows (psboot)").unwrap();
        assert_eq!((v.boots(), v.order()), (vec![0, 3, 2], vec![0, 3, 2]));
        // Started by Boot0003: the chain, then that again.
        let c = Chain { part: &p, size: 4096, file: (2048, 100), extents: &[(1 << 20, 4096)] };
        assert!(c.set(&v).is_err());
        v.set("BootCurrent", &[3, 0]).unwrap();
        c.set(&v).unwrap();
        assert_eq!(v.get("BootNext"), Some(vec![3, 0]));
        let b = v.get("PsbootChain").unwrap();
        assert_eq!((&b[..8], b.len()), (&b"PSBCHAIN"[..], 68 + 16));
        assert_eq!((&b[40..48], &b[48..56]), (&4096u64.to_le_bytes()[..], &2048u64.to_le_bytes()[..]));
        let hive = [b"regf".to_vec(), vec![0; 4092], b"hbin".to_vec(), vec![0; 100]].concat();
        Files(&[
            ("EFI/BOOT/BOOTX64.EFI", Source::On(p.clone(), vec![(1 << 20, 4000), (3 << 20, 96)])),
            ("BCD", Source::Bytes(hive)),
        ])
        .set(&v)
        .unwrap();
        let b = v.get("PsbootChain").unwrap();
        assert_eq!(
            (&b[8..16], &b[16..18], &b[18..38]),
            (&[2, 0, 0, 0, 1 << 1, 0, 0, 0][..], &[20, 0][..], &b"EFI/BOOT/BOOTX64.EFI"[..])
        );
        let id = [&1u32.to_le_bytes()[..], &p.sig, &[1, 0, 0, 0]].concat();
        assert_eq!((&b[38..46], b[46], &b[47..71]), (&4096u64.to_le_bytes()[..], 1, &id[..]));
        let at = 71 + 4 + 32;
        assert_eq!((&b[at..at + 2], &b[at + 2..at + 5], b[at + 13]), (&[3, 0][..], &b"BCD"[..], 0));
        let runs = &b[at + 18..];
        assert_eq!(runs, [&[4, 0][..], b"regf", &[0xfc, 0x0f][..], &[4, 0][..], b"hbin", &[100, 0][..]].concat());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn chain_without_boot_next() {
        let dir = std::env::temp_dir().join(format!("psboot-chain-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(format!("BootNext-{GLOBAL}"))).unwrap();
        let v = Vars(dir.to_str().unwrap());
        v.set("BootCurrent", &[3, 0]).unwrap();
        let p = gpt();
        let c = Chain { part: &p, size: 4096, file: (2048, 100), extents: &[(1 << 20, 4096)] };
        assert!(c.set(&v).is_err());
        assert_eq!(v.get(chain::NAME), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
