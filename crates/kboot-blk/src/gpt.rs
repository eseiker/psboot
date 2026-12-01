//! GPT: reading a disk's or a disk image's, and what writing one takes.
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Discoverable Partitions Specification.
pub const XBOOTLDR: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";
pub const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
pub const ROOT_X86_64: &str = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709";
pub const ROOT_AARCH64: &str = "b921b045-1df0-41c3-af44-4c6f280d3fae";
/// This machine's root.
pub const ROOT: &str = if cfg!(target_arch = "aarch64") { ROOT_AARCH64 } else { ROOT_X86_64 };
pub const LINUX_DATA: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";

pub const SIGNATURE: &[u8] = b"EFI PART";

pub fn le(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n].iter().rev().fold(0, |v, &x| v << 8 | x as u64)
}

pub fn put(b: &mut [u8], at: usize, v: u64, n: usize) {
    b[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
}

pub fn crc32(b: &[u8]) -> u32 {
    !b.iter()
        .fold(!0u32, |c, &x| (0..8).fold(c ^ x as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
}

/// The bytes of a GUID as they are on disk.
pub fn guid_bytes(g: &str) -> [u8; 16] {
    let hex = g.replace('-', "");
    let h: Vec<u8> =
        (0..16).map(|i| hex.get(i * 2..i * 2 + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0)).collect();
    let mut b = [0; 16];
    for (i, &j) in [3, 2, 1, 0, 5, 4, 7, 6].iter().enumerate() {
        b[i] = h[j];
    }
    b[8..].copy_from_slice(&h[8..]);
    b
}

fn guid(b: &[u8]) -> String {
    let h = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let le = |r: &[u8]| h(&r.iter().rev().copied().collect::<Vec<_>>());
    format!("{}-{}-{}-{}-{}", le(&b[0..4]), le(&b[4..6]), le(&b[6..8]), h(&b[8..10]), h(&b[10..16]))
}

pub struct Entry {
    pub n: u32,
    pub kind: String,
    pub uuid: String,
    pub name: String,
    pub first_lba: u64,
    pub last_lba: u64,
}

/// Where a header says its entries are: their LBA, how many, the size of one.
fn header(h: &[u8]) -> Option<(u64, usize, usize)> {
    let there = h.len() >= 92 && &h[..8] == SIGNATURE;
    there.then(|| (le(h, 72, 8), le(h, 80, 4).min(256) as usize, le(h, 84, 4) as usize)).filter(|h| h.2 >= 128)
}

fn used(entries: &[u8], size: usize) -> Vec<Entry> {
    entries
        .chunks_exact(size)
        .enumerate()
        .filter(|(_, e)| e[..16].iter().any(|&b| b != 0))
        .map(|(i, e)| {
            let name: Vec<u16> =
                e[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            Entry {
                n: i as u32 + 1,
                kind: guid(&e[..16]),
                uuid: guid(&e[16..32]),
                name: String::from_utf16_lossy(&name),
                first_lba: le(e, 32, 8),
                last_lba: le(e, 40, 8),
            }
        })
        .collect()
}

/// The PS5 kernel's GPT header on an M.2 SSD: after PS5 OS's first 32 MiB.
pub const PS5_HEADER_LBA: u64 = 65537;

fn table_at(f: &File, lba: u64, sector: u64) -> Option<Vec<Entry>> {
    // Whole sectors: PS5 OS's disk devices read nothing less.
    let mut h = vec![0; sector as usize];
    f.read_exact_at(&mut h, lba * sector).ok()?;
    let (at, n, size) = header(&h)?;
    let mut e = vec![0; (n * size).next_multiple_of(sector as usize)];
    f.read_exact_at(&mut e, at * sector).ok()?;
    Some(used(&e[..n * size], size))
}

/// The used entries of a disk's GPT, the PS5 M.2 SSD's (LBA 65537) too.
pub fn table(disk: &Path, sector: u64) -> Vec<Entry> {
    let Ok(f) = File::open(disk) else { return vec![] };
    [1, PS5_HEADER_LBA].into_iter().find_map(|lba| table_at(&f, lba, sector)).unwrap_or_default()
}

/// The entries of a GPT only the PS5 kernel reads (at LBA 65537), none for
/// a disk with an ordinary one.
pub fn ps5_table(disk: &Path, sector: u64) -> Option<Vec<Entry>> {
    let f = File::open(disk).ok()?;
    match table_at(&f, 1, sector) {
        Some(_) => None,
        None => table_at(&f, PS5_HEADER_LBA, sector),
    }
}

/// The used entries of the GPT at the start of a disk image with 512-byte
/// sectors. None: no GPT, or its entries are not within `start`.
pub fn in_image(start: &[u8]) -> Option<Vec<Entry>> {
    let (at, n, size) = header(start.get(512..1024)?)?;
    let at = usize::try_from(at).ok()?.checked_mul(512)?;
    Some(used(start.get(at..at.checked_add(n * size)?)?, size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn guids() {
        assert_eq!(guid(&guid_bytes(ROOT_X86_64)), ROOT_X86_64);
    }

    #[test]
    fn tables() {
        let img = std::env::temp_dir().join(format!("ps5-gpt-{}.img", std::process::id()));
        File::create(&img).unwrap().set_len(8 << 20).unwrap();
        let mut c = Command::new("sfdisk").args(["--quiet"]).arg(&img).stdin(Stdio::piped()).spawn().unwrap();
        let script = format!(
            "label: gpt\nstart=2048, size=4096, type={ROOT_X86_64}, name=ps5root, uuid=01234567-89ab-cdef-0123-456789abcdef\nstart=6144, size=2048, type=uefi, name=ps5boot\n"
        );
        c.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
        let start = std::fs::read(&img).unwrap();
        for t in [table(&img, 512), in_image(&start[..1 << 20]).unwrap()] {
            assert_eq!(t.len(), 2);
            assert_eq!(
                (t[0].n, t[0].kind.as_str(), t[0].uuid.as_str(), t[0].name.as_str()),
                (1, ROOT_X86_64, "01234567-89ab-cdef-0123-456789abcdef", "ps5root")
            );
            assert_eq!((t[1].n, t[1].kind.as_str(), t[1].name.as_str()), (2, ESP, "ps5boot"));
            assert_eq!((t[0].first_lba, t[0].last_lba, t[1].first_lba), (2048, 6143, 6144));
        }
        assert!(in_image(&start[..1024]).is_none());
        assert!(in_image(&[0; 4096]).is_none());
        let _ = std::fs::remove_file(&img);
    }
}
