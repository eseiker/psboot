//! GPT: reading a disk's or a disk image's, and what writing one takes.
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Discoverable Partitions Specification.
pub const XBOOTLDR: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";
pub const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
pub const ROOT_X86_64: &str = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709";
pub const ROOT_AARCH64: &str = "b921b045-1df0-41c3-af44-4c6f280d3fae";
/// This machine's root; empty for an architecture the specification has none for.
pub const ROOT: &str = if cfg!(target_arch = "x86_64") {
    ROOT_X86_64
} else if cfg!(target_arch = "aarch64") {
    ROOT_AARCH64
} else if cfg!(target_arch = "x86") {
    "44479540-f297-41b2-9af7-d131d5f0458a"
} else if cfg!(target_arch = "arm") {
    "69dad710-2ce4-4e3c-b16c-21a1d49abed3"
} else if cfg!(target_arch = "riscv32") {
    "60d5a7fe-8e7d-435c-b714-3dd8162144e1"
} else if cfg!(target_arch = "riscv64") {
    "72ec70a6-cf74-40e6-bd49-4bda08e8f224"
} else if cfg!(target_arch = "loongarch64") {
    "77055800-792c-4f94-b39a-98c91b762bb6"
} else if cfg!(all(target_arch = "mips", target_endian = "little")) {
    "37c58c8a-d913-4156-a25f-48b1b64e07f0"
} else if cfg!(all(target_arch = "mips64", target_endian = "little")) {
    "700bda43-7a34-4507-b179-eeb93d7a7ca3"
} else if cfg!(target_arch = "powerpc") {
    "1de3f1ef-fa98-47b5-8dcd-4a860a654d78"
} else if cfg!(all(target_arch = "powerpc64", target_endian = "little")) {
    "c31c45e6-3f39-412e-80fb-4809c4980599"
} else if cfg!(target_arch = "powerpc64") {
    "912ade1d-a839-4913-8964-a10eee08fbd2"
} else if cfg!(target_arch = "s390x") {
    "5eead9a9-fe09-4a1e-a1d7-520d00531306"
} else {
    ""
};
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

