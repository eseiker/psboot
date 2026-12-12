//! Which file system a device holds, from its superblock.
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub struct Fs {
    pub kind: &'static str,
    pub label: String,
    pub uuid: String,
}

/// How many bytes [`fs_in`] looks at.
pub const PROBE: usize = 0x11000;
/// The most read past them for a label.
const LABEL_READ: u64 = 64 << 10;

/// `n` little-endian bytes of `b` at `at`, when `b` has them.
fn le(b: &[u8], at: usize, n: usize) -> Option<u64> {
    Some(b.get(at..at.checked_add(n)?)?.iter().rev().fold(0, |v, &x| v << 8 | x as u64))
}

fn utf16(b: &[u8]) -> String {
    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u)
}

fn uuid(b: &[u8]) -> String {
    let h = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", h(&b[0..4]), h(&b[4..6]), h(&b[6..8]), h(&b[8..10]), h(&b[10..16]))
}

/// The volume's modification time, digits as blkid splits them; none when it is not all letters and digits, as
/// it goes into UUID= on command lines and in unit files.
fn iso_uuid(d: &[u8]) -> String {
    if !d.iter().all(u8::is_ascii_alphanumeric) {
        return String::new();
    }
    let t = |r: core::ops::Range<usize>| String::from_utf8_lossy(&d[r]).into_owned();
    format!("{}-{}-{}-{}-{}-{}-{}", t(0..4), t(4..6), t(6..8), t(8..10), t(10..12), t(12..14), t(14..16))
}

/// A serial number as FAT and exFAT write it: `XXXX-XXXX`.
fn serial(id: u64) -> String {
    format!("{:04X}-{:04X}", id >> 16 & 0xffff, id & 0xffff)
}

/// ext4, btrfs, xfs, vfat, exfat, ntfs or iso9660 from the first [`PROBE`] bytes; exfat's and ntfs' labels are
/// elsewhere.
pub fn fs_in(b: &[u8]) -> Option<Fs> {
    let text =
        |r: &[u8]| String::from_utf8_lossy(r.split(|&c| c == 0).next().unwrap_or_default()).trim_end().to_string();
    let b = b.get(..PROBE)?;
    let sb = &b[1024..];
    if sb[0x38..0x3a] == [0x53, 0xef] {
        return Some(Fs { kind: "ext4", label: text(&sb[0x78..0x88]), uuid: uuid(&sb[0x68..0x78]) });
    }
    if &b[0x10040..0x10048] == b"_BHRfS_M" {
        return Some(Fs { kind: "btrfs", label: text(&b[0x1012b..0x1022b]), uuid: uuid(&b[0x10020..0x10030]) });
    }
    if &b[..4] == b"XFSB" {
        return Some(Fs { kind: "xfs", label: text(&b[0x6c..0x78]), uuid: uuid(&b[0x20..0x30]) });
    }
    if &b[3..11] == b"EXFAT   " {
        return Some(Fs { kind: "exfat", label: String::new(), uuid: serial(le(b, 0x64, 4)?) });
    }
    if &b[3..11] == b"NTFS    " {
        return Some(Fs { kind: "ntfs", label: String::new(), uuid: format!("{:016X}", le(b, 0x48, 8)?) });
    }
    if &b[0x8000..0x8006] == b"\x01CD001" {
        return Some(Fs { kind: "iso9660", label: text(&b[0x8028..0x8048]), uuid: iso_uuid(&b[0x832d..0x833d]) });
    }
    if b[0x1fe..0x200] == [0x55, 0xaa] {
        let at = if &b[0x52..0x57] == b"FAT32" {
            0x43
        } else if &b[0x36..0x39] == b"FAT" {
            0x27
        } else {
            return None;
        };
        let label = text(&b[at + 4..at + 15]);
        let label = if label == "NO NAME" { String::new() } else { label };
        return Some(Fs { kind: "vfat", label, uuid: serial(le(b, at, 4)?) });
    }
    None
}

pub fn probe(dev: &Path) -> Option<Fs> {
    let mut b = vec![0; PROBE];
    let f = File::open(dev).ok()?;
    f.read_exact_at(&mut b, 0).ok()?;
    let mut fs = fs_in(&b)?;
    let label = match fs.kind {
        "exfat" => exfat_label(&f, &b),
        "ntfs" => ntfs_label(&f, &b),
        _ => None,
    };
    if let Some(l) = label {
        fs.label = l;
    }
    Some(fs)
}

