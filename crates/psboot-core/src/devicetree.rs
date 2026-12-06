//! An entry's own DeviceTree (BLS `devicetree`, a UKI's .dtb) on arm64. kexec_file_load hands the next kernel
//! the running one's, so this is kexec_load's: the kernel, initrd, tree and a few instructions that start the
//! kernel with the tree in x0 (the purgatory), placed in RAM as kexec-tools places them. The tree gets the
//! command line, the initrd and the firmware's UEFI properties of the running kernel's /chosen.
use crate::fdt::{Fdt, Node};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Mutex;

const PAGE: u64 = 4096;
const MIB2: u64 = 2 << 20;

static TREE: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// The tree the next kexec boots with; none: the running kernel's.
pub fn set(dtb: Option<Vec<u8>>) {
    *TREE.lock().unwrap() = dtb;
}

pub fn take() -> Option<Vec<u8>> {
    TREE.lock().unwrap().take()
}

/// RAM as /proc/iomem tells it: its System RAM less what is reserved in it (the UEFI memory map, the tables).
fn ram(iomem: &str) -> Vec<(u64, u64)> {
    fn range(l: &str) -> Option<(u64, u64, &str)> {
        let (r, name) = l.trim().split_once(" : ")?;
        let (a, b) = r.split_once('-')?;
        Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()? + 1, name))
    }
    let mut free: Vec<(u64, u64)> = iomem
        .lines()
        .filter(|l| !l.starts_with(' '))
        .filter_map(range)
        .filter(|r| r.2 == "System RAM")
        .map(|r| (r.0, r.1))
        .collect();
    for (a, b, _) in iomem.lines().filter_map(range).filter(|r| r.2.eq_ignore_ascii_case("reserved")) {
        free = free.into_iter().flat_map(|(s, e)| [(s, e.min(a)), (s.max(b), e)]).filter(|(s, e)| s < e).collect();
    }
    free.sort();
    free
}

/// Where each of `sizes` goes, one after the other, the first at a multiple of 2 MiB plus `offset`, the others at
/// pages: the lowest place they all fit.
fn place(ram: &[(u64, u64)], offset: u64, sizes: &[u64]) -> Option<Vec<u64>> {
    ram.iter().find_map(|&(s, e)| {
        let mut at = s.checked_next_multiple_of(MIB2)?.checked_add(offset)?;
        let mut v = vec![];
        for &n in sizes {
            v.push(at);
            at = at.checked_add(n)?.checked_next_multiple_of(PAGE)?;
        }
        (at <= e).then_some(v)
    })
}

/// The instructions that start an arm64 kernel at `entry` with the tree at `dtb`, as booting.rst asks.
fn purgatory(dtb: u64, entry: u64) -> Vec<u8> {
    let code: [u32; 6] = [
        0x5800_00c0, // ldr x0, dtb
        0xaa1f_03e1, // mov x1, xzr
        0xaa1f_03e2, // mov x2, xzr
        0xaa1f_03e3, // mov x3, xzr
        0x5800_0084, // ldr x4, entry
        0xd61f_0080, // br x4
    ];
    let mut b: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    b.extend(dtb.to_le_bytes());
    b.extend(entry.to_le_bytes());
    b
}

/// `dtb` as the next kernel gets it: the command line, the initrd, the UEFI properties of `running`'s /chosen.
fn chosen(dtb: &[u8], running: Option<&Node>, cmdline: &str, initrd: (u64, u64)) -> io::Result<Fdt> {
    let mut t = Fdt::read(dtb)?;
    let c = t.root.child_mut("chosen");
    c.props.retain(|(n, _)| !n.starts_with("linux,") && !matches!(n.as_str(), "bootargs" | "kaslr-seed" | "rng-seed"));
    c.set("bootargs", [cmdline.as_bytes(), b"\0"].concat());
    if initrd.1 > initrd.0 {
        c.set("linux,initrd-start", initrd.0.to_be_bytes());
        c.set("linux,initrd-end", initrd.1.to_be_bytes());
    }
    for (n, v) in running.iter().flat_map(|r| &r.props).filter(|(n, _)| n.starts_with("linux,uefi-")) {
        c.set(n, v.clone());
    }
    let mut seed = [0u8; 72];
    if crate::seed::getrandom(&mut seed).is_ok() {
        c.set("kaslr-seed", &seed[..8]);
        c.set("rng-seed", &seed[8..]);
    }
    Ok(t)
}