/// A GUID as it is written: its first three fields little-endian.
pub fn guid(b: &[u8]) -> String {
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

/// The most bytes of entries read: 8192 of the usual 128 bytes.
const ENTRIES_MAX: usize = 1 << 20;

/// What a header says of its entries.
struct Header {
    /// The LBA it says it is at.
    lba: u64,
    /// Its entries' LBA, how many, the size of one.
    at: u64,
    n: usize,
    size: usize,
    /// The entries' CRC32, when the header's own is right.
    crc: Option<u32>,
}

fn header(h: &[u8]) -> Option<Header> {
    if h.len() < 92 || &h[..8] != SIGNATURE {
        return None;
    }
    let len = le(h, 12, 4) as usize;
    let crc = h.get(..len).filter(|_| len >= 92).is_some_and(|own| {
        let mut own = own.to_vec();
        own[16..20].fill(0);
        crc32(&own) as u64 == le(h, 16, 4)
    });
    let (n, size) = (le(h, 80, 4) as usize, le(h, 84, 4) as usize);
    (128..=4096).contains(&size).then(|| Header {
        lba: le(h, 24, 8),
        at: le(h, 72, 8),
        n: n.min(ENTRIES_MAX / size),
        size,
        crc: crc.then(|| le(h, 88, 4) as u32).filter(|_| n * size <= ENTRIES_MAX),
    })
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

/// A header [`table`] also looks for when LBA 1 has none (0: none).
static ALSO_AT: AtomicU64 = AtomicU64::new(0);

/// Have [`table`] look for a header at `lba` too, for disks that keep it there.
pub fn also_at(lba: u64) {
    ALSO_AT.store(lba, Ordering::Relaxed);
}

/// The used entries of the GPT whose header is at `lba`, as UEFI checks them when `checked`: the CRC32s, and
/// that the header says it is at `lba`.
fn read_at(f: &File, lba: u64, sector: u64, checked: bool) -> Option<Vec<Entry>> {
    // Whole sectors: some disk devices read nothing less.
    let mut h = vec![0; sector as usize];
    f.read_exact_at(&mut h, lba.checked_mul(sector)?).ok()?;
    let h = header(&h)?;
    if checked && (h.crc.is_none() || h.lba != lba) {
        return None;
    }
    let mut e = vec![0; (h.n * h.size).next_multiple_of(sector as usize)];
    f.read_exact_at(&mut e, h.at.checked_mul(sector)?).ok()?;
    let e = &e[..h.n * h.size];
    if checked && h.crc != Some(crc32(e)) {
        return None;
    }
    Some(used(e, h.size))
}

/// The used entries of the GPT whose header is at `lba`, CRC32s unchecked: for headers where UEFI puts none.
pub fn table_at(f: &File, lba: u64, sector: u64) -> Option<Vec<Entry>> {
    read_at(f, lba, sector, false)
}

/// The used entries of the GPT on `f`: its primary header's, else its backup's at the last LBA, each checked as
/// UEFI does.
pub fn read(f: &File, sector: u64) -> Option<Vec<Entry>> {
    let last = (f.metadata().ok()?.len().max(seek_end(f)) / sector).checked_sub(1);
    read_at(f, 1, sector, true).or_else(|| read_at(f, last?, sector, true))
}

/// A block device's size: its metadata says 0.
fn seek_end(f: &File) -> u64 {
    use std::io::Seek;
    let mut f = f;
    f.seek(std::io::SeekFrom::End(0)).unwrap_or(0)
}

/// The used entries of a disk's GPT ([`read`]), else of the header [`also_at`] names.
pub fn table(disk: &Path, sector: u64) -> Vec<Entry> {
    let Ok(f) = File::open(disk) else { return vec![] };
    let also = ALSO_AT.load(Ordering::Relaxed);
    read(&f, sector).or_else(|| (also != 0).then(|| table_at(&f, also, sector)).flatten()).unwrap_or_default()
}

/// The used entries of the GPT at the start of a disk image with 512-byte
/// sectors. None: no GPT, or its entries are not within `start`.
pub fn in_image(start: &[u8]) -> Option<Vec<Entry>> {
    let h = header(start.get(512..1024)?).filter(|h| h.lba == 1)?;
    let at = usize::try_from(h.at).ok()?.checked_mul(512)?;
    let e = start.get(at..at.checked_add(h.n * h.size)?)?;
    (h.crc? == crc32(e)).then(|| used(e, h.size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::FileExt;
    use std::process::{Command, Stdio};

    #[test]
    fn guids() {
        assert_eq!(guid(&guid_bytes(ROOT_X86_64)), ROOT_X86_64);
        assert_eq!(guid(&guid_bytes(ROOT)), ROOT);
    }

    #[test]
    fn tables() {
        let img = std::env::temp_dir().join(format!("psboot-gpt-{}.img", std::process::id()));
        File::create(&img).unwrap().set_len(8 << 20).unwrap();
        let mut c = Command::new("sfdisk").args(["--quiet"]).arg(&img).stdin(Stdio::piped()).spawn().unwrap();
        let script = format!(
            "label: gpt\nstart=2048, size=4096, type={ROOT_X86_64}, name=root1, uuid=01234567-89ab-cdef-0123-456789abcdef\nstart=6144, size=2048, type=uefi, name=esp\n"
        );
        c.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
        let start = std::fs::read(&img).unwrap();
        for t in [table(&img, 512), in_image(&start[..1 << 20]).unwrap()] {
            assert_eq!(t.len(), 2);
            assert_eq!(
                (t[0].n, t[0].kind.as_str(), t[0].uuid.as_str(), t[0].name.as_str()),
                (1, ROOT_X86_64, "01234567-89ab-cdef-0123-456789abcdef", "root1")
            );
            assert_eq!((t[1].n, t[1].kind.as_str(), t[1].name.as_str()), (2, ESP, "esp"));
            assert_eq!((t[0].first_lba, t[0].last_lba, t[1].first_lba), (2048, 6143, 6144));
        }
        assert!(in_image(&start[..1024]).is_none());
        assert!(in_image(&[0; 4096]).is_none());
        let mut h = start[512..1024].to_vec();
        assert_eq!(header(&h).map(|h| (h.n, h.size, h.crc.is_some())), Some((128, 128, true)));
        put(&mut h, 84, 0xffff_ffff, 4);
        assert!(header(&h).is_none());

        // A primary header or entries that fail their CRC32: the backup's, at the last LBA.
        let f = File::options().read(true).write(true).open(&img).unwrap();
        let names = || table(&img, 512).iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        f.write_all_at(b"X", 2 * 512 + 56).unwrap();
        assert!(in_image(&std::fs::read(&img).unwrap()[..1 << 20]).is_none());
        assert_eq!(names(), ["root1", "esp"]);
        f.write_all_at(&start[2 * 512..3 * 512], 2 * 512).unwrap();
        f.write_all_at(b"X", 512 + 40).unwrap();
        assert_eq!(names(), ["root1", "esp"]);
        let last = (8 << 20) - 512;
        f.write_all_at(b"X", last + 40).unwrap();
        assert!(names().is_empty());
        // Whatever is at the LBA also_at names, as it is.
        f.write_all_at(&start[512..1024], 100 * 512).unwrap();
        also_at(100);
        assert_eq!(names(), ["root1", "esp"]);
        also_at(0);
        let _ = std::fs::remove_file(&img);
    }
}
