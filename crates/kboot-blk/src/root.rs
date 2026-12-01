//! Finding a root: file systems by LABEL= and UUID=, GPT partitions by
//! PARTLABEL= and PARTUUID=, then by partition type. Stage-1 and the
//! payload each say where the disks are ([`Disks`]).
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Discoverable Partitions Specification.
pub const XBOOTLDR: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";
pub const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
pub const ROOT_X86_64: &str = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709";
pub const LINUX_DATA: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
/// Where BLS entries may be: /boot on its own first, then a root.
pub const TYPES: [&str; 4] = [XBOOTLDR, ESP, ROOT_X86_64, LINUX_DATA];

/// The bytes of a GUID as they are on disk.
pub fn guid_bytes(g: &str) -> [u8; 16] {
    let hex = g.replace('-', "");
    let h: Vec<u8> = (0..16).map(|i| hex.get(i * 2..i * 2 + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0)).collect();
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

fn uuid(b: &[u8]) -> String {
    let h = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", h(&b[0..4]), h(&b[4..6]), h(&b[6..8]), h(&b[8..10]), h(&b[10..16]))
}

fn le(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n].iter().rev().fold(0, |v, &x| v << 8 | x as u64)
}

pub struct Fs {
    pub kind: &'static str,
    pub label: String,
    pub uuid: String,
}

/// How many bytes [`fs_in`] looks at.
pub const PROBE: usize = 0x11000;

/// ext4, btrfs, xfs or vfat from the first [`PROBE`] bytes.
pub fn fs_in(b: &[u8]) -> Option<Fs> {
    let text = |r: &[u8]| String::from_utf8_lossy(r.split(|&c| c == 0).next().unwrap_or_default()).trim_end().to_string();
    if b.len() < PROBE {
        return None;
    }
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
    if b[0x1fe..0x200] == [0x55, 0xaa] {
        let at = if &b[0x52..0x57] == b"FAT32" { 0x43 } else if &b[0x36..0x39] == b"FAT" { 0x27 } else { return None };
        let id = le(b, at, 4);
        let label = text(&b[at + 4..at + 15]);
        let label = if label == "NO NAME" { String::new() } else { label };
        return Some(Fs { kind: "vfat", label, uuid: format!("{:04X}-{:04X}", id >> 16, id & 0xffff) });
    }
    None
}

pub fn probe(dev: &Path) -> Option<Fs> {
    let mut b = vec![0; PROBE];
    File::open(dev).ok()?.read_exact_at(&mut b, 0).ok()?;
    fs_in(&b)
}

pub struct Entry {
    pub n: u32,
    pub kind: String,
    pub uuid: String,
    pub name: String,
    pub first_lba: u64,
}

