//! GPT: reading a disk's or a disk image's, and writing one.
use std::fs::File;
#[cfg(feature = "write")]
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::OnceLock;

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

/// A partition: a used slot of the table.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Its slot, from 1: the partition's number.
    pub n: u32,
    pub kind: String,
    pub uuid: String,
    pub name: String,
    pub first_lba: u64,
    pub last_lba: u64,
    /// Its attribute bits (0: required, 1: no block I/O protocol, 2: legacy BIOS bootable, 48-63: the type's).
    pub attrs: u64,
}

/// The most bytes of entries read: 8192 of the usual 128 bytes.
const ENTRIES_MAX: usize = 1 << 20;

/// What a header says of its entries.
struct Header {
    /// The LBA it says it is at, and the other header's.
    lba: u64,
    alt: u64,
    /// The first and last LBA partitions may use.
    usable: (u64, u64),
    disk_guid: String,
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
        alt: le(h, 32, 8),
        usable: (le(h, 40, 8), le(h, 48, 8)),
        disk_guid: guid(&h[56..72]),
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
                attrs: le(e, 48, 8),
            }
        })
        .collect()
}

/// Asked of a disk without a GPT where UEFI puts one: the LBA of a header its platform keeps elsewhere.
static ELSEWHERE: OnceLock<fn(&Path) -> Option<u64>> = OnceLock::new();

/// Has [`table`] ask `f` about each such disk; the first `f` given stays.
pub fn elsewhere(f: fn(&Path) -> Option<u64>) {
    let _ = ELSEWHERE.set(f);
}

/// The header at `lba` and its entries' bytes, as UEFI checks them when `checked`: the CRC32s, and that the header
/// says it is at `lba`.
fn header_at(f: &File, lba: u64, sector: u64, checked: bool) -> Option<(Header, Vec<u8>)> {
    // Whole sectors: some disk devices read nothing less.
    let mut h = vec![0; sector as usize];
    f.read_exact_at(&mut h, lba.checked_mul(sector)?).ok()?;
    let h = header(&h)?;
    if checked && (h.crc.is_none() || h.lba != lba) {
        return None;
    }
    let mut e = vec![0; (h.n * h.size).next_multiple_of(sector as usize)];
    f.read_exact_at(&mut e, h.at.checked_mul(sector)?).ok()?;
    e.truncate(h.n * h.size);
    if checked && h.crc != Some(crc32(&e)) {
        return None;
    }
    Some((h, e))
}

/// The used entries of the GPT whose header is at `lba`, checked as UEFI checks one ([`header_at`]).
pub fn read_at(f: &File, lba: u64, sector: u64) -> Option<Vec<Entry>> {
    header_at(f, lba, sector, true).map(|(h, e)| used(&e, h.size))
}

/// The used entries of whatever header is at `lba`, nothing checked: to tell what a disk holds, not to trust it.
pub fn table_at(f: &File, lba: u64, sector: u64) -> Option<Vec<Entry>> {
    header_at(f, lba, sector, false).map(|(h, e)| used(&e, h.size))
}

/// The used entries of the GPT on `f`: its primary header's, else its backup's at the last LBA, each checked as
/// UEFI does.
pub fn read(f: &File, sector: u64) -> Option<Vec<Entry>> {
    let last = (f.metadata().ok()?.len().max(seek_end(f)) / sector).checked_sub(1);
    read_at(f, 1, sector).or_else(|| read_at(f, last?, sector))
}

/// A block device's size: its metadata says 0.
fn seek_end(f: &File) -> u64 {
    use std::io::Seek;
    let mut f = f;
    f.seek(std::io::SeekFrom::End(0)).unwrap_or(0)
}

/// The used entries of a disk's GPT ([`read`]), else of the one [`elsewhere`] knows for this disk.
pub fn table(disk: &Path, sector: u64) -> Vec<Entry> {
    table_or(disk, sector, &|d| ELSEWHERE.get().and_then(|f| f(d)))
}