/// Where a swap area's signature ends: its first page, of 4 to 64 KiB as the kernel that wrote it had.
const SWAP_PAGES: [usize; 5] = [4 << 10, 8 << 10, 16 << 10, 32 << 10, 64 << 10];
/// What the kernel or uswsusp puts there in place of SWAPSPACE2 as it hibernates, as blkid knows them.
const HIBERNATED: [&[u8; 9]; 3] = [b"S1SUSPEND", b"S2SUSPEND", b"ULSUSPEND"];

/// Whether `b`, the start of a device, is a swap area a system hibernated to.
pub fn hibernated_in(b: &[u8]) -> bool {
    SWAP_PAGES.iter().filter_map(|&page| b.get(page - 10..page - 1)).any(|sig| HIBERNATED.iter().any(|h| sig == *h))
}

/// [`hibernated_in`] for the device `dev`.
pub fn hibernated(dev: &Path) -> bool {
    let mut b = Vec::with_capacity(SWAP_PAGES[4]);
    File::open(dev).and_then(|f| f.take(SWAP_PAGES[4] as u64).read_to_end(&mut b)).is_ok() && hibernated_in(&b)
}

/// The volume label entry in the root directory's first cluster.
fn exfat_label(f: &File, b: &[u8]) -> Option<String> {
    let (sector, cluster) = (u32::from(*b.get(0x6c)?), u32::from(*b.get(0x6d)?));
    // As the spec has them: 512-byte to 4 KiB sectors, clusters of up to 32 MiB.
    if !(9..=12).contains(&sector) || sector + cluster > 25 {
        return None;
    }
    let (heap, root) = (le(b, 0x58, 4)?, le(b, 0x60, 4)?.checked_sub(2)?);
    let at = heap.checked_add(root << cluster)? << sector;
    let mut dir = vec![0; (1u64 << (sector + cluster)).min(LABEL_READ) as usize];
    f.read_exact_at(&mut dir, at).ok()?;
    let e = dir.chunks_exact(32).take_while(|e| e[0] != 0).find(|e| e[0] == 0x83)?;
    let n = (e[1] as usize).min(11);
    Some(utf16(&e[2..2 + 2 * n]))
}