/// The used entries of a disk's GPT, the PS5 M.2 SSD's (LBA 65537) too.
pub fn table(disk: &Path, sector: u64) -> Vec<Entry> {
    let Ok(f) = File::open(disk) else { return vec![] };
    // Whole sectors: PS5 OS's disk devices read nothing less.
    for lba in [1, 65537] {
        let mut h = vec![0; sector as usize];
        if f.read_exact_at(&mut h, lba * sector).is_err() || &h[..8] != b"EFI PART" {
            continue;
        }
        let (at, n, size) = (le(&h, 72, 8), le(&h, 80, 4).min(256), le(&h, 84, 4) as usize);
        let mut e = vec![0; (n as usize * size).next_multiple_of(sector as usize)];
        if size < 128 || f.read_exact_at(&mut e, at * sector).is_err() {
            continue;
        }
        e.truncate(n as usize * size);
        return e
            .chunks(size)
            .enumerate()
            .filter(|(_, e)| e[..16].iter().any(|&b| b != 0))
            .map(|(i, e)| {
                let name: Vec<u16> = e[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
                Entry { n: i as u32 + 1, kind: guid(&e[..16]), uuid: guid(&e[16..32]), name: String::from_utf16_lossy(&name), first_lba: le(e, 32, 8) }
            })
            .collect();
    }
    vec![]
}

pub struct Part {
    pub dev: PathBuf,
    pub entry: Entry,
}

/// Where the disks are.
pub trait Disks {
    /// Whole disks with their logical sector size, in the order to look at them.
    fn disks(&self) -> Vec<(PathBuf, u64)>;
    /// The device node of partition n.
    fn partition(&self, disk: &Path, n: u32) -> Option<PathBuf>;
    /// Every node that may hold a file system, in the order to look at them.
    fn devices(&self) -> Vec<PathBuf>;

    fn partitions(&self) -> Vec<Part> {
        let mut v = vec![];
        for (disk, sector) in self.disks() {
            for entry in table(&disk, sector) {
                if let Some(dev) = self.partition(&disk, entry.n) {
                    v.push(Part { dev, entry });
                }
            }
        }
        v
    }

    /// LABEL= and UUID= name file systems, PARTLABEL= and PARTUUID= GPT
    /// partitions with one on them, anything else a node. LABEL= and
    /// PARTLABEL= stand in for each other where `boots` says yes.
    fn find(&self, spec: &str, boots: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        let by_fs = |f: &dyn Fn(&Fs) -> bool| self.devices().into_iter().find(|d| probe(d).is_some_and(|fs| f(&fs)));
        let by_part = |f: &dyn Fn(&Entry) -> bool| {
            self.partitions().into_iter().find(|p| f(&p.entry) && probe(&p.dev).is_some()).map(|p| p.dev)
        };
        match spec.split_once('=') {
            Some(("LABEL", v)) => by_fs(&|f| f.label == v).or_else(|| by_part(&|e| e.name == v).filter(|d| boots(d))),
            Some(("UUID", v)) => by_fs(&|f| f.uuid.eq_ignore_ascii_case(v)),
            Some(("PARTLABEL", v)) => by_part(&|e| e.name == v).or_else(|| by_fs(&|f| f.label == v).filter(|d| boots(d))),
            Some(("PARTUUID", v)) => by_part(&|e| e.uuid.eq_ignore_ascii_case(v)),
            _ => Some(PathBuf::from(spec)).filter(|d| d.exists()),
        }
    }

    /// The first partition of [`TYPES`], in that order, that boots.
    fn by_type(&self, boots: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        let parts = self.partitions();
        TYPES.iter().find_map(|t| parts.iter().filter(|p| p.entry.kind == *t && probe(&p.dev).is_some()).map(|p| p.dev.clone()).find(|d| boots(d)))
    }
}

/// Linux: /sys/class/block and /dev. USB drives before the SSD.
pub struct Sysfs;

fn sys() -> PathBuf {
    PathBuf::from(std::env::var("PS5_ROOT_SYS").unwrap_or_else(|_| "/sys/class/block".into()))
}

fn ordered(mut v: Vec<String>) -> Vec<String> {
    v.sort_by_key(|d| (d.starts_with("nvme"), d.clone()));
    v
}

impl Disks for Sysfs {
    fn disks(&self) -> Vec<(PathBuf, u64)> {
        let names = fs::read_dir(sys()).into_iter().flatten().flatten().filter(|e| !e.path().join("partition").exists());
        let names = ordered(names.map(|e| e.file_name().to_string_lossy().into_owned()).collect());
        names
            .into_iter()
            .map(|d| {
                let sector = fs::read_to_string(sys().join(&d).join("queue/logical_block_size")).ok().and_then(|s| s.trim().parse().ok());
                (Path::new("/dev").join(d), sector.unwrap_or(512))
            })
            .collect()
    }

    fn partition(&self, disk: &Path, n: u32) -> Option<PathBuf> {
        let dir = sys().join(disk.file_name()?);
        fs::read_dir(dir)
            .ok()?
            .flatten()
            .find(|c| fs::read_to_string(c.path().join("partition")).is_ok_and(|p| p.trim() == n.to_string()))
            .map(|c| Path::new("/dev").join(c.file_name()))
    }

    fn devices(&self) -> Vec<PathBuf> {
        let names = fs::read_dir(sys()).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        ordered(names.collect()).into_iter().map(|d| Path::new("/dev").join(d)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn guids() {
        let g = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709";
        assert_eq!(guid(&guid_bytes(g)), g);
    }

    #[test]
    fn gpt_and_file_systems() {
        let dir = std::env::temp_dir().join(format!("ps5-root-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("disk.img");
        File::create(&img).unwrap().set_len(8 << 20).unwrap();
        let mut c = Command::new("sfdisk").args(["--quiet"]).arg(&img).stdin(Stdio::piped()).spawn().unwrap();
        let script = format!("label: gpt\nstart=2048, size=4096, type={ROOT_X86_64}, name=ps5root, uuid=01234567-89ab-cdef-0123-456789abcdef\nstart=6144, size=2048, type=uefi, name=ps5boot\n");
        c.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
        let t = table(&img, 512);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].n, t[0].kind.as_str(), t[0].uuid.as_str(), t[0].name.as_str()), (1, ROOT_X86_64, "01234567-89ab-cdef-0123-456789abcdef", "ps5root"));
        assert_eq!((t[1].n, t[1].kind.as_str(), t[1].name.as_str()), (2, ESP, "ps5boot"));
        assert_eq!((t[0].first_lba, t[1].first_lba), (2048, 6144));

        for (kind, mkfs) in [("ext4", vec!["mke2fs", "-q", "-F", "-t", "ext4", "-L", "r1", "-U", "11111111-2222-3333-4444-555555555555"]), ("vfat", vec!["mkfs.vfat", "-n", "BOOT", "-i", "1234ABCD", "-C"])] {
            let f = dir.join(kind);
            let _ = fs::remove_file(&f);
            let mut args = mkfs[1..].to_vec();
            let p = f.to_string_lossy().into_owned();
            args.push(&p);
            args.push(if kind == "vfat" { "8192" } else { "8M" });
            assert!(Command::new(mkfs[0]).args(&args).status().unwrap().success());
            let fs = probe(&f).unwrap();
            assert_eq!(fs.kind, kind);
            match kind {
                "ext4" => assert_eq!((fs.label.as_str(), fs.uuid.as_str()), ("r1", "11111111-2222-3333-4444-555555555555")),
                _ => assert_eq!((fs.label.as_str(), fs.uuid.as_str()), ("BOOT", "1234-ABCD")),
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