/// [`table`], `elsewhere` naming the LBA of the disk's other header; that GPT is checked like any.
pub fn table_or(disk: &Path, sector: u64, elsewhere: &dyn Fn(&Path) -> Option<u64>) -> Vec<Entry> {
    let Ok(f) = File::open(disk) else { return vec![] };
    read(&f, sector).or_else(|| read_at(&f, elsewhere(disk)?, sector)).unwrap_or_default()
}

/// The used entries of the GPT at the start of a disk image with 512-byte
/// sectors. None: no GPT, or its entries are not within `start`.
pub fn in_image(start: &[u8]) -> Option<Vec<Entry>> {
    let h = header(start.get(512..1024)?).filter(|h| h.lba == 1)?;
    let at = usize::try_from(h.at).ok()?.checked_mul(512)?;
    let e = start.get(at..at.checked_add(h.n * h.size)?)?;
    (h.crc? == crc32(e)).then(|| used(e, h.size))
}

/// A GUID as it is written, checked: None for anything else.
pub fn parse_guid(g: &str) -> Option<[u8; 16]> {
    let b = g.as_bytes();
    let ok = b.len() == 36
        && b.iter()
            .enumerate()
            .all(|(i, c)| if [8, 13, 18, 23].contains(&i) { *c == b'-' } else { c.is_ascii_hexdigit() });
    ok.then(|| guid_bytes(g))
}

/// Where [`write`] puts a GPT, and what its header says besides the partitions.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// 512 or 4096.
    pub sector: u64,
    /// The protective MBR's LBA, the primary header in the next and its entries after that: 0, unless a platform
    /// keeps its GPT further in.
    pub start: u64,
    /// The backup header's LBA, its entries before it: the disk's last LBA, usually.
    pub backup: u64,
    /// Slots of 128 bytes in each copy of the entries: 128, usually.
    pub entries: u32,
    /// The first and last LBA the partitions may use.
    pub first_usable: u64,
    pub last_usable: u64,
    pub disk_guid: String,
    /// A protective MBR at `start`.
    pub mbr: bool,
}

/// The bytes UEFI has kept for each copy of the entries, at least.
const ENTRIES_MIN: u64 = 16384;

impl Layout {
    /// A protective MBR at `start`, the backup at `last`, all usable between the room each copy of the entries
    /// has: [`ENTRIES_MIN`] for fewer than 128.
    pub fn new(sector: u64, start: u64, last: u64, entries: u32, disk_guid: &str) -> Layout {
        let esec = (entries as u64 * 128).max(ENTRIES_MIN).div_ceil(sector.max(1));
        Layout {
            sector,
            start,
            backup: last,
            entries,
            first_usable: start + 2 + esec,
            last_usable: last.saturating_sub(esec + 1),
            disk_guid: disk_guid.into(),
            mbr: true,
        }
    }

    /// The sectors one copy of the entries takes.
    #[cfg(feature = "write")]
    fn entry_sectors(&self) -> u64 {
        (self.entries as u64 * 128).div_ceil(self.sector)
    }
}

/// The GPT whose header is at `lba`, as [`write`] takes it, and its used entries; checked as UEFI does. For writing
/// it again changed, so None too for entries of another size than the 128 bytes [`write`] makes.
pub fn read_layout(f: &File, lba: u64, sector: u64) -> Option<(Layout, Vec<Entry>)> {
    let (h, e) = header_at(f, lba, sector, true).filter(|(h, _)| h.size == 128)?;
    let start = lba.checked_sub(1)?;
    let mut mbr = vec![0; sector as usize];
    f.read_exact_at(&mut mbr, start * sector).ok()?;
    let l = Layout {
        sector,
        start,
        backup: h.alt,
        entries: h.n as u32,
        first_usable: h.usable.0,
        last_usable: h.usable.1,
        disk_guid: h.disk_guid,
        mbr: mbr[510..512] == [0x55, 0xaa] && mbr[450] == 0xee,
    };
    Some((l, used(&e, h.size)))
}

#[cfg(feature = "write")]
fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("gpt: {why}"))
}