/// The volume name attribute of $Volume, the MFT's fourth record.
fn ntfs_label(f: &File, b: &[u8]) -> Option<String> {
    let cluster = le(b, 0xb, 2)?.checked_mul(le(b, 0xd, 1)?)?;
    // Clusters per record, or a negative n for 2^-n bytes.
    let size = match *b.get(0x40)? as i8 {
        n @ -31..=-1 => 1u64 << -n,
        n @ 1.. => n as u64 * cluster,
        _ => return None,
    };
    let mut r = vec![0; size.min(LABEL_READ) as usize];
    let at = le(b, 0x30, 8)?.checked_mul(cluster)?.checked_add(size.checked_mul(3)?)?;
    f.read_exact_at(&mut r, at).ok()?;
    if r.get(..4)? != b"FILE" {
        return None;
    }
    let mut at = le(&r, 0x14, 2)? as usize;
    while at + 0x18 <= r.len() {
        let (kind, len) = (le(&r, at, 4)?, le(&r, at + 4, 4)? as usize);
        if kind == 0xffff_ffff || len == 0 {
            return None;
        }
        if kind == 0x60 {
            let (n, from) = (le(&r, at + 0x10, 4)? as usize, at + le(&r, at + 0x14, 2)? as usize);
            return Some(utf16(r.get(from..from.checked_add(n)?)?));
        }
        at = at.checked_add(len)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn file_systems() {
        let dir = std::env::temp_dir().join(format!("psboot-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (kind, mkfs, size, label, uuid) in [
            (
                "ext4",
                &["mke2fs", "-q", "-F", "-t", "ext4", "-L", "r1", "-U", "11111111-2222-3333-4444-555555555555"][..],
                "8M",
                "r1",
                "11111111-2222-3333-4444-555555555555",
            ),
            ("vfat", &["mkfs.vfat", "-n", "BOOT", "-i", "1234ABCD", "-C"][..], "8192", "BOOT", "1234-ABCD"),
            // Its serial is random.
            ("exfat", &["mkfs.exfat", "-L", "Sticks"][..], "", "Sticks", ""),
            ("ntfs", &["mkntfs", "-q", "-F", "-f", "-L", "Windows"][..], "", "Windows", ""),
            (
                "iso9660",
                &["xorriso", "-volid", "LIVE", "-volume_date", "c", "2024042312345600", "-outdev"][..],
                "",
                "LIVE",
                "2024-04-23-12-34-56-00",
            ),
        ] {
            let f = dir.join(kind);
            if kind == "exfat" || kind == "ntfs" {
                std::fs::File::create(&f).unwrap().set_len(8 << 20).unwrap();
            }
            let size = if size.is_empty() { None } else { Some(size) };
            let mut c = Command::new(mkfs[0]);
            c.args(&mkfs[1..]).arg(&f).args(size).stderr(std::process::Stdio::null());
            if kind == "iso9660" {
                c.args(["-map", env!("CARGO_MANIFEST_DIR"), "/"]);
            }
            assert!(c.stdout(std::process::Stdio::null()).status().unwrap().success(), "{kind}");
            let fs = probe(&f).unwrap();
            let got = if uuid.is_empty() { "" } else { fs.uuid.as_str() };
            assert_eq!((fs.kind, fs.label.as_str(), got), (kind, label, uuid));
            assert_eq!(
                fs.uuid.len(),
                [("exfat", 9), ("ntfs", 16)].iter().find(|k| k.0 == kind).map_or(uuid.len(), |k| k.1)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Superblocks of every kind with garbage around their magic, whole or cut short: no panic.
    #[test]
    fn garbage() {
        let path = std::env::temp_dir().join(format!("psboot-probe-garbage-{}", std::process::id()));
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = |n: usize| {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect::<Vec<u8>>()
        };
        let magics: [&[(usize, &[u8])]; 8] = [
            &[(1024 + 0x38, b"\x53\xef")],
            &[(0x10040, b"_BHRfS_M")],
            &[(0, b"XFSB")],
            &[(3, b"EXFAT   ")],
            &[(3, b"NTFS    ")],
            &[(0x8000, b"\x01CD001")],
            &[(0x52, b"FAT32"), (0x1fe, b"\x55\xaa")],
            &[(0x36, b"FAT"), (0x1fe, b"\x55\xaa")],
        ];
        for magic in magics {
            for round in 0..8 {
                let mut b = noise(PROBE + 4096);
                for (at, m) in magic {
                    b[*at..at + m.len()].copy_from_slice(m);
                }
                if round % 2 == 1 {
                    // Zeros where sizes and offsets are.
                    b[0x0b..0x70].fill(0);
                }
                for cut in [0, 1, 512, 0x6d, 0x8000, PROBE - 1, PROBE, b.len()] {
                    let _ = fs_in(&b[..cut]);
                    std::fs::write(&path, &b[..cut]).unwrap();
                    let _ = probe(&path);
                }
                let f = File::open(&path).unwrap();
                for x in 0..=255u8 {
                    for y in [0, 1, 4, 12, 16, 25, 63, 64, 128, 255] {
                        let (mut e, mut n) = (b.clone(), b.clone());
                        (e[0x6c], e[0x6d]) = (x, y);
                        (n[0x40], n[0x0d]) = (x, y);
                        let _ = (exfat_label(&f, &e), ntfs_label(&f, &n));
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn iso_uuid_is_letters_and_digits() {
        assert_eq!(iso_uuid(b"2024042312345600"), "2024-04-23-12-34-56-00");
        assert_eq!(iso_uuid(b"2024042312345\n00"), "");
        assert_eq!(iso_uuid(b"20240423 ExecSt"), "");
        assert_eq!(iso_uuid(&[0; 16]), "");
    }

    /// A swap area's last ten bytes of its first page: SWAPSPACE2 as mkswap writes it, S1SUSPEND as Linux
    /// hibernates to it, at each page size; cut short; elsewhere.
    #[test]
    fn hibernated_swap() {
        let swap = |page: usize, sig: &[u8]| {
            let mut b = vec![0; 64 << 10];
            b[page - 10..page - 10 + sig.len()].copy_from_slice(sig);
            b
        };
        for page in SWAP_PAGES {
            assert!(!hibernated_in(&swap(page, b"SWAPSPACE2")));
            assert!(hibernated_in(&swap(page, b"S1SUSPEND\0")));
            assert!(hibernated_in(&swap(page, b"ULSUSPEND")));
            assert!(!hibernated_in(&swap(page, b"S1SUSPEND\0")[..page - 2]));
        }
        assert!(!hibernated_in(&swap(4096 + 512, b"S1SUSPEND\0")));
        assert!(!hibernated_in(&[]));
    }
}