/// The kernel image's offset from 2 MiB and its size in memory (Documentation/arch/arm64/booting.rst).
fn image(k: &[u8]) -> io::Result<(u64, u64)> {
    if k.get(56..60) != Some(b"ARM\x64") {
        return Err(io::Error::other("not an arm64 Image"));
    }
    let u = |i: usize| u64::from_le_bytes(k[i..i + 8].try_into().unwrap());
    Ok(match u(16) {
        0 => (0x80000, k.len() as u64),
        size => (u(8), size),
    })
}

#[repr(C)]
struct Segment {
    buf: *const u8,
    bufsz: usize,
    mem: u64,
    memsz: u64,
}

/// kexec_load of `kernel` (a plain Image), `initrd` and the tree `dtb`.
pub fn load(kernel: &Path, initrd: &Path, cmdline: &str, dtb: &[u8]) -> io::Result<()> {
    let k = crate::read_all(crate::open_file(kernel, 0)?, crate::room())?;
    let i = crate::read_all(crate::open_file(initrd, 0)?, crate::room())?;
    let (offset, size) = image(&k)?;
    let size = size.max(k.len() as u64);
    let running = fs::read("/sys/firmware/fdt").ok().and_then(|b| Fdt::read(&b).ok());
    let running = running.as_ref().and_then(|t| t.root.child("chosen"));
    // The tree's size once changed: room for it, and then where the initrd ends.
    let room = chosen(dtb, running, cmdline, (1, 2))?.write().len() as u64 + PAGE;
    let ram = ram(&fs::read_to_string("/proc/iomem")?);
    let at = place(&ram, offset, &[size, i.len() as u64, room, PAGE])
        .ok_or_else(|| io::Error::other("no room in RAM for the kernel, its initrd and DeviceTree"))?;
    let tree = chosen(dtb, running, cmdline, (at[1], at[1] + i.len() as u64))?.write();
    let entry = purgatory(at[2], at[0]);
    let parts: [(&[u8], u64, u64); 4] =
        [(&k, at[0], size), (&i, at[1], i.len() as u64), (&tree, at[2], room), (&entry, at[3], PAGE)];
    let segments: Vec<Segment> = parts
        .iter()
        .filter(|p| p.2 > 0)
        .map(|&(b, mem, n)| Segment { buf: b.as_ptr(), bufsz: b.len(), mem, memsz: n.next_multiple_of(PAGE) })
        .collect();
    let r = unsafe { libc::syscall(libc::SYS_kexec_load, at[3], segments.len(), segments.as_ptr(), 0) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_and_places() {
        let iomem = "00000000-03ffffff : 0.flash flash@0\n40000000-bfffffff : System RAM\n  40210000-4185ffff : Kernel code\n  \
                     40400000-405fffff : reserved\nc0000000-c0ffffff : reserved\n";
        assert_eq!(ram(iomem), [(0x4000_0000, 0x4040_0000), (0x4060_0000, 0xc000_0000)]);
        let at = place(&ram(iomem), 0, &[0x30_0000, 5000, 100, PAGE]).unwrap();
        assert_eq!(at, [0x4000_0000, 0x4030_0000, 0x4030_2000, 0x4030_3000]);
        let at = place(&ram(iomem), 0, &[0x50_0000, 5000, 100, PAGE]).unwrap();
        assert_eq!(at, [0x4060_0000, 0x40b0_0000, 0x40b0_2000, 0x40b0_3000]);
        assert!(place(&ram(iomem), 0, &[0x8000_0000]).is_none() && place(&ram(iomem), u64::MAX, &[1]).is_none());
        assert_eq!(purgatory(1, 2).len(), 40);
    }

    #[test]
    fn chosen_kept() {
        let mut t = Fdt { reserved: vec![], boot_cpu: 0, root: Node::default() };
        t.root.child_mut("chosen").set("linux,initrd-start", 9u64.to_be_bytes());
        let mut running = Node::default();
        running.set("linux,uefi-system-table", 7u64.to_be_bytes());
        running.set("bootargs", b"old\0");
        let c = chosen(&t.write(), Some(&running), "quiet", (0x1000, 0x2000)).unwrap();
        let c = c.root.child("chosen").unwrap();
        assert_eq!(c.prop("bootargs"), Some(&b"quiet\0"[..]));
        assert_eq!(c.prop("linux,uefi-system-table"), Some(&7u64.to_be_bytes()[..]));
        assert_eq!(c.prop("linux,initrd-start"), Some(&0x1000u64.to_be_bytes()[..]));
    }
}