/// What is wrong with writing `parts` as `l` on a disk of `size` bytes.
#[cfg(feature = "write")]
fn check(l: &Layout, parts: &[Entry], size: u64) -> Result<(), String> {
    if !l.sector.is_power_of_two() || !(512..=4096).contains(&l.sector) {
        return Err(format!("sectors of {} bytes", l.sector));
    }
    if l.entries == 0 || l.entries as usize * 128 > ENTRIES_MAX {
        return Err(format!("{} entries", l.entries));
    }
    let esec = l.entry_sectors();
    let fits = l.start + 2 + esec <= l.first_usable
        && l.first_usable <= l.last_usable
        && l.last_usable.checked_add(esec).is_some_and(|x| x < l.backup)
        && l.backup.checked_add(1).and_then(|x| x.checked_mul(l.sector)).is_some_and(|x| x <= size);
    if !fits {
        return Err(format!(
            "LBA {} to {} usable between the copies at {} and {} does not fit on {} sectors",
            l.first_usable,
            l.last_usable,
            l.start + 1,
            l.backup,
            size / l.sector
        ));
    }
    parse_guid(&l.disk_guid).ok_or_else(|| format!("{}: not a GUID", l.disk_guid))?;
    let mut by_lba: Vec<&Entry> = parts.iter().collect();
    by_lba.sort_by_key(|p| p.first_lba);
    for (i, p) in by_lba.iter().enumerate() {
        let what = format!("partition {}", p.n);
        if p.n == 0 || p.n > l.entries || parts.iter().filter(|x| x.n == p.n).count() > 1 {
            return Err(format!("{what}: not one of {} slots, or twice", l.entries));
        }
        if parse_guid(&p.kind).is_none_or(|k| k == [0; 16]) || parse_guid(&p.uuid).is_none() {
            return Err(format!("{what}: its type or GUID"));
        }
        if p.name.encode_utf16().count() > 36 {
            return Err(format!("{what}: a name longer than 36"));
        }
        if p.first_lba < l.first_usable || p.first_lba > p.last_lba || p.last_lba > l.last_usable {
            return Err(format!("{what}: LBA {} to {} is not within the usable ones", p.first_lba, p.last_lba));
        }
        if by_lba.get(i + 1).is_some_and(|next| next.first_lba <= p.last_lba) {
            return Err(format!("{what} overlaps the next"));
        }
    }
    Ok(())
}

/// A header of `l`'s at `lba`, the other at `alt`, its entries at `at` with CRC32 `crc`: a whole sector.
#[cfg(feature = "write")]
fn header_bytes(l: &Layout, lba: u64, alt: u64, at: u64, crc: u32) -> Vec<u8> {
    let mut h = vec![0; l.sector as usize];
    h[..8].copy_from_slice(SIGNATURE);
    put(&mut h, 8, 0x10000, 4);
    put(&mut h, 12, 92, 4);
    put(&mut h, 24, lba, 8);
    put(&mut h, 32, alt, 8);
    put(&mut h, 40, l.first_usable, 8);
    put(&mut h, 48, l.last_usable, 8);
    h[56..72].copy_from_slice(&guid_bytes(&l.disk_guid));
    put(&mut h, 72, at, 8);
    put(&mut h, 80, l.entries as u64, 4);
    put(&mut h, 84, 128, 4);
    put(&mut h, 88, crc as u64, 4);
    let own = crc32(&h[..92]);
    put(&mut h, 16, own as u64, 4);
    h
}

/// `parts`, each in its slot `n`, as the GPT `l` says, on the disk or disk image `f`: the backup's entries and
/// header and a sync, then the primary's and a sync, so that a power cut leaves one whole copy, then the protective
/// MBR, which keeps the boot code of an MBR already there. The header of a backup the table had elsewhere (the
/// disk grew) is wiped last. Nothing is written when `l` or `parts` is wrong (InvalidInput): sizes, GUIDs, names,
/// partitions outside the usable LBAs or overlapping.
#[cfg(feature = "write")]
pub fn write(f: &File, l: &Layout, parts: &[Entry]) -> io::Result<()> {
    let size = f.metadata()?.len().max(seek_end(f));
    check(l, parts, size).map_err(invalid)?;
    let sector = || vec![0; l.sector as usize];
    let header_in = |lba: u64| {
        let mut s = sector();
        f.read_exact_at(&mut s, lba.checked_mul(l.sector)?).ok()?;
        header(&s).filter(|h| h.crc.is_some() && h.lba == lba)
    };
    let old_backup = header_in(l.start + 1).map(|h| h.alt).filter(|&alt| alt != l.backup);
    let mut e = vec![0; l.entries as usize * 128];
    for p in parts {
        let e = &mut e[(p.n as usize - 1) * 128..][..128];
        e[..16].copy_from_slice(&guid_bytes(&p.kind));
        e[16..32].copy_from_slice(&guid_bytes(&p.uuid));
        put(e, 32, p.first_lba, 8);
        put(e, 40, p.last_lba, 8);
        put(e, 48, p.attrs, 8);
        for (i, c) in p.name.encode_utf16().enumerate() {
            put(e, 56 + 2 * i, c as u64, 2);
        }
    }
    let crc = crc32(&e);
    e.resize(e.len().next_multiple_of(l.sector as usize), 0);
    let (primary, backup_at) = (l.start + 1, l.backup - l.entry_sectors());
    let w = |b: &[u8], lba: u64| f.write_all_at(b, lba * l.sector);
    w(&e, backup_at)?;
    w(&header_bytes(l, l.backup, primary, backup_at, crc), l.backup)?;
    f.sync_data()?;
    w(&e, primary + 1)?;
    w(&header_bytes(l, primary, l.backup, primary + 1, crc), primary)?;
    f.sync_data()?;
    if l.mbr {
        let mut m = sector();
        f.read_exact_at(&mut m, l.start * l.sector)?;
        if m[510..512] != [0x55, 0xaa] {
            m.fill(0);
        }
        m[440..510].fill(0);
        // Its one partition, all of the disk after it: CHS as the specification has them, the type, the LBAs.
        m[446..454].copy_from_slice(&[0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff]);
        put(&mut m, 454, primary, 4);
        put(&mut m, 458, (l.backup - l.start).min(u32::MAX as u64), 4);
        m[510..512].copy_from_slice(&[0x55, 0xaa]);
        w(&m, l.start)?;
    }
    if let Some(old) = old_backup.filter(|&old| header_in(old).is_some()) {
        w(&sector(), old)?;
    }
    f.sync_all()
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
        // A header copied elsewhere says it is at LBA 1: only the unchecked look takes it.
        f.write_all_at(&start[512..1024], 100 * 512).unwrap();
        assert_eq!(table_at(&f, 100, 512).map(|t| t.len()), Some(2));
        assert!(read_at(&f, 100, 512).is_none() && table_or(&img, 512, &|_| Some(100)).is_empty());
        let _ = std::fs::remove_file(&img);
    }
}

#[cfg(all(test, feature = "write"))]
mod write_tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::process::Command;

    const DISK: &str = "5f1c1c56-8d3a-4b2e-9f0a-1d2e3f405060";

    fn part(n: u32, kind: &str, first: u64, last: u64, name: &str) -> Entry {
        let uuid = format!("01234567-89ab-cdef-0123-4567890000{n:02x}");
        Entry { n, kind: kind.into(), uuid, name: name.into(), first_lba: first, last_lba: last, attrs: 0 }
    }

    /// A partition in slot 1 and one in slot 3, its attributes set.
    fn parts() -> Vec<Entry> {
        let esp = Entry { attrs: 1 << 2 | 1 << 60, ..part(3, ESP, 6144, 8191, "esp") };
        vec![part(1, ROOT_X86_64, 2048, 6143, "root ünïcode"), esp]
    }

    fn image(name: &str, size: u64) -> (std::path::PathBuf, File) {
        let img = std::env::temp_dir().join(format!("psboot-gpt-{name}-{}.img", std::process::id()));
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(size).unwrap();
        (img, f)
    }

    /// `sfdisk -d`'s header lines and each partition's fields; None without sfdisk.
    fn sfdisk(dev: &Path) -> Option<(Vec<String>, Vec<Vec<String>>)> {
        let out = match Command::new("sfdisk").arg("-d").arg(dev).output() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            o => o.unwrap(),
        };
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let dump = String::from_utf8(out.stdout).unwrap();
        let (head, parts): (Vec<&str>, Vec<&str>) = dump.lines().partition(|l| !l.contains(" : start="));
        let fields = |l: &str| l.split_once(" : ").unwrap().1.split(", ").map(|f| f.replace(' ', "")).collect();
        Some((head.iter().map(|l| l.to_string()).collect(), parts.iter().map(|l| fields(l)).collect()))
    }

    #[test]
    fn written_and_read_back() {
        let (img, f) = image("write", 8 << 20);
        let l = Layout::new(512, 0, (8 << 20) / 512 - 1, 128, DISK);
        assert_eq!((l.first_usable, l.last_usable), (34, 16350));
        write(&f, &l, &parts()).unwrap();
        assert_eq!(read(&f, 512).unwrap(), parts());
        assert_eq!(table(&img, 512), parts());
        assert_eq!(in_image(&std::fs::read(&img).unwrap()[..1 << 20]).unwrap(), parts());
        assert_eq!(read_layout(&f, 1, 512).unwrap(), (l.clone(), parts()));
        // The backup, alone, the same.
        assert_eq!(read_layout(&f, 16383, 512).map(|(b, p)| (b.backup, p)), Some((1, parts())));
        f.write_all_at(&[0; 512], 512).unwrap();
        assert_eq!(read(&f, 512).unwrap(), parts());
        write(&f, &l, &parts()).unwrap();

        let mut mbr = [0; 512];
        f.read_exact_at(&mut mbr, 0).unwrap();
        assert_eq!(mbr[446..462], [0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff, 1, 0, 0, 0, 0xff, 0x3f, 0, 0]);
        assert_eq!(mbr[510..], [0x55, 0xaa]);

        if let Some((head, p)) = sfdisk(&img) {
            for want in
                ["label: gpt", &format!("label-id: {}", DISK.to_uppercase()), "first-lba: 34", "last-lba: 16350"]
            {
                assert!(head.iter().any(|h| h == want), "{want} not in {head:?}");
            }
            let at = |n: &str| p.iter().find(|f| f.contains(&n.to_string())).unwrap_or_else(|| panic!("{n}: {p:?}"));
            let root = at("start=2048");
            assert!(
                root.contains(&"size=4096".into()) && root.contains(&format!("type={}", ROOT_X86_64.to_uppercase()))
            );
            assert!(
                root.contains(&"name=\"root\\xc3\\xbcn\\xc3\\xafcode\"".into())
                    && root.contains(&format!("uuid={}", parts()[0].uuid.to_uppercase()))
            );
            let esp = at("start=6144");
            assert!(
                esp.contains(&"size=2048".into()) && esp.contains(&"attrs=\"LegacyBIOSBootableGUID:60\"".into()),
                "{esp:?}"
            );
            let v = Command::new("sfdisk").arg("-V").arg(&img).output().unwrap();
            assert!(
                v.status.success() && String::from_utf8_lossy(&v.stdout).contains("No errors detected."),
                "{}",
                String::from_utf8_lossy(&v.stdout)
            );
        }
        let _ = std::fs::remove_file(&img);
    }

    /// 4096-byte sectors: the header in LBA 1 and the entries in 4 sectors.
    #[test]
    fn written_with_4k_sectors() {
        let (img, f) = image("4k", 8 << 20);
        let l = Layout::new(4096, 0, 2047, 128, DISK);
        assert_eq!((l.first_usable, l.last_usable), (6, 2042));
        let p = [part(1, LINUX_DATA, 256, 2042, "data")];
        write(&f, &l, &p).unwrap();
        assert_eq!(read(&f, 4096).unwrap(), p);
        assert_eq!(read_layout(&f, 1, 4096).unwrap(), (l, p.to_vec()));
        assert!(read(&f, 512).is_none());
        let _ = std::fs::remove_file(&img);
    }

    /// A GPT a platform keeps further in: its MBR at LBA 65536, 32 entries, the backup before space kept at the end.
    /// Found only on the disk its platform names, and only while its CRC32s are right.
    #[test]
    fn written_at_an_offset() {
        let (img, f) = image("offset", 64 << 20);
        let last = (64 << 20) / 512 - 1 - 34224;
        let l = Layout { first_usable: 65546, last_usable: last - 9, ..Layout::new(512, 65536, last, 32, DISK) };
        let p = [part(1, ROOT_X86_64, 65536 + 2048, 90111, "root"), part(2, ESP, 90112, last - 9, "esp")];
        write(&f, &l, &p).unwrap();
        assert!(read(&f, 512).is_none());
        assert_eq!(read_at(&f, 65537, 512).unwrap(), p);
        assert_eq!(read_at(&f, last, 512).unwrap(), p);
        assert_eq!(read_layout(&f, 65537, 512).unwrap(), (l, p.to_vec()));
        let named = |d: &Path| (d == img).then_some(65537);
        assert_eq!(table_or(&img, 512, &named), p);
        assert!(table(&img, 512).is_empty() && table_or(&img, 512, &|_| None).is_empty());
        assert!(table_or(Path::new("/nonexistent"), 512, &named).is_empty());
        let mut mbr = [0; 512];
        f.read_exact_at(&mut mbr, 65536 * 512).unwrap();
        assert_eq!((mbr[450], le(&mbr, 454, 4), le(&mbr, 458, 4)), (0xee, 65537, last - 65536));
        // Nothing before it.
        assert!(std::fs::read(&img).unwrap()[..65536 * 512].iter().all(|&b| b == 0));
        // An entry changed under its header: not a GPT anymore, though the unchecked look still lists it.
        f.write_all_at(b"X", 65538 * 512 + 56).unwrap();
        assert!(table_or(&img, 512, &named).is_empty());
        assert_eq!(table_at(&f, 65537, 512).map(|t| t.len()), Some(2));
        let _ = std::fs::remove_file(&img);
    }

    /// The disk grew: the backup at its new end, and no header where the old one was.
    #[test]
    fn a_moved_backup_leaves_no_header() {
        let (img, f) = image("grow", 8 << 20);
        let p = [part(1, LINUX_DATA, 2048, 4095, "a")];
        write(&f, &Layout::new(512, 0, 8191, 128, DISK), &p).unwrap();
        let (mut l, parts) = read_layout(&f, 1, 512).unwrap();
        (l.backup, l.last_usable) = (16383, 16350);
        write(&f, &l, &parts).unwrap();
        assert_eq!(read_layout(&f, 1, 512).unwrap(), (l, p.to_vec()));
        assert_eq!(read_at(&f, 16383, 512).unwrap(), p);
        let mut old = [0xff; 512];
        f.read_exact_at(&mut old, 8191 * 512).unwrap();
        assert_eq!(old, [0; 512]);
        let _ = std::fs::remove_file(&img);
    }

    /// Fewer entries than UEFI keeps room for, and entries of a size write does not make.
    #[test]
    fn room_and_size_of_entries() {
        let l = Layout::new(512, 0, 2047, 32, DISK);
        assert_eq!((l.first_usable, l.last_usable), (34, 2014));
        let (img, f) = image("size", 1 << 20);
        write(&f, &Layout::new(512, 0, 2047, 128, DISK), &[part(1, LINUX_DATA, 34, 100, "a")]).unwrap();
        let mut h = [0; 512];
        f.read_exact_at(&mut h, 512).unwrap();
        put(&mut h, 80, 64, 4);
        put(&mut h, 84, 256, 4);
        put(&mut h, 16, 0, 4);
        let own = crc32(&h[..92]);
        put(&mut h, 16, own as u64, 4);
        f.write_all_at(&h, 512).unwrap();
        assert_eq!(read_at(&f, 1, 512).map(|p| p.len()), Some(1));
        assert!(read_layout(&f, 1, 512).is_none());
        let _ = std::fs::remove_file(&img);
    }

    #[test]
    fn an_mbrs_boot_code_kept() {
        let (img, f) = image("boot", 1 << 20);
        let mut mbr = [0x90; 512];
        mbr[510..].copy_from_slice(&[0x55, 0xaa]);
        f.write_all_at(&mbr, 0).unwrap();
        let l = Layout::new(512, 0, 2047, 128, DISK);
        write(&f, &l, &[]).unwrap();
        f.read_exact_at(&mut mbr, 0).unwrap();
        assert!(mbr[..440].iter().all(|&b| b == 0x90) && mbr[440..446].iter().all(|&b| b == 0));
        assert_eq!((mbr[450], &mbr[462..510]), (0xee, &[0; 48][..]));
        assert_eq!(read(&f, 512).unwrap(), []);
        // None asked for: the sector as it was.
        f.write_all_at(&[7; 512], 0).unwrap();
        write(&f, &Layout { mbr: false, ..l }, &[]).unwrap();
        f.read_exact_at(&mut mbr, 0).unwrap();
        assert_eq!(mbr, [7; 512]);
        let _ = std::fs::remove_file(&img);
    }

    #[test]
    fn nothing_written_when_wrong() {
        let (img, f) = image("wrong", 1 << 20);
        let l = Layout::new(512, 0, 2047, 128, DISK);
        let ok = part(1, LINUX_DATA, 34, 100, "a");
        let wrong = [
            (l.clone(), vec![ok.clone(), part(2, LINUX_DATA, 100, 200, "b")]),
            (l.clone(), vec![ok.clone(), part(1, LINUX_DATA, 200, 300, "b")]),
            (l.clone(), vec![part(129, LINUX_DATA, 200, 300, "b")]),
            (l.clone(), vec![part(0, LINUX_DATA, 200, 300, "b")]),
            (l.clone(), vec![part(1, LINUX_DATA, 33, 100, "a")]),
            (l.clone(), vec![part(1, LINUX_DATA, 34, 2015, "a")]),
            (l.clone(), vec![part(1, LINUX_DATA, 100, 99, "a")]),
            (l.clone(), vec![part(1, "not-a-guid", 34, 100, "a")]),
            (l.clone(), vec![part(1, "00000000-0000-0000-0000-000000000000", 34, 100, "a")]),
            (l.clone(), vec![part(1, LINUX_DATA, 34, 100, &"x".repeat(37))]),
            (Layout { disk_guid: "x".into(), ..l.clone() }, vec![]),
            (Layout::new(512, 0, 2048, 128, DISK), vec![]),
            (Layout::new(1024 + 512, 0, 600, 128, DISK), vec![]),
            (Layout::new(512, 0, 2047, 0, DISK), vec![]),
            (Layout { first_usable: 33, ..l.clone() }, vec![]),
        ];
        for (l, p) in wrong {
            assert_eq!(write(&f, &l, &p).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{l:?} {p:?}");
        }
        assert!(std::fs::read(&img).unwrap().iter().all(|&b| b == 0));
        write(&f, &l, &[ok.clone(), Entry { name: "x".repeat(36), ..part(2, LINUX_DATA, 101, 2014, "") }]).unwrap();
        let _ = std::fs::remove_file(&img);
    }

    /// sfdisk reads a table with 4096-byte sectors from a device that has them.
    #[test]
    #[ignore = "needs root and losetup"]
    fn sfdisk_reads_4k_sectors() {
        let (img, f) = image("4k-loop", 8 << 20);
        write(&f, &Layout::new(4096, 0, 2047, 128, DISK), &[part(1, LINUX_DATA, 256, 2042, "data")]).unwrap();
        let out = Command::new("losetup").args(["-f", "--show", "-b", "4096"]).arg(&img).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let dev = String::from_utf8(out.stdout).unwrap().trim().to_string();
        let dump = sfdisk(Path::new(&dev));
        Command::new("losetup").args(["-d", &dev]).status().unwrap();
        if let Some((head, p)) = dump {
            assert!(head.iter().any(|h| h == "sector-size: 4096"), "{head:?}");
            assert!(p[0].contains(&"start=256".into()) && p[0].contains(&"size=1787".into()), "{p:?}");
        }
        let _ = std::fs::remove_file(&img);
    }
}
